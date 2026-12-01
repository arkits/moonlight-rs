//! AES helpers for the stream protocols. All streams share one key: the
//! `rikey` sent at `/launch`.

use aes::Aes128;
use aes_gcm::aead::AeadInPlace;
use aes_gcm::aead::generic_array::GenericArray;
use aes_gcm::aes::cipher::consts::{U12, U16};
use aes_gcm::{AesGcm, KeyInit};
use cbc::cipher::{BlockDecryptMut, KeyIvInit, block_padding::Pkcs7};

/// AES-128-GCM with the standard 12-byte nonce.
type Gcm12 = AesGcm<Aes128, U12>;
/// AES-128-GCM with a 16-byte nonce (legacy control stream v1).
type Gcm16 = AesGcm<Aes128, U16>;

pub const TAG_LEN: usize = 16;

#[derive(Clone)]
pub struct StreamCipher {
    gcm12: Gcm12,
    gcm16: Gcm16,
    key: [u8; 16],
}

impl StreamCipher {
    pub fn new(key: [u8; 16]) -> Self {
        Self {
            gcm12: Gcm12::new(GenericArray::from_slice(&key)),
            gcm16: Gcm16::new(GenericArray::from_slice(&key)),
            key,
        }
    }

    /// Encrypt `buf` in place; returns the detached tag.
    pub fn seal(&self, iv: &[u8], buf: &mut [u8]) -> [u8; TAG_LEN] {
        let tag = match iv.len() {
            12 => self
                .gcm12
                .encrypt_in_place_detached(GenericArray::from_slice(iv), &[], buf),
            16 => self
                .gcm16
                .encrypt_in_place_detached(GenericArray::from_slice(iv), &[], buf),
            n => panic!("unsupported GCM IV length {n}"),
        }
        .expect("GCM encryption cannot fail for in-memory buffers");
        tag.into()
    }

    /// Decrypt `buf` in place, verifying `tag`.
    pub fn open(&self, iv: &[u8], tag: &[u8], buf: &mut [u8]) -> bool {
        if tag.len() != TAG_LEN {
            return false;
        }
        let tag = GenericArray::from_slice(tag);
        match iv.len() {
            12 => self
                .gcm12
                .decrypt_in_place_detached(GenericArray::from_slice(iv), &[], buf, tag),
            16 => self
                .gcm16
                .decrypt_in_place_detached(GenericArray::from_slice(iv), &[], buf, tag),
            _ => return false,
        }
        .is_ok()
    }

    /// AES-128-CBC with PKCS#7 padding (host side of encrypted audio).
    pub fn cbc_encrypt(&self, iv: &[u8; 16], plain: &[u8]) -> Vec<u8> {
        use cbc::cipher::BlockEncryptMut;
        let mut buf = vec![0u8; (plain.len() / 16 + 1) * 16];
        buf[..plain.len()].copy_from_slice(plain);
        let n = cbc::Encryptor::<Aes128>::new(GenericArray::from_slice(&self.key), GenericArray::from_slice(iv))
            .encrypt_padded_mut::<Pkcs7>(&mut buf, plain.len())
            .expect("buffer sized for PKCS#7 padding")
            .len();
        buf.truncate(n);
        buf
    }

    /// AES-128-CBC with PKCS#7 padding (encrypted audio).
    pub fn cbc_decrypt<'a>(&self, iv: &[u8; 16], buf: &'a mut [u8]) -> Option<&'a [u8]> {
        cbc::Decryptor::<Aes128>::new(
            GenericArray::from_slice(&self.key),
            GenericArray::from_slice(iv),
        )
        .decrypt_padded_mut::<Pkcs7>(buf)
        .ok()
        .map(|b| b)
    }
}

/// IV used by RTSP / control-v2: little-endian sequence number in bytes 0..4,
/// and two ASCII tags at bytes 10 and 11 (`origin`, `stream`).
pub fn tagged_iv(seq: u32, origin: u8, stream: u8) -> [u8; 12] {
    let mut iv = [0u8; 12];
    iv[..4].copy_from_slice(&seq.to_le_bytes());
    iv[10] = origin;
    iv[11] = stream;
    iv
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cbc_roundtrip() {
        let c = StreamCipher::new([5; 16]);
        let iv = [9u8; 16];
        let mut ct = c.cbc_encrypt(&iv, b"opus packet bytes");
        assert_eq!(ct.len(), 32);
        assert_eq!(c.cbc_decrypt(&iv, &mut ct).unwrap(), b"opus packet bytes");
    }

    #[test]
    fn gcm_roundtrip() {
        let c = StreamCipher::new([3; 16]);
        let iv = tagged_iv(7, b'C', b'R');
        let mut buf = b"OPTIONS rtsp://x RTSP/1.0\r\n\r\n".to_vec();
        let orig = buf.clone();
        let tag = c.seal(&iv, &mut buf);
        assert_ne!(buf, orig);
        assert!(c.open(&iv, &tag, &mut buf));
        assert_eq!(buf, orig);
    }
}
