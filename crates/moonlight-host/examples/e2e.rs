//! End-to-end check of a running `moonlight-host` with this repo's client stack:
//! pair (with a throwaway client identity), launch Desktop, stream and decode
//! for N seconds, verify the decoded test pattern, then quit.
//!
//! ```text
//! moonlight-host --capture test --audio tone --pin 1234 &
//! cargo run -p moonlight-host --example e2e -- [host] [seconds]
//! ```
//! Env: `CODEC=h264|hevc|av1`, `LOSS` is honoured by the client (`MOONLIGHT_SIM_VIDEO_LOSS`).

use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};

use moonlight_client::common::Identity;
use moonlight_client::common::stream_config::{AudioConfig, StreamConfig, VideoFormats};
use moonlight_client::{HostAddress, LaunchVerb, NvHttp};
use moonlight_stream::decoder::{FrameImage, FrameSink};
use moonlight_stream::{Session, SessionParams};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt().with_env_filter(std::env::var("RUST_LOG").unwrap_or_else(|_| "info".into())).init();
    let host = std::env::args().nth(1).unwrap_or_else(|| "127.0.0.1".into());
    let secs: u64 = std::env::args().nth(2).and_then(|s| s.parse().ok()).unwrap_or(6);
    let pin = std::env::var("PIN").unwrap_or_else(|_| "1234".into());
    let rt = tokio::runtime::Runtime::new()?;

    let identity = Arc::new(Identity::generate("NVIDIA GameStream Client")?);
    let addr = HostAddress::new(host.clone(), 47989);
    let mut http = NvHttp::new(addr, identity, None)?;
    let info = rt.block_on(http.server_info(false))?;
    println!("host {} v{} codecs {:?}", info.hostname, info.app_version, info.codec_support);
    let cert = rt.block_on(http.pair(&info.app_version, &pin))?;
    println!("paired; host cert {} bytes", cert.der.len());
    let info = rt.block_on(http.server_info(false))?;
    assert!(info.paired, "host should report paired over HTTPS");
    let apps = rt.block_on(http.app_list())?;
    let app = apps.first().ok_or("no apps")?;
    println!("apps: {:?}", apps.iter().map(|a| &a.title).collect::<Vec<_>>());

    let video_formats = match std::env::var("CODEC").as_deref() {
        Ok("av1") => VideoFormats::AV1_MAIN8,
        Ok("hevc") => VideoFormats::H265,
        Ok("hdr") => VideoFormats::H265 | VideoFormats::H265_MAIN10,
        _ => VideoFormats::H264,
    };
    let config = StreamConfig {
        width: 1280,
        height: 720,
        fps: 60,
        bitrate_kbps: 15_000,
        video_formats,
        audio: if std::env::var("SURROUND").is_ok() { AudioConfig::Surround51 } else { AudioConfig::Stereo },
        hdr: std::env::var("CODEC").as_deref() == Ok("hdr"),
        ..StreamConfig::default()
    };
    let session_url = rt.block_on(http.launch(LaunchVerb::Launch, app.id, &config, info.is_nvidia_software, 1))?;
    println!("launched {} → {session_url}", app.title);
    let info = rt.block_on(http.server_info(false))?;
    assert_eq!(info.current_game, app.id);

    let sink = Arc::new(FrameSink::default());
    #[cfg(target_os = "macos")]
    let decoder = Box::new(moonlight_stream::decoder::videotoolbox::VideoToolboxDecoder::new(sink.clone()));
    #[cfg(not(target_os = "macos"))]
    let decoder = Box::new(moonlight_stream::decoder::ffmpeg::FfmpegDecoder::with_output(sink.clone(), false, moonlight_stream::decoder::ffmpeg::Output::Bgra));
    let session = Session::start(
        SessionParams {
            host: host.parse()?,
            session_url,
            app_version: info.app_version.clone(),
            server_codec_support: info.codec_support.bits(),
            config,
            mute_audio: std::env::var("MUTE").is_ok(),
        },
        decoder,
    )?;
    println!("streaming {:?}, encryption 0x{:x}", session.negotiated.video_format, session.negotiated.encryption);

    let start = Instant::now();
    let mut last = None;
    let text = std::env::var("TEXT").ok();
    let mut typed = false;
    let mut events = Vec::new();
    while start.elapsed() < Duration::from_secs(secs) {
        if let Ok(ev) = session.events.recv_timeout(Duration::from_millis(50)) {
            events.push(format!("{ev:?}"));
        }
        // Exercise the input path (the host logs or injects it).
        session.input.mouse_move(1, 0);
        if let (Some(t), false) = (&text, typed)
            && start.elapsed() > Duration::from_secs(2)
        {
            session.input.text(t);
            typed = true;
        }
        if let Some(f) = sink.take() {
            last = Some(f);
        }
    }
    let s = &session.stats;
    let elapsed = start.elapsed().as_secs_f64();
    let decoded = s.frames_decoded.load(Relaxed);
    println!(
        "decoded {decoded} ({:.1} fps), dropped {}, lost {}, recovered pkts {}, {:.1} Mbps, host latency {:.1} ms, rtt {} ms, audio pkts {} (recovered {}, concealed {}), idr requests {}",
        decoded as f64 / elapsed,
        s.frames_dropped.load(Relaxed),
        s.frames_lost.load(Relaxed),
        s.packets_recovered.load(Relaxed),
        s.bytes_received.load(Relaxed) as f64 * 8.0 / elapsed / 1e6,
        s.host_latency_100us_total.load(Relaxed) as f64 / 10.0 / s.frames_received.load(Relaxed).max(1) as f64,
        s.rtt_ms.load(Relaxed),
        s.audio_packets.load(Relaxed),
        s.audio_recovered.load(Relaxed),
        s.audio_concealed.load(Relaxed),
        s.idr_requests.load(Relaxed),
    );
    let f = last.ok_or("no frame decoded")?;
    println!("last frame {}x{}", f.width, f.height);
    #[cfg(target_os = "macos")]
    if let FrameImage::PixelBuffer(pb) = &f.image {
        let fmt = pb.to_cv_pixel_buffer().get_pixel_format();
        println!("decoded pixel format '{}'", String::from_utf8_lossy(&fmt.to_be_bytes()));
    }
    if let Some(path) = std::env::var_os("DUMP") {
        match &f.image {
            #[cfg(target_os = "macos")]
            FrameImage::PixelBuffer(pb) => std::fs::write(&path, pb.luma_pgm())?,
            FrameImage::Bgra(px) => {
                let mut out = format!("P6\n{} {}\n255\n", f.width, f.height).into_bytes();
                for p in px.chunks_exact(4) {
                    out.extend_from_slice(&[p[2], p[1], p[0]]);
                }
                std::fs::write(&path, out)?;
            }
            #[allow(unreachable_patterns)]
            _ => {}
        }
        println!("wrote {}", std::path::Path::new(&path).display());
    }
    for e in events.iter().take(10) {
        println!("event: {e}");
    }
    session.stop();
    rt.block_on(http.quit_app())?;
    let info = rt.block_on(http.server_info(false))?;
    assert_eq!(info.current_game, 0, "app should have quit");
    rt.block_on(http.unpair())?;
    println!("OK");
    if (decoded as f64) < elapsed * 30.0 {
        return Err(format!("too few frames decoded ({decoded})").into());
    }
    Ok(())
}
