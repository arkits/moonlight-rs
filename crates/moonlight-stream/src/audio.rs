//! Audio stream: RTP/UDP → (AES-CBC decrypt) → Opus multistream decode → cpal output.
//!
//! Decoding happens on the receive thread (Opus is ~µs per 5 ms packet); PCM
//! goes into a small jitter buffer drained by the cpal callback. Lost packets
//! are concealed with Opus PLC. The buffer is kept short (≈20–40 ms) by
//! dropping samples when it grows, trading rare glitches for low latency.

use std::collections::VecDeque;
use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

use crate::audio_fec::AudioFecQueue;
use crate::crypto::StreamCipher;
use crate::handshake::{Negotiated, SS_ENC_AUDIO};
use crate::rtsp::OpusConfig;
use crate::{Error, Result, udp};

/// Target / maximum buffered audio before we start dropping (ms).
const TARGET_LATENCY_MS: usize = 30;
const MAX_LATENCY_MS: usize = 80;

struct OpusDecoder {
    ptr: *mut audiopus_sys::OpusMSDecoder,
}

// The decoder is only used from the receive thread.
unsafe impl Send for OpusDecoder {}

impl OpusDecoder {
    fn new(cfg: &OpusConfig) -> Result<Self> {
        let mut err = 0;
        let ptr = unsafe {
            audiopus_sys::opus_multistream_decoder_create(
                cfg.sample_rate as i32,
                cfg.channels as i32,
                cfg.streams as i32,
                cfg.coupled_streams as i32,
                cfg.mapping.as_ptr(),
                &mut err,
            )
        };
        if ptr.is_null() || err != 0 {
            return Err(Error::Audio(format!(
                "opus_multistream_decoder_create failed: {err}"
            )));
        }
        Ok(Self { ptr })
    }

    /// Decode a packet (or conceal a lost one with `None`) into `out`; returns samples per channel.
    fn decode(&mut self, data: Option<&[u8]>, out: &mut [f32], frame_size: usize) -> usize {
        let (p, len) = match data {
            Some(d) => (d.as_ptr(), d.len() as i32),
            None => (std::ptr::null(), 0),
        };
        let n = unsafe {
            audiopus_sys::opus_multistream_decode_float(
                self.ptr,
                p,
                len,
                out.as_mut_ptr(),
                frame_size as i32,
                0,
            )
        };
        if n < 0 { 0 } else { n as usize }
    }
}

impl Drop for OpusDecoder {
    fn drop(&mut self) {
        unsafe { audiopus_sys::opus_multistream_decoder_destroy(self.ptr) }
    }
}

/// Shared PCM jitter buffer (interleaved f32 at the *device* channel count).
struct PcmBuffer {
    samples: VecDeque<f32>,
    channels: usize,
    primed: bool,
}

pub struct AudioStream {
    pub threads: Vec<std::thread::JoinHandle<()>>,
}

/// Start the audio pinger right after RTSP SETUP (Sunshine waits for it).
pub fn bind_and_ping(
    host: IpAddr,
    port: u16,
    ping: Option<[u8; 16]>,
    stop: Arc<AtomicBool>,
) -> Result<(UdpSocket, std::thread::JoinHandle<()>)> {
    let socket = udp::bind(host, 1024 * 1024)?;
    let pinger = udp::start_pinger(
        "ml-audio-ping",
        socket.try_clone()?,
        SocketAddr::new(host, port),
        ping,
        stop,
    )?;
    Ok((socket, pinger))
}

pub fn start(
    socket: UdpSocket,
    neg: &Negotiated,
    key: [u8; 16],
    iv: [u8; 16],
    stop: Arc<AtomicBool>,
    muted: bool,
    stats: Arc<crate::video::VideoStats>,
) -> Result<AudioStream> {
    let cfg = neg.opus.clone();
    let encrypted = neg.encryption & SS_ENC_AUDIO != 0;
    let channels = cfg.channels as usize;
    let buffer = Arc::new(Mutex::new(PcmBuffer {
        samples: VecDeque::with_capacity(48 * 200 * channels),
        channels,
        primed: false,
    }));

    // Output thread: owns the cpal stream (not Send on every platform).
    let out_thread = if muted {
        None
    } else {
        let buffer = buffer.clone();
        let stop = stop.clone();
        let (ready_tx, ready_rx) = crossbeam_channel::bounded::<Result<()>>(1);
        let t = std::thread::Builder::new()
            .name("ml-audio-out".into())
            .spawn(move || match open_output(channels, buffer) {
                Ok(stream) => {
                    let _ = ready_tx.send(Ok(()));
                    while !stop.load(Ordering::Relaxed) {
                        std::thread::sleep(Duration::from_millis(50));
                    }
                    drop(stream);
                }
                Err(e) => {
                    let _ = ready_tx.send(Err(e));
                }
            })?;
        match ready_rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(())) => {}
            Ok(Err(e)) => tracing::warn!("audio output unavailable, continuing without sound: {e}"),
            Err(_) => tracing::warn!("audio output init timed out"),
        }
        Some(t)
    };

    let recv = {
        let mut decoder = OpusDecoder::new(&cfg)?;
        let frame_size = cfg.samples_per_frame as usize;
        let cipher = encrypted.then(|| StreamCipher::new(key));
        let ri_key_id = u32::from_be_bytes(iv[..4].try_into().unwrap());
        socket.set_read_timeout(Some(Duration::from_millis(100)))?;
        std::thread::Builder::new()
            .name("ml-audio-recv".into())
            .spawn(move || {
                let mut pkt = [0u8; 1500];
                let mut pcm = vec![0f32; frame_size * channels * 2];
                let mut queue = AudioFecQueue::new();
                let mut raw_count = 0u64;
                while !stop.load(Ordering::Relaxed) {
                    let n = match socket.recv(&mut pkt) {
                        Ok(n) => n,
                        Err(e)
                            if matches!(
                                e.kind(),
                                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                            ) =>
                        {
                            continue;
                        }
                        Err(e) => {
                            tracing::warn!("audio socket: {e}");
                            break;
                        }
                    };
                    if raw_count < 5 {
                        tracing::trace!(
                            n,
                            pt = pkt[1] & 0x7F,
                            seq = u16::from_be_bytes([pkt[2], pkt[3]]),
                            "audio packet"
                        );
                    }
                    raw_count += 1;
                    for (seq, payload) in queue.push(&pkt[..n], Instant::now()) {
                        let got = match payload {
                            None => decoder.decode(None, &mut pcm, frame_size),
                            Some(mut payload) => {
                                let opus: &[u8] = match &cipher {
                                    None => &payload,
                                    Some(c) => {
                                        let mut iv = [0u8; 16];
                                        iv[..4].copy_from_slice(
                                            &ri_key_id.wrapping_add(seq as u32).to_be_bytes(),
                                        );
                                        match c.cbc_decrypt(&iv, &mut payload) {
                                            Some(d) => d,
                                            None => continue,
                                        }
                                    }
                                };
                                decoder.decode(Some(opus), &mut pcm, frame_size)
                            }
                        };
                        if got > 0 {
                            push(&buffer, &pcm[..got * channels]);
                        }
                        stats.audio_packets.fetch_add(1, Ordering::Relaxed);
                    }
                    stats
                        .audio_recovered
                        .store(queue.stats.recovered, Ordering::Relaxed);
                    stats
                        .audio_concealed
                        .store(queue.stats.lost, Ordering::Relaxed);
                }
            })?
    };
    let mut threads = vec![recv];
    threads.extend(out_thread);
    Ok(AudioStream { threads })
}

fn push(buffer: &Mutex<PcmBuffer>, pcm: &[f32]) {
    let mut b = buffer.lock().unwrap();
    let max = 48 * MAX_LATENCY_MS * b.channels;
    b.samples.extend(pcm);
    if b.samples.len() > max {
        // Fell behind (e.g. output device hiccup): jump back to the target latency.
        let excess = b.samples.len() - 48 * TARGET_LATENCY_MS * b.channels;
        let excess = excess - excess % b.channels;
        b.samples.drain(..excess);
    }
}

fn open_output(channels: usize, buffer: Arc<Mutex<PcmBuffer>>) -> Result<cpal::Stream> {
    let host = cpal::default_host();
    let device = host
        .default_output_device()
        .ok_or_else(|| Error::Audio("no output device".into()))?;
    let supports_48k = device
        .supported_output_configs()
        .map(|mut cfgs| {
            cfgs.any(|c| {
                c.channels() as usize >= channels.min(2)
                    && c.min_sample_rate().0 <= 48_000
                    && c.max_sample_rate().0 >= 48_000
            })
        })
        .unwrap_or(false);
    let default = device
        .default_output_config()
        .map_err(|e| Error::Audio(e.to_string()))?;
    let out_channels = if channels <= default.channels() as usize {
        channels
    } else {
        default.channels() as usize
    };
    let rate = if supports_48k {
        48_000
    } else {
        default.sample_rate().0
    };
    let config = cpal::StreamConfig {
        channels: out_channels as u16,
        sample_rate: cpal::SampleRate(rate),
        buffer_size: cpal::BufferSize::Default,
    };
    tracing::info!(device = ?device.name().ok(), rate, out_channels, src_channels = channels, "audio output");

    let step = 48_000f64 / rate as f64; // source samples per output sample
    let mut phase = 0f64;
    let stream = device
        .build_output_stream(
            &config,
            move |out: &mut [f32], _| {
                let mut b = buffer.lock().unwrap();
                let src_ch = b.channels;
                // Wait until a little audio is buffered so we don't underrun immediately.
                if !b.primed {
                    if b.samples.len() < 48 * 10 * src_ch {
                        out.fill(0.0);
                        return;
                    }
                    b.primed = true;
                }
                for frame in out.chunks_mut(out_channels) {
                    if b.samples.len() < src_ch {
                        frame.fill(0.0);
                        b.primed = false;
                        continue;
                    }
                    for (c, s) in frame.iter_mut().enumerate() {
                        *s = if c < src_ch { b.samples[c] } else { 0.0 };
                    }
                    if src_ch > out_channels && out_channels == 2 {
                        // Simple surround → stereo downmix: add center/LFE to both sides.
                        let center = b.samples.get(2).copied().unwrap_or(0.0) * 0.7;
                        frame[0] += center;
                        frame[1] += center;
                    }
                    phase += step;
                    while phase >= 1.0 && b.samples.len() >= src_ch {
                        b.samples.drain(..src_ch);
                        phase -= 1.0;
                    }
                }
            },
            |e| tracing::warn!("audio output error: {e}"),
            None,
        )
        .map_err(|e| Error::Audio(e.to_string()))?;
    stream.play().map_err(|e| Error::Audio(e.to_string()))?;
    Ok(stream)
}
