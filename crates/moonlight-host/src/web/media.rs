//! Video and audio producers for a browser session: the same capture, encoders
//! and audio source as GameStream, handing whole access units / Opus packets to
//! the WebRTC thread instead of packetizing them for UDP.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use crossbeam_channel::{RecvTimeoutError, Sender};

use crate::audio::{OpusEncoder, SAMPLE_RATE, Source};
use crate::host::Options;
use crate::stream::{LiveStats, Shared, StreamParams};
use crate::video::capture::Frame;
use crate::video::encoder::{self, EncoderConfig, Request};
use crate::video::{ERR_ENCODER, KEEPALIVE, capture_loop};

/// One encoded video frame (Annex B).
pub struct VideoFrame {
    pub data: Vec<u8>,
    pub captured: Instant,
    pub keyframe: bool,
}

/// One Opus packet.
pub struct AudioPacket {
    pub data: Vec<u8>,
    pub captured: Instant,
    /// Samples (per channel) sent before this packet: its RTP timestamp. Counting
    /// keeps timestamps exactly one packet apart, whatever the sender's wakeup jitter.
    pub samples: u64,
}

/// Minimum time after reopening an encoder (to change its bitrate) before cutting
/// again, or raising.
const REOPEN_CUT_INTERVAL: Duration = Duration::from_secs(2);
const REOPEN_RAISE_INTERVAL: Duration = Duration::from_secs(10);

/// Audio packet duration. Browsers decode any Opus frame size; 10 ms keeps latency low.
pub const AUDIO_PACKET_MS: u32 = 10;

pub fn video(params: StreamParams, opts: Options, shared: Arc<Shared>, target_kbps: Arc<AtomicU32>, out: Sender<VideoFrame>) {
    crate::rt::set_thread_priority(crate::rt::Priority::High);
    let (tx, rx) = crossbeam_channel::bounded::<Frame>(1);
    let capture = {
        let (shared, opts, params, rx2) = (shared.clone(), opts.clone(), params.clone(), rx.clone());
        std::thread::Builder::new().name("web-capture".into()).spawn(move || capture_loop(&opts, &params, &shared, tx, rx2))
    };
    if let Err(e) = encode(&params, &shared, &target_kbps, rx, &out)
        && !shared.stopping()
    {
        tracing::error!("web video failed: {e:#}");
        shared.fail(ERR_ENCODER);
    }
    shared.stop.store(true, Ordering::Relaxed);
    if let Ok(t) = capture {
        let _ = t.join();
    }
}

fn encode(params: &StreamParams, shared: &Shared, target_kbps: &AtomicU32, frames: crossbeam_channel::Receiver<Frame>, out: &Sender<VideoFrame>) -> anyhow::Result<()> {
    let first = loop {
        match frames.recv_timeout(Duration::from_millis(100)) {
            Ok(f) => break f,
            Err(RecvTimeoutError::Timeout) if !shared.stopping() && shared.started.elapsed() < Duration::from_secs(30) => {}
            _ if shared.stopping() => return Ok(()),
            _ => anyhow::bail!("no frames from the capture"),
        }
    };
    let mut config = EncoderConfig {
        codec: params.codec,
        width: params.width,
        height: params.height,
        fps: params.fps,
        bitrate_kbps: params.bitrate_kbps,
        color: params.color,
        // Browsers' decoders take whatever the encoder picks.
        max_ref_frames: 0,
    };
    let mut encoder = encoder::open_for(config, &first)?;
    let (cw, ch) = first.size();
    tracing::info!(encoder = %encoder.name(), capture = format!("{cw}x{ch}"), stream = format!("{}x{}", params.width, params.height), fps = params.fps, kbps = params.bitrate_kbps, "web video encoding");

    // Whether the encoder takes bitrate changes live, and when it was last reopened instead.
    let mut live_bitrate = true;
    let mut reopened = Instant::now();
    let mut last: Option<Frame> = None;
    let mut next = Some(first);
    let mut last_encode = Instant::now();
    let mut index = 0u32;
    let (mut frames_n, mut bytes, mut keyframes, mut encode_time, mut since) = (0u32, 0usize, 0u32, Duration::ZERO, Instant::now());

    while !shared.stopping() {
        let frame = match next.take() {
            Some(f) => f,
            None => match frames.recv_timeout(Duration::from_millis(5)) {
                Ok(f) => f,
                Err(RecvTimeoutError::Timeout) => {
                    let wanted = shared.idr.load(Ordering::Relaxed) || last_encode.elapsed() >= KEEPALIVE;
                    match (&last, wanted) {
                        (Some(l), true) => l.clone_ref(),
                        _ => continue,
                    }
                }
                Err(RecvTimeoutError::Disconnected) => anyhow::bail!("capture stopped"),
            },
        };
        let target = target_kbps.load(Ordering::Relaxed);
        if target != config.bitrate_kbps {
            if live_bitrate && encoder.set_bitrate(target) {
                config.bitrate_kbps = target;
                tracing::debug!(kbps = target, "web video bitrate");
            } else {
                // This backend is reopened instead, which costs a keyframe whose burst can
                // itself dent the estimate: cut soon, but raise only now and then.
                live_bitrate = false;
                let wait = if target < config.bitrate_kbps { REOPEN_CUT_INTERVAL } else { REOPEN_RAISE_INTERVAL };
                if reopened.elapsed() >= wait {
                    let previous = config.bitrate_kbps;
                    config.bitrate_kbps = target;
                    reopened = Instant::now();
                    match encoder::open_for(config, &frame) {
                        Ok(e) => {
                            encoder = e;
                            tracing::debug!(kbps = target, encoder = %encoder.name(), "web video bitrate (encoder reopened)");
                        }
                        // Don't retry every frame; the next target change tries again.
                        Err(e) => tracing::warn!("reopening the encoder at {target} kbps: {e:#}; still encoding at {previous} kbps"),
                    }
                }
            }
        }
        let captured = Instant::now();
        let req = if shared.idr.swap(false, Ordering::Relaxed) { Request::Idr } else { Request::None };
        let mut aus = Vec::new();
        encoder.encode(&frame, index, req, &mut |au| {
            aus.push(VideoFrame { data: au.data.to_vec(), captured, keyframe: au.keyframe });
        })?;
        index = index.wrapping_add(1);
        last_encode = Instant::now();
        encode_time += last_encode - captured;
        last = Some(frame);
        for au in aus {
            bytes += au.data.len();
            keyframes += au.keyframe as u32;
            // Blocks only if the WebRTC thread falls behind; dropping frames would break decoding.
            if out.send(au).is_err() {
                return Ok(());
            }
        }
        frames_n += 1;
        if since.elapsed() >= Duration::from_secs(1) {
            let secs = since.elapsed().as_secs_f64();
            tracing::debug!(target_kbps = config.bitrate_kbps, sent_kbps = (bytes as f64 * 8.0 / 1e3 / secs) as u64, fps = format!("{:.0}", frames_n as f64 / secs), "web video");
            *shared.live.lock().unwrap() = LiveStats {
                encoder: format!("{} → browser", encoder.name()),
                width: cw,
                height: ch,
                fps: frames_n as f64 / secs,
                encode_ms: encode_time.as_secs_f64() * 1000.0 / frames_n.max(1) as f64,
                packetize_ms: 0.0,
                send_ms: 0.0,
                mbps: bytes as f64 * 8.0 / 1e6 / secs,
                keyframes,
                recoveries: 0,
            };
            (frames_n, bytes, encode_time, since) = (0, 0, Duration::ZERO, Instant::now());
        }
    }
    Ok(())
}

pub fn audio(opts: Options, shared: Arc<Shared>, out: Sender<AudioPacket>) {
    const CHANNELS: usize = 2;
    let frame_size = (SAMPLE_RATE / 1000 * AUDIO_PACKET_MS) as usize;
    let mut encoder = match OpusEncoder::new(CHANNELS as u8, true) {
        Ok(e) => e,
        Err(e) => return tracing::error!("{e:#}"),
    };
    let mut source = match Source::open(&opts.audio, CHANNELS) {
        Ok(s) => s,
        Err(e) => {
            tracing::error!("audio source: {e:#}; streaming silence");
            Source::Generated { tone: false, phase: 0.0 }
        }
    };
    let mut pcm = vec![0f32; frame_size * CHANNELS];
    let mut buf = vec![0u8; 4000];
    crate::rt::set_thread_priority(crate::rt::Priority::Critical);
    let interval = Duration::from_millis(AUDIO_PACKET_MS as u64);
    let mut next = Instant::now();
    let mut samples = 0u64;
    while !shared.stopping() {
        crate::rt::sleep_until(next);
        next += interval;
        if Instant::now() > next + interval * 20 {
            // Resync after a stall, and skip the timestamps forward to match.
            let behind = (Instant::now() - next).as_millis() as u64 / AUDIO_PACKET_MS as u64;
            samples += behind * frame_size as u64;
            next = Instant::now();
        }
        source.read(&mut pcm, CHANNELS);
        let n = match encoder.encode(&pcm, frame_size, &mut buf) {
            Ok(n) => n,
            Err(e) => return tracing::error!("{e:#}"),
        };
        // Never block the audio clock on the network thread.
        if let Err(crossbeam_channel::TrySendError::Disconnected(_)) = out.try_send(AudioPacket { data: buf[..n].to_vec(), captured: Instant::now(), samples }) {
            return;
        }
        samples += frame_size as u64;
    }
}
