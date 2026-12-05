//! Low-latency video encoding on FFmpeg: hardware encoders first (NVENC, AMF,
//! Quick Sync, VideoToolbox), software (x264 / x265 / SVT-AV1) as fallback.
//!
//! Settings follow Sunshine: no B-frames, an effectively infinite GOP (the
//! client asks for IDR frames when it loses data), CBR with a one-frame VBV,
//! and Annex B / OBU output with parameter sets in every keyframe.

use std::ffi::{CStr, CString, c_int};
use std::ptr;

use ffmpeg_sys_next as ff;

use super::capture::{AvFrame, Frame};

/// `SWS_BILINEAR`: a `#define` before FFmpeg 8, an enum after — same value.
pub(super) const SWS_BILINEAR: c_int = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Codec {
    H264,
    Hevc,
    Av1,
}

impl Codec {
    /// `x-nv-vqos[0].bitStreamFormat` from the client's ANNOUNCE.
    pub fn from_bitstream_format(v: u32) -> Self {
        match v {
            1 => Self::Hevc,
            2 => Self::Av1,
            _ => Self::H264,
        }
    }

    fn candidates(self) -> &'static [&'static str] {
        match self {
            Codec::H264 => &["h264_nvenc", "h264_amf", "h264_qsv", "h264_vaapi", "h264_videotoolbox", "libx264", "libopenh264"],
            Codec::Hevc => &["hevc_nvenc", "hevc_amf", "hevc_qsv", "hevc_vaapi", "hevc_videotoolbox", "libx265"],
            Codec::Av1 => &["av1_nvenc", "av1_amf", "av1_qsv", "av1_vaapi", "libsvtav1", "libaom-av1"],
        }
    }
}

/// Colour setup requested by the client (`x-nv-video[0].encoderCscMode`):
/// bit 0 = full range, bits 1.. = colour space (0 = BT.601, 1 = BT.709, 2 = BT.2020).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Colorimetry {
    pub full_range: bool,
    pub space: u32,
    /// HDR10: BT.2020 primaries/matrix with the PQ transfer, 10-bit.
    pub hdr: bool,
}

impl Colorimetry {
    pub fn from_csc_mode(mode: u32) -> Self {
        Self { full_range: mode & 1 != 0, space: mode >> 1, hdr: false }
    }
    pub(super) fn sws_cs(self) -> c_int {
        match self.space {
            1 => ff::SWS_CS_ITU709 as c_int,
            2 => ff::SWS_CS_BT2020 as c_int,
            _ => ff::SWS_CS_ITU601 as c_int,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct EncoderConfig {
    pub codec: Codec,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_kbps: u32,
    pub color: Colorimetry,
    /// Reference frames the client's decoder can hold (0 = encoder default).
    pub max_ref_frames: u32,
}

/// One encoded access unit.
pub struct EncodedFrame<'a> {
    pub data: &'a [u8],
    pub keyframe: bool,
    /// First frame after a reference invalidation (it no longer references lost frames).
    pub recovery: bool,
}

/// What the client needs from the next frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Request {
    None,
    /// A full keyframe.
    Idr,
    /// Stop referencing frames `start..=end` (protocol frame indices); encoders
    /// that can't do that send a keyframe instead.
    Invalidate { start: u32, end: u32 },
}

/// A video encoder backend.
pub trait VideoEncoder: Send {
    fn name(&self) -> &str;
    /// Encode `frame`, which will carry protocol frame index `index`.
    fn encode(&mut self, frame: &Frame, index: u32, req: Request, out: &mut dyn FnMut(EncodedFrame)) -> anyhow::Result<()>;
    /// Can honour [`Request::Invalidate`] without a keyframe.
    fn supports_rfi(&self) -> bool {
        false
    }
    /// Change the target bitrate mid-stream, without a keyframe. Returns `false` if
    /// this backend can't, in which case the caller reopens the encoder.
    fn set_bitrate(&mut self, _kbps: u32) -> bool {
        false
    }
}

/// Open the best encoder for this frame source: VideoToolbox directly on macOS
/// (zero-copy IOSurfaces, low-latency rate control, LTR-based recovery), FFmpeg otherwise.
pub fn open_for(cfg: EncoderConfig, first: &Frame) -> anyhow::Result<Box<dyn VideoEncoder>> {
    // `MOONLIGHT_HOST_ENCODER=x264` skips hardware encoders (testing loss recovery).
    #[cfg(has_x264)]
    if cfg.codec == Codec::H264 && std::env::var("MOONLIGHT_HOST_ENCODER").is_ok_and(|v| v == "x264") {
        return Ok(Box::new(super::x264::X264Encoder::open(cfg)?));
    }
    #[cfg(target_os = "macos")]
    if cfg.codec != Codec::Av1 && std::env::var_os("MOONLIGHT_HOST_FFMPEG_ENCODER").is_none() {
        match super::vt::VtEncoder::open(cfg) {
            Ok(e) => return Ok(Box::new(e)),
            Err(e) => tracing::warn!("VideoToolbox encoder: {e:#}; using FFmpeg"),
        }
    }
    #[cfg(any(target_os = "windows", target_os = "linux"))]
    if std::env::var_os("MOONLIGHT_HOST_FFMPEG_ENCODER").is_none() {
        match super::nvenc::NvEncoder::open(cfg, first) {
            Ok(e) => return Ok(Box::new(e)),
            Err(e) => tracing::debug!("direct NVENC unavailable: {e:#}"),
        }
        // AMF and Quick Sync directly: long-term references for loss recovery.
        #[cfg(target_os = "windows")]
        match super::amf::AmfEncoder::open(cfg, first) {
            Ok(e) => return Ok(Box::new(e)),
            Err(e) => tracing::debug!("direct AMF unavailable: {e:#}"),
        }
        // Quick Sync here takes system memory; GPU frames (VAAPI on Linux) stay on
        // the GPU with FFmpeg's encoders instead.
        let gpu_frames = matches!(first, Frame::Av(f) if unsafe { !(*f.as_ptr()).hw_frames_ctx.is_null() });
        if !gpu_frames || cfg!(target_os = "windows") {
            match super::qsv::QsvEncoder::open(cfg) {
                Ok(e) => return Ok(Box::new(e)),
                Err(e) => tracing::debug!("direct Quick Sync unavailable: {e:#}"),
            }
        }
    }
    let hw = match first {
        Frame::Av(f) => HwInput::from_frame(f),
        #[cfg(target_os = "macos")]
        Frame::PixelBuffer(_) => None,
    };
    // Software H.264: drive libx264 directly, which adds reference frame invalidation.
    // FFmpeg only gets to libx264 once its hardware encoders fail, so try those first
    // and open libx264 once, not through FFmpeg and then again directly.
    #[cfg(has_x264)]
    if cfg.codec == Codec::H264 {
        let names = cfg.codec.candidates();
        let hardware = &names[..names.iter().position(|n| *n == "libx264").unwrap_or(names.len())];
        if let Ok(enc) = Encoder::open_from(cfg, hw, hardware) {
            return Ok(Box::new(enc));
        }
        match super::x264::X264Encoder::open(cfg) {
            Ok(x) => return Ok(Box::new(x)),
            Err(e) => tracing::warn!("direct x264: {e:#}; using FFmpeg's libx264"),
        }
    }
    Ok(Box::new(Encoder::open_input(cfg, hw)?))
}

/// A GPU surface format the capture produces, which some encoders take directly.
#[derive(Clone, Copy)]
pub struct HwInput {
    format: ff::AVPixelFormat,
    frames_ctx: *mut ff::AVBufferRef,
    sw_format: ff::AVPixelFormat,
    width: u32,
    height: u32,
}

impl HwInput {
    fn from_frame(f: &AvFrame) -> Option<Self> {
        unsafe {
            let p = &*f.as_ptr();
            if p.hw_frames_ctx.is_null() {
                return None;
            }
            let fc = &*((*p.hw_frames_ctx).data as *const ff::AVHWFramesContext);
            Some(Self { format: f.format(), frames_ctx: p.hw_frames_ctx, sw_format: fc.sw_format, width: p.width as u32, height: p.height as u32 })
        }
    }
    /// Encoders that read this surface type natively.
    fn accepted_by(&self, name: &str) -> bool {
        match self.format {
            ff::AVPixelFormat::AV_PIX_FMT_D3D11 => name.ends_with("_nvenc") || name.ends_with("_amf"),
            // KMS capture mapped and scaled on the GPU (zero-copy).
            ff::AVPixelFormat::AV_PIX_FMT_VAAPI => name.ends_with("_vaapi"),
            _ => false,
        }
    }
}

pub struct Encoder {
    pub name: String,
    ctx: *mut ff::AVCodecContext,
    frame: *mut ff::AVFrame,
    /// Download target for GPU frames going to a CPU encoder.
    download: *mut ff::AVFrame,
    pkt: *mut ff::AVPacket,
    sws: *mut ff::SwsContext,
    pts: i64,
    color: Colorimetry,
    /// Frames go to the encoder as GPU surfaces (no conversion).
    hw_input: bool,
    /// Encoders that only take GPU surfaces (VAAPI) get CPU frames uploaded into this pool.
    upload_pool: *mut ff::AVBufferRef,
    uploaded: *mut ff::AVFrame,
}

// The FFmpeg objects are only touched from the thread that owns the encoder.
unsafe impl Send for Encoder {}

pub(super) fn err_str(code: c_int) -> String {
    let mut buf = [0 as std::ffi::c_char; 128];
    unsafe {
        ff::av_strerror(code, buf.as_mut_ptr(), buf.len());
        CStr::from_ptr(buf.as_ptr()).to_string_lossy().into_owned()
    }
}

fn set_opt(obj: *mut std::ffi::c_void, key: &str, value: &str) {
    let (k, v) = (CString::new(key).unwrap(), CString::new(value).unwrap());
    unsafe {
        ff::av_opt_set(obj, k.as_ptr(), v.as_ptr(), ff::AV_OPT_SEARCH_CHILDREN as c_int);
    }
}

/// Per-encoder private options for minimum latency.
fn tune(name: &str, priv_data: *mut std::ffi::c_void, cfg: &EncoderConfig) {
    let set = |k: &str, v: &str| set_opt(priv_data, k, v);
    match name {
        n if n.ends_with("_nvenc") => {
            set("preset", "p1");
            set("tune", "ull");
            set("rc", "cbr");
            set("zerolatency", "1");
            set("delay", "0");
            set("forced-idr", "1");
            // `refs` only sets numRefL0; the SPS/DPB limit is `dpb_size`.
            if cfg.max_ref_frames > 0 {
                set("dpb_size", &cfg.max_ref_frames.to_string());
            }
        }
        n if n.ends_with("_amf") => {
            set("usage", "ultralowlatency");
            set("quality", "speed");
            set("rc", "cbr");
            set("enforce_hrd", "1");
        }
        n if n.ends_with("_qsv") => {
            set("preset", "veryfast");
            set("async_depth", "1");
            set("look_ahead", "0");
            set("forced_idr", "1");
        }
        n if n.ends_with("_vaapi") => {
            set("rc_mode", "CBR");
            // The default (2) keeps a second frame in flight: a frame of latency.
            set("async_depth", "1");
        }
        n if n.ends_with("_videotoolbox") => {
            if cfg.max_ref_frames > 0 {
                set("max_ref_frames", &cfg.max_ref_frames.to_string());
            }
            set("realtime", "1");
            set("prio_speed", "1");
            set("allow_sw", "1");
            if cfg.codec == Codec::H264 {
                set("profile", "high");
            }
        }
        "libx264" => {
            set("preset", "superfast");
            set("tune", "zerolatency");
            set("forced-idr", "1");
            set("x264-params", "repeat-headers=1");
        }
        "libx265" => {
            set("preset", "ultrafast");
            set("tune", "zerolatency");
            set("forced-idr", "1");
            set("x265-params", "repeat-headers=1:open-gop=0:info=0:log-level=error");
        }
        "libsvtav1" => {
            set("preset", "10");
            set("svtav1-params", "rtc=1:pred-struct=1:rc=2:enable-overlays=0:scd=0");
        }
        "libaom-av1" => {
            set("usage", "realtime");
            set("cpu-used", "10");
            set("lag-in-frames", "0");
        }
        _ => {}
    }
}

impl Encoder {
    /// Open the first encoder for `cfg.codec` that works on this machine.
    pub fn open(cfg: EncoderConfig) -> anyhow::Result<Self> {
        Self::open_input(cfg, None)
    }

    /// Like [`Encoder::open`], preferring encoders that take `hw` surfaces directly.
    pub fn open_input(cfg: EncoderConfig, hw: Option<HwInput>) -> anyhow::Result<Self> {
        Self::open_from(cfg, hw, cfg.codec.candidates())
    }

    /// The first of `names` that opens, GPU input first.
    fn open_from(cfg: EncoderConfig, hw: Option<HwInput>, names: &[&str]) -> anyhow::Result<Self> {
        let mut errors = Vec::new();
        if let Some(hw) = hw {
            for name in names.iter().filter(|n| hw.accepted_by(n)) {
                match Self::try_open(cfg, name, Some(hw)) {
                    Ok(e) => return Ok(e),
                    Err(e) => errors.push(format!("{name} (GPU input): {e}")),
                }
            }
        }
        for name in names {
            match Self::try_open(cfg, name, None) {
                Ok(e) => return Ok(e),
                Err(e) => errors.push(format!("{name}: {e}")),
            }
        }
        anyhow::bail!("no usable {:?} encoder ({})", cfg.codec, errors.join("; "))
    }

    fn try_open(cfg: EncoderConfig, name: &str, hw: Option<HwInput>) -> anyhow::Result<Self> {
        unsafe {
            let cname = CString::new(name).unwrap();
            let codec = ff::avcodec_find_encoder_by_name(cname.as_ptr());
            if codec.is_null() {
                anyhow::bail!("not built in");
            }
            let pix_fmt = pick_pix_fmt(codec);
            let ctx = ff::avcodec_alloc_context3(codec);
            let mut enc = Self {
                name: name.to_string(),
                ctx,
                frame: ff::av_frame_alloc(),
                download: ff::av_frame_alloc(),
                pkt: ff::av_packet_alloc(),
                sws: ptr::null_mut(),
                pts: 0,
                color: cfg.color,
                hw_input: hw.is_some(),
                upload_pool: ptr::null_mut(),
                uploaded: ff::av_frame_alloc(),
            };
            let c = &mut *ctx;
            c.width = cfg.width as c_int;
            c.height = cfg.height as c_int;
            // The codec context's format, and that of the CPU frame we convert into.
            let (pix_fmt, frame_fmt) = match hw {
                Some(hw) => {
                    // The GPU already scaled/converted (or the encoder converts RGB itself).
                    c.width = hw.width as c_int;
                    c.height = hw.height as c_int;
                    c.hw_frames_ctx = ff::av_buffer_ref(hw.frames_ctx);
                    c.sw_pix_fmt = hw.sw_format;
                    (hw.format, hw.format)
                }
                // VAAPI encoders take only VAAPI surfaces: convert to NV12 on the CPU, upload.
                None if name.ends_with("_vaapi") => {
                    enc.upload_pool = vaapi_pool(cfg.width, cfg.height)?;
                    c.hw_frames_ctx = ff::av_buffer_ref(enc.upload_pool);
                    c.sw_pix_fmt = ff::AVPixelFormat::AV_PIX_FMT_NV12;
                    (ff::AVPixelFormat::AV_PIX_FMT_VAAPI, ff::AVPixelFormat::AV_PIX_FMT_NV12)
                }
                None => (pix_fmt, pix_fmt),
            };
            c.time_base = ff::AVRational { num: 1, den: cfg.fps as c_int };
            c.framerate = ff::AVRational { num: cfg.fps as c_int, den: 1 };
            c.pix_fmt = pix_fmt;
            c.max_b_frames = 0;
            if cfg.max_ref_frames > 0 {
                c.refs = cfg.max_ref_frames as c_int;
            }
            c.gop_size = i32::MAX;
            c.keyint_min = i32::MAX;
            c.flags |= ff::AV_CODEC_FLAG_LOW_DELAY as c_int;
            c.flags2 |= ff::AV_CODEC_FLAG2_FAST as c_int;
            let bitrate = cfg.bitrate_kbps as i64 * 1000;
            c.bit_rate = bitrate;
            c.rc_max_rate = bitrate;
            c.rc_buffer_size = (bitrate / cfg.fps.max(1) as i64) as c_int;
            if name == "libsvtav1" {
                // SVT-AV1 wants a 20 ms+ buffer and only honours a max rate with TPL on.
                c.rc_buffer_size = (bitrate / 25) as c_int;
                c.rc_max_rate = 0;
            }
            c.color_range = if cfg.color.full_range { ff::AVColorRange::AVCOL_RANGE_JPEG } else { ff::AVColorRange::AVCOL_RANGE_MPEG };
            let (prim, trc, space) = match cfg.color.space {
                1 => (ff::AVColorPrimaries::AVCOL_PRI_BT709, ff::AVColorTransferCharacteristic::AVCOL_TRC_BT709, ff::AVColorSpace::AVCOL_SPC_BT709),
                2 => (ff::AVColorPrimaries::AVCOL_PRI_BT2020, ff::AVColorTransferCharacteristic::AVCOL_TRC_BT2020_10, ff::AVColorSpace::AVCOL_SPC_BT2020_NCL),
                _ => (ff::AVColorPrimaries::AVCOL_PRI_SMPTE170M, ff::AVColorTransferCharacteristic::AVCOL_TRC_SMPTE170M, ff::AVColorSpace::AVCOL_SPC_SMPTE170M),
            };
            c.color_primaries = prim;
            c.color_trc = trc;
            c.colorspace = space;
            if name.starts_with("lib") {
                // Software encoders: frame threads add a frame of latency each; use slices.
                c.thread_count = 0;
                c.thread_type = ff::FF_THREAD_SLICE as c_int;
            }
            tune(name, c.priv_data, &cfg);
            let r = ff::avcodec_open2(ctx, codec, ptr::null_mut());
            if r < 0 {
                anyhow::bail!("{}", err_str(r));
            }
            let f = &mut *enc.frame;
            f.format = frame_fmt as c_int;
            f.width = c.width;
            f.height = c.height;
            f.color_range = c.color_range;
            f.colorspace = c.colorspace;
            f.color_primaries = c.color_primaries;
            f.color_trc = c.color_trc;
            if hw.is_none() && ff::av_frame_get_buffer(enc.frame, 0) < 0 {
                anyhow::bail!("frame allocation failed");
            }
            tracing::debug!(name, ?pix_fmt, w = c.width, h = c.height, gpu_input = hw.is_some(), "encoder open");
            Ok(enc)
        }
    }

    /// Scale/convert `src` into the encoder's format and encode it. `out` is
    /// called for every access unit produced (normally exactly one).
    ///
    /// # Safety
    /// `src` must point to a valid `AVFrame` for the duration of the call.
    pub unsafe fn encode(&mut self, src: *const ff::AVFrame, force_idr: bool, mut out: impl FnMut(EncodedFrame)) -> anyhow::Result<()> {
        unsafe {
            if self.hw_input && (*src).format == (*self.ctx).pix_fmt as c_int {
                // GPU surface straight in: just retag a new reference.
                let f = AvFrame::new_ref(src);
                let p = &mut *f.as_ptr();
                p.pts = self.pts;
                self.pts += 1;
                p.pict_type = if force_idr { ff::AVPictureType::AV_PICTURE_TYPE_I } else { ff::AVPictureType::AV_PICTURE_TYPE_NONE };
                return self.submit(f.as_ptr(), &mut out);
            }
            let mut src = src;
            if !(*src).hw_frames_ctx.is_null() {
                // GPU frame for a CPU encoder: download first.
                ff::av_frame_unref(self.download);
                let r = ff::av_hwframe_transfer_data(self.download, src, 0);
                if r < 0 {
                    anyhow::bail!("GPU frame download: {}", err_str(r));
                }
                src = self.download;
            }
            if ff::av_frame_make_writable(self.frame) < 0 {
                anyhow::bail!("encoder frame not writable");
            }
            let (sw, sh) = ((*src).width, (*src).height);
            let sfmt: ff::AVPixelFormat = std::mem::transmute((*src).format);
            let dst = &mut *self.frame;
            self.sws = ff::sws_getCachedContext(self.sws, sw, sh, sfmt, dst.width, dst.height, std::mem::transmute::<c_int, ff::AVPixelFormat>(dst.format), SWS_BILINEAR, ptr::null_mut(), ptr::null_mut(), ptr::null());
            if self.sws.is_null() {
                anyhow::bail!("sws_getCachedContext failed");
            }
            let cs = ff::sws_getCoefficients(self.color.sws_cs());
            ff::sws_setColorspaceDetails(self.sws, cs, 1, cs, self.color.full_range as c_int, 0, 1 << 16, 1 << 16);
            ff::sws_scale(self.sws, (*src).data.as_ptr() as *const *const u8, (*src).linesize.as_ptr(), 0, sh, dst.data.as_ptr(), dst.linesize.as_ptr());

            dst.pts = self.pts;
            self.pts += 1;
            dst.pict_type = if force_idr { ff::AVPictureType::AV_PICTURE_TYPE_I } else { ff::AVPictureType::AV_PICTURE_TYPE_NONE };
            if force_idr {
                dst.flags |= ff::AV_FRAME_FLAG_KEY as c_int;
            } else {
                dst.flags &= !(ff::AV_FRAME_FLAG_KEY as c_int);
            }
            if !self.upload_pool.is_null() {
                ff::av_frame_unref(self.uploaded);
                let r = ff::av_hwframe_get_buffer(self.upload_pool, self.uploaded, 0);
                if r < 0 {
                    anyhow::bail!("VAAPI surface: {}", err_str(r));
                }
                let r = ff::av_hwframe_transfer_data(self.uploaded, self.frame, 0);
                if r < 0 {
                    anyhow::bail!("VAAPI upload: {}", err_str(r));
                }
                ff::av_frame_copy_props(self.uploaded, self.frame);
                return self.submit(self.uploaded, &mut out);
            }
            self.submit(self.frame, &mut out)
        }
    }

    unsafe fn submit(&mut self, frame: *mut ff::AVFrame, out: &mut impl FnMut(EncodedFrame)) -> anyhow::Result<()> {
        unsafe {
            let r = ff::avcodec_send_frame(self.ctx, frame);
            if r < 0 {
                anyhow::bail!("avcodec_send_frame: {}", err_str(r));
            }
            loop {
                let r = ff::avcodec_receive_packet(self.ctx, self.pkt);
                if r == ff::AVERROR(ff::EAGAIN) || r == ff::AVERROR_EOF {
                    break;
                }
                if r < 0 {
                    anyhow::bail!("avcodec_receive_packet: {}", err_str(r));
                }
                let p = &*self.pkt;
                let data = std::slice::from_raw_parts(p.data, p.size as usize);
                out(EncodedFrame { data, keyframe: p.flags & ff::AV_PKT_FLAG_KEY as c_int != 0, recovery: false });
                ff::av_packet_unref(self.pkt);
            }
            Ok(())
        }
    }
}

impl VideoEncoder for Encoder {
    fn name(&self) -> &str {
        &self.name
    }
    fn encode(&mut self, frame: &Frame, _index: u32, req: Request, out: &mut dyn FnMut(EncodedFrame)) -> anyhow::Result<()> {
        let force_idr = req != Request::None;
        match frame {
            // SAFETY: `f` (and the converted buffer below) outlive the call.
            Frame::Av(f) => unsafe { Encoder::encode(self, f.as_ptr(), force_idr, out) },
            #[cfg(target_os = "macos")]
            Frame::PixelBuffer(pb) => {
                let f = pb.to_avframe()?;
                unsafe { Encoder::encode(self, f.as_ptr(), force_idr, out) }
            }
        }
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        unsafe {
            ff::avcodec_free_context(&mut self.ctx);
            ff::av_frame_free(&mut self.frame);
            ff::av_frame_free(&mut self.download);
            ff::av_frame_free(&mut self.uploaded);
            ff::av_buffer_unref(&mut self.upload_pool);
            ff::av_packet_free(&mut self.pkt);
            if !self.sws.is_null() {
                ff::sws_freeContext(self.sws);
            }
        }
    }
}

/// The render node VAAPI runs on (`MOONLIGHT_HOST_RENDER_NODE`, else the first).
pub fn render_node() -> String {
    std::env::var("MOONLIGHT_HOST_RENDER_NODE").unwrap_or_else(|_| "/dev/dri/renderD128".into())
}

/// A pool of `width` × `height` NV12 VAAPI surfaces on a new device.
fn vaapi_pool(width: u32, height: u32) -> anyhow::Result<*mut ff::AVBufferRef> {
    unsafe {
        let mut device = ptr::null_mut();
        let node = CString::new(render_node()).unwrap();
        let r = ff::av_hwdevice_ctx_create(&mut device, ff::AVHWDeviceType::AV_HWDEVICE_TYPE_VAAPI, node.as_ptr(), ptr::null_mut(), 0);
        if r < 0 {
            anyhow::bail!("no VAAPI device: {}", err_str(r));
        }
        let mut frames = ff::av_hwframe_ctx_alloc(device);
        ff::av_buffer_unref(&mut device);
        if frames.is_null() {
            anyhow::bail!("VAAPI frames context");
        }
        let fc = &mut *((*frames).data as *mut ff::AVHWFramesContext);
        fc.format = ff::AVPixelFormat::AV_PIX_FMT_VAAPI;
        fc.sw_format = ff::AVPixelFormat::AV_PIX_FMT_NV12;
        fc.width = width as c_int;
        fc.height = height as c_int;
        // Fixed size: room for the encoder's references and frames in flight.
        fc.initial_pool_size = 16;
        let r = ff::av_hwframe_ctx_init(frames);
        if r < 0 {
            ff::av_buffer_unref(&mut frames);
            anyhow::bail!("VAAPI surface pool: {}", err_str(r));
        }
        Ok(frames)
    }
}

/// Prefer NV12 (what hardware encoders eat natively), then planar 4:2:0.
unsafe fn pick_pix_fmt(codec: *const ff::AVCodec) -> ff::AVPixelFormat {
    use ff::AVPixelFormat::*;
    // `AVCodec::pix_fmts` is gone in FFmpeg 9; this API exists since 7.1.
    let mut configs: *const std::ffi::c_void = std::ptr::null();
    let mut n: c_int = 0;
    let ret = unsafe { ff::avcodec_get_supported_config(std::ptr::null(), codec, ff::AVCodecConfig::AV_CODEC_CONFIG_PIX_FORMAT, 0, &mut configs, &mut n) };
    let supported: Vec<ff::AVPixelFormat> = if ret >= 0 && !configs.is_null() && n > 0 {
        unsafe { std::slice::from_raw_parts(configs.cast::<ff::AVPixelFormat>(), n as usize) }.to_vec()
    } else {
        Vec::new() // NULL means "any format".
    };
    for want in [AV_PIX_FMT_NV12, AV_PIX_FMT_YUV420P] {
        if supported.is_empty() || supported.contains(&want) {
            return want;
        }
    }
    supported[0]
}

/// Which codecs this machine can encode, with the encoder that will be used.
pub fn probe() -> Vec<(Codec, String)> {
    unsafe { ff::av_log_set_level(ff::AV_LOG_FATAL as c_int) };
    let mut found = Vec::new();
    for codec in [Codec::H264, Codec::Hevc, Codec::Av1] {
        let cfg = EncoderConfig { codec, width: 1280, height: 720, fps: 60, bitrate_kbps: 10_000, color: Colorimetry { full_range: false, space: 0, hdr: false }, max_ref_frames: 1 };
        if let Ok(mut enc) = Encoder::open(cfg) {
            // Opening isn't proof (some hardware encoders fail on the first frame).
            let mut pattern = crate::video::capture::TestPattern::new(1280, 720);
            let frame = pattern.next_frame(0);
            let mut ok = false;
            let r = unsafe { enc.encode(frame, true, |_| ok = true) };
            if r.is_ok() {
                found.push((codec, enc.name.clone()));
            } else {
                tracing::debug!(?codec, name = %enc.name, "encoder failed its test frame");
            }
            let _ = ok;
        }
    }
    unsafe { ff::av_log_set_level(ff::AV_LOG_ERROR as c_int) };
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_h264_with_parameter_sets_on_idr() {
        let cfg = EncoderConfig { codec: Codec::H264, width: 320, height: 240, fps: 30, bitrate_kbps: 2000, color: Colorimetry::from_csc_mode(1), max_ref_frames: 1 };
        let mut enc = Encoder::open(cfg).unwrap();
        let mut pattern = crate::video::capture::TestPattern::new(320, 240);
        let mut aus: Vec<(Vec<u8>, bool)> = Vec::new();
        for i in 0..10 {
            let f = pattern.next_frame(i);
            unsafe { enc.encode(f, i == 0 || i == 6, |e| aus.push((e.data.to_vec(), e.keyframe))) }.unwrap();
        }
        assert!(aus.len() >= 8, "only {} frames out", aus.len());
        assert!(aus[0].1, "first frame must be a keyframe");
        // Annex B with SPS (NAL 7) in the keyframe, limited to one reference frame.
        let sps_at = aus[0].0.windows(4).position(|w| w[..3] == [0, 0, 1] && w[3] & 0x1F == 7).expect("SPS");
        assert_eq!(sps_max_num_ref_frames(&aus[0].0[sps_at + 4..]), 1);
    }

    /// Parse `max_num_ref_frames` from an H.264 SPS payload (after the NAL header).
    fn sps_max_num_ref_frames(nal: &[u8]) -> u32 {
        // Strip emulation-prevention bytes.
        let mut rbsp = Vec::new();
        let mut zeros = 0;
        for &b in nal {
            if zeros >= 2 && b == 3 {
                zeros = 0;
                continue;
            }
            zeros = if b == 0 { zeros + 1 } else { 0 };
            rbsp.push(b);
        }
        let mut pos = 0usize;
        let bit = |pos: &mut usize| {
            let v = (rbsp[*pos / 8] >> (7 - *pos % 8)) & 1;
            *pos += 1;
            v as u32
        };
        let ue = |pos: &mut usize| {
            let mut lz = 0;
            while bit(pos) == 0 {
                lz += 1;
            }
            let mut v = 0;
            for _ in 0..lz {
                v = (v << 1) | bit(pos);
            }
            (1 << lz) - 1 + v
        };
        let profile = rbsp[0];
        pos += 24;
        ue(&mut pos); // seq_parameter_set_id
        if [100, 110, 122, 244, 44, 83, 86, 118, 128, 138, 139, 134, 135].contains(&profile) {
            if ue(&mut pos) == 3 {
                pos += 1;
            }
            ue(&mut pos);
            ue(&mut pos);
            pos += 1;
            assert_eq!((rbsp[pos / 8] >> (7 - pos % 8)) & 1, 0, "scaling matrices not handled");
            pos += 1;
        }
        ue(&mut pos); // log2_max_frame_num_minus4
        match ue(&mut pos) {
            0 => {
                ue(&mut pos);
            }
            1 => panic!("poc type 1 not handled"),
            _ => {}
        }
        ue(&mut pos)
    }
}
