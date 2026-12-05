//! Persistent host state: identity, paired clients, apps.

use std::path::PathBuf;

use moonlight_common::identity::StoredIdentity;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairedClient {
    pub name: String,
    pub unique_id: String,
    pub cert_pem: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppEntry {
    pub id: u32,
    pub title: String,
    /// Command to run on launch (killed on quit). `None` = just stream the desktop.
    #[serde(default)]
    pub command: Option<String>,
    /// Display to capture (macOS display ID / Windows output index); `None` = main display.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostState {
    pub identity: StoredIdentity,
    /// Stable host id reported as `uniqueid`.
    pub uuid: String,
    #[serde(default)]
    pub clients: Vec<PairedClient>,
    #[serde(default = "default_apps")]
    pub apps: Vec<AppEntry>,
    /// Access code for the browser client (generated on first start).
    #[serde(default)]
    pub web_code: String,
}

pub fn default_apps() -> Vec<AppEntry> {
    vec![AppEntry { id: 881448767, title: "Desktop".into(), command: None, display: None }]
}

/// `$MOONLIGHT_HOST_STATE`, else the platform config dir.
pub fn state_path() -> PathBuf {
    if let Some(p) = std::env::var_os("MOONLIGHT_HOST_STATE") {
        return PathBuf::from(p);
    }
    directories::ProjectDirs::from("com", "moonlight-rs", "MoonlightHost")
        .map(|d| d.config_dir().join("host.json"))
        .unwrap_or_else(|| PathBuf::from("host.json"))
}

impl HostState {
    pub fn load_or_create(path: &std::path::Path) -> anyhow::Result<Self> {
        if let Ok(bytes) = std::fs::read(path) {
            let mut state: Self = serde_json::from_slice(&bytes)?;
            if state.web_code.is_empty() {
                state.web_code = web_code();
                state.save(path)?;
            }
            return Ok(state);
        }
        tracing::info!("generating host identity");
        let identity = moonlight_common::Identity::generate("NVIDIA GameStream Server")?;
        let state = Self {
            identity: identity.to_stored(),
            uuid: uuid_like(),
            clients: Vec::new(),
            apps: default_apps(),
            web_code: web_code(),
        };
        state.save(path)?;
        Ok(state)
    }

    pub fn save(&self, path: &std::path::Path) -> anyhow::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("json.tmp");
        {
            use std::io::Write;
            let mut opts = std::fs::OpenOptions::new();
            opts.write(true).create(true).truncate(true);
            #[cfg(unix)]
            std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
            opts.open(&tmp)?.write_all(&serde_json::to_vec_pretty(self)?)?;
        }
        std::fs::rename(tmp, path)?;
        Ok(())
    }
}

/// Eight characters from an alphabet without look-alikes (0/O, 1/I/L).
pub fn web_code() -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHJKMNPQRSTUVWXYZ23456789";
    (0..8).map(|_| ALPHABET[rand::random::<u32>() as usize % ALPHABET.len()] as char).collect()
}

fn uuid_like() -> String {
    let b: [u8; 16] = rand::random();
    let h = hex::encode_upper(b);
    format!("{}-{}-{}-{}-{}", &h[0..8], &h[8..12], &h[12..16], &h[16..20], &h[20..32])
}
