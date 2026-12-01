//! Split encoded frames into RTP video packets with Reed-Solomon parity, in
//! exactly Sunshine's layout (what moonlight-common-c and our client expect).
//!
//! ```text
//! packet  = RTP(12, X bit set) ‖ reserved(4) ‖ NV_VIDEO_PACKET(16) ‖ payload
//! payload = (first packet only) short frame header(8) ‖ bitstream…
//! ```
//!
//! A frame is cut into 1–4 FEC blocks of at most 255 shards; each block gets
//! `ceil(data × fec% / 100)` parity packets (at least `minRequiredFecPackets`).

use moonlight_stream::fec;

const RTP_LEN: usize = 16; // RTP header + 4 reserved bytes
const NV_LEN: usize = 16;
const HEADER_LEN: usize = RTP_LEN + NV_LEN;
const MAX_FEC_BLOCKS: usize = 4;
const RS_MAX_SHARDS: usize = 255;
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

    /// Packetize one access unit; `out` receives the finished packets in send order.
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

        let mut fec_pct = self.fec_percentage;
        let max_ds = RS_MAX_SHARDS * 100 / (100 + fec_pct);
        let mut blocks = payload.len().div_ceil(max_ds * blocksize).max(1);
        if blocks > MAX_FEC_BLOCKS {
            tracing::warn!(bytes = au.len(), "frame too large for FEC; sending without parity");
            fec_pct = 0;
            blocks = MAX_FEC_BLOCKS;
        }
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
            p.packetize(&au, if i == 0 { FRAME_IDR } else { FRAME_P }, 10, i as u32 * 1500, &mut pkts);
            for (n, pkt) in pkts.into_iter().enumerate() {
                if drop(frame, n) {
                    continue;
                }
                if let AddResult::Frame(f) = q.add_packet(pkt) {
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

    #[test]
    fn tiny_frame_gets_minimum_parity() {
        let mut p = Packetizer::new(1024, 20, 2);
        let mut pkts = Vec::new();
        p.packetize(&annexb_frame(10, 0), FRAME_IDR, 0, 0, &mut pkts);
        assert_eq!(pkts.len(), 3, "1 data + 2 parity");
        assert!(pkts.iter().all(|s| s.len() == 1040));
    }
}
