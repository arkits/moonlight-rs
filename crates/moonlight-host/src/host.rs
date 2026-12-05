//! Shared host runtime state.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};

use moonlight_common::Identity;
use moonlight_common::identity::PeerCert;
use moonlight_common::pairing::ServerPairing;

use crate::state::{HostState, PairedClient};

/// Options from the command line.
#[derive(Debug, Clone)]
pub struct Options {
    pub name: String,
    /// `test` (synthetic pattern) or `screen`.
    pub capture: String,
    /// Capture device/display override (AVFoundation name, X11 display, `desktop`).
    pub display: Option<String>,
    /// `default`, `silence`, `tone`, or a substring of an audio device name.
    pub audio: String,
    /// Fixed pairing PIN (automation); otherwise prompt on stdin / `GET /pin?pin=`.
    pub pin: Option<String>,
    /// When to ask clients to encrypt the video stream.
    pub encrypt_video: VideoEncryption,
}

/// Video encryption policy (`SS_ENC_VIDEO`). Control and audio are always
/// encrypted when the client supports it; video costs an AES-GCM pass per packet,
/// so by default it is only asked for when the client is outside the local network.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VideoEncryption {
    Never,
    /// Only for clients that are not on a private, link-local or loopback address.
    #[default]
    Remote,
    Always,
}

impl VideoEncryption {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "never" | "off" => Some(Self::Never),
            "remote" | "wan" => Some(Self::Remote),
            "always" | "on" => Some(Self::Always),
            _ => None,
        }
    }

    /// Whether a client connecting from `peer` should be asked to encrypt video.
    pub fn wanted_for(self, peer: std::net::IpAddr) -> bool {
        match self {
            Self::Never => false,
            Self::Always => true,
            Self::Remote => !is_local(peer),
        }
    }
}

/// Loopback, RFC 1918 / link-local IPv4, and loopback / ULA / link-local IPv6.
/// Not CGNAT (100.64.0.0/10): that space is shared across an ISP's customers.
pub fn is_local(ip: std::net::IpAddr) -> bool {
    use std::net::IpAddr;
    match ip {
        IpAddr::V4(v4) => {
            v4.is_loopback() || v4.is_private() || v4.is_link_local()
        }
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => is_local(IpAddr::V4(v4)),
            None => {
                let s = v6.segments()[0];
                v6.is_loopback() || (s & 0xfe00) == 0xfc00 || (s & 0xffc0) == 0xfe80
            }
        },
    }
}

/// What the client asked for at `/launch`.
#[derive(Debug, Clone)]
pub struct LaunchSession {
    pub app_id: u32,
    pub rikey: [u8; 16],
    pub rikeyid: i32,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub surround_info: u32,
    pub encrypted_rtsp: bool,
    /// 16 ASCII chars the client echoes in UDP pings (`X-SS-Ping-Payload`).
    pub ping_payload: [u8; 16],
    pub connect_data: u32,
    pub client_unique_id: String,
    /// Video AES-GCM nonce counter for `rikey`. Every stream of this launch (a client
    /// may PLAY more than once) draws from it, so no nonce is ever used twice.
    pub video_nonce: Arc<AtomicU64>,
}

pub struct Host {
    pub identity: &'static Identity,
    pub state: Mutex<HostState>,
    pub state_path: PathBuf,
    pub options: Options,
    /// Displays found at startup; each beyond the main one is offered as an extra Desktop app.
    pub displays: Vec<crate::displays::Display>,
    /// Codecs we can encode (`ServerCodecModeSupport` bits).
    pub codec_support: u32,
    /// The encoder can recover from loss without keyframes (reference frame invalidation).
    pub rfi: bool,
    /// In-flight pairing handshakes, by client uniqueid.
    pub pairing: Mutex<HashMap<String, ServerPairing<'static>>>,
    /// PINs entered by the operator (stdin / `/pin`).
    pub pin_tx: tokio::sync::watch::Sender<Option<String>>,
    pub launch: Mutex<Option<LaunchSession>>,
    /// Device name of a client waiting for its pairing PIN (for UIs).
    pub pairing_request: Mutex<Option<String>>,
    /// Parameters from the client's RTSP ANNOUNCE, used by PLAY.
    pub announced: Mutex<Option<crate::stream::StreamParams>>,
    /// The running stream, if any.
    pub stream: Mutex<Option<crate::stream::StreamHandle>>,
    /// Process started for the launched app (killed when the session ends).
    pub app_process: Mutex<Option<std::process::Child>>,
}

impl Host {
    pub fn new(state: HostState, state_path: PathBuf, options: Options, codec_support: u32, rfi: bool) -> anyhow::Result<Arc<Self>> {
        let identity: &'static Identity = Box::leak(Box::new(Identity::from_stored(state.identity.clone())?));
        let (pin_tx, _) = tokio::sync::watch::channel(None);
        Ok(Arc::new(Self {
            identity,
            state: Mutex::new(state),
            state_path,
            options,
            codec_support,
            rfi,
            displays: crate::displays::list(),
            pairing: Mutex::new(HashMap::new()),
            pin_tx,
            launch: Mutex::new(None),
            pairing_request: Mutex::new(None),
            announced: Mutex::new(None),
            stream: Mutex::new(None),
            app_process: Mutex::new(None),
        }))
    }

    /// Access code the browser client must present.
    pub fn web_code(&self) -> String {
        self.state.lock().unwrap().web_code.clone()
    }

    pub fn uuid(&self) -> String {
        self.state.lock().unwrap().uuid.clone()
    }

    /// Is this TLS client certificate (DER) one we paired with?
    pub fn is_paired(&self, cert_der: &[u8]) -> bool {
        self.state.lock().unwrap().clients.iter().any(|c| PeerCert::from_pem(&c.cert_pem).is_ok_and(|p| p.der == cert_der))
    }

    pub fn add_client(&self, client: PairedClient) {
        let mut s = self.state.lock().unwrap();
        s.clients.retain(|c| c.cert_pem != client.cert_pem);
        s.clients.push(client);
        if let Err(e) = s.save(&self.state_path) {
            tracing::error!("saving host state: {e}");
        }
    }

    /// Add an app (a command to run, or the desktop when `command` is empty).
    pub fn add_app(&self, title: &str, command: Option<String>) {
        let mut s = self.state.lock().unwrap();
        let id = s.apps.iter().map(|a| a.id).max().unwrap_or(0).max(1000) + 1;
        s.apps.push(crate::state::AppEntry { id, title: title.to_string(), command, display: None });
        let _ = s.save(&self.state_path);
    }

    pub fn remove_app(&self, id: u32) {
        let mut s = self.state.lock().unwrap();
        s.apps.retain(|a| a.id != id);
        let _ = s.save(&self.state_path);
    }

    /// The running stream's live statistics.
    pub fn live(&self) -> Option<crate::stream::LiveStats> {
        self.stream.lock().unwrap().as_ref().filter(|s| !s.shared.stopping()).map(|s| s.shared.live.lock().unwrap().clone())
    }

    pub fn remove_client(&self, unique_id: &str) {
        let mut s = self.state.lock().unwrap();
        s.clients.retain(|c| c.unique_id != unique_id);
        let _ = s.save(&self.state_path);
    }

    /// Configured apps plus one "Desktop N" per extra display.
    pub fn apps(&self) -> Vec<crate::state::AppEntry> {
        let mut apps = self.state.lock().unwrap().apps.clone();
        let base = crate::state::default_apps()[0].id;
        for (i, d) in self.displays.iter().enumerate().filter(|(_, d)| !d.main) {
            apps.push(crate::state::AppEntry {
                id: base + 1 + i as u32,
                title: format!("Desktop {} ({}×{})", i + 1, d.width, d.height),
                command: None,
                display: Some(d.id.clone()),
            });
        }
        apps
    }

    /// App id currently streaming (0 = none).
    pub fn current_app(&self) -> u32 {
        self.launch.lock().unwrap().as_ref().map(|l| l.app_id).unwrap_or(0)
    }

    /// Stop the stream (if any), quit the app and forget the launch.
    pub fn end_session(&self) {
        self.stop_stream();
        self.launch.lock().unwrap().take();
        self.announced.lock().unwrap().take();
        if let Some(mut child) = self.app_process.lock().unwrap().take() {
            tracing::info!(pid = child.id(), "stopping app");
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    /// Stop the stream threads (the app keeps running; the client may resume).
    pub fn stop_stream(&self) {
        let stream = self.stream.lock().unwrap().take();
        if let Some(stream) = stream {
            stream.stop();
        }
    }

    /// Start the app's command, if it has one.
    pub fn start_app(&self, app_id: u32) -> anyhow::Result<()> {
        let command = self.apps().into_iter().find(|a| a.id == app_id).and_then(|a| a.command);
        let Some(command) = command else { return Ok(()) };
        #[cfg(windows)]
        let child = std::process::Command::new("cmd").args(["/C", &command]).spawn()?;
        #[cfg(not(windows))]
        let child = std::process::Command::new("sh").args(["-c", &command]).spawn()?;
        tracing::info!(pid = child.id(), %command, "started app");
        *self.app_process.lock().unwrap() = Some(child);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn video_encryption_policy() {
        let ip = |s: &str| s.parse::<std::net::IpAddr>().unwrap();
        for local in ["127.0.0.1", "10.1.2.3", "172.20.0.1", "192.168.1.9", "169.254.3.4", "::1", "fd00::1", "fe80::1", "::ffff:192.168.0.2"] {
            assert!(is_local(ip(local)), "{local}");
            assert!(!VideoEncryption::Remote.wanted_for(ip(local)), "{local}");
        }
        for remote in ["8.8.8.8", "100.100.1.1", "100.128.0.1", "2001:db8::1", "::ffff:1.1.1.1"] {
            assert!(!is_local(ip(remote)), "{remote}");
            assert!(VideoEncryption::Remote.wanted_for(ip(remote)), "{remote}");
        }
        assert!(VideoEncryption::Always.wanted_for(ip("127.0.0.1")));
        assert!(!VideoEncryption::Never.wanted_for(ip("8.8.8.8")));
    }
}
