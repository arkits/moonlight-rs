//! Audio pipeline: capture (cpal) or a generated signal → Opus (CBR, 5 ms) →
//! RTP with Reed-Solomon parity (4 data + 2 parity, GFE's fixed matrix) and
//! optional AES-CBC encryption.
//!
//! Sources (`--audio`):
//! - `default`: system output loopback on Windows; silence elsewhere (macOS and
//!   Linux need a loopback device such as BlackHole or a PulseAudio monitor).
//! - `silence`, `tone` (440 Hz test tone), or a substring of an input device name.

use std::net::UdpSocket;
use std::sync::Arc;
use std::time::{Duration, Instant};

use audiopus_sys as opus;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use crossbeam_channel::{Receiver, RecvTimeoutError};
use moonlight_stream::crypto::StreamCipher;
use moonlight_stream::fec::{self, AUDIO_PARITY, Matrix};

use crate::host::{LaunchSession, Options};
use crate::rtsp::{OPUS_LAYOUTS, SS_ENC_AUDIO};
use crate::stream::{Shared, StreamParams, wait_for_ping};

const SAMPLE_RATE: u32 = 48_000;
const DATA_SHARDS: usize = 4;
const FEC_SHARDS: usize = 2;
const PT_AUDIO: u8 = 97;
const PT_FEC: u8 = 127;

/// Sunshine's bitrates for the six layouts in [`OPUS_LAYOUTS`].
const BITRATES: [i32; 6] = [96_000, 512_000, 256_000, 1_536_000, 450_000, 2_048_000];

fn layout_index(channels: u8, high_quality: bool) -> usize {
    let base = match channels {
        6 => 2,
        8 => 4,
        _ => 0,
    };
    base + high_quality as usize
}

struct OpusEncoder(*mut opus::OpusMSEncoder);
unsafe impl Send for OpusEncoder {}

impl OpusEncoder {
    fn new(channels: u8, high_quality: bool) -> anyhow::Result<Self> {
        let i = layout_index(channels, high_quality);
        let (ch, streams, coupled, mapping) = OPUS_LAYOUTS[i];
        let mut err = 0;
        let enc = unsafe {
            opus::opus_multistream_encoder_create(SAMPLE_RATE as i32, ch as i32, streams as i32, coupled as i32, mapping.as_ptr(), opus::OPUS_APPLICATION_RESTRICTED_LOWDELAY, &mut err)
        };
        if enc.is_null() || err != 0 {
            anyhow::bail!("opus encoder: error {err}");
        }
        unsafe {
            opus::opus_multistream_encoder_ctl(enc, opus::OPUS_SET_BITRATE_REQUEST, BITRATES[i]);
            opus::opus_multistream_encoder_ctl(enc, opus::OPUS_SET_VBR_REQUEST, 0i32);
        }
        Ok(Self(enc))
    }

    fn encode(&mut self, pcm: &[f32], frame_size: usize, out: &mut [u8]) -> anyhow::Result<usize> {
        let n = unsafe { opus::opus_multistream_encode_float(self.0, pcm.as_ptr(), frame_size as i32, out.as_mut_ptr(), out.len() as i32) };
        if n < 0 {
            anyhow::bail!("opus encode error {n}");
        }
        Ok(n as usize)
    }
}

impl Drop for OpusEncoder {
    fn drop(&mut self) {
        unsafe { opus::opus_multistream_encoder_destroy(self.0) };
    }
}

/// Where PCM comes from. Captured audio arrives as interleaved f32 at 48 kHz
/// with the stream's channel count.
enum Source {
    Generated { tone: bool, phase: f32, next: Instant },
    Captured { rx: Receiver<Vec<f32>>, pending: Vec<f32>, _stream: cpal::Stream },
}

impl Source {
    fn open(spec: &str, channels: usize) -> anyhow::Result<Self> {
        let generated = |tone| Source::Generated { tone, phase: 0.0, next: Instant::now() };
        match spec {
            "silence" => Ok(generated(false)),
            "tone" => Ok(generated(true)),
            "default" if !cfg!(target_os = "windows") => Ok(generated(false)),
            _ => match capture(spec, channels) {
                Ok(s) => Ok(s),
                Err(e) if spec == "default" => {
                    tracing::warn!("audio capture unavailable ({e:#}); streaming silence");
                    Ok(generated(false))
                }
                Err(e) => Err(e),
            },
        }
    }

    /// Fill `frame` (frame_size × channels samples); paces generated audio in real time.
    fn read(&mut self, frame: &mut [f32], channels: usize, frame_ms: u32, shared: &Shared) -> bool {
        match self {
            Source::Generated { tone, phase, next } => {
                let now = Instant::now();
                if *next > now {
                    std::thread::sleep(*next - now);
                }
                *next = (*next).max(now - Duration::from_millis(50)) + Duration::from_millis(frame_ms as u64);
                for s in frame.chunks_exact_mut(channels) {
                    let v = if *tone { (*phase * std::f32::consts::TAU).sin() * 0.2 } else { 0.0 };
                    *phase = (*phase + 440.0 / SAMPLE_RATE as f32).fract();
                    s.fill(0.0);
                    s[0] = v;
                    if channels > 1 {
                        s[1] = v;
                    }
                }
                true
            }
            Source::Captured { rx, pending, .. } => {
                while pending.len() < frame.len() {
                    if shared.stopping() {
                        return false;
                    }
                    match rx.recv_timeout(Duration::from_millis(100)) {
                        Ok(chunk) => pending.extend_from_slice(&chunk),
                        Err(RecvTimeoutError::Timeout) => {
                            // Device delivers nothing while idle on some systems: send silence.
                            pending.resize(pending.len().max(frame.len()), 0.0);
                        }
                        Err(RecvTimeoutError::Disconnected) => return false,
                    }
                }
                frame.copy_from_slice(&pending[..frame.len()]);
                pending.drain(..frame.len());
                // Don't let latency build up if we fall behind.
                let max = frame.len() * 8;
                if pending.len() > max {
                    let excess = pending.len() - frame.len();
                    pending.drain(..excess - excess % channels);
                }
                true
            }
        }
    }
}

/// Open a cpal capture stream (input device, or output loopback on Windows).
fn capture(spec: &str, channels: usize) -> anyhow::Result<Source> {
    let host = cpal::default_host();
    let device = if spec == "default" {
        // WASAPI captures an output device's mix when an input stream is built on it.
        host.default_output_device()
    } else {
        let want = spec.to_lowercase();
        host.input_devices()?.chain(host.output_devices()?).find(|d| d.name().is_ok_and(|n| n.to_lowercase().contains(&want)))
    }
    .ok_or_else(|| anyhow::anyhow!("no audio device matching '{spec}'"))?;
    let name = device.name().unwrap_or_default();
    let config = device
        .default_input_config()
        .or_else(|_| device.default_output_config())
        .map_err(|e| anyhow::anyhow!("{name}: {e}"))?;
    let dev_channels = config.channels() as usize;
    let dev_rate = config.sample_rate().0;
    tracing::info!(device = %name, dev_channels, dev_rate, "audio capture");

    let (tx, rx) = crossbeam_channel::bounded::<Vec<f32>>(64);
    let mut resampler = Resampler::new(dev_rate, SAMPLE_RATE, channels);
    let mut convert = move |input: &[f32]| {
        // Remix to the stream's channel count (missing channels stay silent).
        let frames = input.len() / dev_channels;
        let mut mixed = vec![0f32; frames * channels];
        for f in 0..frames {
            for c in 0..channels.min(dev_channels) {
                mixed[f * channels + c] = input[f * dev_channels + c];
            }
            if dev_channels == 1 && channels > 1 {
                mixed[f * channels + 1] = input[f];
            }
        }
        let out = resampler.process(&mixed);
        let _ = tx.try_send(out);
    };
    let err = |e| tracing::warn!("audio capture: {e}");
    let stream_config: cpal::StreamConfig = config.clone().into();
    let stream = match config.sample_format() {
        cpal::SampleFormat::F32 => device.build_input_stream(&stream_config, move |d: &[f32], _| convert(d), err, None)?,
        cpal::SampleFormat::I16 => device.build_input_stream(
            &stream_config,
            move |d: &[i16], _| convert(&d.iter().map(|&s| s as f32 / 32768.0).collect::<Vec<_>>()),
            err,
            None,
        )?,
        cpal::SampleFormat::I32 => device.build_input_stream(
            &stream_config,
            move |d: &[i32], _| convert(&d.iter().map(|&s| s as f32 / 2147483648.0).collect::<Vec<_>>()),
            err,
            None,
        )?,
        f => anyhow::bail!("unsupported sample format {f:?}"),
    };
    stream.play()?;
    Ok(Source::Captured { rx, pending: Vec::new(), _stream: stream })
}

/// Linear-interpolation resampler (only used when the device isn't at 48 kHz).
struct Resampler {
    step: f64,
    pos: f64,
    channels: usize,
    last: Vec<f32>,
}

impl Resampler {
    fn new(from: u32, to: u32, channels: usize) -> Self {
        Self { step: from as f64 / to as f64, pos: 0.0, channels, last: vec![0.0; channels] }
    }
    fn process(&mut self, input: &[f32]) -> Vec<f32> {
        if (self.step - 1.0).abs() < 1e-9 {
            return input.to_vec();
        }
        let ch = self.channels;
        let frames = input.len() / ch;
        // Virtual buffer: index 0 is the previous call's last frame, k ≥ 1 is input[k - 1].
        let last = self.last.clone();
        let get = |k: usize, c: usize| if k == 0 { last[c] } else { input[(k - 1) * ch + c] };
        let mut out = Vec::with_capacity((frames as f64 / self.step) as usize * ch + ch);
        while self.pos + 1.0 <= frames as f64 {
            let k = self.pos.floor() as usize;
            let t = (self.pos - k as f64) as f32;
            for c in 0..ch {
                out.push(get(k, c) * (1.0 - t) + get(k + 1, c) * t);
            }
            self.pos += self.step;
        }
        self.pos -= frames as f64;
        if frames > 0 {
            self.last.copy_from_slice(&input[(frames - 1) * ch..frames * ch]);
        }
        out
    }
}

/// Builds the RTP audio and FEC packets for a stream.
pub struct AudioPacketizer {
    seq: u16,
    timestamp: u32,
    packet_ms: u32,
    cipher: Option<(StreamCipher, u32)>,
    block: Vec<Vec<u8>>,
    block_base: (u16, u32),
}

impl AudioPacketizer {
    pub fn new(packet_ms: u32, cipher: Option<(StreamCipher, u32)>) -> Self {
        Self { seq: 0, timestamp: 0, packet_ms, cipher, block: Vec::with_capacity(DATA_SHARDS), block_base: (0, 0) }
    }

    /// Wrap one Opus packet; returns the data packet plus, at the end of each
    /// 4-packet block, the two parity packets.
    pub fn packetize(&mut self, opus_packet: &[u8], out: &mut Vec<Vec<u8>>) {
        let payload = match &self.cipher {
            Some((c, key_id)) => {
                let mut iv = [0u8; 16];
                iv[..4].copy_from_slice(&key_id.wrapping_add(self.seq as u32).to_be_bytes());
                c.cbc_encrypt(&iv, opus_packet)
            }
            None => opus_packet.to_vec(),
        };
        let mut pkt = Vec::with_capacity(12 + payload.len());
        pkt.extend_from_slice(&[0x80, PT_AUDIO]);
        pkt.extend_from_slice(&self.seq.to_be_bytes());
        pkt.extend_from_slice(&self.timestamp.to_be_bytes());
        pkt.extend_from_slice(&0u32.to_be_bytes());
        pkt.extend_from_slice(&payload);
        out.push(pkt);

        if self.seq as usize % DATA_SHARDS == 0 {
            self.block.clear();
            self.block_base = (self.seq, self.timestamp);
        }
        self.block.push(payload);
        if self.seq as usize % DATA_SHARDS == DATA_SHARDS - 1 && self.block.len() == DATA_SHARDS {
            let size = self.block[0].len();
            // CBR keeps packets equal-sized; if not, this block goes unprotected.
            if self.block.iter().all(|b| b.len() == size) {
                let mut shards = std::mem::take(&mut self.block);
                shards.resize(DATA_SHARDS + FEC_SHARDS, vec![0u8; size]);
                if fec::encode_with(Matrix::Fixed(&AUDIO_PARITY), &mut shards, DATA_SHARDS, FEC_SHARDS).is_ok() {
                    for (x, parity) in shards[DATA_SHARDS..].iter().enumerate() {
                        let mut p = Vec::with_capacity(24 + size);
                        p.extend_from_slice(&[0x80, PT_FEC]);
                        p.extend_from_slice(&self.seq.wrapping_add(x as u16 + 1).to_be_bytes());
                        p.extend_from_slice(&0u32.to_be_bytes());
                        p.extend_from_slice(&0u32.to_be_bytes());
                        // AUDIO_FEC_HEADER: shard index, payload type, base seq, base timestamp, ssrc
                        p.push(x as u8);
                        p.push(PT_AUDIO);
                        p.extend_from_slice(&self.block_base.0.to_be_bytes());
                        p.extend_from_slice(&self.block_base.1.to_be_bytes());
                        p.extend_from_slice(&0u32.to_be_bytes());
                        p.extend_from_slice(parity);
                        out.push(p);
                    }
                }
            }
            self.block.clear();
        }
        self.seq = self.seq.wrapping_add(1);
        self.timestamp = self.timestamp.wrapping_add(self.packet_ms);
    }
}

pub fn run(sock: UdpSocket, launch: LaunchSession, params: StreamParams, opts: Options, shared: Arc<Shared>) {
    let Some(peer) = wait_for_ping(&sock, &launch.ping_payload, &shared, Duration::from_secs(20)) else {
        return;
    };
    tracing::info!(%peer, "audio peer");
    let channels = params.audio_channels as usize;
    let frame_size = (SAMPLE_RATE / 1000 * params.audio_packet_ms) as usize;
    let mut encoder = match OpusEncoder::new(params.audio_channels, params.audio_high_quality) {
        Ok(e) => e,
        Err(e) => return tracing::error!("{e:#}"),
    };
    let mut source = match Source::open(&opts.audio, channels) {
        Ok(s) => s,
        Err(e) => {
            tracing::error!("audio source: {e:#}; streaming silence");
            Source::Generated { tone: false, phase: 0.0, next: Instant::now() }
        }
    };
    let cipher = (params.encryption & SS_ENC_AUDIO != 0).then(|| (StreamCipher::new(launch.rikey), launch.rikeyid as u32));
    let mut packetizer = AudioPacketizer::new(params.audio_packet_ms, cipher);
    let mut pcm = vec![0f32; frame_size * channels];
    let mut opus_buf = vec![0u8; 4000];
    let mut packets = Vec::new();
    while !shared.stopping() {
        if !source.read(&mut pcm, channels, params.audio_packet_ms, &shared) {
            break;
        }
        let n = match encoder.encode(&pcm, frame_size, &mut opus_buf) {
            Ok(n) => n,
            Err(e) => {
                tracing::error!("{e:#}");
                break;
            }
        };
        packets.clear();
        packetizer.packetize(&opus_buf[..n], &mut packets);
        for p in &packets {
            let _ = sock.send_to(p, peer);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use moonlight_stream::audio_fec::AudioFecQueue;

    #[test]
    fn client_recovers_lost_audio_via_parity() {
        let mut enc = OpusEncoder::new(2, false).unwrap();
        let mut pk = AudioPacketizer::new(5, Some((StreamCipher::new([7; 16]), 42)));
        let mut q = AudioFecQueue::new();
        let pcm: Vec<f32> = (0..480).map(|i| ((i as f32) * 0.05).sin() * 0.3).collect();
        let mut buf = [0u8; 1500];
        let mut sent = Vec::new();
        let mut delivered = 0;
        let mut recovered_lost = 0;
        for i in 0..16 {
            let n = enc.encode(&pcm, 240, &mut buf).unwrap();
            let mut pkts = Vec::new();
            pk.packetize(&buf[..n], &mut pkts);
            for p in pkts {
                // Drop data packet 1 of each block.
                if p[1] == PT_AUDIO && i % 4 == 1 {
                    continue;
                }
                sent.push(p.clone());
                for (_, data) in q.push(&p, Instant::now()) {
                    match data {
                        Some(_) => delivered += 1,
                        None => recovered_lost += 1,
                    }
                }
            }
        }
        assert_eq!(recovered_lost, 0, "parity should have rebuilt every dropped packet");
        assert!(delivered >= 12, "delivered {delivered}");
        // CBR + CBC padding keep every audio payload the same size.
        let sizes: std::collections::HashSet<usize> = sent.iter().filter(|p| p[1] == PT_AUDIO).map(Vec::len).collect();
        assert_eq!(sizes.len(), 1);
    }
}
