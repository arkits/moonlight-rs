//! Video pipeline: capture → encode → packetize (+FEC) → paced UDP send.

pub mod capture;
pub mod encoder;
pub mod packetizer;

use std::net::{SocketAddr, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use crate::host::{LaunchSession, Options};
use crate::stream::{Shared, StreamParams, is_ping, wait_for_ping};
use encoder::{Encoder, EncoderConfig};
use packetizer::{FRAME_IDR, FRAME_P, Packetizer};

/// FEC percentage per block (Sunshine's default).
const FEC_PERCENTAGE: usize = 20;
/// Termination code for "the host failed to start/keep the encoder".
const ERR_ENCODER: u32 = 0x800e_9403;

/// Leave headroom below 1 Gbps so bursts don't overrun the client's buffer.
const PACING_BYTES_PER_MS: usize = 1_000_000_000 * 80 / 100 / 1000 / 8;

pub fn run(sock: UdpSocket, launch: LaunchSession, params: StreamParams, opts: Options, shared: Arc<Shared>) {
    let Some(mut peer) = wait_for_ping(&sock, &launch.ping_payload, &shared, Duration::from_secs(20)) else {
        if !shared.stopping() {
            tracing::warn!("no video ping from the client");
            shared.fail(ERR_ENCODER);
        }
        return;
    };
    tracing::info!(%peer, "video peer");
    if let Err(e) = stream(&sock, &mut peer, &launch, &params, &opts, &shared) {
        tracing::error!("video stream failed: {e:#}");
        shared.fail(ERR_ENCODER);
    }
}

fn stream(sock: &UdpSocket, peer: &mut SocketAddr, launch: &LaunchSession, params: &StreamParams, opts: &Options, shared: &Shared) -> anyhow::Result<()> {
    let mut source = capture::open(&opts.capture, opts.display.as_deref(), params.width, params.height, params.fps)?;
    *shared.capture_size.lock().unwrap() = source.size();
    let mut encoder = Encoder::open(EncoderConfig {
        codec: params.codec,
        width: params.width,
        height: params.height,
        fps: params.fps,
        bitrate_kbps: params.bitrate_kbps,
        color: params.color,
        max_ref_frames: params.max_ref_frames,
    })?;
    tracing::info!(encoder = %encoder.name, w = params.width, h = params.height, fps = params.fps, kbps = params.bitrate_kbps, "video encoding");

    let mut packetizer = Packetizer::new(params.packet_size, FEC_PERCENTAGE, params.min_fec_packets);
    let blocksize = packetizer.blocksize();
    let packets_per_ms = (PACING_BYTES_PER_MS / blocksize).max(1);
    let epoch = Instant::now();
    let mut packets = Vec::new();
    let mut ping_buf = [0u8; 64];
    sock.set_nonblocking(true)?;
    let mut frames = 0u64;
    let mut stats_at = Instant::now();
    let mut bytes = 0usize;

    while !shared.stopping() {
        // The client may re-ping from a new port (NAT rebinding).
        while let Ok((n, from)) = sock.recv_from(&mut ping_buf) {
            if is_ping(&ping_buf[..n], &launch.ping_payload) && from != *peer {
                tracing::info!(%from, "video peer moved");
                *peer = from;
            }
        }

        let frame = source.next_frame(frames);
        let captured = Instant::now();
        let force_idr = shared.idr.swap(false, Ordering::Relaxed);
        let ts = (captured.duration_since(epoch).as_micros() * 9 / 100) as u32;
        packets.clear();
        encoder.encode(frame, force_idr, |au| {
            let latency = (captured.elapsed().as_micros() / 100).min(u16::MAX as u128) as u16;
            let kind = if au.keyframe { FRAME_IDR } else { FRAME_P };
            bytes += au.data.len();
            packetizer.packetize(au.data, kind, latency, ts, &mut packets);
        })?;
        frames += 1;

        // Pace within the frame: at most `packets_per_ms` packets per millisecond.
        let start = Instant::now();
        for (i, p) in packets.iter().enumerate() {
            if i > 0 && i % 64 == 0 {
                let due = start + Duration::from_micros((i * 1000 / packets_per_ms) as u64);
                let now = Instant::now();
                if due > now {
                    std::thread::sleep(due - now);
                }
            }
            if let Err(e) = sock.send_to(p, *peer) {
                if e.kind() == std::io::ErrorKind::WouldBlock {
                    std::thread::sleep(Duration::from_micros(200));
                    let _ = sock.send_to(p, *peer);
                } else {
                    tracing::debug!("video send: {e}");
                }
            }
        }

        if stats_at.elapsed() >= Duration::from_secs(10) {
            let secs = stats_at.elapsed().as_secs_f64();
            tracing::debug!(fps = frames as f64 / shared.started.elapsed().as_secs_f64(), kbps = (bytes as f64 * 8.0 / 1000.0 / secs) as u64, "video");
            stats_at = Instant::now();
            bytes = 0;
        }
    }
    Ok(())
}
