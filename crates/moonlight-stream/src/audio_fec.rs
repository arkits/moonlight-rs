//! Audio reordering + Reed-Solomon recovery (port of the idea behind
//! moonlight-common-c `RtpAudioQueue`).
//!
//! The host groups audio packets in blocks of 4 (`base = seq / 4 * 4`) and
//! sends 2 parity packets (RTP payload type 127) per block. Packets that arrive
//! in order are released immediately; a gap is held for up to
//! [`OOS_WAIT`] so FEC or a late packet can fill it, after which the missing
//! packet is reported as lost (the decoder conceals it).

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use crate::fec;

pub const PT_AUDIO: u8 = 97;
pub const PT_FEC: u8 = 127;
const DATA_SHARDS: usize = 4;
const FEC_SHARDS: usize = 2;
const RTP_HEADER: usize = 12;
const FEC_HEADER: usize = 12;
const OOS_WAIT: Duration = Duration::from_millis(10);
/// Never hold more than this many packets waiting on a gap.
const MAX_AHEAD: u16 = 16;

#[derive(Default)]
struct Block {
    data: [Option<Vec<u8>>; DATA_SHARDS],
    /// Already handed to the decoder (data kept for recovering siblings).
    played: [bool; DATA_SHARDS],
    fec: [Option<Vec<u8>>; FEC_SHARDS],
    size: Option<usize>,
}

#[derive(Debug, Default, Clone, Copy)]
pub struct AudioFecStats {
    pub recovered: u64,
    pub lost: u64,
}

pub struct AudioFecQueue {
    next_seq: Option<u16>,
    blocks: BTreeMap<u16, Block>,
    gap_since: Option<Instant>,
    pub stats: AudioFecStats,
}

/// `seq` a before `b` (16-bit wrapping).
fn before(a: u16, b: u16) -> bool {
    a.wrapping_sub(b) > u16::MAX / 2
}

impl Default for AudioFecQueue {
    fn default() -> Self {
        Self::new()
    }
}

impl AudioFecQueue {
    pub fn new() -> Self {
        Self {
            next_seq: None,
            blocks: BTreeMap::new(),
            gap_since: None,
            stats: AudioFecStats::default(),
        }
    }

    /// Feed one RTP packet; returns `(seq, payload)` ready to decode in order
    /// (`None` payload = lost, conceal it).
    pub fn push(&mut self, pkt: &[u8], now: Instant) -> Vec<(u16, Option<Vec<u8>>)> {
        if pkt.len() <= RTP_HEADER {
            return Vec::new();
        }
        let pt = pkt[1] & 0x7F;
        match pt {
            PT_AUDIO => {
                let seq = u16::from_be_bytes([pkt[2], pkt[3]]);
                let next = *self.next_seq.get_or_insert(seq);
                if before(seq, next) {
                    return Vec::new(); // late duplicate / already concealed
                }
                let base = seq / DATA_SHARDS as u16 * DATA_SHARDS as u16;
                let block = self.blocks.entry(base).or_default();
                let payload = &pkt[RTP_HEADER..];
                if block.size.is_some_and(|s| s != payload.len()) {
                    // Variable-size packets can't be FEC-protected; just pass data through.
                    block.size = None;
                }
                block.size.get_or_insert(payload.len());
                block.data[(seq - base) as usize] = Some(payload.to_vec());
                self.try_recover(base);
            }
            PT_FEC => {
                if pkt.len() <= RTP_HEADER + FEC_HEADER {
                    return Vec::new();
                }
                let h = &pkt[RTP_HEADER..RTP_HEADER + FEC_HEADER];
                let index = h[0] as usize;
                let base = u16::from_be_bytes([h[2], h[3]]);
                if index >= FEC_SHARDS || base % DATA_SHARDS as u16 != 0 {
                    return Vec::new();
                }
                if self
                    .next_seq
                    .is_some_and(|n| before(base.wrapping_add(DATA_SHARDS as u16 - 1), n))
                {
                    return Vec::new(); // block already fully played
                }
                let block = self.blocks.entry(base).or_default();
                block.fec[index] = Some(pkt[RTP_HEADER + FEC_HEADER..].to_vec());
                self.try_recover(base);
            }
            _ => return Vec::new(),
        }
        self.drain(now)
    }

    fn try_recover(&mut self, base: u16) {
        let Some(block) = self.blocks.get_mut(&base) else {
            return;
        };
        let have_data = block.data.iter().filter(|d| d.is_some()).count();
        let have_fec = block.fec.iter().filter(|d| d.is_some()).count();
        if have_data == DATA_SHARDS || have_data + have_fec < DATA_SHARDS {
            return;
        }
        let Some(size) = block
            .size
            .or_else(|| block.fec.iter().flatten().next().map(Vec::len))
        else {
            return;
        };
        if block.fec.iter().flatten().any(|f| f.len() != size) {
            return;
        }
        let mut present = Vec::with_capacity(DATA_SHARDS + FEC_SHARDS);
        let mut shards: Vec<Vec<u8>> = Vec::with_capacity(DATA_SHARDS + FEC_SHARDS);
        for s in block.data.iter().chain(block.fec.iter()) {
            present.push(s.is_some());
            shards.push(s.clone().unwrap_or_else(|| vec![0; size]));
        }
        if fec::decode_with(
            fec::Matrix::Fixed(&fec::AUDIO_PARITY),
            &mut shards,
            &present,
            DATA_SHARDS,
            FEC_SHARDS,
        )
        .is_ok()
        {
            for (i, shard) in shards.into_iter().take(DATA_SHARDS).enumerate() {
                if block.data[i].is_none() {
                    block.data[i] = Some(shard);
                    self.stats.recovered += 1;
                }
            }
        }
    }

    fn drain(&mut self, now: Instant) -> Vec<(u16, Option<Vec<u8>>)> {
        let mut out = Vec::new();
        let Some(mut next) = self.next_seq else {
            return out;
        };
        loop {
            let base = next / DATA_SHARDS as u16 * DATA_SHARDS as u16;
            let idx = (next - base) as usize;
            let ready = self.blocks.get_mut(&base).and_then(|b| {
                let d = b.data[idx].clone()?;
                b.played[idx] = true;
                Some(d)
            });
            match ready {
                Some(p) => {
                    out.push((next, Some(p)));
                    self.gap_since = None;
                }
                None => {
                    // Is anything buffered beyond the gap?
                    let newest = self.newest_seq();
                    let Some(newest) = newest.filter(|&n| before(next, n)) else {
                        break;
                    };
                    let since = *self.gap_since.get_or_insert(now);
                    if now.duration_since(since) < OOS_WAIT && newest.wrapping_sub(next) < MAX_AHEAD
                    {
                        break;
                    }
                    out.push((next, None));
                    self.stats.lost += 1;
                    self.gap_since = Some(now); // each further missing packet gets its own wait
                }
            }
            next = next.wrapping_add(1);
            if next % DATA_SHARDS as u16 == 0 {
                self.blocks.remove(&base);
            }
        }
        self.next_seq = Some(next);
        // Bound memory if the stream jumps.
        while self.blocks.len() > 32 {
            let k = *self.blocks.keys().next().unwrap();
            self.blocks.remove(&k);
        }
        out
    }

    fn newest_seq(&self) -> Option<u16> {
        self.blocks
            .iter()
            .flat_map(|(base, b)| {
                b.data
                    .iter()
                    .enumerate()
                    .filter(|(_, d)| d.is_some())
                    .map(move |(i, _)| base.wrapping_add(i as u16))
            })
            .max_by(|a, b| {
                if before(*a, *b) {
                    std::cmp::Ordering::Less
                } else {
                    std::cmp::Ordering::Greater
                }
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data_pkt(seq: u16, payload: &[u8]) -> Vec<u8> {
        let mut p = vec![0x80, PT_AUDIO];
        p.extend_from_slice(&seq.to_be_bytes());
        p.extend_from_slice(&[0; 8]);
        p.extend_from_slice(payload);
        p
    }

    fn fec_pkts(base: u16, payloads: &[Vec<u8>]) -> Vec<Vec<u8>> {
        let mut shards: Vec<Vec<u8>> = payloads.to_vec();
        shards.resize(DATA_SHARDS + FEC_SHARDS, vec![0; payloads[0].len()]);
        fec::encode_with(
            fec::Matrix::Fixed(&fec::AUDIO_PARITY),
            &mut shards,
            DATA_SHARDS,
            FEC_SHARDS,
        )
        .unwrap();
        (0..FEC_SHARDS)
            .map(|i| {
                let mut p = vec![0x80, PT_FEC, 0, 0];
                p.extend_from_slice(&[0; 8]);
                p.push(i as u8);
                p.push(PT_AUDIO);
                p.extend_from_slice(&base.to_be_bytes());
                p.extend_from_slice(&[0; 8]);
                p.extend_from_slice(&shards[DATA_SHARDS + i]);
                p
            })
            .collect()
    }

    #[test]
    fn in_order_passthrough() {
        let mut q = AudioFecQueue::new();
        let t = Instant::now();
        for s in 100..104u16 {
            let out = q.push(&data_pkt(s, &[s as u8; 10]), t);
            assert_eq!(out, vec![(s, Some(vec![s as u8; 10]))]);
        }
    }

    #[test]
    fn recovers_lost_packet_with_fec() {
        let mut q = AudioFecQueue::new();
        let t = Instant::now();
        let payloads: Vec<Vec<u8>> = (0..4u8).map(|i| vec![i * 7 + 1; 20]).collect();
        let mut out = Vec::new();
        out.extend(q.push(&data_pkt(200, &payloads[0]), t));
        // 201 lost
        out.extend(q.push(&data_pkt(202, &payloads[2]), t));
        out.extend(q.push(&data_pkt(203, &payloads[3]), t));
        for f in fec_pkts(200, &payloads) {
            out.extend(q.push(&f, t));
        }
        let got: Vec<_> = out.into_iter().map(|(_, p)| p).collect();
        assert_eq!(got, payloads.iter().cloned().map(Some).collect::<Vec<_>>());
        assert_eq!(q.stats.recovered, 1);
    }

    #[test]
    fn conceals_after_timeout() {
        let mut q = AudioFecQueue::new();
        let t = Instant::now();
        assert_eq!(q.push(&data_pkt(300, &[1]), t).len(), 1);
        assert!(q.push(&data_pkt(302, &[3]), t).is_empty()); // waiting on 301
        let out = q.push(&data_pkt(303, &[4]), t + Duration::from_millis(15));
        assert_eq!(
            out,
            vec![(301, None), (302, Some(vec![3])), (303, Some(vec![4]))]
        );
        assert_eq!(q.stats.lost, 1);
    }
}
