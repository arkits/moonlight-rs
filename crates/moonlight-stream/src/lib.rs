//! Pure-Rust Moonlight streaming engine (the counterpart of moonlight-common-c).
//!
//! ```text
//!  /launch ──► RTSP handshake ──► control (ENet, AES-GCM) ◄── input
//!                    │                  ▲ IDR requests
//!                    ├──► video  UDP ─► FEC queue ─► depacketizer ─► decoder thread ─► frames
//!                    └──► audio  UDP ─► Opus ─► jitter buffer ─► cpal
//! ```
//!
//! Start with [`Session::start`]. Video decoding is pluggable via
//! [`VideoDecoder`]; [`decoder::videotoolbox`] is the macOS hardware path.

pub mod audio;
pub mod audio_fec;
pub mod control;
pub mod crypto;
pub mod decoder;
pub mod fec;
pub mod handshake;
pub mod input;
pub mod rtsp;
pub mod session;
pub mod udp;
pub mod video;

pub use input::InputSender;
pub use moonlight_common::stream_config::{AudioConfig, StreamConfig, VideoFormats};
pub use session::{AdaptiveTriggers, Session, SessionEvent, SessionParams, TerminationReason};
pub use video::{AccessUnit, VideoDecoder, VideoStats};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("protocol error: {0}")]
    Protocol(String),
    #[error("timed out waiting for {0}")]
    Timeout(&'static str),
    #[error("unsupported: {0}")]
    Unsupported(String),
    #[error("decoder error: {0}")]
    Decoder(String),
    #[error("audio error: {0}")]
    Audio(String),
}

pub type Result<T, E = Error> = std::result::Result<T, E>;
