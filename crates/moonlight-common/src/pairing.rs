//! Sans-IO GameStream pairing handshake (both sides).
//!
//! The wire protocol (all over plain HTTP `/pair`, query params hex-encoded):
//!
//! | # | client sends                         | server replies                     |
//! |---|--------------------------------------|------------------------------------|
//! | 1 | `phrase=getservercert&salt&clientcert` | `plaincert` (server cert PEM)    |
//! | 2 | `clientchallenge = E(rand16)`        | `challengeresponse = E(H(c‖sigS‖sS) ‖ sc)` |
//! | 3 | `serverchallengeresp = E(H(sc‖sigC‖cS))` | `pairingsecret = sS ‖ sign_S(sS)` |
//! | 4 | `clientpairingsecret = cS ‖ sign_C(cS)` | `paired=1`                       |
//! | 5 | (HTTPS) `phrase=pairchallenge`       | `paired=1`                         |
//!
//! `E` is AES-128-ECB keyed with `H(salt ‖ pin)[..16]`, `sig*` are the raw
//! signatures of each side's certificate and `H` is SHA-256 (Gen 7+) or SHA-1.
//! A wrong PIN is detected by the client at step 3, by the server at step 4.

use crate::crypto::{
    PairingHash, aes_ecb_decrypt, aes_ecb_encrypt, pad_to_block, pairing_aes_key, random_bytes,
};
use crate::identity::{Identity, IdentityError, PeerCert};

#[derive(Debug, thiserror::Error)]
pub enum PairingError {
    #[error("the PIN was incorrect")]
    WrongPin,
    #[error("server signature verification failed (possible MITM)")]
    BadSignature,
    #[error("malformed {0} from peer")]
    Malformed(&'static str),
    #[error(transparent)]
    Identity(#[from] IdentityError),
}

/// Generate a random 4-digit PIN, shown to the user and typed on the host.
pub fn generate_pin() -> String {
    let n = u16::from_le_bytes(random_bytes::<2>()) % 10_000;
    format!("{n:04}")
}

// ---------------------------------------------------------------- client --

/// Client half. Call the methods in order; each returns the hex-encoded
/// parameter for the next request.
pub struct ClientPairing<'a> {
    identity: &'a Identity,
    hash: PairingHash,
    salt: [u8; 16],
    aes_key: [u8; 16],
    server_cert: Option<PeerCert>,
    client_challenge: [u8; 16],
    client_secret: [u8; 16],
    server_response: Vec<u8>,
}

impl<'a> ClientPairing<'a> {
    pub fn new(identity: &'a Identity, pin: &str, server_app_version: &str) -> Self {
        let hash = PairingHash::for_app_version(server_app_version);
        let salt = random_bytes::<16>();
        Self {
            identity,
            hash,
            aes_key: pairing_aes_key(hash, &salt, pin),
            salt,
            server_cert: None,
            client_challenge: random_bytes::<16>(),
            client_secret: random_bytes::<16>(),
            server_response: Vec::new(),
        }
    }

    /// Step 1 params: `(salt_hex, clientcert_hex)`.
    pub fn get_server_cert_params(&self) -> (String, String) {
        (
            hex::encode(self.salt),
            hex::encode(self.identity.cert_pem().as_bytes()),
        )
    }

    /// Step 1 response → step 2 `clientchallenge` hex.
    pub fn on_server_cert(&mut self, plaincert: &[u8]) -> Result<String, PairingError> {
        let pem =
            std::str::from_utf8(plaincert).map_err(|_| PairingError::Malformed("plaincert"))?;
        self.server_cert = Some(PeerCert::from_pem(pem)?);
        Ok(hex::encode(aes_ecb_encrypt(
            &self.aes_key,
            &self.client_challenge,
        )))
    }

    /// The server certificate received in step 1 — pin it for HTTPS.
    pub fn server_cert(&self) -> Option<&PeerCert> {
        self.server_cert.as_ref()
    }

    /// Step 2 response → step 3 `serverchallengeresp` hex.
    pub fn on_challenge_response(
        &mut self,
        challengeresponse: &[u8],
    ) -> Result<String, PairingError> {
        let plain = aes_ecb_decrypt(&self.aes_key, challengeresponse);
        let hl = self.hash.len();
        if plain.len() < hl + 16 {
            return Err(PairingError::Malformed("challengeresponse"));
        }
        self.server_response = plain[..hl].to_vec();
        let server_challenge = &plain[hl..hl + 16];
        let mut digest = self.hash.digest(&[
            server_challenge,
            self.identity.cert_signature(),
            &self.client_secret,
        ]);
        digest.resize(32, 0);
        Ok(hex::encode(aes_ecb_encrypt(&self.aes_key, &digest)))
    }

    /// Step 3 response → step 4 `clientpairingsecret` hex. This is where a
    /// wrong PIN or an impostor server is detected.
    pub fn on_pairing_secret(&mut self, pairingsecret: &[u8]) -> Result<String, PairingError> {
        if pairingsecret.len() <= 16 {
            return Err(PairingError::Malformed("pairingsecret"));
        }
        let server_cert = self
            .server_cert
            .as_ref()
            .ok_or(PairingError::Malformed("state"))?;
        let (server_secret, server_sig) = pairingsecret.split_at(16);
        if !server_cert.verify(server_secret, server_sig) {
            return Err(PairingError::BadSignature);
        }
        let expected = self.hash.digest(&[
            &self.client_challenge,
            &server_cert.signature,
            server_secret,
        ]);
        if expected != self.server_response {
            return Err(PairingError::WrongPin);
        }
        let mut out = self.client_secret.to_vec();
        out.extend(self.identity.sign(&self.client_secret));
        Ok(hex::encode(out))
    }
}

// ---------------------------------------------------------------- server --

/// Server half, for the future host implementation (and for testing the client).
pub struct ServerPairing<'a> {
    identity: &'a Identity,
    hash: PairingHash,
    aes_key: [u8; 16],
    client_cert: PeerCert,
    server_secret: [u8; 16],
    server_challenge: [u8; 16],
    client_hash: Vec<u8>,
}

impl<'a> ServerPairing<'a> {
    /// Step 1: the client sent `salt` + `clientcert`; `pin` is what the user
    /// typed on the host. Respond with `plaincert = hex(identity.cert_pem())`.
    pub fn new(
        identity: &'a Identity,
        hash: PairingHash,
        salt: &[u8],
        client_cert_pem: &[u8],
        pin: &str,
    ) -> Result<Self, PairingError> {
        let salt: [u8; 16] = salt
            .try_into()
            .map_err(|_| PairingError::Malformed("salt"))?;
        let pem = std::str::from_utf8(client_cert_pem)
            .map_err(|_| PairingError::Malformed("clientcert"))?;
        Ok(Self {
            identity,
            hash,
            aes_key: pairing_aes_key(hash, &salt, pin),
            client_cert: PeerCert::from_pem(pem)?,
            server_secret: random_bytes::<16>(),
            server_challenge: random_bytes::<16>(),
            client_hash: Vec::new(),
        })
    }

    pub fn plaincert_hex(&self) -> String {
        hex::encode(self.identity.cert_pem().as_bytes())
    }

    /// Step 2 → `challengeresponse` hex.
    pub fn on_client_challenge(&mut self, clientchallenge: &[u8]) -> Result<String, PairingError> {
        let challenge = aes_ecb_decrypt(&self.aes_key, clientchallenge);
        if challenge.len() < 16 {
            return Err(PairingError::Malformed("clientchallenge"));
        }
        let mut plain = self.hash.digest(&[
            &challenge[..16],
            self.identity.cert_signature(),
            &self.server_secret,
        ]);
        plain.extend_from_slice(&self.server_challenge);
        Ok(hex::encode(aes_ecb_encrypt(
            &self.aes_key,
            &pad_to_block(plain),
        )))
    }

    /// Step 3 → `pairingsecret` hex.
    pub fn on_server_challenge_resp(&mut self, resp: &[u8]) -> Result<String, PairingError> {
        let plain = aes_ecb_decrypt(&self.aes_key, resp);
        if plain.len() < self.hash.len() {
            return Err(PairingError::Malformed("serverchallengeresp"));
        }
        self.client_hash = plain[..self.hash.len()].to_vec();
        let mut out = self.server_secret.to_vec();
        out.extend(self.identity.sign(&self.server_secret));
        Ok(hex::encode(out))
    }

    /// Step 4: verify the client. On success the caller persists
    /// [`Self::client_cert`] as a paired client.
    pub fn on_client_pairing_secret(&self, secret: &[u8]) -> Result<(), PairingError> {
        if secret.len() <= 16 {
            return Err(PairingError::Malformed("clientpairingsecret"));
        }
        let (client_secret, sig) = secret.split_at(16);
        if !self.client_cert.verify(client_secret, sig) {
            return Err(PairingError::BadSignature);
        }
        let expected = self.hash.digest(&[
            &self.server_challenge,
            &self.client_cert.signature,
            client_secret,
        ]);
        if expected != self.client_hash {
            return Err(PairingError::WrongPin);
        }
        Ok(())
    }

    pub fn client_cert(&self) -> &PeerCert {
        &self.client_cert
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(client_pin: &str, server_pin: &str, version: &str) -> Result<(), PairingError> {
        let client_id = Identity::generate("NVIDIA GameStream Client").unwrap();
        let server_id = Identity::generate("Sunshine Gamestream Host").unwrap();
        let unhex = |s: String| hex::decode(s).unwrap();

        let mut client = ClientPairing::new(&client_id, client_pin, version);
        let (salt, cert) = client.get_server_cert_params();
        let mut server = ServerPairing::new(
            &server_id,
            PairingHash::for_app_version(version),
            &unhex(salt),
            &unhex(cert),
            server_pin,
        )?;
        let challenge = client.on_server_cert(&unhex(server.plaincert_hex()))?;
        let resp = server.on_client_challenge(&unhex(challenge))?;
        let scr = client.on_challenge_response(&unhex(resp))?;
        let secret = server.on_server_challenge_resp(&unhex(scr))?;
        let cps = client.on_pairing_secret(&unhex(secret))?;
        server.on_client_pairing_secret(&unhex(cps))
    }

    #[test]
    fn pairs_sha256() {
        run("1234", "1234", "7.1.431.-1").unwrap();
    }

    #[test]
    fn pairs_sha1() {
        run("0042", "0042", "6.2.0.0").unwrap();
    }

    #[test]
    fn wrong_pin_detected_by_client() {
        assert!(matches!(
            run("1234", "4321", "7.1.0.0"),
            Err(PairingError::WrongPin)
        ));
    }

    #[test]
    fn pin_is_four_digits() {
        let pin = generate_pin();
        assert_eq!(pin.len(), 4);
        assert!(pin.chars().all(|c| c.is_ascii_digit()));
    }
}
