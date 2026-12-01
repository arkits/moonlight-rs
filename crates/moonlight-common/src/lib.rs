//! Protocol building blocks shared by the Moonlight client and a future host.
//!
//! Everything in this crate is *sans-IO*: no sockets, no async runtime. The
//! client crate drives these types over HTTP; a future host implementation
//! will drive the server-side halves (e.g. [`pairing::ServerPairing`]) from
//! its own HTTP server.

pub mod crypto;
pub mod identity;
pub mod pairing;
pub mod stream_config;
pub mod xml;

pub use identity::Identity;

/// Default GameStream HTTP port (unauthenticated: serverinfo, pairing).
pub const DEFAULT_HTTP_PORT: u16 = 47989;
/// Default GameStream HTTPS port (mutual-TLS: applist, launch, ...).
pub const DEFAULT_HTTPS_PORT: u16 = 47984;
/// mDNS service type advertised by GameStream / Sunshine hosts.
pub const MDNS_SERVICE_TYPE: &str = "_nvstream._tcp.local.";
