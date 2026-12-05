//! RTSP session negotiation: OPTIONS → DESCRIBE → SETUP ×3 → ANNOUNCE → PLAY.

use std::net::IpAddr;

use moonlight_common::stream_config::{StreamConfig, VideoFormats};

use crate::rtsp::{self, OpusConfig, RtspClient};
use crate::{Error, Result};

pub const SS_ENC_CONTROL_V2: u32 = 0x01;
pub const SS_ENC_VIDEO: u32 = 0x02;
pub const SS_ENC_AUDIO: u32 = 0x04;
const ML_FF_SESSION_ID_V1: u32 = 0x02;
const HIGH_AUDIO_BITRATE_THRESHOLD: u32 = 15_000;
/// Bytes prepended to each video packet when video encryption is on.
pub const ENC_VIDEO_HEADER_LEN: u32 = 32;

/// Parsed `appversion` quad, e.g. `7.1.431.-1` (negative last field = Sunshine).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AppVersion(pub [i32; 4]);

impl AppVersion {
    pub fn parse(s: &str) -> Self {
        let mut q = [0i32; 4];
        for (i, p) in s.split('.').take(4).enumerate() {
            q[i] = p.trim().parse().unwrap_or(0);
        }
        Self(q)
    }
    pub fn at_least(&self, a: i32, b: i32, c: i32) -> bool {
        (self.0[0], self.0[1], self.0[2]) >= (a, b, c)
    }
    pub fn is_sunshine(&self) -> bool {
        self.0[3] < 0
    }
}

/// Everything the stream threads need from the handshake.
#[derive(Debug, Clone)]
pub struct Negotiated {
    pub video_format: VideoFormats,
    pub audio_port: u16,
    pub video_port: u16,
    pub control_port: u16,
    pub audio_ping: Option<[u8; 16]>,
    pub video_ping: Option<[u8; 16]>,
    pub control_connect_data: u32,
    pub encryption: u32,
    pub opus: OpusConfig,
    /// Video payload size per packet (after any encryption header is subtracted).
    pub packet_size: u32,
    pub app_version: AppVersion,
    /// Reference frame invalidation in use (host + decoder support it for this codec).
    pub rfi: bool,
    /// Sunshine's `x-ss-general.featureFlags` (`FF_*`): which input extensions the host takes.
    pub feature_flags: u32,
}

/// The host accepts touch and pen events.
pub const FF_PEN_TOUCH_EVENTS: u32 = 0x01;
/// The host accepts controller touchpad and motion events.
pub const FF_CONTROLLER_TOUCH_EVENTS: u32 = 0x02;

pub struct HandshakeParams<'a> {
    pub host: IpAddr,
    pub session_url: &'a str,
    pub app_version: &'a str,
    pub server_codec_support: u32,
    pub config: &'a StreamConfig,
    pub remote: bool,
    /// Codecs for which the local decoder can handle reference frame invalidation.
    pub rfi_formats: VideoFormats,
}

/// Run the handshake. `on_audio_port` is called as soon as the audio port is
/// known so the audio pinger can start (Sunshine waits for it before PLAY).
pub fn perform(
    p: &HandshakeParams,
    mut on_audio_port: impl FnMut(u16, Option<[u8; 16]>),
) -> Result<Negotiated> {
    let app_version = AppVersion::parse(p.app_version);
    if !app_version.at_least(7, 1, 431) {
        return Err(Error::Unsupported(format!(
            "host version {} is too old (needs GFE 3.22+/Sunshine)",
            p.app_version
        )));
    }
    let cfg = p.config;
    let mut rtsp = RtspClient::new(p.host, p.session_url, cfg.remote_input_aes_key);

    rtsp.request("OPTIONS", &rtsp.target_url.clone(), &[], None)?;

    let describe = rtsp.request(
        "DESCRIBE",
        &rtsp.target_url.clone(),
        &[
            ("Accept", "application/sdp"),
            ("If-Modified-Since", "Thu, 01 Jan 1970 00:00:00 GMT"),
        ],
        None,
    )?;
    let sdp = describe.payload;
    tracing::trace!(%sdp, "host SDP");
    let video_format =
        rtsp::choose_video_format(cfg.video_formats, p.server_codec_support, &sdp)
            .ok_or_else(|| Error::Unsupported("no common video codec with host".into()))?;
    let rfi =
        sdp.contains("x-nv-video[0].refPicInvalidation") && p.rfi_formats.intersects(video_format);
    let enc_supported = rtsp::sdp_attr_u32(&sdp, "x-ss-general.encryptionSupported").unwrap_or(0);
    let enc_requested = rtsp::sdp_attr_u32(&sdp, "x-ss-general.encryptionRequested").unwrap_or(0);
    let feature_flags = rtsp::sdp_attr_u32(&sdp, "x-ss-general.featureFlags").unwrap_or(0);
    let channels = cfg.audio.channel_count() as u8;
    let high_quality_audio =
        cfg.bitrate_kbps >= HIGH_AUDIO_BITRATE_THRESHOLD && (!p.remote || channels <= 2);
    let mut opus = rtsp::parse_opus_config(&sdp, channels, high_quality_audio)?;
    let hq_surround = high_quality_audio
        && channels > 2
        && sdp.matches(&format!("surround-params={channels}")).count() > 1;
    let audio_packet_ms = 5;
    opus.samples_per_frame = 48 * audio_packet_ms;
    tracing::info!(?video_format, enc_supported, enc_requested, "DESCRIBE ok");

    // SETUP audio
    let transport = [
        ("Transport", "unicast;X-GS-ClientPort=50000-50001"),
        ("If-Modified-Since", "Thu, 01 Jan 1970 00:00:00 GMT"),
    ];
    let audio = rtsp.request("SETUP", "streamid=audio/0/0", &transport, None)?;
    let audio_port = rtsp::server_port(&audio).unwrap_or(48000);
    let audio_ping = ping_payload(&audio);
    let session = audio
        .header("Session")
        .and_then(|s| s.split(';').next())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| Error::Protocol("SETUP response has no Session".into()))?
        .to_string();
    rtsp.set_session(session);
    on_audio_port(audio_port, audio_ping);

    // SETUP video
    let video = rtsp.request("SETUP", "streamid=video/0/0", &transport, None)?;
    let video_port = rtsp::server_port(&video).unwrap_or(47998);
    let video_ping = ping_payload(&video);

    // SETUP control
    let control_id = "streamid=control/13/0";
    let control = rtsp.request("SETUP", control_id, &transport, None)?;
    let control_port = rtsp::server_port(&control).unwrap_or(47999);
    let control_connect_data = control
        .header("X-SS-Connect-Data")
        .and_then(|v| {
            v.strip_prefix("0x")
                .map(|h| u32::from_str_radix(h, 16).ok())
                .unwrap_or_else(|| v.parse().ok())
        })
        .unwrap_or(0);

    // Encryption: always take control-v2; video/audio only if the host insists.
    let mut encryption = 0;
    if app_version.is_sunshine() {
        if enc_supported & SS_ENC_CONTROL_V2 != 0 {
            encryption |= SS_ENC_CONTROL_V2;
        }
        if enc_requested & SS_ENC_VIDEO != 0 {
            encryption |= SS_ENC_VIDEO;
        }
        if enc_requested & SS_ENC_AUDIO != 0 {
            encryption |= SS_ENC_AUDIO;
        }
    }
    let mut packet_size = if p.remote {
        1024
    } else {
        cfg.packet_size - cfg.packet_size % 16
    };
    if encryption & SS_ENC_VIDEO != 0 {
        packet_size -= ENC_VIDEO_HEADER_LEN;
    }

    let announce = build_sdp(
        p,
        &app_version,
        video_format,
        encryption,
        packet_size,
        hq_surround,
        audio_packet_ms,
        video_port,
        rfi,
    );
    rtsp.request(
        "ANNOUNCE",
        control_id,
        &[
            ("Content-type", "application/sdp"),
            ("Content-length", &announce.len().to_string()),
        ],
        Some(&announce),
    )?;

    rtsp.request("PLAY", "/", &[], None)?;

    Ok(Negotiated {
        video_format,
        audio_port,
        video_port,
        control_port,
        audio_ping,
        video_ping,
        control_connect_data,
        encryption,
        opus,
        packet_size,
        app_version,
        rfi,
        feature_flags: if app_version.is_sunshine() { feature_flags } else { 0 },
    })
}

fn ping_payload(resp: &rtsp::RtspResponse) -> Option<[u8; 16]> {
    let p = resp.header("X-SS-Ping-Payload")?;
    p.as_bytes().try_into().ok()
}

#[allow(clippy::too_many_arguments)]
fn build_sdp(
    p: &HandshakeParams,
    ver: &AppVersion,
    format: VideoFormats,
    encryption: u32,
    packet_size: u32,
    hq_surround: bool,
    audio_packet_ms: u32,
    video_port: u16,
    rfi: bool,
) -> String {
    let cfg = p.config;
    let mut a: Vec<(&str, String)> = Vec::new();
    if ver.is_sunshine() {
        a.push(("x-ml-general.featureFlags", ML_FF_SESSION_ID_V1.to_string()));
        a.push(("x-ss-general.encryptionEnabled", encryption.to_string()));
        let yuv444 = format.intersects(VideoFormats::MASK_YUV444);
        a.push((
            "x-ss-video[0].chromaSamplingType",
            (yuv444 as u8).to_string(),
        ));
        a.push(("x-ss-video[0].intraRefresh", "0".into()));
    }
    a.push(("x-nv-video[0].clientViewportWd", cfg.width.to_string()));
    a.push((
        "x-nv-video[0].clientViewportHt",
        (cfg.height & !1).to_string(),
    ));
    a.push(("x-nv-video[0].maxFPS", cfg.fps.to_string()));
    a.push(("x-nv-video[0].packetSize", packet_size.to_string()));
    a.push(("x-nv-video[0].rateControlMode", "4".into()));
    a.push(("x-nv-video[0].timeoutLengthMs", "7000".into()));
    a.push(("x-nv-video[0].framesWithInvalidRefThreshold", "0".into()));
    let mut bitrate = (cfg.bitrate_kbps as f64 * 0.80) as u32;
    if p.remote && bitrate > 500 {
        bitrate -= 500;
    }
    let bitrate = bitrate.min(100_000).to_string();
    a.push(("x-nv-video[0].initialBitrateKbps", bitrate.clone()));
    a.push(("x-nv-video[0].initialPeakBitrateKbps", bitrate.clone()));
    a.push(("x-nv-vqos[0].bw.minimumBitrateKbps", bitrate.clone()));
    a.push(("x-nv-vqos[0].bw.maximumBitrateKbps", bitrate));
    if ver.is_sunshine() {
        a.push((
            "x-ml-video.configuredBitrateKbps",
            cfg.bitrate_kbps.to_string(),
        ));
    }
    a.push(("x-nv-vqos[0].fec.enable", "1".into()));
    a.push(("x-nv-vqos[0].videoQualityScoreUpdateTime", "5000".into()));
    let (vq, aq) = if p.remote { ("0", "0") } else { ("5", "4") };
    a.push(("x-nv-vqos[0].qosTrafficType", vq.into()));
    a.push(("x-nv-aqos.qosTrafficType", aq.into()));
    // Gen 5+ options
    a.push(("x-nv-general.featureFlags", (0x07u32 | 0x80).to_string()));
    a.push(("x-nv-general.useReliableUdp", "13".into()));
    a.push(("x-nv-vqos[0].fec.minRequiredFecPackets", "2".into()));
    a.push(("x-nv-vqos[0].bllFec.enable", "0".into()));
    a.push(("x-nv-vqos[0].drc.enable", "0".into()));
    a.push(("x-nv-general.enableRecoveryMode", "0".into()));
    a.push(("x-nv-video[0].videoEncoderSlicesPerFrame", "1".into()));
    if format.intersects(
        VideoFormats::AV1_MAIN8
            | VideoFormats::AV1_MAIN10
            | VideoFormats::AV1_HIGH8_444
            | VideoFormats::AV1_HIGH10_444,
    ) {
        a.push(("x-nv-vqos[0].bitStreamFormat", "2".into()));
    } else if format.intersects(
        VideoFormats::H265
            | VideoFormats::H265_MAIN10
            | VideoFormats::H265_REXT8_444
            | VideoFormats::H265_REXT10_444,
    ) {
        a.push(("x-nv-clientSupportHevc", "1".into()));
        a.push(("x-nv-vqos[0].bitStreamFormat", "1".into()));
    } else {
        a.push(("x-nv-clientSupportHevc", "0".into()));
        a.push(("x-nv-vqos[0].bitStreamFormat", "0".into()));
    }
    a.push((
        "x-nv-video[0].dynamicRangeMode",
        (format.intersects(VideoFormats::MASK_10BIT) as u8).to_string(),
    ));
    // 0 = encoder may use multiple references (needed to recover via RFI); 1 = single ref.
    a.push((
        "x-nv-video[0].maxNumReferenceFrames",
        (if rfi { "0" } else { "1" }).into(),
    ));
    a.push((
        "x-nv-video[0].clientRefreshRateX100",
        (cfg.fps * 100).to_string(),
    ));
    let ch = cfg.audio.channel_count();
    a.push(("x-nv-audio.surround.numChannels", ch.to_string()));
    a.push((
        "x-nv-audio.surround.channelMask",
        cfg.audio.channel_mask().to_string(),
    ));
    a.push(("x-nv-audio.surround.enable", ((ch > 2) as u8).to_string()));
    a.push((
        "x-nv-audio.surround.AudioQuality",
        (hq_surround as u8).to_string(),
    ));
    a.push(("x-nv-aqos.packetDuration", audio_packet_ms.to_string()));
    // Rec. 601 full range: matches the NV12 full-range surfaces gpui renders.
    a.push((
        "x-nv-video[0].encoderCscMode",
        cfg.color_csc_mode().to_string(),
    ));

    let family = if p.host.is_ipv4() { "IPv4" } else { "IPv6" };
    let mut sdp = format!(
        "v=0\r\no=android 0 {} IN {family} {}\r\ns=NVIDIA Streaming Client\r\n",
        rtsp::RTSP_CLIENT_VERSION,
        p.host
    );
    for (k, v) in a {
        sdp.push_str(&format!("a={k}:{v} \r\n"));
    }
    sdp.push_str(&format!("t=0 0\r\nm=video {video_port}  \r\n"));
    sdp
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        let v = AppVersion::parse("7.1.431.-1");
        assert!(v.is_sunshine());
        assert!(v.at_least(7, 1, 431));
        assert!(!v.at_least(7, 1, 446));
    }
}
