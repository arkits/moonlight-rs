//! H.264 through libx264 directly rather than FFmpeg's wrapper, which doesn't
//! expose `x264_encoder_invalidate_reference`. With it, a client's loss report
//! costs one P-frame that skips the lost frames instead of a keyframe: the
//! encoder keeps several reference frames and falls back to an older one.

use std::ffi::c_int;
use std::ptr;

use ffmpeg_sys_next as ff;

use super::capture::Frame;
use super::encoder::{Codec, EncodedFrame, EncoderConfig, Request, SWS_BILINEAR, VideoEncoder, err_str};

#[allow(non_camel_case_types, non_upper_case_globals, non_snake_case, dead_code, clippy::all)]
mod sys {
    include!(concat!(env!("OUT_DIR"), "/x264.rs"));
}

/// Reference frames kept when the client can do reference frame invalidation:
/// how far back a recovery frame can reach.
const RFI_REFS: c_int = 4;

pub struct X264Encoder {
    h: *mut sys::x264_t,
    pic: sys::x264_picture_t,
    /// The source converted to I420 for x264.
    yuv: *mut ff::AVFrame,
    /// Download target for GPU frames.
    download: *mut ff::AVFrame,
    sws: *mut ff::SwsContext,
    color: super::encoder::Colorimetry,
    refs: c_int,
    name: String,
}

// The x264 handle and FFmpeg frames are only used from the encode thread.
unsafe impl Send for X264Encoder {}

impl X264Encoder {
    pub fn open(cfg: EncoderConfig) -> anyhow::Result<Self> {
        anyhow::ensure!(cfg.codec == Codec::H264, "x264 encodes H.264 only");
        anyhow::ensure!(!cfg.color.hdr, "x264 here is 8-bit only");
        // Clients without RFI ask for one reference frame; with RFI any number (0).
        let refs = if cfg.max_ref_frames == 0 { RFI_REFS } else { cfg.max_ref_frames as c_int };
        unsafe {
            let mut p: sys::x264_param_t = std::mem::zeroed();
            if sys::x264_param_default_preset(&mut p, c"superfast".as_ptr(), c"zerolatency".as_ptr()) < 0 {
                anyhow::bail!("x264 preset rejected");
            }
            p.i_log_level = sys::X264_LOG_ERROR as c_int;
            p.i_width = cfg.width as c_int;
            p.i_height = cfg.height as c_int;
            p.i_csp = sys::X264_CSP_I420 as c_int;
            p.i_fps_num = cfg.fps;
            p.i_fps_den = 1;
            p.i_timebase_num = 1;
            p.i_timebase_den = cfg.fps;
            p.i_keyint_max = sys::X264_KEYINT_MAX_INFINITE as c_int;
            // Keyframes only when asked for: no scene-cut I-frames (big, and a burst of loss risk).
            p.i_scenecut_threshold = 0;
            p.i_bframe = 0;
            p.i_frame_reference = refs;
            p.b_intra_refresh = 0;
            p.b_repeat_headers = 1;
            p.b_annexb = 1;
            p.rc.i_rc_method = sys::X264_RC_ABR as c_int;
            p.rc.i_bitrate = cfg.bitrate_kbps as c_int;
            p.rc.i_vbv_max_bitrate = cfg.bitrate_kbps as c_int;
            // One frame's worth of bits, as the FFmpeg path does.
            p.rc.i_vbv_buffer_size = (cfg.bitrate_kbps / cfg.fps.max(1)).max(1) as c_int;
            p.vui.b_fullrange = cfg.color.full_range as c_int;
            let (prim, trc, matrix) = match cfg.color.space {
                1 => (1, 1, 1),   // BT.709
                2 => (9, 14, 9),  // BT.2020
                _ => (6, 6, 6),   // BT.601 (SMPTE 170M)
            };
            p.vui.i_colorprim = prim;
            p.vui.i_transfer = trc;
            p.vui.i_colmatrix = matrix;
            if sys::x264_param_apply_profile(&mut p, c"high".as_ptr()) < 0 {
                anyhow::bail!("x264 profile rejected");
            }
            let h = sys::x264_encoder_open(&mut p);
            if h.is_null() {
                anyhow::bail!("x264_encoder_open failed");
            }
            let mut pic: sys::x264_picture_t = std::mem::zeroed();
            sys::x264_picture_init(&mut pic);
            pic.img.i_csp = sys::X264_CSP_I420 as c_int;
            pic.img.i_plane = 3;

            let yuv = ff::av_frame_alloc();
            (*yuv).format = ff::AVPixelFormat::AV_PIX_FMT_YUV420P as c_int;
            (*yuv).width = cfg.width as c_int;
            (*yuv).height = cfg.height as c_int;
            let enc = Self { h, pic, yuv, download: ff::av_frame_alloc(), sws: ptr::null_mut(), color: cfg.color, refs, name: format!("libx264 (direct, {refs} refs)") };
            if ff::av_frame_get_buffer(yuv, 0) < 0 {
                anyhow::bail!("frame allocation failed");
            }
            Ok(enc)
        }
    }

    /// Convert `src` (any format, CPU or GPU) to I420 in `self.yuv`.
    unsafe fn convert(&mut self, mut src: *const ff::AVFrame) -> anyhow::Result<()> {
        unsafe {
            if !(*src).hw_frames_ctx.is_null() {
                ff::av_frame_unref(self.download);
                let r = ff::av_hwframe_transfer_data(self.download, src, 0);
                if r < 0 {
                    anyhow::bail!("GPU frame download: {}", err_str(r));
                }
                src = self.download;
            }
            if ff::av_frame_make_writable(self.yuv) < 0 {
                anyhow::bail!("encoder frame not writable");
            }
            let (sw, sh) = ((*src).width, (*src).height);
            let sfmt: ff::AVPixelFormat = std::mem::transmute((*src).format);
            let dst = &mut *self.yuv;
            self.sws = ff::sws_getCachedContext(self.sws, sw, sh, sfmt, dst.width, dst.height, ff::AVPixelFormat::AV_PIX_FMT_YUV420P, SWS_BILINEAR, ptr::null_mut(), ptr::null_mut(), ptr::null());
            if self.sws.is_null() {
                anyhow::bail!("sws_getCachedContext failed");
            }
            let cs = ff::sws_getCoefficients(self.color.sws_cs());
            ff::sws_setColorspaceDetails(self.sws, cs, 1, cs, self.color.full_range as c_int, 0, 1 << 16, 1 << 16);
            ff::sws_scale(self.sws, (*src).data.as_ptr() as *const *const u8, (*src).linesize.as_ptr(), 0, sh, dst.data.as_ptr(), dst.linesize.as_ptr());
            Ok(())
        }
    }

    unsafe fn encode_av(&mut self, src: *const ff::AVFrame, index: u32, req: Request, out: &mut dyn FnMut(EncodedFrame)) -> anyhow::Result<()> {
        unsafe {
            self.convert(src)?;
            let mut idr = req == Request::Idr;
            let mut recovery = false;
            if let Request::Invalidate { start, end } = req {
                // Every frame from `start` on was built on what the client lost.
                if sys::x264_encoder_invalidate_reference(self.h, start as i64) == 0 {
                    recovery = true;
                    tracing::debug!(start, end, "x264: invalidated references");
                } else {
                    idr = true;
                }
            }
            for i in 0..3 {
                self.pic.img.plane[i] = (*self.yuv).data[i];
                self.pic.img.i_stride[i] = (*self.yuv).linesize[i];
            }
            // pts = protocol frame index, which is what invalidation counts in.
            self.pic.i_pts = index as i64;
            self.pic.i_type = if idr { sys::X264_TYPE_IDR as c_int } else { sys::X264_TYPE_AUTO as c_int };
            let mut nals: *mut sys::x264_nal_t = ptr::null_mut();
            let mut n: c_int = 0;
            let mut pic_out: sys::x264_picture_t = std::mem::zeroed();
            let size = sys::x264_encoder_encode(self.h, &mut nals, &mut n, &mut self.pic, &mut pic_out);
            if size < 0 {
                anyhow::bail!("x264_encoder_encode failed");
            }
            if size > 0 && n > 0 {
                // x264 lays a frame's NAL units out contiguously.
                let data = std::slice::from_raw_parts((*nals).p_payload, size as usize);
                let keyframe = pic_out.b_keyframe != 0;
                out(EncodedFrame { data, keyframe, recovery: recovery && !keyframe });
            }
            Ok(())
        }
    }
}

impl VideoEncoder for X264Encoder {
    fn name(&self) -> &str {
        &self.name
    }

    fn encode(&mut self, frame: &Frame, index: u32, req: Request, out: &mut dyn FnMut(EncodedFrame)) -> anyhow::Result<()> {
        match frame {
            Frame::Av(f) => unsafe { self.encode_av(f.as_ptr(), index, req, out) },
            #[cfg(target_os = "macos")]
            Frame::PixelBuffer(pb) => {
                let f = pb.to_avframe()?;
                unsafe { self.encode_av(f.as_ptr(), index, req, out) }
            }
        }
    }

    fn supports_rfi(&self) -> bool {
        self.refs > 1
    }
}

impl Drop for X264Encoder {
    fn drop(&mut self) {
        unsafe {
            sys::x264_encoder_close(self.h);
            ff::av_frame_free(&mut self.yuv);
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
    use crate::video::capture::TestPattern;
    use crate::video::encoder::Colorimetry;

    const W: u32 = 640;
    const H: u32 = 360;

    /// FFmpeg's H.264 decoder, standing in for the client's.
    struct Decoder {
        ctx: *mut ff::AVCodecContext,
        pkt: *mut ff::AVPacket,
        frame: *mut ff::AVFrame,
    }

    impl Decoder {
        fn new() -> Self {
            unsafe {
                let codec = ff::avcodec_find_decoder(ff::AVCodecID::AV_CODEC_ID_H264);
                let ctx = ff::avcodec_alloc_context3(codec);
                (*ctx).flags |= ff::AV_CODEC_FLAG_LOW_DELAY as c_int;
                assert!(ff::avcodec_open2(ctx, codec, ptr::null_mut()) >= 0);
                Self { ctx, pkt: ff::av_packet_alloc(), frame: ff::av_frame_alloc() }
            }
        }

        /// Decode one access unit; returns its luma plane.
        fn decode(&mut self, au: &[u8]) -> Vec<u8> {
            unsafe {
                assert!(ff::av_new_packet(self.pkt, au.len() as c_int) >= 0);
                std::ptr::copy_nonoverlapping(au.as_ptr(), (*self.pkt).data, au.len());
                assert!(ff::avcodec_send_packet(self.ctx, self.pkt) >= 0);
                ff::av_packet_unref(self.pkt);
                assert!(ff::avcodec_receive_frame(self.ctx, self.frame) >= 0, "no frame out");
                luma(self.frame)
            }
        }
    }

    impl Drop for Decoder {
        fn drop(&mut self) {
            unsafe {
                ff::avcodec_free_context(&mut self.ctx);
                ff::av_packet_free(&mut self.pkt);
                ff::av_frame_free(&mut self.frame);
            }
        }
    }

    unsafe fn luma(f: *const ff::AVFrame) -> Vec<u8> {
        unsafe {
            let stride = (*f).linesize[0] as usize;
            (0..H as usize).flat_map(|y| std::slice::from_raw_parts((*f).data[0].add(y * stride), W as usize).to_vec()).collect()
        }
    }

    /// Mean absolute luma difference of the worst 16×16 block: lost references show
    /// up locally (the moving block, the frame counter), not across the frame.
    fn mean_abs_diff(a: &[u8], b: &[u8]) -> f64 {
        let (w, h) = (W as usize, H as usize);
        let mut worst: f64 = 0.0;
        for by in (0..h - 15).step_by(16) {
            for bx in (0..w - 15).step_by(16) {
                let mut sum = 0u32;
                for y in by..by + 16 {
                    for x in bx..bx + 16 {
                        sum += (a[y * w + x] as i32 - b[y * w + x] as i32).unsigned_abs();
                    }
                }
                worst = worst.max(sum as f64 / 256.0);
            }
        }
        worst
    }

    /// Encode frames 1..=12 of the test pattern; frames 6 and 7 are "lost" and
    /// the client asks for them to be invalidated before frame 8. Returns each
    /// frame's access unit, whether it was a keyframe / recovery frame, and the
    /// source luma the encoder saw.
    struct Encoded {
        index: u32,
        au: Vec<u8>,
        keyframe: bool,
        recovery: bool,
        /// The luma the encoder was given.
        source: Vec<u8>,
    }

    fn encode(invalidate: bool) -> Vec<Encoded> {
        let cfg = EncoderConfig { codec: Codec::H264, width: W, height: H, fps: 60, bitrate_kbps: 4000, color: Colorimetry::from_csc_mode(0), max_ref_frames: 0 };
        let mut enc = X264Encoder::open(cfg).unwrap();
        assert!(enc.supports_rfi());
        let mut pattern = TestPattern::new(W, H);
        let mut out = Vec::new();
        for index in 1..=12u32 {
            let req = if invalidate && index == 8 { Request::Invalidate { start: 6, end: 7 } } else { Request::None };
            let frame = pattern.next_frame(index as u64);
            let mut got = None;
            unsafe { enc.encode_av(frame, index, req, &mut |f| got = Some((f.data.to_vec(), f.keyframe, f.recovery))).unwrap() };
            let (au, key, rec) = got.expect("zerolatency gives one frame out per frame in");
            out.push(Encoded { index, au, keyframe: key, recovery: rec, source: unsafe { luma(enc.yuv) } });
        }
        out
    }

    #[test]
    fn recovers_from_loss_without_a_keyframe() {
        let frames = encode(true);
        let keyframes: Vec<u32> = frames.iter().filter(|f| f.keyframe).map(|f| f.index).collect();
        assert_eq!(keyframes, vec![1], "only the first frame is a keyframe");
        let recovery: Vec<u32> = frames.iter().filter(|f| f.recovery).map(|f| f.index).collect();
        assert_eq!(recovery, vec![8]);

        // The client decodes everything except the lost frames 6 and 7.
        let mut dec = Decoder::new();
        for Encoded { index, au, source: src, .. } in &frames {
            if (6..=7).contains(index) {
                continue;
            }
            let diff = mean_abs_diff(&dec.decode(au), src);
            assert!(diff < 2.0, "frame {index} decodes {diff:.2} away from its source");
        }
    }

    /// Without invalidation the same loss corrupts what follows: the decoder is
    /// missing references the encoder used.
    #[test]
    fn without_invalidation_the_loss_shows() {
        let frames = encode(false);
        let mut dec = Decoder::new();
        let mut worst: f64 = 0.0;
        for Encoded { index, au, source: src, .. } in &frames {
            if (6..=7).contains(index) {
                continue;
            }
            if *index >= 8 {
                worst = worst.max(mean_abs_diff(&dec.decode(au), src));
            } else {
                dec.decode(au);
            }
        }
        assert!(worst > 20.0, "expected visible corruption, got {worst:.2}");
    }
}
