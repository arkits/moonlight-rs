//! Video pipeline: capture → encode → packetize (+FEC) → paced UDP send.

pub mod capture;
pub mod encoder;
#[cfg_attr(target_os = "macos", allow(dead_code))]
pub mod ltr;
pub mod nv12;
pub mod packetizer;
pub mod seal;
#[cfg(has_x264)]
pub mod x264;
#[cfg(target_os = "windows")]
pub mod amf;
#[cfg(any(target_os = "windows", target_os = "linux"))]
pub mod dl;
#[cfg(any(target_os = "windows", target_os = "linux"))]
pub mod nvenc;
#[cfg(any(target_os = "windows", target_os = "linux"))]
pub mod qsv;
#[cfg(target_os = "macos")]
pub mod sck;
#[cfg(target_os = "macos")]
pub mod vt;

use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, RecvTimeoutError, Sender};

use crate::host::{LaunchSession, Options};
use crate::stream::{Shared, StreamParams, is_ping, wait_for_ping};
use capture::Frame;
use encoder::{EncoderConfig, Request};
use packetizer::{FRAME_IDR, FRAME_P, FRAME_RFI, Packetizer};

/// FEC percentage per block (Sunshine's default).
const FEC_PERCENTAGE: usize = 20;
/// Termination code for "the host failed to start/keep the encoder".
pub(crate) const ERR_ENCODER: u32 = 0x800e_9403;
/// Leave headroom below 1 Gbps so bursts don't overrun the client's buffer.
const PACING_BYTES_PER_MS: usize = 1_000_000_000 * 80 / 100 / 1000 / 8;
/// Re-send the last frame this often when the screen is static (capture APIs
/// that only deliver changes), so the client's stream never looks dead.
pub(crate) const KEEPALIVE: Duration = Duration::from_millis(250);

pub fn run(sock: UdpSocket, launch: LaunchSession, params: StreamParams, opts: Options, shared: Arc<Shared>) {
    let Some(peer) = wait_for_ping(&sock, &launch.ping_payload, &shared, Duration::from_secs(20)) else {
        if !shared.stopping() {
            tracing::warn!("no video ping from the client");
            shared.fail(ERR_ENCODER);
        }
        return;
    };
    tracing::info!(%peer, "video peer");
    crate::rt::set_thread_priority(crate::rt::Priority::High);
    let peer = Arc::new(Mutex::new(peer));
    let pinger = spawn_ping_listener(&sock, launch.ping_payload, peer.clone(), shared.clone());
    let (tx, rx) = crossbeam_channel::bounded::<Frame>(1);
    let capture = {
        let (shared, opts, params, rx2) = (shared.clone(), opts.clone(), params.clone(), rx.clone());
        std::thread::Builder::new().name("host-capture".into()).spawn(move || capture_loop(&opts, &params, &shared, tx, rx2))
    };
    if let Err(e) = stream(&sock, &peer, &params, &launch, &shared, rx) {
        tracing::error!("video stream failed: {e:#}");
        shared.fail(ERR_ENCODER);
    }
    shared.stop.store(true, Ordering::Relaxed);
    if let Ok(t) = capture {
        let _ = t.join();
    }
    if let Ok(t) = pinger {
        let _ = t.join();
    }
}

/// The client may re-ping from a new port (NAT rebinding): follow it. Runs on its
/// own thread so the sending socket can stay blocking (a non-blocking UDP socket
/// drops packets whenever a keyframe burst fills the send buffer).
fn spawn_ping_listener(sock: &UdpSocket, payload: [u8; 16], peer: Arc<Mutex<SocketAddr>>, shared: Arc<Shared>) -> std::io::Result<std::thread::JoinHandle<()>> {
    let sock = sock.try_clone()?;
    sock.set_read_timeout(Some(Duration::from_millis(100)))?;
    std::thread::Builder::new().name("host-video-ping".into()).spawn(move || {
        let mut buf = [0u8; 64];
        while !shared.stopping() {
            if let Ok((n, from)) = sock.recv_from(&mut buf)
                && is_ping(&buf[..n], &payload)
            {
                let mut p = peer.lock().unwrap();
                if *p != from {
                    tracing::info!(%from, "video peer moved");
                    *p = from;
                }
            }
        }
    })
}

pub(crate) fn capture_loop(opts: &Options, params: &StreamParams, shared: &Shared, tx: Sender<Frame>, rx: Receiver<Frame>) {
    crate::rt::set_thread_priority(crate::rt::Priority::High);
    let mut source = match capture::open(&opts.capture, opts.display.as_deref(), params.width, params.height, params.fps, params.color) {
        Ok(s) => s,
        Err(e) => {
            tracing::error!("screen capture: {e:#}");
            return shared.fail(ERR_ENCODER);
        }
    };
    *shared.capture_size.lock().unwrap() = source.size();
    while !shared.stopping() {
        match source.next_frame() {
            Ok(None) => {}
            Ok(Some(f)) => {
                // Only the newest frame matters: replace one the encoder hasn't taken yet.
                if let Err(crossbeam_channel::TrySendError::Full(f)) = tx.try_send(f) {
                    let _ = rx.try_recv();
                    let _ = tx.try_send(f);
                }
            }
            Err(e) => {
                tracing::error!("screen capture: {e:#}");
                return shared.fail(ERR_ENCODER);
            }
        }
    }
}

#[derive(Default)]
struct Timing {
    frames: u64,
    encode: Duration,
    /// Part of `encode` spent splitting frames into packets and computing FEC.
    packetize: Duration,
    send: Duration,
    bytes: usize,
    keyframes: u32,
    recoveries: u32,
    since: Option<Instant>,
}

fn stream(sock: &UdpSocket, peer: &Mutex<SocketAddr>, params: &StreamParams, launch: &LaunchSession, shared: &Shared, frames: Receiver<Frame>) -> anyhow::Result<()> {
    let first = loop {
        match frames.recv_timeout(Duration::from_millis(100)) {
            Ok(f) => break f,
            Err(RecvTimeoutError::Timeout) if !shared.stopping() && shared.started.elapsed() < Duration::from_secs(30) => {}
            _ => anyhow::bail!("no frames from the capture"),
        }
    };
    let encoder = encoder::open_for(
        EncoderConfig {
            codec: params.codec,
            width: params.width,
            height: params.height,
            fps: params.fps,
            bitrate_kbps: params.bitrate_kbps,
            color: params.color,
            max_ref_frames: params.max_ref_frames,
        },
        &first,
    )?;
    let (cw, ch) = first.size();
    tracing::info!(encoder = %encoder.name(), capture = format!("{cw}x{ch}"), stream = format!("{}x{}", params.width, params.height), fps = params.fps, kbps = params.bitrate_kbps, rfi = encoder.supports_rfi(), "video encoding");

    let packetizer = Packetizer::new(params.packet_size, FEC_PERCENTAGE, params.min_fec_packets);
    let blocksize = packetizer.blocksize();
    // The client shrank `packetSize` by the prefix length, so sealed packets still fit its MTU.
    let sealer = (params.encryption & crate::rtsp::SS_ENC_VIDEO != 0).then(|| seal::VideoSealer::new(&launch.rikey, launch.video_nonce.clone()));
    if sealer.is_some() {
        tracing::info!("video encryption on");
    }
    // Sending is paced, so a large frame takes a couple of milliseconds to leave. It
    // happens on its own thread: the next frame is already encoding meanwhile, which
    // is what lets the stream hold its frame rate when encode time + send time
    // exceeds the frame interval.
    let (send_tx, send_rx) = crossbeam_channel::bounded::<Vec<u8>>(2);
    let (spare_tx, spare_rx) = crossbeam_channel::bounded::<Vec<u8>>(4);
    let send_nanos = AtomicU64::new(0);
    std::thread::scope(|scope| {
        std::thread::Builder::new().name("host-video-send".into()).spawn_scoped(scope, || {
            crate::rt::set_thread_priority(crate::rt::Priority::High);
            send_loop(sock, peer, blocksize, sealer, send_rx, spare_tx, &send_nanos);
        })?;
        // Dropping `send_tx` when this returns ends the send thread.
        encode_loop(encoder, packetizer, shared, frames, first, (cw, ch), send_tx, spare_rx, &send_nanos)
    })
}

/// Send each frame's packets, at most `PACING_BYTES_PER_MS` per millisecond.
fn send_loop(sock: &UdpSocket, peer: &Mutex<SocketAddr>, blocksize: usize, mut sealer: Option<seal::VideoSealer>, frames: Receiver<Vec<u8>>, spare: Sender<Vec<u8>>, nanos: &AtomicU64) {
    use moonlight_stream::udp::{BATCH, BatchSender};
    let wire_len = blocksize + if sealer.is_some() { seal::PREFIX_LEN } else { 0 };
    let packets_per_ms = (PACING_BYTES_PER_MS / wire_len).max(1);
    // Packets leave in runs of `BATCH`, one syscall each where the OS can batch
    // (UDP GSO / sendmmsg on Linux), with the pacing sleep between runs.
    let mut sender = BatchSender::new();
    let mut logged = false;
    // Encrypted runs: each packet sealed on its own, then the run sent back to back.
    let (mut one, mut run_sealed) = (Vec::with_capacity(wire_len), Vec::with_capacity(BATCH * wire_len));
    for packets in frames {
        let started = Instant::now();
        let to = *peer.lock().unwrap();
        for (r, run) in packets.chunks(BATCH * blocksize).enumerate() {
            if r > 0 {
                crate::rt::sleep_until(started + Duration::from_micros((r * BATCH * 1000 / packets_per_ms) as u64));
            }
            let run = match &mut sealer {
                Some(s) => {
                    run_sealed.clear();
                    for p in run.chunks_exact(blocksize) {
                        s.seal(p, &mut one);
                        run_sealed.extend_from_slice(&one);
                    }
                    &run_sealed[..]
                }
                None => run,
            };
            if let Err(e) = sender.send(sock, to, run, wire_len) {
                tracing::debug!("video send: {e}");
            }
        }
        if !std::mem::replace(&mut logged, true) {
            tracing::info!(gso = sender.uses_gso(), "video send path");
        }
        nanos.fetch_add(started.elapsed().as_nanos() as u64, Ordering::Relaxed);
        // Hand the buffer back for the next frame.
        let _ = spare.try_send(packets);
    }
}

#[allow(clippy::too_many_arguments)]
fn encode_loop(
    mut encoder: Box<dyn encoder::VideoEncoder>,
    mut packetizer: Packetizer,
    shared: &Shared,
    frames: Receiver<Frame>,
    first: Frame,
    (cw, ch): (u32, u32),
    send: Sender<Vec<u8>>,
    spare: Receiver<Vec<u8>>,
    send_nanos: &AtomicU64,
) -> anyhow::Result<()> {
    // RTP timestamps count from the stream start, so tools sharing our clock (the
    // benchmark) can turn them back into capture times.
    let epoch = shared.started;
    let mut last: Option<Frame> = None;
    let mut next = Some(first);
    let mut last_encode = Instant::now();
    let mut t = Timing { since: Some(Instant::now()), ..Default::default() };
    let mut log_every = 0u32;

    while !shared.stopping() {
        let frame = match next.take() {
            Some(f) => f,
            None => match frames.recv_timeout(Duration::from_millis(5)) {
                Ok(f) => f,
                Err(RecvTimeoutError::Timeout) => {
                    let wanted = shared.idr.load(Ordering::Relaxed) || shared.rfi.lock().unwrap().is_some() || last_encode.elapsed() >= KEEPALIVE;
                    match (&last, wanted) {
                        (Some(l), true) => l.clone_ref(),
                        _ => continue,
                    }
                }
                Err(RecvTimeoutError::Disconnected) => anyhow::bail!("capture stopped"),
            },
        };
        let captured = Instant::now();
        let index = packetizer.frame_index();
        let req = if shared.idr.swap(false, Ordering::Relaxed) {
            shared.rfi.lock().unwrap().take();
            Request::Idr
        } else if let Some((start, end)) = shared.rfi.lock().unwrap().take() {
            if encoder.supports_rfi() { Request::Invalidate { start, end } } else { Request::Idr }
        } else {
            Request::None
        };
        let ts = (captured.duration_since(epoch).as_micros() * 9 / 100) as u32;
        let mut packets = spare.try_recv().unwrap_or_default();
        packets.clear();
        encoder.encode(&frame, index, req, &mut |au| {
            let latency = (captured.elapsed().as_micros() / 100).min(u16::MAX as u128) as u16;
            let kind = if au.keyframe {
                t.keyframes += 1;
                FRAME_IDR
            } else if au.recovery {
                t.recoveries += 1;
                FRAME_RFI
            } else {
                FRAME_P
            };
            t.bytes += au.data.len();
            let started = Instant::now();
            if !packetizer.packetize(au.data, kind, latency, ts, &mut packets) {
                // The client sees the gap and asks for recovery.
                tracing::warn!(bytes = au.data.len(), max = packetizer.max_frame_len(), "frame too large to send; dropped");
            }
            t.packetize += started.elapsed();
        })?;
        let encoded = Instant::now();
        t.encode += encoded - captured;
        last_encode = encoded;
        last = Some(frame);

        // Blocks only when the sender is two frames behind (the network can't take the bitrate).
        if !packets.is_empty() && send.send(packets).is_err() {
            anyhow::bail!("video send thread stopped");
        }
        t.send = Duration::from_nanos(send_nanos.load(Ordering::Relaxed));
        t.frames += 1;

        let since = t.since.unwrap();
        if since.elapsed() >= Duration::from_secs(1) {
            let secs = since.elapsed().as_secs_f64();
            let n = t.frames.max(1) as f64;
            *shared.live.lock().unwrap() = crate::stream::LiveStats {
                encoder: encoder.name().to_string(),
                width: cw,
                height: ch,
                fps: t.frames as f64 / secs,
                encode_ms: t.encode.as_secs_f64() * 1000.0 / n,
                packetize_ms: t.packetize.as_secs_f64() * 1000.0 / n,
                send_ms: t.send.as_secs_f64() * 1000.0 / n,
                mbps: t.bytes as f64 * 8.0 / 1e6 / secs,
                keyframes: t.keyframes,
                recoveries: t.recoveries,
            };
            log_every += 1;
        }
        if since.elapsed() >= Duration::from_secs(1) && log_every >= 5 {
            log_every = 0;
            let secs = since.elapsed().as_secs_f64();
            let n = t.frames.max(1) as f64;
            tracing::info!(
                fps = format!("{:.1}", t.frames as f64 / secs),
                encode_ms = format!("{:.2}", t.encode.as_secs_f64() * 1000.0 / n),
                packetize_ms = format!("{:.2}", t.packetize.as_secs_f64() * 1000.0 / n),
                send_ms = format!("{:.2}", t.send.as_secs_f64() * 1000.0 / n),
                mbps = format!("{:.1}", t.bytes as f64 * 8.0 / 1e6 / secs),
                keyframes = t.keyframes,
                recoveries = t.recoveries,
                "video"
            );
        }
        if since.elapsed() >= Duration::from_secs(1) {
            send_nanos.fetch_sub(t.send.as_nanos() as u64, Ordering::Relaxed);
            t = Timing { since: Some(Instant::now()), ..Default::default() };
        }
    }
    Ok(())
}
