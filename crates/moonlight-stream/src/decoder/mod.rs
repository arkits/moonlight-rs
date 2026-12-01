//! Platform decoders and the hand-off of decoded frames to the renderer.

#[cfg(any(feature = "ffmpeg", not(target_os = "macos")))]
pub mod ffmpeg;
#[cfg(target_os = "macos")]
pub mod videotoolbox;

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

/// An owned (retained) `CVPixelBufferRef` (macOS).
#[cfg(target_os = "macos")]
pub struct PixelBuffer(pub(crate) *mut std::ffi::c_void);

// CoreVideo buffers are reference counted and safe to pass between threads.
#[cfg(target_os = "macos")]
unsafe impl Send for PixelBuffer {}
#[cfg(target_os = "macos")]
unsafe impl Sync for PixelBuffer {}

/// Decoded picture, in whichever form the decoder produces most cheaply.
pub enum FrameImage {
    /// GPU-resident NV12 surface (VideoToolbox) — rendered zero-copy.
    #[cfg(target_os = "macos")]
    PixelBuffer(PixelBuffer),
    /// CPU BGRA pixels, tightly packed (`width * 4` bytes per row).
    Bgra(Vec<u8>),
    /// CPU NV12: `height` rows of luma, `height / 2` rows of interleaved CbCr.
    Nv12 {
        y: Vec<u8>,
        y_stride: u32,
        uv: Vec<u8>,
        uv_stride: u32,
    },
    /// A decoder surface on the renderer's D3D11 device (zero-copy): an NV12
    /// `ID3D11Texture2D*` slice, kept alive by `owner`.
    #[cfg(target_os = "windows")]
    D3d11 {
        texture: usize,
        array_index: u32,
        owner: Box<dyn Send + Sync>,
    },
}

pub struct DecodedFrame {
    pub image: FrameImage,
    pub frame_index: u32,
    pub width: u32,
    pub height: u32,
    pub decoded_at: Instant,
}

/// Mailbox between the decoder and the renderer, which takes one frame per
/// display refresh.
///
/// - **Latest** (`pacing = false`): only the newest frame is kept. Lowest latency,
///   but when network jitter lands two frames inside one refresh interval the
///   first is never shown — a visible stutter.
/// - **Paced** (default): up to one extra frame waits for the next refresh, so a
///   jittery pair is shown on consecutive refreshes. Adds at most one refresh of
///   latency, and only while frames are arriving in bursts.
pub struct FrameSink {
    queue: Mutex<std::collections::VecDeque<DecodedFrame>>,
    pacing: std::sync::atomic::AtomicBool,
    pub frames_presented: AtomicU64,
    /// Frames decoded but never shown.
    pub frames_replaced: AtomicU64,
}

impl Default for FrameSink {
    fn default() -> Self {
        Self {
            queue: Mutex::new(std::collections::VecDeque::with_capacity(4)),
            pacing: std::sync::atomic::AtomicBool::new(true),
            frames_presented: AtomicU64::new(0),
            frames_replaced: AtomicU64::new(0),
        }
    }
}

impl FrameSink {
    /// Paced (true, default) or latest-frame (false) presentation.
    pub fn set_pacing(&self, on: bool) {
        self.pacing.store(on, Ordering::Relaxed);
    }

    pub fn push(&self, frame: DecodedFrame) {
        let mut q = self.queue.lock().unwrap();
        q.push_back(frame);
        // Hard cap: never queue more than two refreshes' worth.
        while q.len() > 3 {
            q.pop_front();
            self.frames_replaced.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// The frame to show at this refresh, if any.
    pub fn take(&self) -> Option<DecodedFrame> {
        let mut q = self.queue.lock().unwrap();
        // Keep at most one frame in reserve after this one (paced), or none (latest).
        let reserve = if self.pacing.load(Ordering::Relaxed) { 1 } else { 0 };
        while q.len() > 1 + reserve {
            q.pop_front();
            self.frames_replaced.fetch_add(1, Ordering::Relaxed);
        }
        let f = q.pop_front();
        if f.is_some() {
            self.frames_presented.fetch_add(1, Ordering::Relaxed);
        }
        f
    }
}

#[cfg(test)]
mod sink_tests {
    use super::*;

    fn frame(i: u32) -> DecodedFrame {
        DecodedFrame { image: FrameImage::Bgra(Vec::new()), frame_index: i, width: 1, height: 1, decoded_at: Instant::now() }
    }

    #[test]
    fn paced_sink_shows_a_burst_on_consecutive_refreshes() {
        let sink = FrameSink::default();
        // Two frames land inside one refresh interval (network jitter)…
        sink.push(frame(1));
        sink.push(frame(2));
        // …both get shown, one per refresh, none dropped.
        assert_eq!(sink.take().map(|f| f.frame_index), Some(1));
        assert_eq!(sink.take().map(|f| f.frame_index), Some(2));
        assert!(sink.take().is_none());
        assert_eq!(sink.frames_replaced.load(Ordering::Relaxed), 0);
        // A longer backlog is trimmed to one frame in reserve.
        for i in 3..7 {
            sink.push(frame(i));
        }
        assert_eq!(sink.take().map(|f| f.frame_index), Some(5));
        assert_eq!(sink.take().map(|f| f.frame_index), Some(6));
    }

    #[test]
    fn latest_sink_keeps_only_the_newest() {
        let sink = FrameSink::default();
        sink.set_pacing(false);
        sink.push(frame(1));
        sink.push(frame(2));
        assert_eq!(sink.take().map(|f| f.frame_index), Some(2));
        assert_eq!(sink.frames_replaced.load(Ordering::Relaxed), 1);
    }
}
