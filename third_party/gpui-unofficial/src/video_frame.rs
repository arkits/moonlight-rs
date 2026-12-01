//! moonlight-rs patch: video frames for `surface()` on platforms other than
//! macOS (where `CVPixelBuffer` surfaces are used instead).
//!
//! Frames are NV12 (full-range BT.601). Renderers either upload the CPU
//! planes and convert on the GPU (wgpu / Linux), or sample a decoder-owned
//! D3D11 texture that lives on the renderer's own device (Windows, zero-copy).

use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_FRAME_ID: AtomicU64 = AtomicU64::new(1);

/// One decoded video frame.
pub struct VideoFrame {
    /// Unique per frame; renderers use it to avoid re-uploading.
    pub id: u64,
    /// Visible size in pixels.
    pub width: u32,
    /// Visible size in pixels.
    pub height: u32,
    /// Pixel storage.
    pub data: VideoFrameData,
}

/// Where a [`VideoFrame`]'s pixels live.
pub enum VideoFrameData {
    /// CPU NV12 planes: `y` is `height` rows of `y_stride` bytes, `uv` is
    /// `height / 2` rows of `uv_stride` bytes (interleaved Cb/Cr).
    Nv12 {
        /// Luma plane.
        y: Vec<u8>,
        /// Bytes per luma row.
        y_stride: u32,
        /// Interleaved chroma plane.
        uv: Vec<u8>,
        /// Bytes per chroma row.
        uv_stride: u32,
    },
    /// An NV12 `ID3D11Texture2D` (or one slice of a texture array) created on
    /// the device returned by [`d3d11_device`]. The renderer samples it in place.
    #[cfg(target_os = "windows")]
    D3D11 {
        /// Raw `ID3D11Texture2D*`, kept alive by `owner`.
        texture: usize,
        /// Array slice holding this frame.
        array_index: u32,
        /// Keeps the texture (e.g. the decoder's frame reference) alive.
        owner: Box<dyn Send + Sync>,
    },
}

impl VideoFrame {
    /// Wrap decoded pixels, assigning a fresh id.
    pub fn new(width: u32, height: u32, data: VideoFrameData) -> Self {
        Self { id: NEXT_FRAME_ID.fetch_add(1, Ordering::Relaxed), width, height, data }
    }
}

impl std::fmt::Debug for VideoFrame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VideoFrame").field("id", &self.id).field("width", &self.width).field("height", &self.height).finish()
    }
}

#[cfg(target_os = "windows")]
static D3D11_DEVICE: std::sync::Mutex<usize> = std::sync::Mutex::new(0);

/// The renderer's `ID3D11Device*` (Windows), so video decoders can create
/// their textures on it and hand them over without copies. `0` until a window
/// has been created. The pointer is owned by the renderer: AddRef it to keep it.
#[cfg(target_os = "windows")]
pub fn d3d11_device() -> usize {
    *D3D11_DEVICE.lock().unwrap()
}

/// Called by the Windows renderer whenever it (re)creates its device.
#[cfg(target_os = "windows")]
#[doc(hidden)]
pub fn set_d3d11_device(device: usize) {
    *D3D11_DEVICE.lock().unwrap() = device;
}
