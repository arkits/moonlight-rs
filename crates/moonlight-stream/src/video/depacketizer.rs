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

pub struct Depacketizer {
    format: VideoFormats,
    version: AppVersion,
    next_frame: u32,
    waiting_for_idr: bool,
    last_stream_packet: Option<u32>,
    pub frames_dropped: u64,
}

pub enum DepacketizeResult {
    Frame(AccessUnit),
    /// Frame dropped; an IDR must be requested.
    NeedIdr,
    Dropped,
}

impl Depacketizer {
    pub fn new(format: VideoFormats, version: AppVersion) -> Self {
        Self {
            format,
            version,
            next_frame: 0,
            waiting_for_idr: true,
            last_stream_packet: None,
            frames_dropped: 0,
        }
    }

    /// Force a resync on the next IDR (e.g. after a decoder error or queue loss).
    pub fn require_idr(&mut self) {
        self.waiting_for_idr = true;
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

    pub fn process(&mut self, frame: &CompletedFrame, lost_before: bool) -> DepacketizeResult {
        if lost_before || (self.next_frame != 0 && frame.frame_index != self.next_frame) {
            self.waiting_for_idr = true;
        }
        self.next_frame = frame.frame_index.wrapping_add(1);

        let mut data = Vec::with_capacity(frame.packets.iter().map(Vec::len).sum());
        let mut host_latency = None;
        let mut header_type = 0u8;
        let mut last_payload_len = 0usize;
        let mut header_len = 0usize;
        let av1 = is_av1(self.format);
        let n_packets = frame.packets.len();
        for (i, pkt) in frame.packets.iter().enumerate() {
            let Some(info) = PacketInfo::parse(pkt) else {
                return self.drop_frame();
            };
            let spi = (info.stream_packet_index >> 8) & 0xFF_FFFF;
            if i == 0 && info.flags & FLAG_SOF == 0 {
                return self.drop_frame();
            }
            if i > 0
                && self
                    .last_stream_packet
                    .is_some_and(|last| spi != (last + 1) & 0xFF_FFFF)
            {
                return self.drop_frame();
            }
            self.last_stream_packet = Some(spi);
            let mut payload = &pkt[info.data_offset + NV_HEADER_LEN..];
            if i == 0 {
                if payload.len() < 8 {
                    return self.drop_frame();
                }
                header_type = payload[3];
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
                    return self.drop_frame();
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

        let is_idr = header_type == 2 || contains_parameter_sets(&data, self.format);
        if self.waiting_for_idr && !is_idr {
            self.frames_dropped += 1;
            return DepacketizeResult::NeedIdr;
        }
        self.waiting_for_idr = false;
        DepacketizeResult::Frame(AccessUnit {
            frame_index: frame.frame_index,
            data,
            is_idr,
            rtp_timestamp: frame.rtp_timestamp,
            receive_time: frame.first_packet_time,
            host_latency_100us: host_latency,
        })
    }

    fn drop_frame(&mut self) -> DepacketizeResult {
        self.frames_dropped += 1;
        self.waiting_for_idr = true;
        DepacketizeResult::NeedIdr
    }
}

/// Iterate NAL unit payloads (without start codes) of an Annex-B stream.
pub fn nal_units(data: &[u8]) -> impl Iterator<Item = &[u8]> {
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
            // Strip the start code (3 or 4 bytes) and any zero padding before it.
            let mut e = s - 3;
            while e > 0 && data[e - 1] == 0 {
                e -= 1;
            }
            e
        })
        .chain(std::iter::once(data.len()))
        .collect();
    starts
        .into_iter()
        .zip(ends)
        .filter(|(s, e)| e > s)
        .map(move |(s, e)| &data[s..e])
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
    let hevc = is_hevc(format);
    nal_units(data).take(4).any(|nal| {
        if hevc {
            matches!((nal[0] >> 1) & 0x3F, 32..=34)
        } else {
            matches!(nal[0] & 0x1F, 5 | 7)
        }
    })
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

    #[test]
    fn av1_trims_last_packet_padding() {
        let ver = AppVersion::parse("7.1.431.-1");
        let mut d = Depacketizer::new(VideoFormats::AV1_MAIN8, ver);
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
        let DepacketizeResult::Frame(au) = d.process(&frame, false) else {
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
}
