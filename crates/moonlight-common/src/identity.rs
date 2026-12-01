//! Client/host identity: a self-signed RSA-2048 certificate.
//!
//! GameStream authenticates peers purely by pinned certificates exchanged
//! during pairing, so the certificate contents only need to be well-formed.
//! We mirror moonlight-qt: RSA-2048, SHA-256 signature, 20 year validity,
//! CN = "NVIDIA GameStream Client".

use rsa::pkcs1v15::{Signature, SigningKey, VerifyingKey};
use rsa::pkcs8::{DecodePrivateKey, DecodePublicKey, EncodePrivateKey, LineEnding};
use rsa::signature::{SignatureEncoding, Signer, Verifier};
use rsa::{RsaPrivateKey, RsaPublicKey};
use serde::{Deserialize, Serialize};
use sha2::Sha256;

#[derive(Debug, thiserror::Error)]
pub enum IdentityError {
    #[error("RSA error: {0}")]
    Rsa(#[from] rsa::Error),
    #[error("PKCS#8 error: {0}")]
    Pkcs8(String),
    #[error("certificate generation failed: {0}")]
    Rcgen(#[from] rcgen::Error),
    #[error("invalid certificate: {0}")]
    Certificate(String),
}

/// Persistable form of an identity.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredIdentity {
    pub unique_id: String,
    pub cert_pem: String,
    pub key_pem: String,
}

/// A loaded identity with parsed key material.
#[derive(Clone)]
pub struct Identity {
    /// 16 hex chars sent as `uniqueid` on every request.
    pub unique_id: String,
    cert_pem: String,
    key_pem: String,
    cert_der: Vec<u8>,
    cert_signature: Vec<u8>,
    signing_key: SigningKey<Sha256>,
}

impl std::fmt::Debug for Identity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Identity")
            .field("unique_id", &self.unique_id)
            .finish_non_exhaustive()
    }
}

impl Identity {
    /// Generate a fresh identity. RSA keygen is CPU heavy (~100ms optimized,
    /// seconds unoptimized) so call this off the UI thread.
    pub fn generate(common_name: &str) -> Result<Self, IdentityError> {
        let mut rng = rand::thread_rng();
        let private_key = RsaPrivateKey::new(&mut rng, 2048)?;
        let key_pem = private_key
            .to_pkcs8_pem(LineEnding::LF)
            .map_err(|e| IdentityError::Pkcs8(e.to_string()))?
            .to_string();

        let key_pair =
            rcgen::KeyPair::from_pkcs8_pem_and_sign_algo(&key_pem, &rcgen::PKCS_RSA_SHA256)?;
        let mut params = rcgen::CertificateParams::new(Vec::<String>::new())?;
        let mut dn = rcgen::DistinguishedName::new();
        dn.push(rcgen::DnType::CommonName, common_name);
        params.distinguished_name = dn;
        let year = current_year();
        params.not_before = rcgen::date_time_ymd(year - 1, 1, 1);
        params.not_after = rcgen::date_time_ymd(year + 20, 1, 1);
        let cert = params.self_signed(&key_pair)?;

        let unique_id = hex::encode_upper(crate::crypto::random_bytes::<8>());
        Self::from_stored(StoredIdentity {
            unique_id,
            cert_pem: cert.pem(),
            key_pem,
        })
    }

    pub fn from_stored(stored: StoredIdentity) -> Result<Self, IdentityError> {
        let private_key = RsaPrivateKey::from_pkcs8_pem(&stored.key_pem)
            .map_err(|e| IdentityError::Pkcs8(e.to_string()))?;
        let cert_der = pem_to_der(&stored.cert_pem)?;
        let cert_signature = cert_signature(&cert_der)?;
        Ok(Self {
            unique_id: stored.unique_id,
            cert_pem: stored.cert_pem,
            key_pem: stored.key_pem,
            cert_der,
            cert_signature,
            signing_key: SigningKey::<Sha256>::new(private_key),
        })
    }

    pub fn to_stored(&self) -> StoredIdentity {
        StoredIdentity {
            unique_id: self.unique_id.clone(),
            cert_pem: self.cert_pem.clone(),
            key_pem: self.key_pem.clone(),
        }
    }

    pub fn cert_pem(&self) -> &str {
        &self.cert_pem
    }
    pub fn key_pem(&self) -> &str {
        &self.key_pem
    }
    pub fn cert_der(&self) -> &[u8] {
        &self.cert_der
    }
    /// Raw signature bytes of our own certificate (used in the pairing hashes).
    pub fn cert_signature(&self) -> &[u8] {
        &self.cert_signature
    }

    /// RSASSA-PKCS1-v1_5 / SHA-256 signature.
    pub fn sign(&self, message: &[u8]) -> Vec<u8> {
        self.signing_key.sign(message).to_vec()
    }
}

/// A peer certificate received over the wire (e.g. the host's `plaincert`).
#[derive(Debug, Clone)]
pub struct PeerCert {
    pub pem: String,
    pub der: Vec<u8>,
    pub signature: Vec<u8>,
    verifying_key: VerifyingKey<Sha256>,
}

impl PeerCert {
    pub fn from_pem(pem: &str) -> Result<Self, IdentityError> {
        let der = pem_to_der(pem)?;
        let (_, cert) = x509_parser::parse_x509_certificate(&der)
            .map_err(|e| IdentityError::Certificate(e.to_string()))?;
        let spki = cert.public_key().raw;
        let public_key = RsaPublicKey::from_public_key_der(spki)
            .map_err(|e| IdentityError::Certificate(format!("not an RSA key: {e}")))?;
        Ok(Self {
            pem: pem.to_owned(),
            signature: cert.signature_value.data.to_vec(),
            der,
            verifying_key: VerifyingKey::<Sha256>::new(public_key),
        })
    }

    pub fn verify(&self, message: &[u8], signature: &[u8]) -> bool {
        Signature::try_from(signature)
            .map(|sig| self.verifying_key.verify(message, &sig).is_ok())
            .unwrap_or(false)
    }
}

/// Decode the first certificate in a PEM string.
pub fn pem_to_der(pem: &str) -> Result<Vec<u8>, IdentityError> {
    let (_, parsed) = x509_parser::pem::parse_x509_pem(pem.as_bytes())
        .map_err(|e| IdentityError::Certificate(e.to_string()))?;
    Ok(parsed.contents)
}

fn cert_signature(der: &[u8]) -> Result<Vec<u8>, IdentityError> {
    let (_, cert) = x509_parser::parse_x509_certificate(der)
        .map_err(|e| IdentityError::Certificate(e.to_string()))?;
    Ok(cert.signature_value.data.to_vec())
}

fn current_year() -> i32 {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    1970 + (secs / 31_556_952) as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generate_roundtrip_and_sign() {
        let id = Identity::generate("NVIDIA GameStream Client").unwrap();
        assert_eq!(id.unique_id.len(), 16);
        assert_eq!(id.cert_signature().len(), 256);

        let reloaded = Identity::from_stored(id.to_stored()).unwrap();
        let peer = PeerCert::from_pem(reloaded.cert_pem()).unwrap();
        let sig = reloaded.sign(b"hello");
        assert!(peer.verify(b"hello", &sig));
        assert!(!peer.verify(b"hellp", &sig));
        assert_eq!(peer.signature, id.cert_signature());
    }
}
