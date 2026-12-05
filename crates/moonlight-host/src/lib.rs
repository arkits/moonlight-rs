//! Sunshine-compatible GameStream host as a library: the `moonlight-host` CLI and
//! the `moonlight-host-app` GUI both drive it.

pub mod audio;
pub mod control;
pub mod displays;
pub mod host;
pub mod http;
pub mod input;
pub mod rt;
pub mod rtsp;
pub mod state;
pub mod stream;
pub mod video;
pub mod web;

use std::sync::Arc;

use moonlight_common::stream_config::ServerCodecModeSupport as Scm;
use moonlight_common::{DEFAULT_HTTP_PORT, MDNS_SERVICE_TYPE};

pub use host::{Host, Options, VideoEncryption};
use video::encoder::Codec;

/// What this machine can encode.
#[derive(Debug, Clone)]
pub struct Capabilities {
    /// `(codec, encoder name)` for each codec found.
    pub encoders: Vec<(Codec, String)>,
    /// `ServerCodecModeSupport` bits.
    pub codec_support: u32,
    /// Loss recovery without keyframes.
    pub rfi: bool,
}

/// Probe encoders (opens each briefly). Takes a second or two.
pub fn probe() -> anyhow::Result<Capabilities> {
    if std::env::var_os("SVT_LOG").is_none() {
        // SVT-AV1 prints a banner on every encoder open; keep warnings and errors only.
        // SAFETY: called before streaming threads exist.
        unsafe { std::env::set_var("SVT_LOG", "2") };
    }
    rt::init_timer_resolution();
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
    let rfi = rfi_supported() || x264_rfi(&encoders);
    tracing::info!(rfi, "reference frame invalidation");
    if hdr_supported() {
        scm |= Scm::HEVC_MAIN10;
        tracing::info!("HDR (HEVC Main10) available");
    }
    Ok(Capabilities { encoders, codec_support: scm.bits(), rfi })
}

/// Load (or create) the host state and build the shared [`Host`].
pub fn create(opts: Options, caps: &Capabilities) -> anyhow::Result<Arc<Host>> {
    let path = state::state_path();
    let state = state::HostState::load_or_create(&path)?;
    tracing::info!(state = %path.display(), clients = state.clients.len(), "host state");
    Host::new(state, path, opts, caps.codec_support, caps.rfi)
}

/// Serve the GameStream API, RTSP and mDNS until one of them fails.
pub async fn serve(host: Arc<Host>) -> anyhow::Result<()> {
    let _mdns = advertise(&host.options.name, &host.uuid()).map_err(|e| tracing::warn!("mDNS advertisement failed: {e:#}")).ok();
    let rtsp = tokio::spawn(rtsp::serve(host.clone()));
    let api = tokio::spawn(http::serve(host.clone()));
    // The browser client is optional: if its port is taken (Sunshine's web UI uses
    // 47990 too), GameStream keeps running without it.
    let web = tokio::spawn({
        let host = host.clone();
        async move {
            if let Err(e) = web::serve(host).await {
                tracing::warn!("browser client unavailable: {e:#}");
            }
            std::future::pending::<anyhow::Result<()>>().await
        }
    });
    tracing::info!(name = %host.options.name, "host ready");
    tokio::select! {
        r = rtsp => r??,
        r = api => r??,
        r = web => r??,
    }
    Ok(())
}

/// Can we capture and encode HDR10 (HEVC Main10, PQ)?
pub fn hdr_supported() -> bool {
    #[cfg(target_os = "macos")]
    {
        use crate::video::encoder::{Colorimetry, EncoderConfig};
        let cfg = EncoderConfig { codec: Codec::Hevc, width: 1280, height: 720, fps: 60, bitrate_kbps: 10_000, color: Colorimetry { full_range: false, space: 2, hdr: true }, max_ref_frames: 1 };
        return video::vt::VtEncoder::open(cfg).is_ok();
    }
    // Windows: desktop duplication delivers HDR (10-bit PQ) frames to NVENC.
    #[cfg(target_os = "windows")]
    return video::nvenc::probe_rfi();
    #[allow(unreachable_code)]
    false
}

/// Can the encoder recover from loss without a keyframe? (NVENC invalidation, AMF /
/// Quick Sync long-term references, VideoToolbox LTR on macOS.)
pub fn rfi_supported() -> bool {
    #[cfg(any(target_os = "windows", target_os = "linux"))]
    if video::nvenc::probe_rfi() {
        return true;
    }
    #[cfg(target_os = "windows")]
    if video::amf::probe_rfi() {
        tracing::info!("AMF with long-term references");
        return true;
    }
    #[cfg(any(target_os = "windows", target_os = "linux"))]
    if video::qsv::probe_rfi() {
        tracing::info!("Quick Sync with long-term references");
        return true;
    }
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

/// Software H.264 goes through libx264 directly, which invalidates references.
/// The DESCRIBE flag covers every codec, so HEVC / AV1 clients then send invalidation
/// requests too; an encoder without RFI answers them with a keyframe.
fn x264_rfi(encoders: &[(Codec, String)]) -> bool {
    #[cfg(has_x264)]
    {
        let forced = std::env::var("MOONLIGHT_HOST_ENCODER").is_ok_and(|v| v == "x264");
        if forced || encoders.iter().any(|(c, name)| *c == Codec::H264 && name == "libx264") {
            tracing::info!("H.264 through libx264 directly (reference frame invalidation for H.264 only)");
            return true;
        }
    }
    let _ = encoders;
    false
}

pub fn advertise(name: &str, uuid: &str) -> anyhow::Result<mdns_sd::ServiceDaemon> {
    let daemon = mdns_sd::ServiceDaemon::new()?;
    let instance = name.replace('.', "-");
    let host_name = format!("{}.local.", instance.replace(' ', "-"));
    let info = mdns_sd::ServiceInfo::new(MDNS_SERVICE_TYPE, &instance, &host_name, "", DEFAULT_HTTP_PORT, &[("uniqueid", uuid)][..])?.enable_addr_auto();
    daemon.register(info)?;
    tracing::info!(service = MDNS_SERVICE_TYPE, %instance, "advertising over mDNS");
    Ok(daemon)
}

pub fn hostname() -> String {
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
