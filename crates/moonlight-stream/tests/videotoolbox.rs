//! Decode real H.264 / HEVC / AV1 streams with VideoToolbox (macOS only).
#![cfg(target_os = "macos")]

use std::sync::Arc;
use std::time::Instant;

use moonlight_stream::decoder::FrameSink;
use moonlight_stream::decoder::videotoolbox::{VideoToolboxDecoder, supported_formats};
use moonlight_stream::video::av1;
use moonlight_stream::{AccessUnit, VideoDecoder, VideoFormats};

/// Split an Annex-B stream at access unit delimiters.
fn split_annexb(data: &[u8], is_aud: impl Fn(u8) -> bool) -> Vec<Vec<u8>> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 4 < data.len() {
        if data[i..i + 3] == [0, 0, 1] && is_aud(data[i + 3]) {
            starts.push(if i > 0 && data[i - 1] == 0 { i - 1 } else { i });
        }
        i += 1;
    }
    starts.push(data.len());
    starts
        .windows(2)
        .map(|w| data[w[0]..w[1]].to_vec())
        .collect()
}

fn split_av1(data: &[u8]) -> Vec<Vec<u8>> {
    let mut out: Vec<Vec<u8>> = Vec::new();
    for obu in av1::obus(data) {
        if obu.obu_type == av1::OBU_TEMPORAL_DELIMITER || out.is_empty() {
            out.push(Vec::new());
        }
        out.last_mut().unwrap().extend_from_slice(obu.raw);
    }
    out
}

fn in_virtual_machine() -> bool {
    std::process::Command::new("sysctl")
        .args(["-n", "kern.hv_vmm_present"])
        .output()
        .is_ok_and(|o| o.stdout.trim_ascii() == b"1")
}

fn run(format: VideoFormats, aus: Vec<Vec<u8>>) {
    let sink = Arc::new(FrameSink::default());
    let mut dec = VideoToolboxDecoder::new(sink.clone());
    dec.setup(format, 320, 240, 30).unwrap();
    let mut decoded = 0;
    for (i, data) in aus.into_iter().enumerate() {
        let au = AccessUnit {
            frame_index: i as u32 + 1,
            data,
            is_idr: i == 0,
            rtp_timestamp: i as u32 * 3000,
            receive_time: Instant::now(),
            host_latency_100us: None,
        };
        assert!(dec.decode(&au), "{format:?}: frame {i} failed to decode");
        if let Some(f) = sink.take() {
            assert_eq!((f.width, f.height), (320, 240));
            decoded += 1;
        }
    }
    assert!(decoded >= 5, "{format:?}: only {decoded} frames came out");
}

#[test]
fn decodes_h264() {
    let data = include_bytes!("fixtures/h264.annexb");
    run(VideoFormats::H264, split_annexb(data, |h| h & 0x1F == 9));
}

#[test]
fn decodes_hevc() {
    if !supported_formats().contains(VideoFormats::H265) {
        return;
    }
    let data = include_bytes!("fixtures/hevc.annexb");
    run(
        VideoFormats::H265,
        split_annexb(data, |h| (h >> 1) & 0x3F == 35),
    );
}

#[test]
fn decodes_av1() {
    if !supported_formats().contains(VideoFormats::AV1_MAIN8) {
        eprintln!("no AV1 hardware decoder; skipping");
        return;
    }
    // GitHub's macOS runners are VMs whose paravirtualized GPU reports AV1
    // hardware decode but then fails every frame.
    if in_virtual_machine() {
        eprintln!("AV1 decode is unreliable in a VM; skipping");
        return;
    }
    let data = include_bytes!("fixtures/av1.obu");
    run(VideoFormats::AV1_MAIN8, split_av1(data));
}
