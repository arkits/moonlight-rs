//! Headless end-to-end test against a real paired host:
//! `cargo run -p moonlight-stream --example stream_probe -- [seconds] [app-name]`
//!
//! Launches the app (default "Desktop"), streams for N seconds decoding with
//! VideoToolbox (no window), prints stats, then quits the app.

use std::sync::Arc;
use std::time::Duration;

use moonlight_client::common::Identity;
use moonlight_client::common::identity::PeerCert;
use moonlight_client::common::stream_config::{StreamConfig, VideoFormats};
use moonlight_client::store::Store;
use moonlight_client::{LaunchVerb, NvHttp};
use moonlight_stream::decoder::FrameSink;
use moonlight_stream::{Session, SessionParams};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            std::env::var("RUST_LOG").unwrap_or_else(|_| "info,moonlight_stream=debug".into()),
        )
        .init();
    let secs: u64 = std::env::args()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(8);
    let app_name = std::env::args().nth(2).unwrap_or_else(|| "Desktop".into());
    let rt = tokio::runtime::Runtime::new()?;

    let state = Store::default_location().load()?;
    let identity = Arc::new(Identity::from_stored(state.identity.ok_or("no identity")?)?);
    let host = state
        .hosts
        .into_iter()
        .find(|h| h.server_cert_pem.is_some())
        .ok_or("no paired host")?;
    let cert = PeerCert::from_pem(host.server_cert_pem.as_deref().unwrap())?;
    let addr = host.addresses[0].clone();
    let mut http = NvHttp::new(addr.clone(), identity, Some(cert))?
        .with_https_port(host.https_port.unwrap_or(47984));
    let info = rt.block_on(http.server_info(false))?;
    let apps = rt.block_on(http.app_list())?;
    let app = apps
        .iter()
        .find(|a| a.title == app_name)
        .ok_or("app not found")?;

    let config = StreamConfig {
        width: 1920,
        height: 1080,
        fps: 60,
        bitrate_kbps: 20_000,
        video_formats: match std::env::var("CODEC").as_deref() {
            Ok("av1") => VideoFormats::AV1_MAIN8,
            Ok("h264") => VideoFormats::H264,
            _ => VideoFormats::H264 | VideoFormats::H265,
        },
        ..StreamConfig::default()
    };
    let verb = if info.current_game == app.id {
        LaunchVerb::Resume
    } else {
        LaunchVerb::Launch
    };
    if info.current_game != 0 && info.current_game != app.id {
        return Err("another app is running".into());
    }
    let session_url =
        rt.block_on(http.launch(verb, app.id, &config, info.is_nvidia_software, 1))?;
    println!("launched {} → {session_url}", app.title);

    let sink = Arc::new(FrameSink::default());
    // DECODER=ffmpeg (needs --features ffmpeg) exercises the Windows/Linux decode path.
    let want_ffmpeg =
        std::env::var("DECODER").as_deref() == Ok("ffmpeg") || cfg!(not(target_os = "macos"));
    let decoder: Box<dyn moonlight_stream::VideoDecoder> = {
        #[cfg(any(feature = "ffmpeg", not(target_os = "macos")))]
        if want_ffmpeg {
            Box::new(moonlight_stream::decoder::ffmpeg::FfmpegDecoder::new(
                sink.clone(),
                true,
            ))
        } else {
            #[cfg(target_os = "macos")]
            {
                Box::new(
                    moonlight_stream::decoder::videotoolbox::VideoToolboxDecoder::new(sink.clone()),
                )
            }
            #[cfg(not(target_os = "macos"))]
            unreachable!()
        }
        #[cfg(not(any(feature = "ffmpeg", not(target_os = "macos"))))]
        {
            let _ = want_ffmpeg;
            Box::new(
                moonlight_stream::decoder::videotoolbox::VideoToolboxDecoder::new(sink.clone()),
            )
        }
    };
    let host_ip = addr.host.parse()?;
    let session = Session::start(
        SessionParams {
            host: host_ip,
            session_url,
            app_version: info.app_version.clone(),
            server_codec_support: info.codec_support.bits(),
            config,
            mute_audio: false,
        },
        decoder,
    )?;
    println!("session started: {:?}", session.negotiated.video_format);

    let start = std::time::Instant::now();
    let mut last_size = (0, 0);
    // DUMP_DIR=… : move the host mouse to two known spots and save a luma snapshot after each,
    // proving the input → host → video path end to end.
    let dump_dir = std::env::var("DUMP_DIR").ok();
    let mut dumped = 0;
    while start.elapsed() < Duration::from_secs(secs) {
        if let Ok(ev) = session.events.recv_timeout(Duration::from_millis(100)) {
            println!("event: {ev:?}");
        }
        let t = start.elapsed().as_millis();
        if dump_dir.is_some() {
            for (i, (x, y)) in [(300i16, 250i16), (1600i16, 800i16)]
                .into_iter()
                .enumerate()
            {
                let at = 3000 + i as u128 * 2000;
                if t >= at && t < at + 1000 {
                    session.input.mouse_position(x, y, 1920, 1080);
                }
            }
        } else {
            // Wiggle the mouse to prove input works.
            session
                .input
                .mouse_move(if (t / 500).is_multiple_of(2) { 5 } else { -5 }, 0);
        }
        if let Some(f) = sink.take() {
            last_size = (f.width, f.height);
            if let Some(dir) = &dump_dir {
                let at = 3000 + dumped as u128 * 2000 + 1500;
                if dumped < 2 && t >= at {
                    let path = format!("{dir}/frame{dumped}.pgm");
                    match &f.image {
                        #[cfg(target_os = "macos")]
                        moonlight_stream::decoder::FrameImage::PixelBuffer(pb) => {
                            std::fs::write(&path, pb.luma_pgm())?
                        }
                        moonlight_stream::decoder::FrameImage::Bgra(px) => {
                            // Binary PPM (RGB) from BGRA.
                            let mut out =
                                format!("P6\n{} {}\n255\n", f.width, f.height).into_bytes();
                            for p in px.chunks_exact(4) {
                                out.extend_from_slice(&[p[2], p[1], p[0]]);
                            }
                            std::fs::write(path.replace(".pgm", ".ppm"), out)?;
                        }
                        #[allow(unreachable_patterns)]
                        _ => {}
                    }
                    println!("wrote {path}");
                    dumped += 1;
                }
            }
        }
    }
    use std::sync::atomic::Ordering::Relaxed;
    let s = &session.stats;
    let elapsed = start.elapsed().as_secs_f64();
    println!(
        "frames: received {} decoded {} dropped {} lost {} recovered-pkts {} | {:.1} fps | {:.1} Mbps | frame {}x{} | host latency {:.1} ms | rtt {} ms | audio pkts {} recovered {} concealed {} | idr-req {} rfi-req {}",
        s.frames_received.load(Relaxed),
        s.frames_decoded.load(Relaxed),
        s.frames_dropped.load(Relaxed),
        s.frames_lost.load(Relaxed),
        s.packets_recovered.load(Relaxed),
        s.frames_decoded.load(Relaxed) as f64 / elapsed,
        s.bytes_received.load(Relaxed) as f64 * 8.0 / elapsed / 1e6,
        last_size.0,
        last_size.1,
        s.host_latency_100us_total.load(Relaxed) as f64
            / 10.0
            / s.frames_received.load(Relaxed).max(1) as f64,
        s.rtt_ms.load(Relaxed),
        s.audio_packets.load(Relaxed),
        s.audio_recovered.load(Relaxed),
        s.audio_concealed.load(Relaxed),
        s.idr_requests.load(Relaxed),
        s.rfi_requests.load(Relaxed),
    );
    session.stop();
    rt.block_on(http.quit_app())?;
    println!("quit app");
    Ok(())
}
