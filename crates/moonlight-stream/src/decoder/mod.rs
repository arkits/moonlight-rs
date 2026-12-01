//! Platform decoders and the hand-off of decoded frames to the renderer.

#[cfg(target_os = "macos")]
pub mod videotoolbox;

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

/// An owned (retained) platform image buffer — a `CVPixelBufferRef` on macOS.
pub struct PixelBuffer(pub(crate) *mut std::ffi::c_void);

// CoreVideo buffers are reference counted and safe to pass between threads.
unsafe impl Send for PixelBuffer {}
unsafe impl Sync for PixelBuffer {}

pub struct DecodedFrame {
    pub pixel_buffer: PixelBuffer,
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
