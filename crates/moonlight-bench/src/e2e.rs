//! The real host and the real client in one process, streaming over loopback.
//!
//! The host captures a test source and encodes it; the client runs its whole
//! receive path. Because both share one clock, every frame's capture → decoded
//! latency is measured directly, and CPU time is attributed per thread.

use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use moonlight_client::common::Identity;
use moonlight_client::common::identity::PeerCert;
use moonlight_client::common::stream_config::{StreamConfig, VideoFormats};
use moonlight_client::{HostAddress, LaunchVerb, NvHttp};
use moonlight_host::state::{HostState, PairedClient};
use moonlight_host::{Host, Options};
use moonlight_stream::decoder::FrameSink;
use moonlight_stream::{AccessUnit, Session, SessionParams, VideoDecoder};

use crate::{Args, Report, cputime};

/// Frames at the start of the stream that are not measured (session setup, the
/// first keyframe, rate control settling).
const WARMUP: Duration = Duration::from_secs(2);

pub struct Config {
    width: u32,
    height: u32,
    fps: u32,
    bitrate_kbps: u32,
    codec: String,
    secs: u64,
    loss: u32,
    /// `null` measures the transport alone; `hw` adds the platform decoder.
    decoder: String,
    capture: String,
    /// Encrypt the video stream (`SS_ENC_VIDEO`).
    encrypt: bool,
}

impl Config {
    pub fn parse(a: &mut Args) -> anyhow::Result<Self> {
        let c = Self {
            width: a.parsed("--width", 1920)?,
            height: a.parsed("--height", 1080)?,
            fps: a.parsed("--fps", 60)?,
            bitrate_kbps: a.parsed("--bitrate", 50_000)?,
            codec: a.value("--codec").unwrap_or_else(|| "hevc".into()),
            secs: a.parsed("--secs", 10)?,
            loss: a.parsed("--loss", 0)?,
            decoder: a.value("--decoder").unwrap_or_else(|| "null".into()),
            capture: a.value("--capture").unwrap_or_else(|| "noise".into()),
            encrypt: a.flag("--encrypt"),
        };
        anyhow::ensure!(matches!(c.codec.as_str(), "h264" | "hevc" | "av1"), "--codec must be h264, hevc or av1");
        anyhow::ensure!(matches!(c.decoder.as_str(), "null" | "hw"), "--decoder must be null or hw");
        anyhow::ensure!(matches!(c.capture.as_str(), "noise" | "test"), "--capture must be noise or test");
        Ok(c)
    }
}

/// One frame as the client's decoder thread saw it.
struct Sample {
    rtp: u32,
    bytes: usize,
    /// First packet of the frame arrived.
    received: Instant,
    /// The complete frame reached the decoder.
    handed: Instant,
    /// `decode()` returned.
    done: Instant,
}

/// Wraps the decoder under test and records each frame's timeline.
struct Probe {
    inner: Option<Box<dyn VideoDecoder>>,
    samples: Arc<Mutex<Vec<Sample>>>,
}

impl VideoDecoder for Probe {
    fn setup(&mut self, format: VideoFormats, width: u32, height: u32, fps: u32) -> moonlight_stream::Result<()> {
        match &mut self.inner {
            Some(d) => d.setup(format, width, height, fps),
            None => Ok(()),
        }
    }
    fn decode(&mut self, au: &AccessUnit) -> bool {
        let handed = Instant::now();
        let ok = self.inner.as_mut().is_none_or(|d| d.decode(au));
        // A rejected frame was not decoded: it must not count towards the latency figures.
        if ok {
            self.samples.lock().unwrap().push(Sample { rtp: au.rtp_timestamp, bytes: au.data.len(), received: au.receive_time, handed, done: Instant::now() });
        }
        ok
    }
    fn supports_rfi(&self, format: VideoFormats) -> bool {
        // Without a real decoder nothing depends on references, so allow RFI.
        self.inner.as_ref().is_none_or(|d| d.supports_rfi(format))
    }
}

fn hw_decoder(sink: Arc<FrameSink>) -> Box<dyn VideoDecoder> {
    #[cfg(target_os = "macos")]
    return Box::new(moonlight_stream::decoder::videotoolbox::VideoToolboxDecoder::new(sink));
    #[cfg(not(target_os = "macos"))]
    return Box::new(moonlight_stream::decoder::ffmpeg::FfmpegDecoder::new(sink, true));
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    sorted[((sorted.len() - 1) as f64 * p).round() as usize]
}

fn spread(report: &mut Report, name: &str, mut values: Vec<f64>) {
    values.sort_by(f64::total_cmp);
    report.insert(format!("{name}_p50_ms"), percentile(&values, 0.5));
    report.insert(format!("{name}_p99_ms"), percentile(&values, 0.99));
    report.insert(format!("{name}_max_ms"), values.last().copied().unwrap_or(0.0));
}

pub fn run(cfg: &Config) -> anyhow::Result<Report> {
    tracing_subscriber::fmt().with_env_filter(std::env::var("RUST_LOG").unwrap_or_else(|_| "warn".into())).with_writer(std::io::stderr).init();
    // SAFETY: no other threads exist yet.
    unsafe {
        std::env::set_var("MOONLIGHT_HOST_NO_INPUT", "1");
        if cfg.loss > 0 {
            std::env::set_var("MOONLIGHT_SIM_VIDEO_LOSS", cfg.loss.to_string());
        }
    }

    // --- host, with our client already paired
    eprintln!("e2e: probing encoders");
    let caps = moonlight_host::probe()?;
    let dir = std::env::temp_dir().join(format!("moonlight-bench-{}", std::process::id()));
    let state_path = dir.join("host.json");
    let mut state = HostState::load_or_create(&state_path)?;
    let identity = Arc::new(Identity::generate("NVIDIA GameStream Client")?);
    state.clients.push(PairedClient { name: "bench".into(), unique_id: identity.unique_id.clone(), cert_pem: identity.cert_pem().to_string() });
    let host_cert = PeerCert::from_pem(&state.identity.cert_pem)?;
    let options = Options { name: "moonlight-bench".into(), capture: cfg.capture.clone(), display: None, audio: "silence".into(), pin: None, encrypt_video: if cfg.encrypt { moonlight_host::VideoEncryption::Always } else { moonlight_host::VideoEncryption::Never } };
    let host = Host::new(state, state_path, options, caps.codec_support, caps.rfi)?;

    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build()?;
    let servers = [rt.spawn(moonlight_host::rtsp::serve(host.clone())), rt.spawn(moonlight_host::http::serve(host.clone()))];

    // --- client
    let mut http = NvHttp::new(HostAddress::new("127.0.0.1", 47989), identity, Some(host_cert))?;
    let deadline = Instant::now() + Duration::from_secs(5);
    let info = loop {
        match rt.block_on(http.server_info(false)) {
            Ok(info) => break info,
            Err(e) => {
                if let Some(s) = servers.iter().find(|s| s.is_finished()) {
                    let _ = s;
                    anyhow::bail!("the host could not start (is another GameStream host using ports 47984-48010?): {e}");
                }
                anyhow::ensure!(Instant::now() < deadline, "host did not answer: {e}");
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    };
    anyhow::ensure!(info.paired, "host does not consider the bench client paired");
    let apps = rt.block_on(http.app_list())?;
    let app = apps.first().ok_or_else(|| anyhow::anyhow!("host has no apps"))?;
    let config = StreamConfig {
        width: cfg.width,
        height: cfg.height,
        fps: cfg.fps,
        bitrate_kbps: cfg.bitrate_kbps,
        video_formats: match cfg.codec.as_str() {
            "h264" => VideoFormats::H264,
            "av1" => VideoFormats::AV1_MAIN8,
            _ => VideoFormats::H265,
        },
        ..StreamConfig::default()
    };
    let session_url = rt.block_on(http.launch(LaunchVerb::Launch, app.id, &config, info.is_nvidia_software, 0))?;

    let samples = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::new(FrameSink::default());
    let inner = (cfg.decoder == "hw").then(|| hw_decoder(sink.clone()));
    let session = Session::start(
        SessionParams {
            host: "127.0.0.1".parse()?,
            session_url,
            app_version: info.app_version.clone(),
            server_codec_support: info.codec_support.bits(),
            config,
            mute_audio: true,
        },
        Box::new(Probe { inner, samples: samples.clone() }),
    )?;
    eprintln!("e2e: streaming {}x{}@{} {} {} kbps for {} s", cfg.width, cfg.height, cfg.fps, cfg.codec, cfg.bitrate_kbps, cfg.secs);

    // --- measure
    std::thread::sleep(WARMUP);
    let shared = host.stream.lock().unwrap().as_ref().map(|s| s.shared.clone()).ok_or_else(|| anyhow::anyhow!("the host is not streaming"))?;
    let epoch = shared.started;
    // Input: one mouse move at a time, timed from the client's send call to the host's
    // input thread picking it up. The interval is not a multiple of any timer period.
    let (tap_tx, tap_rx) = crossbeam_channel::unbounded();
    *shared.input_tap.lock().unwrap() = Some(tap_tx);
    let input_done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let input_thread = {
        let (input, done) = (session.input.clone(), input_done.clone());
        std::thread::Builder::new().name("bench-input".into()).spawn(move || {
            let mut times = Vec::new();
            while !done.load(Relaxed) {
                while tap_rx.try_recv().is_ok() {}
                let sent = Instant::now();
                input.mouse_move(1, 1);
                if tap_rx.recv_timeout(Duration::from_millis(200)).is_ok() {
                    times.push(sent.elapsed().as_secs_f64() * 1e3);
                }
                std::thread::sleep(Duration::from_micros(7300));
            }
            times
        })?
    };
    let stats = &session.stats;
    let counters = || {
        [
            stats.frames_received.load(Relaxed),
            stats.frames_decoded.load(Relaxed),
            stats.frames_dropped.load(Relaxed),
            stats.frames_lost.load(Relaxed),
            stats.packets_recovered.load(Relaxed),
            stats.idr_requests.load(Relaxed),
            stats.rfi_requests.load(Relaxed),
            stats.bytes_received.load(Relaxed),
        ]
    };
    let (cpu0, threads0, counters0, begin) = (cputime::process(), cputime::by_thread(), counters(), Instant::now());
    samples.lock().unwrap().clear();
    let mut live = Vec::new();
    let mut terminated = None;
    while begin.elapsed() < Duration::from_secs(cfg.secs) {
        if let Ok(moonlight_stream::SessionEvent::Terminated(reason)) = session.events.recv_timeout(Duration::from_millis(500)) {
            terminated = Some(reason);
            break;
        }
        // Keep the mailbox drained, as a renderer would.
        while sink.take().is_some() {}
        if let Some(l) = host.live().filter(|l| l.fps > 0.0) {
            live.push(l);
        }
    }
    let wall = begin.elapsed().as_secs_f64();
    let (cpu1, threads1, counters1) = (cputime::process(), cputime::by_thread(), counters());
    let samples = std::mem::take(&mut *samples.lock().unwrap());
    input_done.store(true, Relaxed);
    let input_times = input_thread.join().unwrap_or_default();

    session.stop();
    let _ = rt.block_on(http.quit_app());
    host.end_session();
    let _ = std::fs::remove_dir_all(&dir);
    if let Some(reason) = terminated {
        anyhow::bail!("the stream ended early: {reason}");
    }
    anyhow::ensure!(samples.len() > 10, "only {} frames arrived", samples.len());

    // --- report
    let mut report = Report::new();
    let delta = |i: usize| (counters1[i] - counters0[i]) as f64;
    report.insert("stream/received_fps".into(), delta(0) / wall);
    report.insert("stream/decoded_fps".into(), delta(1) / wall);
    report.insert("stream/wire_mbps".into(), delta(7) * 8.0 / 1e6 / wall);
    report.insert("stream/video_mbps".into(), samples.iter().map(|s| s.bytes).sum::<usize>() as f64 * 8.0 / 1e6 / wall);
    report.insert("stream/frames_dropped".into(), delta(2));
    report.insert("stream/frames_lost".into(), delta(3));
    report.insert("stream/packets_recovered".into(), delta(4));
    report.insert("stream/idr_requests".into(), delta(5));
    report.insert("stream/rfi_requests".into(), delta(6));

    // RTP timestamps count 90 kHz ticks from the host's stream start.
    let captured = |s: &Sample| epoch + Duration::from_micros(s.rtp as u64 * 100 / 9);
    let ms = |from: Instant, to: Instant| to.saturating_duration_since(from).as_secs_f64() * 1e3;
    spread(&mut report, "latency/capture_to_decoded", samples.iter().map(|s| ms(captured(s), s.done)).collect());
    spread(&mut report, "latency/capture_to_first_packet", samples.iter().map(|s| ms(captured(s), s.received)).collect());
    spread(&mut report, "latency/first_packet_to_decoder", samples.iter().map(|s| ms(s.received, s.handed)).collect());
    spread(&mut report, "latency/decode", samples.iter().map(|s| ms(s.handed, s.done)).collect());
    spread(&mut report, "latency/input_to_host", input_times);
    let ideal = 1e3 / cfg.fps as f64;
    spread(&mut report, "pacing/frame_interval_error", samples.windows(2).map(|w| (ms(w[0].handed, w[1].handed) - ideal).abs()).collect());

    if !live.is_empty() {
        let mean = |f: fn(&moonlight_host::stream::LiveStats) -> f64| live.iter().map(f).sum::<f64>() / live.len() as f64;
        report.insert("host/encode_ms".into(), mean(|l| l.encode_ms - l.packetize_ms));
        report.insert("host/packetize_ms".into(), mean(|l| l.packetize_ms));
        report.insert("host/send_ms".into(), mean(|l| l.send_ms));
    }

    // CPU: milliseconds of CPU per second of stream, i.e. 1000 = one full core.
    // Left out where there is no CPU accounting (it would read as zero use).
    if let (Some(cpu0), Some(cpu1)) = (cpu0, cpu1) {
        report.insert("cpu/process_ms_per_s".into(), (cpu1 - cpu0) * 1e3 / wall);
    }
    for (name, after) in &threads1 {
        let used = (after - threads0.get(name).copied().unwrap_or(0.0)) * 1e3 / wall;
        if used >= 0.5 && name != "main" {
            report.insert(format!("cpu/{name}_ms_per_s"), used);
        }
    }
    Ok(report)
}
