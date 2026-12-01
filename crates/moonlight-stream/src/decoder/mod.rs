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

/// Single-slot "latest frame" mailbox between the decoder and the renderer.
/// The renderer always shows the newest frame; stale ones are dropped, which
/// keeps latency at most one display refresh behind decode.
#[derive(Default)]
pub struct FrameSink {
    latest: Mutex<Option<DecodedFrame>>,
    pub frames_presented: AtomicU64,
    pub frames_replaced: AtomicU64,
}

impl FrameSink {
    pub fn push(&self, frame: DecodedFrame) {
        if self.latest.lock().unwrap().replace(frame).is_some() {
            self.frames_replaced.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Take the newest frame, if one arrived since the last call.
    pub fn take(&self) -> Option<DecodedFrame> {
        let f = self.latest.lock().unwrap().take();
        if f.is_some() {
            self.frames_presented.fetch_add(1, Ordering::Relaxed);
        }
        f
    }
}
