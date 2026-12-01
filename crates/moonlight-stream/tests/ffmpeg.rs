//! Decode real H.264 / HEVC / AV1 streams with the FFmpeg decoder (software and hardware).
#![cfg(any(feature = "ffmpeg", not(target_os = "macos")))]

use std::sync::Arc;
use std::time::Instant;

use moonlight_stream::decoder::ffmpeg::{FfmpegDecoder, Output};
use moonlight_stream::decoder::{FrameImage, FrameSink};
use moonlight_stream::video::av1;
use moonlight_stream::{AccessUnit, VideoDecoder, VideoFormats};

fn split_annexb(data: &[u8], is_aud: impl Fn(u8) -> bool) -> Vec<Vec<u8>> {
    let mut starts = Vec::new();
    for i in 0..data.len().saturating_sub(4) {
        if data[i..i + 3] == [0, 0, 1] && is_aud(data[i + 3]) {
            starts.push(if i > 0 && data[i - 1] == 0 { i - 1 } else { i });
        }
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

fn run(format: VideoFormats, aus: Vec<Vec<u8>>, hw: bool) {
    run_output(format, aus.clone(), hw, Output::Bgra);
    run_output(format, aus, hw, Output::Nv12);
}

fn run_output(format: VideoFormats, aus: Vec<Vec<u8>>, hw: bool, output: Output) {
    let sink = Arc::new(FrameSink::default());
    let mut dec = FfmpegDecoder::with_output(sink.clone(), hw, output);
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
        assert!(dec.decode(&au), "{format:?} hw={hw}: frame {i} failed");
        if let Some(f) = sink.take() {
            assert_eq!((f.width, f.height), (320, 240));
            match &f.image {
                FrameImage::Bgra(px) => {
                    assert_eq!(px.len(), 320 * 240 * 4);
                    // testsrc is colourful: the frame must not be uniformly black.
                    assert!(px.chunks(4).any(|p| p[0] > 64 || p[1] > 64 || p[2] > 64));
                }
                FrameImage::Nv12 {
                    y,
                    y_stride,
                    uv,
                    uv_stride,
                } => {
                    assert_eq!((*y_stride, *uv_stride), (320, 320));
                    assert_eq!((y.len(), uv.len()), (320 * 240, 320 * 120));
                    // Chroma must vary (colour bars), not sit at neutral grey.
                    assert!(uv.iter().any(|&c| !(110..=146).contains(&c)));
                }
                #[allow(unreachable_patterns)]
                _ => panic!("unexpected frame type for {output:?}"),
            }
            decoded += 1;
        }
    }
    assert!(decoded >= 5, "{format:?} hw={hw}: only {decoded} frames");
}

#[test]
fn software_and_hardware() {
    let h264 = || split_annexb(include_bytes!("fixtures/h264.annexb"), |h| h & 0x1F == 9);
    let hevc = || {
        split_annexb(include_bytes!("fixtures/hevc.annexb"), |h| {
            (h >> 1) & 0x3F == 35
        })
    };
    let av1 = || split_av1(include_bytes!("fixtures/av1.obu"));
    for hw in [false, true] {
        run(VideoFormats::H264, h264(), hw);
        run(VideoFormats::H265, hevc(), hw);
        if FfmpegDecoder::supported_formats().contains(VideoFormats::AV1_MAIN8) {
            run(VideoFormats::AV1_MAIN8, av1(), hw);
        }
    }
}
