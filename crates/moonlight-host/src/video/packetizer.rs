//! Split encoded frames into RTP video packets with Reed-Solomon parity, in
//! exactly Sunshine's layout (what moonlight-common-c and our client expect).
//!
//! ```text
//! packet  = RTP(12, X bit set) ‖ reserved(4) ‖ NV_VIDEO_PACKET(16) ‖ payload
//! payload = (first packet only) short frame header(8) ‖ bitstream…
//! ```
//!
//! A frame is cut into 1–4 FEC blocks; each block gets `ceil(data × fec% / 100)`
//! parity packets (at least `minRequiredFecPackets`). Reed-Solomon over GF(256)
//! allows 255 shards per block, so a frame too large for four blocks at the full
//! percentage gets as much parity as still fits; a block of more than 255 data
//! packets gets none. The header counts at most 1023 data packets per block, so
//! larger frames cannot be sent at all.

use moonlight_stream::fec;

const RTP_LEN: usize = 16; // RTP header + 4 reserved bytes
const NV_LEN: usize = 16;
const HEADER_LEN: usize = RTP_LEN + NV_LEN;
const MAX_FEC_BLOCKS: usize = 4;
const RS_MAX_SHARDS: usize = 255;
/// Data packets a block can have: the field in the FEC header is 10 bits wide.
const MAX_BLOCK_DATA: usize = 1023;
const FLAG_CONTAINS_PIC_DATA: u8 = 0x1;
const FLAG_EOF: u8 = 0x2;
const FLAG_SOF: u8 = 0x4;

pub const FRAME_P: u8 = 1;
pub const FRAME_IDR: u8 = 2;
/// P-frame that no longer references invalidated frames.
pub const FRAME_RFI: u8 = 5;

pub struct Packetizer {
    /// Negotiated `x-nv-video[0].packetSize` (payload incl. NV header).
    packet_size: usize,
    fec_percentage: usize,
    min_parity: usize,
    lowseq: u16,
    frame_index: u32,
}

impl Packetizer {
    pub fn new(packet_size: usize, fec_percentage: usize, min_parity: usize) -> Self {
        Self { packet_size, fec_percentage, min_parity, lowseq: 0, frame_index: 1 }
    }

    pub fn blocksize(&self) -> usize {
        self.packet_size + RTP_LEN
    }

    /// Next frame index to be sent (starts at 1, as clients expect).
    pub fn frame_index(&self) -> u32 {
        self.frame_index
    }

    /// Largest access unit [`Self::packetize`] can send.
    pub fn max_frame_len(&self) -> usize {
        MAX_FEC_BLOCKS * MAX_BLOCK_DATA * (self.blocksize() - HEADER_LEN) - 8
    }

    /// Packetize one access unit. The finished packets are appended to `out` in send
    /// order, end to end: every packet is exactly [`Self::blocksize`] bytes.
    ///
    /// Returns `false` for an access unit longer than [`Self::max_frame_len`], which the
    /// wire format cannot describe: nothing is appended, but the frame index is used up,
    /// so the client sees a lost frame and asks for recovery.
    #[must_use]
    pub fn packetize(&mut self, au: &[u8], frame_type: u8, latency_100us: u16, rtp_timestamp: u32, out: &mut Vec<u8>) -> bool {
        if au.len() > self.max_frame_len() {
            self.frame_index = self.frame_index.wrapping_add(1);
            return false;
        }
        let blocksize = self.blocksize();
        let payload_bs = blocksize - HEADER_LEN;

        // The stream is an 8-byte frame header followed by the bitstream, cut into
        // `payload_bs` pieces; each piece gets a 32-byte packet header in front.
        let total = 8 + au.len();
        let mut last_len = total % payload_bs;
        if last_len == 0 {
            last_len = payload_bs;
        }
        let mut hdr = [0u8; 8];
        hdr[0] = 0x01;
        hdr[1..3].copy_from_slice(&latency_100us.to_le_bytes());
        hdr[3] = frame_type;
        hdr[4..6].copy_from_slice(&(last_len as u16).to_le_bytes());
        let chunks = total.div_ceil(payload_bs);
        // Bytes the packets occupy before padding (the last one is short).
        let unpadded = (chunks - 1) * blocksize + HEADER_LEN + last_len;

        let fec_pct = self.fec_percentage;
        let max_ds = RS_MAX_SHARDS * 100 / (100 + fec_pct);
        // Past four blocks, the blocks just grow: the per-block clamp below trims their
        // parity to what Reed-Solomon can still cover.
        let blocks = unpadded.div_ceil(max_ds * blocksize).clamp(1, MAX_FEC_BLOCKS);
        // Data packets per block; the last block takes whatever is left.
        let per_block = (unpadded / blocks).div_ceil(blocksize);

        out.reserve((chunks + chunks * fec_pct / 100 + blocks * (self.min_parity + 1)) * blocksize);
        let mut rest: &[u8] = au;
        let mut first_chunk = true;
        for b in 0..blocks {
            let from = (b * per_block).min(chunks);
            let to = if b == blocks - 1 { chunks } else { ((b + 1) * per_block).min(chunks) };
            // A block always carries at least one (possibly empty) packet.
            let ds = (to - from).max(1);
            let multi_fec = ((b << 4) | ((blocks - 1) << 6)) as u8;

            // Data packets, written straight into the output buffer.
            let block_start = out.len();
            out.resize(block_start + ds * blocksize, 0);
            for (x, s) in out[block_start..].chunks_exact_mut(blocksize).enumerate() {
                let mut at = HEADER_LEN;
                if std::mem::take(&mut first_chunk) {
                    s[at..at + hdr.len()].copy_from_slice(&hdr);
                    at += hdr.len();
                }
                let take = (blocksize - at).min(rest.len());
                s[at..at + take].copy_from_slice(&rest[..take]);
                rest = &rest[take..];
                let nv = &mut s[RTP_LEN..HEADER_LEN];
                nv[0..4].copy_from_slice(&((self.lowseq as u32).wrapping_add(x as u32) << 8).to_le_bytes());
                nv[4..8].copy_from_slice(&self.frame_index.to_le_bytes());
                let mut flags = FLAG_CONTAINS_PIC_DATA;
                if x == 0 {
                    flags |= FLAG_SOF;
                }
                if x == ds - 1 {
                    flags |= FLAG_EOF;
                }
                nv[8] = flags;
                nv[10] = 0x10;
                nv[11] = multi_fec;
            }

            // Parity over the data packets as they stand now (headers included).
            let mut pct = fec_pct;
            let mut ps = (ds * pct).div_ceil(100);
            if ps < self.min_parity && pct != 0 {
                ps = self.min_parity;
                pct = 100 * ps / ds;
            }
            if ds + ps > RS_MAX_SHARDS {
                // Clients derive the parity count from the percentage, so pick the
                // largest percentage whose parity still fits.
                ps = RS_MAX_SHARDS.saturating_sub(ds);
                pct = 100 * ps / ds;
                ps = (ds * pct).div_ceil(100);
                if ps == 0 && fec_pct > 0 {
                    tracing::debug!(bytes = au.len(), block = b, "FEC block too large for parity");
                }
            }
            if ps > 0 {
                out.resize(block_start + (ds + ps) * blocksize, 0);
                let (data, parity) = out[block_start..].split_at_mut(ds * blocksize);
                if let Err(e) = fec::encode_flat(data, parity, blocksize) {
                    tracing::warn!("FEC encode failed: {e}");
                    out.truncate(block_start + ds * blocksize);
                    ps = 0;
                    pct = 0;
                }
            }

            // Fields the client reads from every packet, parity included.
            for (x, s) in out[block_start..].chunks_exact_mut(blocksize).enumerate() {
                s[0] = 0x90; // RTP v2 with extension
                s[1] = 0;
                s[2..4].copy_from_slice(&self.lowseq.wrapping_add(x as u16).to_be_bytes());
                s[4..8].copy_from_slice(&rtp_timestamp.to_be_bytes());
                let nv = &mut s[RTP_LEN..HEADER_LEN];
                nv[4..8].copy_from_slice(&self.frame_index.to_le_bytes());
                nv[11] = multi_fec;
                let fec_info = ((x as u32) << 12) | ((ds as u32) << 22) | ((pct as u32) << 4);
                nv[12..16].copy_from_slice(&fec_info.to_le_bytes());
            }
            self.lowseq = self.lowseq.wrapping_add((ds + ps) as u16);
        }
        self.frame_index = self.frame_index.wrapping_add(1);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use moonlight_stream::handshake::AppVersion;
    use moonlight_stream::video::depacketizer::Depacketizer;
    use moonlight_stream::video::queue::{AddResult, VideoQueue};
    use moonlight_stream::VideoFormats;

    fn annexb_frame(len: usize, seed: u8) -> Vec<u8> {
        let mut v = vec![0, 0, 0, 1, 0x65];
        v.extend((0..len).map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed) | 1));
        v
    }

    fn run(sizes: &[usize], packet_size: usize, drop: impl Fn(u32, usize) -> bool) -> Vec<Vec<u8>> {
        let mut p = Packetizer::new(packet_size, 20, 2);
        let mut q = VideoQueue::new(packet_size);
        let mut d = Depacketizer::new(VideoFormats::H264, AppVersion::parse("7.1.431.-1"), false);
        let mut got = Vec::new();
        for (i, &len) in sizes.iter().enumerate() {
            let au = annexb_frame(len, i as u8);
            let mut pkts = Vec::new();
            let frame = p.frame_index();
            assert!(p.packetize(&au, if i == 0 { FRAME_IDR } else { FRAME_P }, 10, i as u32 * 1500, &mut pkts));
            for (n, pkt) in pkts.chunks_exact(p.blocksize()).enumerate() {
                if drop(frame, n) {
                    continue;
                }
                if let AddResult::Frame(f) = q.add_packet(pkt.to_vec()) {
                    let lost = std::mem::take(&mut q.lost_frame_pending);
                    let o = d.process(&f, lost);
                    if let Some((au, _)) = o.frame {
                        got.push(au.data);
                    }
                }
            }
        }
        got
    }

    #[test]
    fn roundtrips_through_client_queue() {
        // Small, single-block and multi-block (> 212 packets) frames.
        let sizes = [100, 1000, 5000, 300_000, 60, 1015, 1016, 1017];
        let got = run(&sizes, 1024, |_, _| false);
        assert_eq!(got.len(), sizes.len());
        for (i, (g, &len)) in got.iter().zip(&sizes).enumerate() {
            assert_eq!(g, &annexb_frame(len, i as u8), "frame {i}");
        }
    }

    #[test]
    fn client_recovers_lost_packets_with_parity() {
        let sizes = [20_000, 20_000, 400_000];
        // Lose the 2nd and 5th packet of every frame; FEC (≥20 %) must cover it.
        let got = run(&sizes, 1024, |_, n| n == 1 || n == 4);
        assert_eq!(got.len(), sizes.len());
        for (i, (g, &len)) in got.iter().zip(&sizes).enumerate() {
            assert_eq!(g, &annexb_frame(len, i as u8), "frame {i}");
        }
    }

    /// Data and parity packet counts of each FEC block, read back from the headers.
    fn block_shape(pkts: &[u8], blocksize: usize) -> Vec<(usize, usize)> {
        let mut blocks: Vec<(usize, usize)> = Vec::new();
        for s in pkts.chunks_exact(blocksize) {
            let nv = &s[RTP_LEN..HEADER_LEN];
            let block = ((nv[11] >> 4) & 3) as usize;
            let info = u32::from_le_bytes(nv[12..16].try_into().unwrap());
            let ds = (info >> 22) as usize;
            let pct = ((info >> 4) & 0xff) as usize;
            if blocks.len() == block {
                blocks.push((ds, (ds * pct).div_ceil(100)));
            }
        }
        blocks
    }

    #[test]
    fn frames_past_four_blocks_keep_what_parity_fits() {
        // 4 × 240 data packets: 20 % would be 48 parity per block, 15 is what fits in 255.
        let payload = 1024 - NV_LEN;
        let len = 4 * 240 * payload - 8;
        let mut p = Packetizer::new(1024, 20, 2);
        let mut pkts = Vec::new();
        assert!(p.packetize(&annexb_frame(len - 5, 0), FRAME_IDR, 0, 0, &mut pkts));
        let shape = block_shape(&pkts, p.blocksize());
        assert_eq!(shape, vec![(240, 15); 4]);
        assert_eq!(pkts.len(), 4 * 255 * p.blocksize());

        // And the client uses it: lose 8 packets of every block, get the frame back.
        let sizes = [len - 5, 1000];
        let got = run(&sizes, 1024, |frame, n| frame == 1 && n % 255 < 8);
        assert_eq!(got.len(), sizes.len());
        assert_eq!(got[0], annexb_frame(sizes[0], 0));
    }

    #[test]
    fn largest_frame_fits_the_header_and_larger_is_refused() {
        let mut p = Packetizer::new(1024, 20, 2);
        let max = p.max_frame_len();
        let mut pkts = Vec::new();
        // `annexb_frame` adds a 5-byte start code + NAL header.
        assert!(p.packetize(&annexb_frame(max - 5, 0), FRAME_IDR, 0, 0, &mut pkts));
        assert_eq!(block_shape(&pkts, p.blocksize()), vec![(1023, 0); 4], "no parity, every block at the 10-bit limit");
        let next = p.frame_index();
        let mut more = Vec::new();
        assert!(!p.packetize(&annexb_frame(max - 4, 0), FRAME_IDR, 0, 0, &mut more));
        assert!(more.is_empty());
        assert_eq!(p.frame_index(), next + 1, "a refused frame still uses its index");

        let got = run(&[max - 5, 500], 1024, |_, _| false);
        assert_eq!(got.len(), 2);
        assert_eq!(got[0], annexb_frame(max - 5, 0));
    }

    #[test]
    fn tiny_frame_gets_minimum_parity() {
        let mut p = Packetizer::new(1024, 20, 2);
        let mut pkts = Vec::new();
        assert!(p.packetize(&annexb_frame(10, 0), FRAME_IDR, 0, 0, &mut pkts));
        assert_eq!(pkts.len(), 3 * 1040, "1 data + 2 parity, 1040 bytes each");
    }

    /// The original packetizer (one `Vec` per packet, FEC through `fec::encode`),
    /// kept as the reference the flat-buffer version must match byte for byte.
    struct Reference {
        packet_size: usize,
        fec_percentage: usize,
        min_parity: usize,
        lowseq: u16,
        frame_index: u32,
    }

    impl Reference {
        fn blocksize(&self) -> usize {
            self.packet_size + RTP_LEN
        }

        pub fn packetize(&mut self, au: &[u8], frame_type: u8, latency_100us: u16, rtp_timestamp: u32, out: &mut Vec<Vec<u8>>) {
            let blocksize = self.blocksize();
            let payload_bs = blocksize - HEADER_LEN;

            // Short frame header, then interleave a 32-byte packet header every payload_bs bytes.
            let total = 8 + au.len();
            let mut last_len = total % payload_bs;
            if last_len == 0 {
                last_len = payload_bs;
            }
            let mut hdr = [0u8; 8];
            hdr[0] = 0x01;
            hdr[1..3].copy_from_slice(&latency_100us.to_le_bytes());
            hdr[3] = frame_type;
            hdr[4..6].copy_from_slice(&(last_len as u16).to_le_bytes());
            let chunks = total.div_ceil(payload_bs);
            let mut payload = Vec::with_capacity(chunks * blocksize);
            // Copy in slices (this runs for every byte of video).
            let mut rest: &[u8] = au;
            for c in 0..chunks {
                payload.extend_from_slice(&[0u8; HEADER_LEN]);
                let mut room = payload_bs;
                if c == 0 {
                    payload.extend_from_slice(&hdr);
                    room -= hdr.len();
                }
                let take = room.min(rest.len());
                payload.extend_from_slice(&rest[..take]);
                rest = &rest[take..];
            }

            let fec_pct = self.fec_percentage;
            let max_ds = RS_MAX_SHARDS * 100 / (100 + fec_pct);
            let blocks = payload.len().div_ceil(max_ds * blocksize).clamp(1, MAX_FEC_BLOCKS);
            let aligned = (payload.len() / blocks).div_ceil(blocksize) * blocksize;

            for b in 0..blocks {
                let start = (b * aligned).min(payload.len());
                let end = if b == blocks - 1 { payload.len() } else { ((b + 1) * aligned).min(payload.len()) };
                self.send_block(&payload[start..end], b, blocks, fec_pct, rtp_timestamp, out);
            }
            self.frame_index = self.frame_index.wrapping_add(1);
        }

        fn send_block(&mut self, block: &[u8], index: usize, blocks: usize, fec_pct: usize, ts: u32, out: &mut Vec<Vec<u8>>) {
            let blocksize = self.blocksize();
            let ds = block.len().div_ceil(blocksize).max(1);
            let multi_fec = ((index << 4) | ((blocks - 1) << 6)) as u8;
            let mut shards: Vec<Vec<u8>> = (0..ds)
                .map(|x| {
                    let mut s = vec![0u8; blocksize];
                    let chunk = &block[(x * blocksize).min(block.len())..((x + 1) * blocksize).min(block.len())];
                    s[..chunk.len()].copy_from_slice(chunk);
                    let nv = &mut s[RTP_LEN..HEADER_LEN];
                    nv[0..4].copy_from_slice(&((self.lowseq as u32).wrapping_add(x as u32) << 8).to_le_bytes());
                    nv[4..8].copy_from_slice(&self.frame_index.to_le_bytes());
                    let mut flags = FLAG_CONTAINS_PIC_DATA;
                    if x == 0 {
                        flags |= FLAG_SOF;
                    }
                    if x == ds - 1 {
                        flags |= FLAG_EOF;
                    }
                    nv[8] = flags;
                    nv[10] = 0x10;
                    nv[11] = multi_fec;
                    s
                })
                .collect();

            let mut pct = fec_pct;
            let mut ps = (ds * pct).div_ceil(100);
            if ps < self.min_parity && pct != 0 {
                ps = self.min_parity;
                pct = 100 * ps / ds;
            }
            if ds + ps > RS_MAX_SHARDS {
                ps = RS_MAX_SHARDS.saturating_sub(ds);
                pct = 100 * ps / ds;
                ps = (ds * pct).div_ceil(100);
            }
            if ps > 0 {
                shards.resize(ds + ps, vec![0u8; blocksize]);
                if let Err(e) = fec::encode(&mut shards, ds, ps) {
                    tracing::warn!("FEC encode failed: {e}");
                    shards.truncate(ds);
                    pct = 0;
                }
            }

            let nr = shards.len();
            for (x, mut s) in shards.into_iter().enumerate() {
                s[0] = 0x90; // RTP v2 with extension
                s[1] = 0;
                s[2..4].copy_from_slice(&self.lowseq.wrapping_add(x as u16).to_be_bytes());
                s[4..8].copy_from_slice(&ts.to_be_bytes());
                let nv = &mut s[RTP_LEN..HEADER_LEN];
                nv[4..8].copy_from_slice(&self.frame_index.to_le_bytes());
                nv[11] = multi_fec;
                let fec_info = ((x as u32) << 12) | ((ds as u32) << 22) | ((pct as u32) << 4);
                nv[12..16].copy_from_slice(&fec_info.to_le_bytes());
                out.push(s);
            }
            self.lowseq = self.lowseq.wrapping_add(nr as u16);
        }
    }

    #[test]
    fn matches_the_reference_packetizer_byte_for_byte() {
        // Sizes around packet and block boundaries, tiny frames, and a frame beyond four FEC blocks.
        let payload = 1024 - NV_LEN;
        let mut sizes = vec![1, 2, 100, payload - 9, payload - 8, payload - 7, 2 * payload - 8, 5000, 60_000, 300_000, 1_500_000];
        sizes.extend((1..=6).map(|k| k * 212 * payload - 8));
        sizes.extend((1..=6).map(|k| k * 212 * payload - 7));
        for (min_parity, pct) in [(2, 20), (0, 20), (1, 0), (4, 50)] {
            let mut new = Packetizer::new(1024, pct, min_parity);
            let mut old = Reference { packet_size: 1024, fec_percentage: pct, min_parity, lowseq: 0, frame_index: 1 };
            for (i, &len) in sizes.iter().enumerate() {
                let au = annexb_frame(len, i as u8);
                let (mut got, mut want) = (Vec::new(), Vec::new());
                assert!(new.packetize(&au, FRAME_P, 7, i as u32 * 1500, &mut got));
                old.packetize(&au, FRAME_P, 7, i as u32 * 1500, &mut want);
                assert!(got == want.concat(), "frame of {len} bytes, fec {pct}% min {min_parity}");
            }
        }
    }
}
