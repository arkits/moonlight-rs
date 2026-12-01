use moonlight_common::{identity::IdentityError, pairing::PairingError, xml::XmlError};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("network error: {0}")]
    Http(#[from] reqwest::Error),
    #[error(transparent)]
    Xml(#[from] XmlError),
    #[error(transparent)]
    Pairing(#[from] PairingError),
    #[error(transparent)]
    Identity(#[from] IdentityError),
    #[error("TLS setup failed: {0}")]
    Tls(String),
    #[error(
        "the host already has a pairing request from this device waiting for a PIN. \
         Enter its PIN in Sunshine, or wait up to 5 minutes for it to expire, then try again"
    )]
    PairingInProgress,
    #[error("host rejected pairing at stage {0}")]
    PairingRejected(u8),
    #[error("this host is not paired")]
    NotPaired,
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("storage error: {0}")]
    Json(#[from] serde_json::Error),
}

impl Error {
    /// HTTP 401 / GameStream "not authorized" — typically means we're unpaired.
    pub fn is_unauthorized(&self) -> bool {
        match self {
            Error::Xml(XmlError::Status { code, .. }) => *code == 401,
            Error::Http(e) => e.status().is_some_and(|s| s.as_u16() == 401),
            _ => false,
        }
    }
}

pub type Result<T, E = Error> = std::result::Result<T, E>;
