//! A streaming session: handshake, then control/video/audio/input running on
//! their own threads until [`Session::stop`] or the host ends it.

use std::net::IpAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crossbeam_channel::Receiver;
use moonlight_common::stream_config::{StreamConfig, VideoFormats};

use crate::control::{self, ControlHandle};
use crate::handshake::{self, HandshakeParams, Negotiated};
use crate::input::InputSender;
use crate::video::{self, VideoDecoder, VideoStats};
use crate::{Result, audio};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminationReason {
    /// The app on the host exited normally.
    Graceful,
    /// Host ended the session before any video arrived (often: app failed to start).
    EarlyTermination,
    ProtectedContent,
    FrameConversion,
    /// No UDP video packets arrived — usually a firewall/NAT problem.
    NoVideoTraffic,
    /// Packets arrived but never a complete frame — usually an MTU problem.
    NoVideoFrame,
    ConnectionLost,
    HostError(u32),
}

impl std::fmt::Display for TerminationReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Graceful => write!(f, "The app was closed on the host"),
            Self::EarlyTermination => write!(
                f,
                "The host ended the stream before it started (the app may have failed to launch)"
            ),
            Self::ProtectedContent => write!(
                f,
                "The host is showing protected content that can't be streamed"
            ),
            Self::FrameConversion => write!(f, "The host's encoder failed to convert a frame"),
            Self::NoVideoTraffic => write!(
                f,
                "No video received. Check that UDP ports 47998-48010 are open on the host"
            ),
            Self::NoVideoFrame => write!(
                f,
                "Video packets arrived but no complete frame. Try lowering the packet size / resolution"
            ),
            Self::ConnectionLost => write!(f, "Connection to the host was lost"),
            Self::HostError(c) => write!(f, "The host ended the session (error 0x{c:08x})"),
        }
    }
}

#[derive(Debug, Clone)]
pub enum SessionEvent {
    Terminated(TerminationReason),
    Rumble {
        controller: u16,
        low_freq: u16,
        high_freq: u16,
    },
    RumbleTriggers {
        controller: u16,
        left: u16,
        right: u16,
    },
    HdrMode(bool),
}

pub struct SessionParams {
    pub host: IpAddr,
    /// `sessionUrl0` from `/launch` / `/resume`.
    pub session_url: String,
    pub app_version: String,
    pub server_codec_support: u32,
    pub config: StreamConfig,
    pub mute_audio: bool,
}

pub struct Session {
    pub input: InputSender,
    pub events: Receiver<SessionEvent>,
    pub stats: Arc<VideoStats>,
    pub negotiated: Negotiated,
    control: ControlHandle,
    stop: Arc<AtomicBool>,
    threads: Vec<std::thread::JoinHandle<()>>,
}

/// Is `ip` on a local network (LAN, link-local)? Remote
/// streams use smaller packets to fit typical Internet MTUs.
pub fn is_local_address(ip: IpAddr) -> bool {
    // VPN overlays (Tailscale/CGNAT 100.64.0.0/10) are *not* local: their MTU is
    // ~1280, so they need the smaller "remote" packet size (as moonlight-common-c).
    match ip {
        IpAddr::V4(v4) => v4.is_private() || v4.is_loopback() || v4.is_link_local(),
        IpAddr::V6(v6) => {
            v6.is_loopback()
                || (v6.segments()[0] & 0xfe00) == 0xfc00
                || (v6.segments()[0] & 0xffc0) == 0xfe80
        }
    }
}

impl Session {
    /// Connect and start streaming. Blocking (several network round-trips);
    /// call from a background thread.
    pub fn start(p: SessionParams, decoder: Box<dyn VideoDecoder>) -> Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let (events_tx, events) = crossbeam_channel::unbounded();
        let key = p.config.remote_input_aes_key;
        let remote = !is_local_address(p.host);
        let mut threads = Vec::new();

        let mut audio_socket = None;
        let hs = HandshakeParams {
            host: p.host,
            session_url: &p.session_url,
            app_version: &p.app_version,
            server_codec_support: p.server_codec_support,
            config: &p.config,
            remote,
            rfi_formats: [
                VideoFormats::H264,
                VideoFormats::H265,
                VideoFormats::H265_MAIN10,
                VideoFormats::AV1_MAIN8,
                VideoFormats::AV1_MAIN10,
            ]
            .into_iter()
            .filter(|f| decoder.supports_rfi(*f))
            .fold(VideoFormats::empty(), |a, f| a | f),
        };
        let neg = handshake::perform(&hs, |port, ping| {
            match audio::bind_and_ping(p.host, port, ping, stop.clone()) {
                Ok((sock, pinger)) => {
                    audio_socket = Some(sock);
                    threads.push(pinger);
                }
                Err(e) => tracing::warn!("audio socket: {e}"),
            }
        })
        .inspect_err(|_| stop.store(true, Ordering::Relaxed))?;
        tracing::info!(?neg, "RTSP handshake complete");

        let saw_video = Arc::new(AtomicBool::new(false));
        let result = (|| {
            let stats = Arc::new(VideoStats::default());
            let (control, control_thread) = control::start(
                p.host,
                &neg,
                key,
                events_tx.clone(),
                saw_video.clone(),
                stats.clone(),
            )?;
            threads.push(control_thread);
            let video = video::start(
                p.host,
                &neg,
                key,
                decoder,
                p.config.width,
                p.config.height & !1,
                p.config.fps,
                control.clone(),
                events_tx.clone(),
                stop.clone(),
                stats.clone(),
                saw_video.clone(),
            )?;
            threads.extend(video.threads);
            if let Some(sock) = audio_socket.take() {
                match audio::start(
                    sock,
                    &neg,
                    key,
                    p.config.remote_input_aes_iv,
                    stop.clone(),
                    p.mute_audio,
                    stats.clone(),
                ) {
                    Ok(a) => threads.extend(a.threads),
                    Err(e) => tracing::warn!("audio disabled: {e}"),
                }
            }
            Ok::<_, crate::Error>((control, stats))
        })();
        match result {
            Ok((control, stats)) => Ok(Self {
                input: InputSender::new(control.clone()),
                events,
                stats,
                negotiated: neg,
                control,
                stop,
                threads,
            }),
            Err(e) => {
                stop.store(true, Ordering::Relaxed);
                for t in threads {
                    let _ = t.join();
                }
                Err(e)
            }
        }
    }

    pub fn request_idr(&self) {
        self.control.request_idr();
    }

    /// Tear down all streams. Does not quit the app on the host.
    pub fn stop(self) {
        self.stop.store(true, Ordering::Relaxed);
        self.control.stop();
        for t in self.threads {
            let _ = t.join();
        }
    }
}
