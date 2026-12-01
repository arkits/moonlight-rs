//! mDNS discovery of GameStream hosts (`_nvstream._tcp.local.`).

use std::net::IpAddr;

use mdns_sd::{ServiceDaemon, ServiceEvent};
use moonlight_common::MDNS_SERVICE_TYPE;

use crate::http::HostAddress;

#[derive(Debug, Clone)]
pub struct DiscoveredHost {
    /// mDNS instance name (usually the host's computer name).
    pub name: String,
    pub address: HostAddress,
}

/// Browses for hosts until dropped.
pub struct Discovery {
    daemon: ServiceDaemon,
    receiver: mdns_sd::Receiver<ServiceEvent>,
}

impl Discovery {
    pub fn start() -> Result<Self, mdns_sd::Error> {
        let daemon = ServiceDaemon::new()?;
        let receiver = daemon.browse(MDNS_SERVICE_TYPE)?;
        Ok(Self { daemon, receiver })
    }

    /// Wait for the next resolved host. Returns `None` once the daemon stops.
    pub async fn next(&self) -> Option<DiscoveredHost> {
        loop {
            match self.receiver.recv_async().await.ok()? {
                ServiceEvent::ServiceResolved(info) => {
                    // Prefer IPv4: GameStream hosts rarely listen on v6 link-local.
                    let mut addrs: Vec<IpAddr> = info
                        .get_addresses()
                        .iter()
                        .map(|a| a.to_ip_addr())
                        .collect();
                    addrs.sort_by_key(|a| (!a.is_ipv4(), a.is_loopback()));
                    let Some(ip) = addrs.first() else { continue };
                    let name = info
                        .get_fullname()
                        .strip_suffix(&format!(".{MDNS_SERVICE_TYPE}"))
                        .unwrap_or(info.get_hostname())
                        .to_owned();
                    return Some(DiscoveredHost {
                        name,
                        address: HostAddress::new(ip.to_string(), info.get_port()),
                    });
                }
                _ => continue,
            }
        }
    }
}

impl Drop for Discovery {
    fn drop(&mut self) {
        let _ = self.daemon.shutdown();
    }
}
