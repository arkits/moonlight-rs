//! Video stream: UDP receive → (decrypt) → FEC queue → depacketize → decode.
//!
//! Threads:
//! - `ml-video-ping`: keeps the host's NAT mapping / client address fresh.
//! - `ml-video-recv`: socket → queue → depacketizer, hands AUs to the decoder thread.
//! - `ml-video-dec`: feeds the platform decoder, so a slow decode never stalls
//!   the socket (which would overflow the kernel buffer and lose packets).

pub mod av1;
pub mod depacketizer;
pub mod queue;

use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use crossbeam_channel::{Receiver, Sender, TrySendError};
use moonlight_common::stream_config::VideoFormats;

use crate::control::ControlHandle;
use crate::crypto::StreamCipher;
use crate::handshake::{Negotiated, SS_ENC_VIDEO};
use crate::session::{SessionEvent, TerminationReason};
use crate::{Result, udp};
pub use depacketizer::AccessUnit;
use depacketizer::{Depacketizer, Recovery};
use queue::{AddResult, VideoQueue};

const FIRST_FRAME_TIMEOUT: Duration = Duration::from_secs(10);
const SOCKET_BUFFER: usize = 8 * 1024 * 1024;

/// Platform video decoder.
pub trait VideoDecoder: Send + 'static {
    /// Called once before the first frame.
    fn setup(&mut self, format: VideoFormats, width: u32, height: u32, fps: u32) -> Result<()>;
    /// Decode one access unit. Return `false` to request an IDR frame (decoder error).
    fn decode(&mut self, au: &AccessUnit) -> bool;
    /// Can this decoder keep going when the host invalidates reference frames
    /// (instead of needing a new IDR after packet loss)?
    fn supports_rfi(&self, _format: VideoFormats) -> bool {
        false
    }
}

#[derive(Default)]
pub struct VideoStats {
    pub frames_received: AtomicU64,
    pub frames_decoded: AtomicU64,
    pub frames_dropped: AtomicU64,
    pub bytes_received: AtomicU64,
    pub packets_recovered: AtomicU64,
    pub frames_lost: AtomicU64,
    pub idr_requests: AtomicU64,
    pub rfi_requests: AtomicU64,
    /// Sum of network+queue latency (µs) for decoded frames, for averaging.
    pub decode_time_us_total: AtomicU64,
    pub host_latency_100us_total: AtomicU64,
    /// ENet round-trip time to the host (control stream).
    pub rtt_ms: std::sync::atomic::AtomicU32,
    pub rtt_var_ms: std::sync::atomic::AtomicU32,
    /// Audio packets handed to the Opus decoder (including concealed ones).
    pub audio_packets: AtomicU64,
    pub audio_recovered: AtomicU64,
    pub audio_concealed: AtomicU64,
    /// Longest silence between any two video packets (µs) since last read —
    /// a network stall (Wi-Fi scans, AWDL) shows up here first.
    pub packet_gap_max_us: AtomicU64,
    /// Longest gap between two completed frames (µs) since last read.
    pub frame_gap_max_us: AtomicU64,
    /// Longest single `decode()` call (µs) since last read.
    pub decode_max_us: AtomicU64,
    /// Longest gap between consecutive frames' *capture* times on the host (µs,
    /// from RTP timestamps) since last read. Large here = the host sent no frames
    /// (static screen, loading); large only in `frame_gap_max_us` = the network held them.
    pub host_gap_max_us: AtomicU64,
}

pub struct VideoStream {
    pub threads: Vec<std::thread::JoinHandle<()>>,
}

#[allow(clippy::too_many_arguments)]
pub fn start(
    host: IpAddr,
    neg: &Negotiated,
    key: [u8; 16],
    mut decoder: Box<dyn VideoDecoder>,
    width: u32,
    height: u32,
    fps: u32,
    control: ControlHandle,
    events: Sender<SessionEvent>,
    stop: Arc<AtomicBool>,
    stats: Arc<VideoStats>,
    saw_video: Arc<AtomicBool>,
) -> Result<VideoStream> {
    decoder.setup(neg.video_format, width, height, fps)?;
    let rfi = neg.rfi;
    let socket = udp::bind(host, SOCKET_BUFFER)?;
    socket.set_read_timeout(Some(Duration::from_millis(100)))?;
    let remote = SocketAddr::new(host, neg.video_port);

    let ping = udp::start_pinger(
        "ml-video-ping",
        socket.try_clone()?,
        remote,
        neg.video_ping,
        stop.clone(),
    )?;

    let (au_tx, au_rx) = crossbeam_channel::bounded::<AccessUnit>(16);
    let dec_thread = {
        let control = control.clone();
        let stop = stop.clone();
        let stats = stats.clone();
        std::thread::Builder::new()
            .name("ml-video-dec".into())
            .spawn(move || decode_loop(decoder, au_rx, control, stop, stats))?
    };

    let encrypted = neg.encryption & SS_ENC_VIDEO != 0;
    let recv_thread = {
        let packet_size = neg.packet_size as usize;
        let format = neg.video_format;
        let version = neg.app_version;
        std::thread::Builder::new()
            .name("ml-video-recv".into())
            .spawn(move || {
                let cipher = encrypted.then(|| StreamCipher::new(key));
                if let Err(reason) = recv_loop(
                    socket,
                    packet_size,
                    format,
                    version,
                    rfi,
                    cipher,
                    au_tx,
                    control,
                    &stop,
                    &stats,
                    &saw_video,
                ) && !stop.load(Ordering::Relaxed)
                {
                    let _ = events.send(SessionEvent::Terminated(reason));
                }
            })?
    };
    Ok(VideoStream {
        threads: vec![ping, recv_thread, dec_thread],
    })
}

#[allow(clippy::too_many_arguments)]
fn recv_loop(
    socket: UdpSocket,
    packet_size: usize,
    format: VideoFormats,
    version: crate::handshake::AppVersion,
    rfi: bool,
    cipher: Option<StreamCipher>,
    au_tx: Sender<AccessUnit>,
    control: ControlHandle,
    stop: &AtomicBool,
    stats: &VideoStats,
    saw_video: &AtomicBool,
) -> std::result::Result<(), TerminationReason> {
    let mut queue = VideoQueue::new(packet_size);
    let mut depack = Depacketizer::new(format, version, rfi);
    // Debug aid: MOONLIGHT_SIM_VIDEO_LOSS=<percent> drops that share of video packets.
    let sim_loss: u32 = std::env::var("MOONLIGHT_SIM_VIDEO_LOSS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    if rfi {
        tracing::info!("reference frame invalidation enabled");
    }
    let recv_len = queue.shard_len() + 64 + if cipher.is_some() { 32 } else { 0 };
    let mut enc_buf = vec![0u8; recv_len];
    // recvmmsg on Linux: one syscall per burst instead of per packet.
    let mut batch = crate::udp::BatchReceiver::new();
    let started = std::time::Instant::now();
    let mut got_data = false;
    let mut got_frame = false;
    let mut last_idr_request = std::time::Instant::now() - Duration::from_secs(1);
    let mut last_packet: Option<std::time::Instant> = None;
    let mut last_frame: Option<std::time::Instant> = None;
    let mut last_rtp: Option<u32> = None;

    while !stop.load(Ordering::Relaxed) {
        let mut buf = queue.take_buffer();
        buf.resize(recv_len, 0);
        let n = match &cipher {
            None => match batch.recv(&socket, &mut buf) {
                Ok(n) => n,
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    queue.recycle(buf);
                    if !got_frame && started.elapsed() > FIRST_FRAME_TIMEOUT {
                        return Err(if got_data {
                            TerminationReason::NoVideoFrame
                        } else {
                            TerminationReason::NoVideoTraffic
                        });
                    }
                    continue;
                }
                Err(e) => {
                    tracing::error!("video socket: {e}");
                    return Err(TerminationReason::ConnectionLost);
                }
            },
            Some(c) => match batch.recv(&socket, &mut enc_buf) {
                Ok(n) if n > 32 => {
                    // iv[12] ‖ LE32 frameNumber ‖ tag[16] ‖ ciphertext
                    let (hdr, body) = enc_buf[..n].split_at_mut(32);
                    if !c.open(&hdr[..12], &hdr[16..32], body) {
                        queue.recycle(buf);
                        continue;
                    }
                    buf[..body.len()].copy_from_slice(body);
                    body.len()
                }
                Ok(_) => {
                    queue.recycle(buf);
                    continue;
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    queue.recycle(buf);
                    if !got_frame && started.elapsed() > FIRST_FRAME_TIMEOUT {
                        return Err(TerminationReason::NoVideoTraffic);
                    }
                    continue;
                }
                Err(_) => return Err(TerminationReason::ConnectionLost),
            },
        };
        buf.truncate(n);
        got_data = true;
        let now = std::time::Instant::now();
        if let Some(prev) = last_packet.replace(now) {
            stats.packet_gap_max_us.fetch_max(now.duration_since(prev).as_micros() as u64, Ordering::Relaxed);
        }
        if sim_loss > 0 && rand::random::<u32>() % 100 < sim_loss {
            queue.recycle(buf);
            continue;
        }
        stats.bytes_received.fetch_add(n as u64, Ordering::Relaxed);

        let AddResult::Frame(frame) = queue.add_packet(buf) else {
            continue;
        };
        if let Some(prev) = last_frame.replace(now) {
            stats.frame_gap_max_us.fetch_max(now.duration_since(prev).as_micros() as u64, Ordering::Relaxed);
        }
        let lost = std::mem::take(&mut queue.lost_frame_pending);
        stats
            .packets_recovered
            .store(queue.stats.packets_recovered, Ordering::Relaxed);
        stats
            .frames_lost
            .store(queue.stats.frames_lost, Ordering::Relaxed);
        let result = depack.process(&frame, lost);
        for p in frame.packets {
            queue.recycle(p);
        }
        match result.request {
            Some(Recovery::Rfi { start, end }) => {
                stats.rfi_requests.fetch_add(1, Ordering::Relaxed);
                control.invalidate_refs(start, end);
            }
            Some(Recovery::Idr) => {
                if last_idr_request.elapsed() > Duration::from_millis(100) {
                    stats.idr_requests.fetch_add(1, Ordering::Relaxed);
                    control.request_idr();
                    last_idr_request = std::time::Instant::now();
                }
            }
            None => {}
        }
        match result.frame {
            Some((au, ltr)) => {
                got_frame = true;
                saw_video.store(true, Ordering::Relaxed);
                stats.frames_received.fetch_add(1, Ordering::Relaxed);
                if let Some(prev) = last_rtp.replace(au.rtp_timestamp) {
                    // 90 kHz clock.
                    let us = au.rtp_timestamp.wrapping_sub(prev) as u64 * 100 / 9;
                    if us < 10_000_000 {
                        stats.host_gap_max_us.fetch_max(us, Ordering::Relaxed);
                    }
                }
                if let Some(l) = au.host_latency_100us {
                    stats
                        .host_latency_100us_total
                        .fetch_add(l as u64, Ordering::Relaxed);
                }
                if ltr {
                    control.ack_ltr(au.frame_index);
                }
                match au_tx.try_send(au) {
                    Ok(()) => {}
                    Err(TrySendError::Full(_)) => {
                        // Decoder is behind: dropping breaks the reference chain, so resync.
                        stats.frames_dropped.fetch_add(1, Ordering::Relaxed);
                        depack.require_idr();
                        stats.idr_requests.fetch_add(1, Ordering::Relaxed);
                        control.request_idr();
                    }
                    Err(TrySendError::Disconnected(_)) => return Ok(()),
                }
            }
            None => {
                stats.frames_dropped.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
    Ok(())
}

fn decode_loop(
    mut decoder: Box<dyn VideoDecoder>,
    rx: Receiver<AccessUnit>,
    control: ControlHandle,
    stop: Arc<AtomicBool>,
    stats: Arc<VideoStats>,
) {
    // Debug aid: MOONLIGHT_DUMP_AU=<dir> writes the first 10 access units to disk.
    let dump_dir = std::env::var("MOONLIGHT_DUMP_AU").ok();
    let mut dumped = 0;
    while !stop.load(Ordering::Relaxed) {
        let Ok(au) = rx.recv_timeout(Duration::from_millis(100)) else {
            continue;
        };
        if let Some(dir) = &dump_dir
            && dumped < 10
        {
            let _ = std::fs::write(format!("{dir}/au{dumped}.bin"), &au.data);
            dumped += 1;
        }
        let started = std::time::Instant::now();
        let ok = decoder.decode(&au);
        stats.decode_max_us.fetch_max(started.elapsed().as_micros() as u64, Ordering::Relaxed);
        if ok {
            stats.frames_decoded.fetch_add(1, Ordering::Relaxed);
            stats.decode_time_us_total.fetch_add(
                au.receive_time.elapsed().as_micros() as u64,
                Ordering::Relaxed,
            );
        } else {
            tracing::warn!(
                frame = au.frame_index,
                "decoder rejected frame; requesting IDR"
            );
            control.request_idr();
        }
    }
}
