//! Video encryption (`SS_ENC_VIDEO`): every packet, FEC parity included, is
//! AES-128-GCM sealed with the launch's `rikey` and sent behind a 32-byte prefix.
//!
//! ```text
//! wire = iv(12) ‖ LE32 frameNumber ‖ tag(16) ‖ ciphertext(packet)
//! ```

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use moonlight_stream::crypto::StreamCipher;

/// Bytes added in front of each packet.
pub const PREFIX_LEN: usize = 32;
/// Offset of the frame index in a plaintext packet (RTP(12) + reserved(4) + streamPacketIndex(4)).
const FRAME_INDEX_AT: usize = 20;

pub struct VideoSealer {
    cipher: StreamCipher,
    /// GCM must never reuse a nonce under one key: a 64-bit packet counter shared by
    /// every sealer for this key (one per stream of the launch).
    counter: Arc<AtomicU64>,
}

impl VideoSealer {
    pub fn new(key: &[u8; 16], counter: Arc<AtomicU64>) -> Self {
        Self { cipher: StreamCipher::new(*key), counter }
    }

    /// Seal one plaintext packet into `out` (replacing its contents).
    pub fn seal(&mut self, packet: &[u8], out: &mut Vec<u8>) {
        // Nonce: LE64 counter, then 'H' (host) 'V' (video) so it can't collide with
        // the control stream's nonces, which share the key.
        let mut iv = [0u8; 12];
        iv[..8].copy_from_slice(&self.counter.fetch_add(1, Ordering::Relaxed).to_le_bytes());
        iv[10] = b'H';
        iv[11] = b'V';

        out.clear();
        out.resize(PREFIX_LEN, 0);
        out.extend_from_slice(packet);
        let tag = self.cipher.seal(&iv, &mut out[PREFIX_LEN..]);
        out[..12].copy_from_slice(&iv);
        if let Some(frame) = packet.get(FRAME_INDEX_AT..FRAME_INDEX_AT + 4) {
            out[12..16].copy_from_slice(frame);
        }
        out[16..32].copy_from_slice(&tag);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opens_the_way_clients_do() {
        let key = [7u8; 16];
        let mut sealer = VideoSealer::new(&key, Default::default());
        let mut packet = vec![0u8; 1408];
        packet[FRAME_INDEX_AT..FRAME_INDEX_AT + 4].copy_from_slice(&42u32.to_le_bytes());
        for (i, b) in packet.iter_mut().enumerate().skip(32) {
            *b = i as u8;
        }
        let client = StreamCipher::new(key);
        let mut ivs = std::collections::HashSet::new();
        for _ in 0..3 {
            let mut wire = Vec::new();
            sealer.seal(&packet, &mut wire);
            assert_eq!(wire.len(), PREFIX_LEN + packet.len());
            assert_eq!(&wire[12..16], &42u32.to_le_bytes());
            assert!(ivs.insert(wire[..12].to_vec()), "nonce reused");
            // Same split as moonlight-common-c and moonlight-stream's receive loop.
            let (hdr, body) = wire.split_at_mut(PREFIX_LEN);
            assert!(client.open(&hdr[..12], &hdr[16..32], body));
            assert_eq!(body, &packet[..]);
        }
    }

    /// A client may PLAY again on the same launch: the new stream's sealer must not
    /// start the nonce sequence over under the same key.
    #[test]
    fn a_second_stream_on_one_launch_never_reuses_nonces() {
        let launch_counter: Arc<AtomicU64> = Default::default();
        let mut ivs = std::collections::HashSet::new();
        let mut wire = Vec::new();
        for _stream in 0..2 {
            let mut sealer = VideoSealer::new(&[3u8; 16], launch_counter.clone());
            for _ in 0..100 {
                sealer.seal(&[0u8; 64], &mut wire);
                assert!(ivs.insert(wire[..12].to_vec()), "nonce reused");
            }
        }
    }

    #[test]
    fn tampering_is_rejected() {
        let key = [1u8; 16];
        let mut wire = Vec::new();
        VideoSealer::new(&key, Default::default()).seal(&[9u8; 64], &mut wire);
        wire[PREFIX_LEN + 3] ^= 1;
        let (hdr, body) = wire.split_at_mut(PREFIX_LEN);
        assert!(!StreamCipher::new(key).open(&hdr[..12], &hdr[16..32], body));
    }
}
