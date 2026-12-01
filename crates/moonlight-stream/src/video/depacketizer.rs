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
                let hl = self.frame_header_len(payload[0]).min(payload.len());
                payload = &payload[hl..];
            }
            data.extend_from_slice(payload);
        }
        // Remove FEC/packet padding after the final NAL.
        while data.last() == Some(&0) {
            data.pop();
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

fn contains_parameter_sets(data: &[u8], format: VideoFormats) -> bool {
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
