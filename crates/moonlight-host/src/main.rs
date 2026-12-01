//! `moonlight-host`: a GameStream / Sunshine-compatible streaming host.
//!
//! ```text
//! moonlight-host [--name NAME] [--capture screen|test] [--display DEV]
//!                [--audio default|silence|tone|DEVICE] [--pin NNNN]
//! moonlight-host pin NNNN        # enter a pairing PIN into a running host
//! moonlight-host unpair-all      # forget every paired client
//! ```

mod audio;
mod control;
mod displays;
mod host;
mod http;
mod input;
mod rt;
mod rtsp;
mod state;
mod stream;
mod video;

use std::io::BufRead;

use moonlight_common::stream_config::ServerCodecModeSupport as Scm;
use moonlight_common::{DEFAULT_HTTP_PORT, MDNS_SERVICE_TYPE};
use tracing_subscriber::EnvFilter;

use crate::host::{Host, Options};
use crate::video::encoder::Codec;

const USAGE: &str = "usage: moonlight-host [--name NAME] [--capture screen|test] [--display DEVICE] [--audio default|silence|tone|DEVICE] [--pin NNNN]
       moonlight-host pin NNNN
       moonlight-host unpair-all";

fn main() -> anyhow::Result<()> {
    if std::env::var_os("SVT_LOG").is_none() {
        // SVT-AV1 prints a banner on every encoder open; keep warnings and errors only.
        // SAFETY: no other threads exist yet.
        unsafe { std::env::set_var("SVT_LOG", "2") };
    }
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info,moonlight_host=info")))
        .init();

    let mut args = std::env::args().skip(1);
    let mut opts = Options {
        name: hostname(),
        capture: "screen".into(),
        display: None,
        audio: "default".into(),
        pin: None,
    };
    while let Some(arg) = args.next() {
        let mut value = || args.next().ok_or_else(|| anyhow::anyhow!("{arg} needs a value\n{USAGE}"));
        match arg.as_str() {
            "--name" => opts.name = value()?,
            "--capture" => opts.capture = value()?,
            "--display" => opts.display = Some(value()?),
            "--audio" => opts.audio = value()?,
            "--pin" => opts.pin = Some(value()?),
            "pin" => return send_pin(&value()?),
            "unpair-all" => {
                let path = state::state_path();
                let mut s = state::HostState::load_or_create(&path)?;
                s.clients.clear();
                s.save(&path)?;
                println!("All clients unpaired.");
                return Ok(());
            }
            "-h" | "--help" => {
                println!("{USAGE}");
                return Ok(());
            }
            _ => anyhow::bail!("unknown argument {arg}\n{USAGE}"),
        }
    }
    if !matches!(opts.capture.as_str(), "screen" | "test") {
        anyhow::bail!("--capture must be 'screen' or 'test'");
    }

    rt::init_timer_resolution();
    let path = state::state_path();
    let state = state::HostState::load_or_create(&path)?;
    tracing::info!(state = %path.display(), clients = state.clients.len(), "host state");

    let encoders = video::encoder::probe();
    if encoders.is_empty() {
        anyhow::bail!("no usable video encoder found in this FFmpeg build");
    }
    let mut scm = Scm::empty();
    for (codec, name) in &encoders {
        tracing::info!(?codec, encoder = %name, "can encode");
        scm |= match codec {
            Codec::H264 => Scm::H264,
            Codec::Hevc => Scm::HEVC,
            Codec::Av1 => Scm::AV1_MAIN8,
        };
    }

    let rfi = rfi_supported();
    tracing::info!(rfi, "reference frame invalidation");
    let host = Host::new(state, path, opts, scm.bits(), rfi)?;
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    rt.block_on(async move {
        let _mdns = advertise(&host.options.name, &host.uuid()).map_err(|e| tracing::warn!("mDNS advertisement failed: {e:#}")).ok();
        spawn_pin_reader(host.clone());
        let rtsp = tokio::spawn(rtsp::serve(host.clone()));
        let api = tokio::spawn(http::serve(host.clone()));
        tracing::info!(name = %host.options.name, "host ready; pair from Moonlight and enter the PIN here");
        tokio::select! {
            r = rtsp => r??,
            r = api => r??,
            _ = tokio::signal::ctrl_c() => tracing::info!("shutting down"),
        }
        host.end_session();
        anyhow::Ok(())
    })
}

/// Can the encoder recover from loss without a keyframe? (VideoToolbox LTR on macOS.)
fn rfi_supported() -> bool {
    #[cfg(target_os = "macos")]
    {
        use crate::video::encoder::{Colorimetry, EncoderConfig, VideoEncoder};
        let cfg = EncoderConfig { codec: Codec::H264, width: 1280, height: 720, fps: 60, bitrate_kbps: 10_000, color: Colorimetry::from_csc_mode(0), max_ref_frames: 0 };
        if let Ok(e) = video::vt::VtEncoder::open(cfg) {
            tracing::info!(encoder = e.name(), "native encoder");
            return e.supports_rfi();
        }
    }
    false
}

/// Read 4-digit PINs typed into the terminal while the host runs.
fn spawn_pin_reader(host: std::sync::Arc<Host>) {
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            let pin = line.trim();
            if pin.len() == 4 && pin.chars().all(|c| c.is_ascii_digit()) {
                host.pin_tx.send_replace(Some(pin.to_string()));
            } else if !pin.is_empty() {
                eprintln!("PIN must be 4 digits");
            }
        }
    });
}

/// `moonlight-host pin 1234`: hand a PIN to the running host over loopback HTTP.
fn send_pin(pin: &str) -> anyhow::Result<()> {
    use std::io::{Read, Write};
    let mut s = std::net::TcpStream::connect(("127.0.0.1", DEFAULT_HTTP_PORT))?;
    write!(s, "GET /pin?pin={pin} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")?;
    let mut resp = String::new();
    s.read_to_string(&mut resp)?;
    if resp.contains("status_code=\"200\"") {
        println!("PIN sent.");
        Ok(())
    } else {
        anyhow::bail!("host rejected the PIN: {}", resp.lines().last().unwrap_or_default())
    }
}

fn advertise(name: &str, uuid: &str) -> anyhow::Result<mdns_sd::ServiceDaemon> {
    let daemon = mdns_sd::ServiceDaemon::new()?;
    let instance = name.replace('.', "-");
    let host_name = format!("{}.local.", instance.replace(' ', "-"));
    let info = mdns_sd::ServiceInfo::new(MDNS_SERVICE_TYPE, &instance, &host_name, "", DEFAULT_HTTP_PORT, &[("uniqueid", uuid)][..])?.enable_addr_auto();
    daemon.register(info)?;
    tracing::info!(service = MDNS_SERVICE_TYPE, %instance, "advertising over mDNS");
    Ok(daemon)
}

fn hostname() -> String {
    let from_env = std::env::var("COMPUTERNAME").or_else(|_| std::env::var("HOSTNAME")).ok();
    let from_cmd = || {
        std::process::Command::new("hostname")
            .output()
            .ok()
            .and_then(|o| String::from_utf8(o.stdout).ok())
            .map(|s| s.trim().trim_end_matches(".local").to_string())
    };
    from_env.or_else(from_cmd).filter(|s| !s.is_empty()).unwrap_or_else(|| "moonlight-host".into())
}
