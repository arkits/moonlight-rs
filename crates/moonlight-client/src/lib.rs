//! Moonlight client backend.
//!
//! - [`NvHttp`]: the GameStream HTTP(S) API — serverinfo, pairing, app list,
//!   box art, launch/resume/quit.
//! - [`discovery`]: mDNS browsing for `_nvstream._tcp` hosts.
//! - [`store`]: persisted identity, paired hosts and settings.
//!
//! All network calls are async (tokio). UIs should own a [`tokio::runtime::Runtime`]
//! and hop results back to their own executor.

pub mod boxart;
pub mod discovery;
pub mod error;
pub mod http;
pub mod store;
mod tls;
pub mod wol;

pub use error::Error;
pub use http::{HostAddress, LaunchVerb, NvHttp};
pub use moonlight_common as common;
