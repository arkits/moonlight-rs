//! Write any captured frame (CPU, or a GPU surface that has to come down first)
//! into caller-owned NV12 planes, scaling as needed: the input path of encoders
//! driven directly with system-memory surfaces (AMF host surfaces, Quick Sync).

#![allow(dead_code)]

use std::ffi::c_int;
use std::ptr;

use ffmpeg_sys_next as ff;

use super::capture::AvFrame;
use super::encoder::{Colorimetry, SWS_BILINEAR, err_str};

pub struct Nv12Writer {
    sws: *mut ff::SwsContext,
    download: *mut ff::AVFrame,
    color: Colorimetry,
}

// Only used from the encode thread.
unsafe impl Send for Nv12Writer {}

impl Nv12Writer {
    pub fn new(color: Colorimetry) -> Self {
        Self { sws: ptr::null_mut(), download: unsafe { ff::av_frame_alloc() }, color }
    }

    /// Convert `frame` to `width` × `height` NV12 at `y` / `uv` with the given pitches.
    ///
    /// # Safety
    /// `y` and `uv` must point to writable planes of at least `y_pitch * height`
    /// and `uv_pitch * height / 2` bytes.
    pub unsafe fn write(&mut self, frame: &AvFrame, width: u32, height: u32, y: *mut u8, y_pitch: usize, uv: *mut u8, uv_pitch: usize) -> anyhow::Result<()> {
        unsafe {
            let mut src: *const ff::AVFrame = frame.as_ptr();
            if !(*src).hw_frames_ctx.is_null() {
                ff::av_frame_unref(self.download);
                let r = ff::av_hwframe_transfer_data(self.download, src, 0);
                if r < 0 {
                    anyhow::bail!("GPU frame download: {}", err_str(r));
                }
                src = self.download;
            }
            let s = &*src;
            let fmt: ff::AVPixelFormat = std::mem::transmute(s.format);
            self.sws = ff::sws_getCachedContext(self.sws, s.width, s.height, fmt, width as c_int, height as c_int, ff::AVPixelFormat::AV_PIX_FMT_NV12, SWS_BILINEAR, ptr::null_mut(), ptr::null_mut(), ptr::null());
            if self.sws.is_null() {
                anyhow::bail!("no conversion from {fmt:?} to NV12");
            }
            let cs = ff::sws_getCoefficients(self.color.sws_cs());
            // RGB is full range; YUV (NV12 from a GPU scaler) says what it is.
            let desc = ff::av_pix_fmt_desc_get(fmt);
            let rgb = !desc.is_null() && (*desc).flags & ff::AV_PIX_FMT_FLAG_RGB as u64 != 0;
            let src_full = rgb || s.color_range == ff::AVColorRange::AVCOL_RANGE_JPEG;
            ff::sws_setColorspaceDetails(self.sws, cs, src_full as c_int, cs, self.color.full_range as c_int, 0, 1 << 16, 1 << 16);
            let dst = [y, uv, ptr::null_mut(), ptr::null_mut()];
            let stride = [y_pitch as c_int, uv_pitch as c_int, 0, 0];
            ff::sws_scale(self.sws, s.data.as_ptr() as *const *const u8, s.linesize.as_ptr(), 0, s.height, dst.as_ptr(), stride.as_ptr());
            Ok(())
        }
    }
}

impl Drop for Nv12Writer {
    fn drop(&mut self) {
        unsafe {
            ff::av_frame_free(&mut self.download);
            if !self.sws.is_null() {
                ff::sws_freeContext(self.sws);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_the_test_pattern() {
        let mut pattern = crate::video::capture::TestPattern::new(64, 48);
        let frame = unsafe { AvFrame::new_ref(pattern.next_frame(0)) };
        let (w, h, pitch) = (32u32, 24u32, 48usize);
        let mut y = vec![0u8; pitch * h as usize];
        let mut uv = vec![0u8; pitch * h as usize / 2];
        let mut nv = Nv12Writer::new(Colorimetry::from_csc_mode(2));
        unsafe { nv.write(&frame, w, h, y.as_mut_ptr(), pitch, uv.as_mut_ptr(), pitch) }.unwrap();
        // First colour bar is near-white: high luma, neutral chroma; the padding is untouched.
        assert!(y[0] > 200, "luma {}", y[0]);
        assert!((uv[0] as i32 - 128).abs() < 8 && (uv[1] as i32 - 128).abs() < 8);
        assert_eq!(y[w as usize + 1], 0);
    }
}
