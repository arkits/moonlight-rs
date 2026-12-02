//! Turns completed frames (ordered RTP packets) into Annex-B access units.

use std::time::Instant;

use moonlight_common::stream_config::VideoFormats;

use super::queue::{CompletedFrame, FLAG_SOF, NV_HEADER_LEN, PacketInfo};
use crate::handshake::AppVersion;

/// One encoded video frame.
#[derive(Debug)]
pub struct AccessUnit {
    pub frame_index: u32,
    /// Annex-B byte stream (start codes included) for H.264/HEVC.
    pub data: Vec<u8>,
    pub is_idr: bool,
    /// 90 kHz RTP timestamp from the host.
    pub rtp_timestamp: u32,
    pub receive_time: Instant,
    /// Host-reported encode latency in 0.1 ms units (Sunshine), if present.
    pub host_latency_100us: Option<u16>,
}

/// Give up on reference-frame invalidation after this many consecutive drops.
const CONSECUTIVE_DROP_LIMIT: u32 = 120;
/// Frame header types (byte 3 of the per-frame header).
const FRAME_IDR: u8 = 2;
const FRAME_INTRA_REFRESH: u8 = 4;
const FRAME_REFS_INVALIDATED: u8 = 5;
const NV_EXTRA_FLAG_LTR: u8 = 0x1;

pub struct Depacketizer {
    format: VideoFormats,
    version: AppVersion,
    /// Host and decoder both support reference frame invalidation.
    rfi: bool,
    next_frame: u32,
    /// First frame after the last one delivered to the decoder.
    start_frame: u32,
    waiting_for_idr: bool,
    waiting_for_rfi: bool,
    idr_seen: bool,
    consecutive_drops: u32,
    last_stream_packet: Option<u32>,
    pub frames_dropped: u64,
}

/// What the host must do so decoding can continue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Recovery {
    /// Send a full keyframe.
    Idr,
    /// Stop referencing frames `start..=end` (reference frame invalidation).
    Rfi { start: u32, end: u32 },
}

impl Recovery {
    fn merge(a: Option<Recovery>, b: Option<Recovery>) -> Option<Recovery> {
        match (a, b) {
            (Some(Recovery::Idr), _) | (_, Some(Recovery::Idr)) => Some(Recovery::Idr),
            (Some(Recovery::Rfi { start, .. }), Some(Recovery::Rfi { end, .. })) => {
                Some(Recovery::Rfi { start, end })
            }
            (x, None) | (None, x) => x,
        }
    }
}

#[derive(Debug, Default)]
pub struct Outcome {
    /// A decodable frame, and whether the host marked it a long-term reference (ACK it).
    pub frame: Option<(AccessUnit, bool)>,
    pub request: Option<Recovery>,
}

impl Depacketizer {
    pub fn new(format: VideoFormats, version: AppVersion, rfi: bool) -> Self {
        Self {
            format,
            version,
            rfi,
            next_frame: 0,
            start_frame: 0,
            waiting_for_idr: true,
            waiting_for_rfi: false,
            idr_seen: false,
            consecutive_drops: 0,
            last_stream_packet: None,
            frames_dropped: 0,
        }
    }

    /// Force a resync on the next IDR (e.g. after a decoder error or queue overflow).
    pub fn require_idr(&mut self) {
        self.waiting_for_idr = true;
        self.waiting_for_rfi = false;
    }

    fn frame_header_len(&self, first_byte: u8) -> usize {
        let v = &self.version;
        if v.at_least(7, 1, 450) {
            if first_byte == 0x01 { 8 } else { 44 }
        } else if v.at_least(7, 1, 446) {
            if first_byte == 0x01 { 8 } else { 41 }
        } else if v.at_least(7, 1, 415) {
            if first_byte == 0x01 { 8 } else { 24 }
        } else if v.at_least(7, 1, 350) {
            8
        } else if v.at_least(7, 1, 320) {
            12
        } else {
            8
        }
    }

    /// Frames up to `end` are unusable: decide between RFI and a full IDR.
    fn on_loss(&mut self, end: u32) -> Recovery {
        self.consecutive_drops += 1;
        if self.consecutive_drops >= CONSECUTIVE_DROP_LIMIT {
            tracing::debug!("consecutive drop limit reached; requesting IDR");
            self.consecutive_drops = 0;
            self.require_idr();
            return Recovery::Idr;
        }
        if self.rfi && self.idr_seen && !self.waiting_for_idr {
            self.waiting_for_rfi = true;
            return Recovery::Rfi {
                start: self.start_frame,
                end,
            };
        }
        self.require_idr();
        Recovery::Idr
    }

    pub fn process(&mut self, frame: &CompletedFrame, lost_before: bool) -> Outcome {
        let mut request = None;
        let gap = self.next_frame != 0 && frame.frame_index != self.next_frame;
        if lost_before || gap {
            tracing::debug!(
                expected = self.next_frame,
                got = frame.frame_index,
                "video frame(s) lost"
            );
            request = Some(self.on_loss(frame.frame_index.wrapping_sub(1)));
        }
        self.next_frame = frame.frame_index.wrapping_add(1);

        let Some((au, header_type, ltr)) = self.assemble(frame) else {
            self.frames_dropped += 1;
            let r = self.on_loss(frame.frame_index);
            return Outcome {
                frame: None,
                request: Recovery::merge(request, Some(r)),
            };
        };
        if self.waiting_for_idr && !au.is_idr {
            self.frames_dropped += 1;
            return Outcome {
                frame: None,
                request: Recovery::merge(request, Some(Recovery::Idr)),
            };
        }
        let recovers =
            au.is_idr || matches!(header_type, FRAME_INTRA_REFRESH | FRAME_REFS_INVALIDATED);
        if self.waiting_for_rfi && !recovers {
            // This frame may reference lost data: drop it and extend the invalidated range.
            self.frames_dropped += 1;
            let r = self.on_loss(frame.frame_index);
            return Outcome {
                frame: None,
                request: Recovery::merge(request, Some(r)),
            };
        }
        if au.is_idr {
            self.idr_seen = true;
        }
        if self.waiting_for_rfi {
            tracing::debug!(
                frame = frame.frame_index,
                header_type,
                "recovered via reference frame invalidation"
            );
        }
        self.waiting_for_idr = false;
        self.waiting_for_rfi = false;
        self.consecutive_drops = 0;
        self.start_frame = frame.frame_index.wrapping_add(1);
        Outcome {
            frame: Some((au, ltr)),
            request,
        }
    }

    /// Concatenate a frame's payloads. Returns `(au, frame header type, is_ltr)`.
    fn assemble(&mut self, frame: &CompletedFrame) -> Option<(AccessUnit, u8, bool)> {
        let mut data = Vec::with_capacity(frame.packets.iter().map(Vec::len).sum());
        let mut host_latency = None;
        let mut header_type = 0u8;
        let mut ltr = false;
        let mut last_payload_len = 0usize;
        let mut header_len = 0usize;
        let av1 = is_av1(self.format);
        let n_packets = frame.packets.len();
        for (i, pkt) in frame.packets.iter().enumerate() {
            let info = PacketInfo::parse(pkt)?;
            let spi = (info.stream_packet_index >> 8) & 0xFF_FFFF;
            if i == 0 && info.flags & FLAG_SOF == 0 {
                return None;
            }
            // Each FEC block of a frame starts with SOF and its stream index skips
            // the previous block's parity packets, so only check within a block.
            if i > 0
                && info.flags & FLAG_SOF == 0
                && self
                    .last_stream_packet
                    .is_some_and(|last| spi != (last + 1) & 0xFF_FFFF)
            {
                return None;
            }
            self.last_stream_packet = Some(spi);
            let mut payload = &pkt[info.data_offset + NV_HEADER_LEN..];
            if i == 0 {
                if payload.len() < 8 {
                    return None;
                }
                header_type = payload[3];
                ltr = info.extra_flags & NV_EXTRA_FLAG_LTR != 0;
                if self.version.is_sunshine() {
                    host_latency = Some(u16::from_le_bytes([payload[1], payload[2]]));
                }
                last_payload_len = u16::from_le_bytes([payload[4], payload[5]]) as usize;
                header_len = self.frame_header_len(payload[0]).min(payload.len());
                payload = &payload[header_len..];
            }
            if av1 && i == n_packets - 1 {
                // AV1 can't tolerate trailing padding; the frame header says how much is real.
                // The length counts the frame header only when this packet also carried it.
                let hdr = if n_packets == 1 { header_len } else { 0 };
                let real = last_payload_len.saturating_sub(hdr);
                if last_payload_len <= hdr || real > payload.len() {
                    return None;
                }
                payload = &payload[..real];
            }
            data.extend_from_slice(payload);
        }
        if !av1 {
            // Remove FEC/packet padding after the final NAL (NALs never end in 0x00).
            while data.last() == Some(&0) {
                data.pop();
            }
        }
        let is_idr = header_type == FRAME_IDR || contains_parameter_sets(&data, self.format);
        let au = AccessUnit {
            frame_index: frame.frame_index,
            data,
            is_idr,
            rtp_timestamp: frame.rtp_timestamp,
            receive_time: frame.first_packet_time,
            host_latency_100us: host_latency,
        };
        Some((au, header_type, ltr))
    }
}

/// Offsets of the byte after each `00 00 01` start code, found lazily. Encoded
/// video has few zero bytes, so the vectorised search skips through it quickly.
fn nal_starts(data: &[u8]) -> impl Iterator<Item = usize> + '_ {
    memchr::memmem::find_iter(data, &[0u8, 0, 1]).map(|i| i + 3)
}

/// Iterate NAL unit payloads (without start codes) of an Annex-B stream.
pub fn nal_units(data: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut starts = nal_starts(data);
    let mut current = starts.next();
    std::iter::from_fn(move || {
        loop {
            let start = current?;
            current = starts.next();
            let end = match current {
                // Strip the next start code (3 or 4 bytes) and any zero padding before it.
                Some(next) => {
                    let mut e = next - 3;
                    while e > start && data[e - 1] == 0 {
                        e -= 1;
                    }
                    e
                }
                None => data.len(),
            };
            if end > start {
                return Some(&data[start..end]);
            }
        }
    })
}

pub fn is_hevc(format: VideoFormats) -> bool {
    format.intersects(
        VideoFormats::H265
            | VideoFormats::H265_MAIN10
            | VideoFormats::H265_REXT8_444
            | VideoFormats::H265_REXT10_444,
    )
}

pub fn is_av1(format: VideoFormats) -> bool {
    format.intersects(
        VideoFormats::AV1_MAIN8
            | VideoFormats::AV1_MAIN10
            | VideoFormats::AV1_HIGH8_444
            | VideoFormats::AV1_HIGH10_444,
    )
}

fn contains_parameter_sets(data: &[u8], format: VideoFormats) -> bool {
    if is_av1(format) {
        return crate::video::av1::obus(data)
            .any(|o| o.obu_type == crate::video::av1::OBU_SEQUENCE_HEADER);
    }
    // Only the NAL headers matter, and parameter sets come before the picture, so
    // stop at the first slice instead of scanning the whole frame for its end.
    let hevc = is_hevc(format);
    for start in nal_starts(data).take(4) {
        let Some(&header) = data.get(start) else { break };
        if hevc {
            match (header >> 1) & 0x3F {
                32..=34 => return true,
                0..=31 => return false,
                _ => {}
            }
        } else {
            match header & 0x1F {
                5 | 7 => return true,
                1..=4 => return false,
                _ => {}
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::video::queue::{FLAG_CONTAINS_PIC_DATA, FLAG_EOF};

    fn packet(spi: u32, flags: u8, payload: &[u8]) -> Vec<u8> {
        let mut p = vec![0u8; 16 + NV_HEADER_LEN];
        p[0] = 0x90;
        p[16..20].copy_from_slice(&(spi << 8).to_le_bytes());
        p[24] = flags;
        p.extend_from_slice(payload);
        p
    }

    fn hevc_frame(index: u32, spi: u32, header_type: u8, nal: u8) -> CompletedFrame {
        let mut payload = vec![0x01, 0, 0, header_type, 0, 0, 0, 0];
        payload.extend_from_slice(&[0, 0, 0, 1, nal, 0x01, 0xAB]);
        CompletedFrame {
            frame_index: index,
            rtp_timestamp: 0,
            first_packet_time: Instant::now(),
            packets: vec![packet(
                spi,
                FLAG_SOF | FLAG_EOF | FLAG_CONTAINS_PIC_DATA,
                &payload,
            )],
        }
    }

    #[test]
    fn rfi_recovers_without_idr() {
        let ver = AppVersion::parse("7.1.431.-1");
        let mut d = Depacketizer::new(VideoFormats::H265, ver, true);
        const VPS: u8 = 32 << 1;
        const TRAIL: u8 = 1 << 1;
        assert!(d.process(&hevc_frame(1, 0, 2, VPS), false).frame.is_some()); // IDR
        assert!(
            d.process(&hevc_frame(2, 1, 1, TRAIL), false)
                .frame
                .is_some()
        );
        // Frames 3-4 lost; frame 5 is an ordinary P-frame → dropped, RFI for 3..=5.
        let o = d.process(&hevc_frame(5, 4, 1, TRAIL), false);
        assert!(o.frame.is_none());
        assert_eq!(o.request, Some(Recovery::Rfi { start: 3, end: 5 }));
        // Another dependent frame extends the range.
        let o = d.process(&hevc_frame(6, 5, 1, TRAIL), false);
        assert_eq!(o.request, Some(Recovery::Rfi { start: 3, end: 6 }));
        // The host's refs-invalidated P-frame resumes decoding with no IDR.
        let o = d.process(&hevc_frame(7, 6, 5, TRAIL), false);
        assert!(o.frame.is_some() && o.request.is_none());
        assert!(
            d.process(&hevc_frame(8, 7, 1, TRAIL), false)
                .frame
                .is_some()
        );
    }

    #[test]
    fn without_rfi_waits_for_idr() {
        let ver = AppVersion::parse("7.1.431.-1");
        let mut d = Depacketizer::new(VideoFormats::H265, ver, false);
        assert!(
            d.process(&hevc_frame(1, 0, 2, 32 << 1), false)
                .frame
                .is_some()
        );
        let o = d.process(&hevc_frame(3, 2, 5, 1 << 1), false);
        assert!(o.frame.is_none());
        assert_eq!(o.request, Some(Recovery::Idr));
        assert!(
            d.process(&hevc_frame(4, 3, 2, 32 << 1), false)
                .frame
                .is_some()
        );
    }

    #[test]
    fn av1_trims_last_packet_padding() {
        let ver = AppVersion::parse("7.1.431.-1");
        let mut d = Depacketizer::new(VideoFormats::AV1_MAIN8, ver, false);
        // 8-byte frame header: 0x01, latency, type=2 (IDR), last payload len = 3 (LE16)
        let mut first = vec![0x01, 0, 0, 2, 3, 0, 0, 0];
        first.extend_from_slice(&[0xAA; 16]);
        let mut last = vec![0xBB, 0xBB, 0xBB];
        last.extend_from_slice(&[0; 13]); // FEC padding
        let frame = CompletedFrame {
            frame_index: 1,
            rtp_timestamp: 0,
            first_packet_time: Instant::now(),
            packets: vec![
                packet(0, FLAG_SOF | FLAG_CONTAINS_PIC_DATA, &first),
                packet(1, FLAG_EOF | FLAG_CONTAINS_PIC_DATA, &last),
            ],
        };
        let Some((au, _)) = d.process(&frame, false).frame else {
            panic!("frame dropped")
        };
        assert_eq!(au.data.len(), 16 + 3);
        assert!(au.is_idr);
    }

    #[test]
    fn splits_nals() {
        let data = [
            0, 0, 0, 1, 0x67, 1, 2, 0, 0, 1, 0x68, 3, 0, 0, 0, 1, 0x65, 9, 9,
        ];
        let nals: Vec<&[u8]> = nal_units(&data).collect();
        assert_eq!(
            nals,
            vec![&[0x67, 1, 2][..], &[0x68, 3][..], &[0x65, 9, 9][..]]
        );
        assert!(contains_parameter_sets(&data, VideoFormats::H264));
    }

    /// The original eager scanner, as the reference for the lazy one.
    fn nal_units_reference(data: &[u8]) -> Vec<&[u8]> {
        let mut starts = Vec::new();
        let mut i = 0;
        while i + 3 <= data.len() {
            if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
                starts.push(i + 3);
                i += 3;
            } else {
                i += 1;
            }
        }
        let ends: Vec<usize> = starts
            .iter()
            .skip(1)
            .map(|&s| {
                let mut e = s - 3;
                while e > 0 && data[e - 1] == 0 {
                    e -= 1;
                }
                e
            })
            .chain(std::iter::once(data.len()))
            .collect();
        starts.into_iter().zip(ends).filter(|(s, e)| e > s).map(|(s, e)| &data[s..e]).collect()
    }

    #[test]
    fn lazy_nal_scan_matches_the_reference() {
        use rand::{Rng, SeedableRng};
        let mut rng = rand::rngs::StdRng::seed_from_u64(11);
        for round in 0..2000 {
            // Mostly zeros and ones, so start codes, padding and empty NALs are common.
            let len = rng.gen_range(0..200);
            let data: Vec<u8> = (0..len).map(|_| if rng.gen_bool(0.7) { rng.gen_range(0..2) } else { rng.r#gen() }).collect();
            assert_eq!(nal_units(&data).collect::<Vec<_>>(), nal_units_reference(&data), "round {round}: {data:?}");
        }
    }

    #[test]
    fn finds_parameter_sets_without_scanning_past_the_first_slice() {
        let h264 = |types: &[u8]| types.iter().flat_map(|t| [0, 0, 0, 1, *t, 0xFF, 0xFF]).collect::<Vec<u8>>();
        assert!(contains_parameter_sets(&h264(&[0x09, 0x67, 0x68, 0x65]), VideoFormats::H264), "AUD, SPS, PPS, IDR");
        assert!(contains_parameter_sets(&h264(&[0x65]), VideoFormats::H264), "bare IDR slice");
        assert!(!contains_parameter_sets(&h264(&[0x09, 0x06, 0x41, 0x41]), VideoFormats::H264), "AUD, SEI, P slices");
        assert!(!contains_parameter_sets(&h264(&[0x41, 0x67]), VideoFormats::H264), "nothing counts after a slice");
        assert!(!contains_parameter_sets(&[0, 0, 1], VideoFormats::H264), "start code at the very end");
        let hevc = |types: &[u8]| types.iter().flat_map(|t| [0, 0, 0, 1, t << 1, 1, 0xFF]).collect::<Vec<u8>>();
        assert!(contains_parameter_sets(&hevc(&[35, 32, 33, 34, 19]), VideoFormats::H265), "AUD, VPS, SPS, PPS, IDR");
        assert!(!contains_parameter_sets(&hevc(&[35, 39, 1]), VideoFormats::H265), "AUD, SEI, P slice");
    }
}
