//! UI-side view of hosts.

use std::collections::HashMap;
use std::sync::Arc;

use moonlight_client::common::Identity;
use moonlight_client::common::identity::PeerCert;
use moonlight_client::common::xml::{App, ServerInfo};
use moonlight_client::store::SavedHost;
use moonlight_client::{HostAddress, NvHttp};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostStatus {
    Unknown,
    Online,
    Offline,
}

pub struct HostEntry {
    pub saved: SavedHost,
    pub status: HostStatus,
    pub info: Option<ServerInfo>,
    pub apps: Vec<App>,
    pub apps_loading: bool,
    /// Why the last app-list request failed (shown on the library page).
    pub apps_error: Option<String>,
    pub box_art: HashMap<u32, Arc<gpui::Image>>,
    pub poll_in_flight: bool,
}

impl HostEntry {
    pub fn new(saved: SavedHost) -> Self {
        Self {
            saved,
            status: HostStatus::Unknown,
            info: None,
            apps: Vec::new(),
            apps_loading: false,
            apps_error: None,
            box_art: HashMap::new(),
            poll_in_flight: false,
        }
    }

    pub fn uuid(&self) -> &str {
        &self.saved.uuid
    }

    /// Paired from our point of view: we hold a pinned cert and the host
    /// (when reachable) agrees.
    pub fn is_paired(&self) -> bool {
        self.saved.server_cert_pem.is_some() && self.info.as_ref().is_none_or(|i| i.paired)
    }

    pub fn running_app(&self) -> Option<u32> {
        self.info
            .as_ref()
            .map(|i| i.current_game)
            .filter(|&g| g != 0)
    }

    /// Candidate addresses, most recently working first.
    pub fn addresses(&self) -> Vec<HostAddress> {
        let mut out = self.saved.addresses.clone();
        if let Some(m) = &self.saved.manual_address
            && !out.contains(m)
        {
            out.push(m.clone());
        }
        out
    }

    pub fn http(&self, identity: &Arc<Identity>) -> Option<NvHttp> {
        let address = self.addresses().into_iter().next()?;
        let cert = self
            .saved
            .server_cert_pem
            .as_deref()
            .and_then(|pem| PeerCert::from_pem(pem).ok());
        let mut http = NvHttp::new(address, identity.clone(), cert).ok()?;
        if let Some(port) = self.saved.https_port {
            http = http.with_https_port(port);
        }
        http.set_nvidia_software(self.saved.is_nvidia_software);
        Some(http)
    }
}
