//! RTP video reordering + FEC recovery (port of moonlight-common-c `RtpVideoQueue`).
//!
//! Each frame is split into 1–4 FEC blocks. A block has `data` packets plus
//! `ceil(data * fec% / 100)` parity packets with consecutive RTP sequence
//! numbers. Once `data` distinct packets of a block arrived we can rebuild the
//! missing data packets; when all blocks of a frame are complete the frame's
//! data packets go to the depacketizer in order.

use crate::fec;

pub const RTP_HEADER_LEN: usize = 12;
pub const RTP_EXT_LEN: usize = 4;
pub const NV_HEADER_LEN: usize = 16;
const FLAG_EXTENSION: u8 = 0x10;
pub const FLAG_CONTAINS_PIC_DATA: u8 = 0x1;
pub const FLAG_EOF: u8 = 0x2;
pub const FLAG_SOF: u8 = 0x4;

#[inline]
pub fn is_before32(a: u32, b: u32) -> bool {
    a.wrapping_sub(b) > u32::MAX / 2
}

/// Parsed view of an RTP video packet (fields in host order).
#[derive(Debug, Clone, Copy)]
pub struct PacketInfo {
    pub seq: u16,
    pub timestamp: u32,
    pub data_offset: usize,
    pub stream_packet_index: u32,
    pub frame_index: u32,
    pub flags: u8,
    pub extra_flags: u8,
    pub multi_fec_blocks: u8,
    pub fec_info: u32,
}

impl PacketInfo {
    pub fn parse(pkt: &[u8]) -> Option<Self> {
        if pkt.len() < RTP_HEADER_LEN {
            return None;
        }
        let data_offset = RTP_HEADER_LEN
            + if pkt[0] & FLAG_EXTENSION != 0 {
                RTP_EXT_LEN
            } else {
                0
            };
        let nv = pkt.get(data_offset..data_offset + NV_HEADER_LEN)?;
        let le32 = |o: usize| u32::from_le_bytes(nv[o..o + 4].try_into().unwrap());
        Some(Self {
            seq: u16::from_be_bytes([pkt[2], pkt[3]]),
            timestamp: u32::from_be_bytes(pkt[4..8].try_into().unwrap()),
            data_offset,
            stream_packet_index: le32(0),
            frame_index: le32(4),
            flags: nv[8],
            extra_flags: nv[9],
            multi_fec_blocks: nv[11],
            fec_info: le32(12),
        })
    }
    fn fec_index(&self) -> u16 {
        ((self.fec_info & 0x3F_F000) >> 12) as u16
    }
    fn block_number(&self) -> u8 {
        (self.multi_fec_blocks >> 4) & 0x3
    }
    fn last_block_number(&self) -> u8 {
        (self.multi_fec_blocks >> 6) & 0x3
    }
}

/// A frame whose packets are all present, ready for the depacketizer.
pub struct CompletedFrame {
    pub frame_index: u32,
    pub rtp_timestamp: u32,
    pub first_packet_time: std::time::Instant,
    /// Data packets (full RTP packets) in order.
    pub packets: Vec<Vec<u8>>,
}

#[derive(Debug, Default, Clone, Copy)]
pub struct QueueStats {
    pub packets_data: u64,
    pub packets_parity: u64,
    pub packets_recovered: u64,
    pub frames_lost: u64,
}

pub enum AddResult {
    Rejected,
    Queued,
    /// A frame completed.
    Frame(CompletedFrame),
}

pub struct VideoQueue {
    shard_len: usize,
    current_frame: u32,
    // Current FEC block
    active: bool,
    block: u8,
    last_block: u8,
    data_packets: u16,
    parity_packets: u16,
    lowest_seq: u16,
    slots: Vec<Option<Vec<u8>>>,
    received: u16,
    received_data: u16,
    block_first_header: Option<PacketInfo>,
    first_packet_time: std::time::Instant,
    completed_blocks: Vec<Vec<u8>>,
    /// Frames before this one were lost (depacketizer must resync on an IDR).
    pub lost_frame_pending: bool,
    pub stats: QueueStats,
    pool: Vec<Vec<u8>>,
}

impl VideoQueue {
    /// `packet_size` is the negotiated video payload size; shards are whole
    /// RTP packets padded to `packet_size + 16`.
    pub fn new(packet_size: usize) -> Self {
        Self {
            shard_len: packet_size + RTP_HEADER_LEN + RTP_EXT_LEN,
            current_frame: 1,
            active: false,
            block: 0,
            last_block: 0,
            data_packets: 0,
            parity_packets: 0,
            lowest_seq: 0,
            slots: Vec::new(),
            received: 0,
            received_data: 0,
            block_first_header: None,
            first_packet_time: std::time::Instant::now(),
            completed_blocks: Vec::new(),
            lost_frame_pending: false,
            stats: QueueStats::default(),
            pool: Vec::new(),
        }
    }

    pub fn shard_len(&self) -> usize {
        self.shard_len
    }

    /// Recycle a packet buffer.
    pub fn recycle(&mut self, mut buf: Vec<u8>) {
        if self.pool.len() < 512 {
            buf.clear();
            self.pool.push(buf);
        }
    }

    pub fn take_buffer(&mut self) -> Vec<u8> {
        self.pool
            .pop()
            .unwrap_or_else(|| Vec::with_capacity(self.shard_len + 64))
    }

    pub fn current_frame(&self) -> u32 {
        self.current_frame
    }

    fn reset_block(&mut self) {
        for s in self.slots.drain(..) {
            if let Some(b) = s
                && self.pool.len() < 512
            {
                let mut b = b;
                b.clear();
                self.pool.push(b);
            }
        }
        self.active = false;
        self.received = 0;
        self.received_data = 0;
        self.block_first_header = None;
    }

    fn drop_frame(&mut self) {
        self.reset_block();
        for b in std::mem::take(&mut self.completed_blocks) {
            self.recycle(b);
        }
        self.stats.frames_lost += 1;
        self.lost_frame_pending = true;
    }

    pub fn add_packet(&mut self, pkt: Vec<u8>) -> AddResult {
        let Some(info) = PacketInfo::parse(&pkt) else {
            self.recycle(pkt);
            return AddResult::Rejected;
        };
        if is_before32(info.frame_index, self.current_frame) {
            self.recycle(pkt);
            return AddResult::Rejected;
        }
        let block = info.block_number();
        if info.frame_index == self.current_frame && block < self.block {
            self.recycle(pkt);
            return AddResult::Rejected;
        }

        let new_block =
            !self.active || info.frame_index != self.current_frame || block != self.block;
        if new_block {
            if self.active {
                // The previous block never completed.
                if info.frame_index == self.current_frame {
                    // Same frame, later block arrived before the earlier finished → frame lost.
                    tracing::debug!(
                        frame = self.current_frame,
                        "FEC block incomplete; dropping frame"
                    );
                    self.drop_frame();
                    self.current_frame = self.current_frame.wrapping_add(1);
                    self.block = 0;
                    self.recycle(pkt);
                    return AddResult::Rejected;
                }
                tracing::debug!(
                    frame = self.current_frame,
                    received = self.received,
                    needed = self.data_packets,
                    "frame incomplete"
                );
                self.drop_frame();
            } else if info.frame_index != self.current_frame && !self.completed_blocks.is_empty() {
                self.drop_frame();
            }
            let expected_block = if info.frame_index == self.current_frame {
                self.block
            } else {
                0
            };
            if block != expected_block {
                // Missed the start of this frame entirely.
                self.drop_frame();
                self.current_frame = info.frame_index.wrapping_add(1);
                self.block = 0;
                self.recycle(pkt);
                return AddResult::Rejected;
            }
            if info.frame_index != self.current_frame {
                // Whole frames went missing in between.
                if !self.lost_frame_pending {
                    self.stats.frames_lost +=
                        info.frame_index.wrapping_sub(self.current_frame) as u64;
                }
                self.lost_frame_pending = true;
                for b in std::mem::take(&mut self.completed_blocks) {
                    self.recycle(b);
                }
            }
            self.current_frame = info.frame_index;
            self.block = block;
            self.last_block = info.last_block_number();
            self.data_packets = ((info.fec_info & 0xFFC0_0000) >> 22) as u16;
            let fec_pct = (info.fec_info & 0xFF0) >> 4;
            self.parity_packets = (self.data_packets as u32 * fec_pct).div_ceil(100) as u16;
            self.lowest_seq = info.seq.wrapping_sub(info.fec_index());
            let total = (self.data_packets + self.parity_packets) as usize;
            self.slots.clear();
            self.slots.resize_with(total, || None);
            self.received = 0;
            self.received_data = 0;
            self.active = true;
            self.block_first_header = Some(info);
            if block == 0 {
                self.first_packet_time = std::time::Instant::now();
            }
            self.stats.packets_data += self.data_packets as u64;
            self.stats.packets_parity += self.parity_packets as u64;
        }

        let index = info.seq.wrapping_sub(self.lowest_seq) as usize;
        if index >= self.slots.len() || self.slots[index].is_some() || self.data_packets == 0 {
            self.recycle(pkt);
            return AddResult::Rejected;
        }
        if index < self.data_packets as usize {
            self.received_data += 1;
        }
        self.received += 1;
        self.slots[index] = Some(pkt);

        if self.received < self.data_packets {
            return AddResult::Queued;
        }
        if self.received_data < self.data_packets && !self.recover() {
            return AddResult::Queued;
        }

        // Block complete: move data packets out in order.
        let data = self.data_packets as usize;
        let mut slots = std::mem::take(&mut self.slots);
        for (i, s) in slots.drain(..).enumerate() {
            match s {
                Some(p) if i < data => self.completed_blocks.push(p),
                Some(p) => self.recycle(p),
                None => {}
            }
        }
        self.slots = slots;
        self.active = false;
        self.received = 0;
        self.received_data = 0;

        if self.block < self.last_block {
            self.block += 1;
            return AddResult::Queued;
        }
        let frame = CompletedFrame {
            frame_index: self.current_frame,
            rtp_timestamp: self.block_first_header.map(|h| h.timestamp).unwrap_or(0),
            first_packet_time: self.first_packet_time,
            packets: std::mem::take(&mut self.completed_blocks),
        };
        self.current_frame = self.current_frame.wrapping_add(1);
        self.block = 0;
        AddResult::Frame(frame)
    }

    /// Reed-Solomon reconstruction of missing data packets in the current block.
    fn recover(&mut self) -> bool {
        let ds = self.data_packets as usize;
        let ps = self.parity_packets as usize;
        if ps == 0 {
            return false;
        }
        let shard_len = self.shard_len;
        let present: Vec<bool> = self.slots.iter().map(Option::is_some).collect();
        let pool = &mut self.pool;
        let mut shards: Vec<Vec<u8>> = self
            .slots
            .iter_mut()
            .map(|s| {
                // Missing shards only need a buffer of the right size.
                let mut p = s.take().or_else(|| pool.pop()).unwrap_or_default();
                p.resize(shard_len, 0);
                p
            })
            .collect();
        // Taken before decoding, which leaves the parity shards it used with other contents.
        let first_present = shards
            .iter()
            .zip(&present)
            .find(|(_, p)| **p)
            .map(|(s, _)| s[..RTP_HEADER_LEN].to_vec());
        if let Err(e) = fec::decode(&mut shards, &present, ds, ps) {
            tracing::debug!("FEC recovery failed: {e}");
            for (slot, (shard, was)) in self.slots.iter_mut().zip(shards.into_iter().zip(&present))
            {
                if *was {
                    *slot = Some(shard);
                }
            }
            return false;
        }
        let template = self.block_first_header.expect("active block has a header");
        for (i, (mut shard, was)) in shards.into_iter().zip(present.iter().copied()).enumerate() {
            if !was && i < ds {
                // Restore the RTP / NV header fields the host overwrote in parity shards.
                if let Some(hdr) = &first_present {
                    shard[0] = hdr[0];
                    shard[1] = hdr[1];
                    shard[4..12].copy_from_slice(&hdr[4..12]);
                }
                shard[2..4].copy_from_slice(&self.lowest_seq.wrapping_add(i as u16).to_be_bytes());
                let off = template.data_offset;
                shard[off + 4..off + 8].copy_from_slice(&self.current_frame.to_le_bytes());
                shard[off + 11] = ((self.last_block << 2) | self.block) << 4;
                let flags = shard[off + 8];
                let valid = (i != 0 || flags & FLAG_SOF != 0 || self.block != 0)
                    && (flags & !(FLAG_SOF | FLAG_EOF | FLAG_CONTAINS_PIC_DATA)) == 0;
                if !valid {
                    tracing::debug!(
                        frame = self.current_frame,
                        i,
                        flags,
                        "recovered packet failed validation"
                    );
                }
                self.stats.packets_recovered += 1;
            }
            self.slots[i] = Some(shard);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build a frame the way Sunshine does: data packets, then parity via RS.
    fn make_frame(
        frame: u32,
        seq0: u16,
        payloads: &[Vec<u8>],
        fec_pct: u32,
        packet_size: usize,
    ) -> Vec<Vec<u8>> {
        let ds = payloads.len();
        let ps = (ds as u32 * fec_pct).div_ceil(100) as usize;
        let shard_len = packet_size + 16;
        let mut shards: Vec<Vec<u8>> = Vec::new();
        for (i, p) in payloads.iter().enumerate() {
            let mut pkt = vec![0u8; 16 + NV_HEADER_LEN];
            pkt[0] = 0x90;
            pkt[2..4].copy_from_slice(&(seq0 + i as u16).to_be_bytes());
            pkt[16..20].copy_from_slice(&((i as u32) << 8).to_le_bytes());
            pkt[20..24].copy_from_slice(&frame.to_le_bytes());
            let mut flags = FLAG_CONTAINS_PIC_DATA;
            if i == 0 {
                flags |= FLAG_SOF;
            }
            if i == ds - 1 {
                flags |= FLAG_EOF;
            }
            pkt[24] = flags;
            pkt.extend_from_slice(p);
            pkt.resize(shard_len, 0);
            shards.push(pkt);
        }
        shards.resize(ds + ps, vec![0u8; shard_len]);
        crate::fec::encode(&mut shards, ds, ps).unwrap();
        for (i, s) in shards.iter_mut().enumerate() {
            s[0] = 0x90;
            s[2..4].copy_from_slice(&(seq0 + i as u16).to_be_bytes());
            s[20..24].copy_from_slice(&frame.to_le_bytes());
            let fec_info = ((ds as u32) << 22) | ((i as u32) << 12) | (fec_pct << 4);
            s[28..32].copy_from_slice(&fec_info.to_le_bytes());
            s[27] = 0;
        }
        shards
    }

    #[test]
    fn recovers_lost_packets() {
        let payloads: Vec<Vec<u8>> = (0..10u8).map(|i| vec![i; 100]).collect();
        let pkts = make_frame(1, 100, &payloads, 20, 116);
        let mut q = VideoQueue::new(116);
        let mut out = None;
        for (i, p) in pkts.into_iter().enumerate() {
            if i == 3 || i == 7 {
                continue; // lose two data packets
            }
            if let AddResult::Frame(f) = q.add_packet(p) {
                out = Some(f);
            }
        }
        let f = out.expect("frame should complete via FEC");
        assert_eq!(f.packets.len(), 10);
        for (i, p) in f.packets.iter().enumerate() {
            let info = PacketInfo::parse(p).unwrap();
            assert_eq!(info.seq, 100 + i as u16);
            assert_eq!(&p[32..132], &payloads[i][..]);
        }
        assert_eq!(q.stats.packets_recovered, 2);
    }

    /// With every data packet lost, the restored header fields come from a parity
    /// packet, which decoding then uses as scratch space.
    #[test]
    fn recovers_a_frame_whose_only_data_packet_was_lost() {
        let payloads = vec![vec![7u8; 100]];
        let pkts = make_frame(1, 100, &payloads, 200, 116);
        assert_eq!(pkts.len(), 3);
        let mut q = VideoQueue::new(116);
        let mut out = None;
        for p in pkts.into_iter().skip(1) {
            if let AddResult::Frame(f) = q.add_packet(p) {
                out = Some(f);
            }
        }
        let f = out.expect("frame should complete via FEC");
        assert_eq!(f.packets.len(), 1);
        assert_eq!(f.packets[0][0], 0x90, "the RTP extension bit must survive");
        assert_eq!(PacketInfo::parse(&f.packets[0]).unwrap().seq, 100);
        assert_eq!(&f.packets[0][32..132], &payloads[0][..]);
    }

    #[test]
    fn detects_lost_frame() {
        let payloads: Vec<Vec<u8>> = (0..4u8).map(|i| vec![i; 50]).collect();
        let mut q = VideoQueue::new(66);
        // Frame 1 loses too many packets, frame 2 arrives complete.
        for (i, p) in make_frame(1, 0, &payloads, 25, 66).into_iter().enumerate() {
            if i < 2 {
                q.add_packet(p);
            }
        }
        let mut got = false;
        for p in make_frame(2, 5, &payloads, 25, 66) {
            if let AddResult::Frame(f) = q.add_packet(p) {
                assert_eq!(f.frame_index, 2);
                got = true;
            }
        }
        assert!(got);
        assert!(q.lost_frame_pending);
    }
}
