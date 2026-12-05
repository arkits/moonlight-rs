//! Persistent state: our identity, known hosts, and user settings.
//!
//! Stored as JSON in the platform config dir
//! (`~/Library/Application Support/com.moonlight-rs.Moonlight` on macOS).

use std::path::{Path, PathBuf};

use moonlight_common::identity::StoredIdentity;
use moonlight_common::stream_config::{AudioConfig, VideoFormats};
use serde::{Deserialize, Serialize};

use crate::error::Result;
use crate::http::HostAddress;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedHost {
    pub uuid: String,
    pub name: String,
    pub mac: Option<String>,
    /// Last address that answered, plus manually entered ones.
    pub addresses: Vec<HostAddress>,
    pub manual_address: Option<HostAddress>,
    pub https_port: Option<u16>,
    /// Pinned server certificate (PEM), set once paired.
    pub server_cert_pem: Option<String>,
    #[serde(default)]
    pub is_nvidia_software: bool,
    /// "Auto" bitrate multiplier learned from past sessions with this host
    /// (lowered after lossy streams, raised back after clean ones).
    #[serde(default = "one")]
    pub bitrate_scale: f32,
}

fn one() -> f32 {
    1.0
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    /// `None` = automatic, from resolution and frame rate.
    pub bitrate_kbps: Option<u32>,
    pub audio: AudioConfig,
    pub video_formats: VideoFormats,
    pub hdr: bool,
    pub local_audio: bool,
    pub optimize_game_settings: bool,
    pub fullscreen: bool,
    pub vsync: bool,
    /// Relative mouse (pointer captured, for games) instead of absolute (desktop).
    pub relative_mouse: bool,
    pub show_stats: bool,
    pub mute_audio: bool,
    /// Queue one extra frame to absorb network jitter (smoother, ≤1 refresh more latency).
    pub frame_pacing: bool,
    /// Write per-second stream statistics to a CSV file.
    pub log_stats: bool,
    /// macOS: pause AWDL (AirDrop/Continuity Wi-Fi) while streaming. Needs an admin prompt.
    pub pause_awdl: bool,
    /// Client app icon (Dock / window icon), by id: see `moonlight-app`'s `icon::ICONS`.
    pub app_icon: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            width: 1920,
            height: 1080,
            fps: 60,
            bitrate_kbps: None,
            audio: AudioConfig::Stereo,
            video_formats: VideoFormats::H264 | VideoFormats::H265 | VideoFormats::AV1_MAIN8,
            hdr: false,
            local_audio: false,
            optimize_game_settings: true,
            fullscreen: false,
            vsync: true,
            relative_mouse: false,
            show_stats: false,
            mute_audio: false,
            frame_pacing: true,
            log_stats: false,
            pause_awdl: false,
            app_icon: "tide".into(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct State {
    pub identity: Option<StoredIdentity>,
    #[serde(default)]
    pub hosts: Vec<SavedHost>,
    #[serde(default)]
    pub settings: Settings,
}

pub struct Store {
    path: PathBuf,
}

impl Store {
    pub fn default_location() -> Self {
        // `MOONLIGHT_STATE=/path/state.json`: use another state file (tests, screenshots).
        if let Some(p) = std::env::var_os("MOONLIGHT_STATE") {
            return Self { path: PathBuf::from(p) };
        }
        let dir = directories::ProjectDirs::from("com", "moonlight-rs", "Moonlight")
            .map(|d| d.config_dir().to_path_buf())
            .unwrap_or_else(|| PathBuf::from("."));
        Self {
            path: dir.join("state.json"),
        }
    }

    /// Where per-stream statistics logs go (`…/stats/stream-<unix time>.csv`).
    pub fn stats_dir() -> PathBuf {
        directories::ProjectDirs::from("com", "moonlight-rs", "Moonlight")
            .map(|d| d.data_dir().join("stats"))
            .unwrap_or_else(|| PathBuf::from("stats"))
    }

    pub fn at(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn load(&self) -> Result<State> {
        match std::fs::read(&self.path) {
            Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(State::default()),
            Err(e) => Err(e.into()),
        }
    }

    /// Atomic write (temp file + rename). The file holds our private key, so
    /// it is created owner-only on Unix.
    pub fn save(&self, state: &State) -> Result<()> {
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = self.path.with_extension("json.tmp");
        let bytes = serde_json::to_vec_pretty(state)?;
        {
            use std::io::Write;
            let mut opts = std::fs::OpenOptions::new();
            opts.write(true).create(true).truncate(true);
            #[cfg(unix)]
            std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
            let mut f = opts.open(&tmp)?;
            f.write_all(&bytes)?;
            f.sync_all()?;
        }
        std::fs::rename(tmp, &self.path)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let dir = std::env::temp_dir().join(format!("moonlight-store-{}", uuid::Uuid::new_v4()));
        let store = Store::at(dir.join("state.json"));
        assert!(store.load().unwrap().hosts.is_empty());
        let mut state = State::default();
        state.hosts.push(SavedHost {
            uuid: "abc".into(),
            name: "pc".into(),
            mac: None,
            addresses: vec![HostAddress::new("10.0.0.2", 47989)],
            manual_address: None,
            https_port: Some(47984),
            server_cert_pem: None,
            is_nvidia_software: false,
            bitrate_scale: 1.0,
        });
        store.save(&state).unwrap();
        assert_eq!(store.load().unwrap().hosts[0].uuid, "abc");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
