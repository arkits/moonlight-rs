//! Small crypto primitives used by the pairing handshake.

use aes::Aes128;
use aes::cipher::{BlockDecrypt, BlockEncrypt, KeyInit, generic_array::GenericArray};
use sha1::Sha1;
use sha2::{Digest, Sha256};

/// Hash algorithm negotiated by server generation: SHA-256 for Gen 7+
/// (all Sunshine versions), SHA-1 for older GeForce Experience hosts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PairingHash {
    Sha1,
    Sha256,
}

impl PairingHash {
    /// Pick the algorithm from the host's `appversion` quad (e.g. `7.1.431.-1`).
    pub fn for_app_version(app_version: &str) -> Self {
        let major = app_version
            .split('.')
            .next()
            .and_then(|s| s.trim().parse::<i32>().ok())
            .unwrap_or(0);
        if major >= 7 { Self::Sha256 } else { Self::Sha1 }
    }

    pub fn len(self) -> usize {
        match self {
            Self::Sha1 => 20,
            Self::Sha256 => 32,
        }
    }

    pub fn digest(self, parts: &[&[u8]]) -> Vec<u8> {
        match self {
            Self::Sha1 => {
                let mut h = Sha1::new();
                parts.iter().for_each(|p| h.update(p));
                h.finalize().to_vec()
            }
            Self::Sha256 => {
                let mut h = Sha256::new();
                parts.iter().for_each(|p| h.update(p));
                h.finalize().to_vec()
            }
        }
    }
}

/// AES key used during pairing: `hash(salt || pin)[..16]`.
pub fn pairing_aes_key(hash: PairingHash, salt: &[u8; 16], pin: &str) -> [u8; 16] {
    let digest = hash.digest(&[salt, pin.as_bytes()]);
    let mut key = [0u8; 16];
    key.copy_from_slice(&digest[..16]);
    key
}

/// AES-128-ECB without padding. `data.len()` must be a multiple of 16.
pub fn aes_ecb_encrypt(key: &[u8; 16], data: &[u8]) -> Vec<u8> {
    assert!(
        data.len().is_multiple_of(16),
        "ECB input must be block aligned"
    );
    let cipher = Aes128::new(GenericArray::from_slice(key));
    let mut out = data.to_vec();
    for block in out.as_chunks_mut::<16>().0 {
        cipher.encrypt_block(GenericArray::from_mut_slice(block));
    }
    out
}

/// AES-128-ECB without padding. Trailing bytes that do not fill a block are dropped.
pub fn aes_ecb_decrypt(key: &[u8; 16], data: &[u8]) -> Vec<u8> {
    let cipher = Aes128::new(GenericArray::from_slice(key));
    let mut out = data[..data.len() - data.len() % 16].to_vec();
    for block in out.as_chunks_mut::<16>().0 {
        cipher.decrypt_block(GenericArray::from_mut_slice(block));
    }
    out
}

/// Zero-pad to the next multiple of 16 bytes.
pub fn pad_to_block(mut data: Vec<u8>) -> Vec<u8> {
    let rem = data.len() % 16;
    if rem != 0 {
        data.resize(data.len() + 16 - rem, 0);
    }
    data
}

pub fn random_bytes<const N: usize>() -> [u8; N] {
    use rand::RngCore;
    let mut buf = [0u8; N];
    rand::thread_rng().fill_bytes(&mut buf);
    buf
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_by_generation() {
        assert_eq!(
            PairingHash::for_app_version("7.1.431.-1"),
            PairingHash::Sha256
        );
        assert_eq!(PairingHash::for_app_version("6.0.0.0"), PairingHash::Sha1);
        assert_eq!(PairingHash::for_app_version(""), PairingHash::Sha1);
    }

    #[test]
    fn ecb_roundtrip() {
        let key = [7u8; 16];
        let pt: Vec<u8> = (0..48).collect();
        let ct = aes_ecb_encrypt(&key, &pt);
        assert_ne!(ct, pt);
        assert_eq!(aes_ecb_decrypt(&key, &ct), pt);
    }
}
