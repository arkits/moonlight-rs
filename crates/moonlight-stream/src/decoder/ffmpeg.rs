//! Cross-platform decoder on FFmpeg: the path for Windows and Linux, and an
//! optional fallback on macOS.
//!
//! Hardware decoding is used when available (D3D11VA on Windows, VAAPI on
//! Linux, VideoToolbox on macOS), with software decoders as fallback (libdav1d
//! for AV1). Output depends on what the renderer can take — see [`Output`]:
//!
//! - [`Output::D3d11`] (Windows): FFmpeg decodes into textures on the
//!   *renderer's own* D3D11 device, created shader-readable, and frames are
//!   handed over as texture slices — zero copies.
//! - [`Output::Nv12`]: NV12 planes in system memory; the renderer uploads them
//!   and converts to RGB on the GPU (no CPU colour conversion).
//! - [`Output::Bgra`]: CPU BGRA for renderers that can only draw images.

use std::ffi::{CStr, c_int};
use std::ptr;
use std::sync::Arc;
use std::time::Instant;

use ffmpeg_sys_next as ff;
use moonlight_common::stream_config::VideoFormats;

use super::{DecodedFrame, FrameImage, FrameSink};
use crate::video::depacketizer::{is_av1, is_hevc};
use crate::video::{AccessUnit, VideoDecoder};
use crate::{Error, Result};

#[cfg(target_os = "windows")]
const HW_DEVICE: Option<(ff::AVHWDeviceType, ff::AVPixelFormat)> = Some((
    ff::AVHWDeviceType::AV_HWDEVICE_TYPE_D3D11VA,
    ff::AVPixelFormat::AV_PIX_FMT_D3D11,
));
#[cfg(target_os = "linux")]
const HW_DEVICE: Option<(ff::AVHWDeviceType, ff::AVPixelFormat)> = Some((
    ff::AVHWDeviceType::AV_HWDEVICE_TYPE_VAAPI,
    ff::AVPixelFormat::AV_PIX_FMT_VAAPI,
));
#[cfg(target_os = "macos")]
const HW_DEVICE: Option<(ff::AVHWDeviceType, ff::AVPixelFormat)> = Some((
    ff::AVHWDeviceType::AV_HWDEVICE_TYPE_VIDEOTOOLBOX,
    ff::AVPixelFormat::AV_PIX_FMT_VIDEOTOOLBOX,
));
#[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
const HW_DEVICE: Option<(ff::AVHWDeviceType, ff::AVPixelFormat)> = None;

/// `SWS_BILINEAR`: a `#define` before FFmpeg 8, an enum after — same value in both.
const SWS_BILINEAR: c_int = 2;

/// What decoded frames are converted to before they reach the [`FrameSink`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Output {
    /// Tightly packed BGRA ([`FrameImage::Bgra`]).
    Bgra,
    /// NV12 planes in system memory ([`FrameImage::Nv12`]).
    Nv12,
    /// Zero-copy D3D11 texture slices on the given device ([`FrameImage::D3d11`]).
    /// Falls back to [`Output::Nv12`] for software-decoded frames.
    #[cfg(target_os = "windows")]
    D3d11 {
        /// Raw `ID3D11Device*` owned by the renderer.
        device: usize,
    },
}

fn av_err(code: c_int) -> String {
    let mut buf = [0 as std::ffi::c_char; 128];
    unsafe {
        ff::av_strerror(code, buf.as_mut_ptr(), buf.len());
        CStr::from_ptr(buf.as_ptr()).to_string_lossy().into_owned()
    }
}

/// State the `get_format` callback needs (pointed to by `AVCodecContext.opaque`).
struct FormatChoice {
    hw_format: ff::AVPixelFormat,
    /// Allocate the frame pool shader-readable so the renderer can sample it.
    shader_readable: bool,
}

/// Picks the hardware surface format if the decoder offers it, else software.
unsafe extern "C" fn get_format(
    ctx: *mut ff::AVCodecContext,
    fmts: *const ff::AVPixelFormat,
) -> ff::AVPixelFormat {
    unsafe {
        let choice = &*((*ctx).opaque as *const FormatChoice);
        let mut p = fmts;
        while *p != ff::AVPixelFormat::AV_PIX_FMT_NONE {
            if *p == choice.hw_format {
                if choice.shader_readable {
                    #[cfg(target_os = "windows")]
                    if !d3d11::make_frames_shader_readable(ctx) {
                        tracing::warn!("could not create shader-readable decoder surfaces");
                    }
                }
                return *p;
            }
            p = p.add(1);
        }
        tracing::warn!("hardware surface format unavailable; decoding in software");
        ff::avcodec_default_get_format(ctx, fmts)
    }
}

#[cfg(target_os = "windows")]
mod d3d11 {
    use super::*;

    const D3D11_BIND_SHADER_RESOURCE: u32 = 0x8;

    /// `IUnknown::AddRef` through the COM vtable.
    pub unsafe fn add_ref(obj: usize) {
        unsafe {
            let vtbl = *(obj as *const *const unsafe extern "system" fn(usize) -> u32);
            (*vtbl.add(1))(obj);
        }
    }

    /// A D3D11VA device context wrapping the renderer's own `ID3D11Device`.
    pub unsafe fn device_from_renderer(device: usize) -> Option<*mut ff::AVBufferRef> {
        unsafe {
            let mut buf = ff::av_hwdevice_ctx_alloc(ff::AVHWDeviceType::AV_HWDEVICE_TYPE_D3D11VA);
            if buf.is_null() {
                return None;
            }
            let hwdev = (*buf).data as *mut ff::AVHWDeviceContext;
            let d3d = (*hwdev).hwctx as *mut ff::AVD3D11VADeviceContext;
            // FFmpeg releases the device when the context is freed.
            add_ref(device);
            (*d3d).device = device as *mut ff::ID3D11Device;
            let r = ff::av_hwdevice_ctx_init(buf);
            if r < 0 {
                tracing::warn!("D3D11VA on the renderer's device failed: {}", av_err(r));
                ff::av_buffer_unref(&mut buf);
                return None;
            }
            Some(buf)
        }
    }

    /// Called from `get_format`: allocate the decoder's texture array with
    /// `D3D11_BIND_SHADER_RESOURCE` (plus spare surfaces held by the renderer).
    pub unsafe fn make_frames_shader_readable(ctx: *mut ff::AVCodecContext) -> bool {
        unsafe {
            let mut frames: *mut ff::AVBufferRef = ptr::null_mut();
            if ff::avcodec_get_hw_frames_parameters(
                ctx,
                (*ctx).hw_device_ctx,
                ff::AVPixelFormat::AV_PIX_FMT_D3D11,
                &mut frames,
            ) < 0
            {
                return false;
            }
            let fctx = (*frames).data as *mut ff::AVHWFramesContext;
            let d3d = (*fctx).hwctx as *mut ff::AVD3D11VAFramesContext;
            (*d3d).BindFlags |= D3D11_BIND_SHADER_RESOURCE;
            // The renderer keeps the current frame (and the previous one until the
            // next paint) referenced; make sure the decoder never runs dry.
            (*fctx).initial_pool_size += 3;
            if ff::av_hwframe_ctx_init(frames) < 0 {
                ff::av_buffer_unref(&mut frames);
                return false;
            }
            ff::av_buffer_unref(&mut (*ctx).hw_frames_ctx);
            (*ctx).hw_frames_ctx = frames;
            true
        }
    }

    /// Keeps a decoded surface alive while the renderer uses it.
    pub struct FrameRef(pub *mut ff::AVFrame);
    // The AVFrame is only freed (never mutated) from other threads.
    unsafe impl Send for FrameRef {}
    unsafe impl Sync for FrameRef {}
    impl Drop for FrameRef {
        fn drop(&mut self) {
            unsafe { ff::av_frame_free(&mut self.0) }
        }
    }
}

pub struct FfmpegDecoder {
    sink: Arc<FrameSink>,
    prefer_hw: bool,
    output: Output,
    ctx: *mut ff::AVCodecContext,
    packet: *mut ff::AVPacket,
    frame: *mut ff::AVFrame,
    sw_frame: *mut ff::AVFrame,
    sws: *mut ff::SwsContext,
    choice: Box<FormatChoice>,
    pub hardware: bool,
    reported: bool,
    native_av1_hw: bool,
    params: Option<(VideoFormats, u32, u32, u32)>,
}

// FFmpeg contexts are only touched from the decoder thread.
unsafe impl Send for FfmpegDecoder {}

impl FfmpegDecoder {
    /// BGRA output (works with any renderer).
    pub fn new(sink: Arc<FrameSink>, prefer_hw: bool) -> Self {
        Self::with_output(sink, prefer_hw, Output::Bgra)
    }

    pub fn with_output(sink: Arc<FrameSink>, prefer_hw: bool, output: Output) -> Self {
        Self {
            sink,
            prefer_hw,
            output,
            ctx: ptr::null_mut(),
            packet: ptr::null_mut(),
            frame: ptr::null_mut(),
            sw_frame: ptr::null_mut(),
            sws: ptr::null_mut(),
            choice: Box::new(FormatChoice {
                hw_format: ff::AVPixelFormat::AV_PIX_FMT_NONE,
                shader_readable: false,
            }),
            hardware: false,
            reported: false,
            native_av1_hw: false,
            params: None,
        }
    }

    /// Codecs FFmpeg was built with decoders for.
    pub fn supported_formats() -> VideoFormats {
        let has = |id| unsafe { !ff::avcodec_find_decoder(id).is_null() };
        let mut f = VideoFormats::empty();
        if has(ff::AVCodecID::AV_CODEC_ID_H264) {
            f |= VideoFormats::H264;
        }
        if has(ff::AVCodecID::AV_CODEC_ID_HEVC) {
            f |= VideoFormats::H265;
        }
        if has(ff::AVCodecID::AV_CODEC_ID_AV1) {
            f |= VideoFormats::AV1_MAIN8;
        }
        f
    }

    fn close(&mut self) {
        unsafe {
            ff::sws_freeContext(self.sws);
            self.sws = ptr::null_mut();
            ff::av_frame_free(&mut self.frame);
            ff::av_frame_free(&mut self.sw_frame);
            ff::av_packet_free(&mut self.packet);
            ff::avcodec_free_context(&mut self.ctx);
        }
    }

    /// Convert a system-memory frame with swscale into `target`.
    fn scale(
        &mut self,
        src: *const ff::AVFrame,
        target: ff::AVPixelFormat,
        dst: [*mut u8; 2],
        dst_stride: [c_int; 2],
    ) -> Result<()> {
        unsafe {
            let (w, h) = ((*src).width, (*src).height);
            let fmt: ff::AVPixelFormat = std::mem::transmute((*src).format);
            self.sws = ff::sws_getCachedContext(
                self.sws,
                w,
                h,
                fmt,
                w,
                h,
                target,
                SWS_BILINEAR,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null(),
            );
            if self.sws.is_null() {
                return Err(Error::Decoder("sws_getCachedContext failed".into()));
            }
            // We ask the host for Rec. 601; honour the stream's range and keep it in the output.
            let full = (*src).color_range == ff::AVColorRange::AVCOL_RANGE_JPEG;
            let coeffs = ff::sws_getCoefficients(ff::SWS_CS_ITU601);
            let out_full = if target == ff::AVPixelFormat::AV_PIX_FMT_BGRA {
                1
            } else {
                full as c_int
            };
            ff::sws_setColorspaceDetails(
                self.sws,
                coeffs,
                full as c_int,
                coeffs,
                out_full,
                0,
                1 << 16,
                1 << 16,
            );
            let dst = [dst[0], dst[1], ptr::null_mut(), ptr::null_mut()];
            let dst_stride = [dst_stride[0], dst_stride[1], 0, 0];
            ff::sws_scale(
                self.sws,
                (*src).data.as_ptr() as *const *const u8,
                (*src).linesize.as_ptr(),
                0,
                h,
                dst.as_ptr(),
                dst_stride.as_ptr(),
            );
        }
        Ok(())
    }

    fn push(&self, image: FrameImage, w: c_int, h: c_int, frame_index: u32) {
        self.sink.push(DecodedFrame {
            image,
            frame_index,
            width: w as u32,
            height: h as u32,
            decoded_at: Instant::now(),
        });
    }

    /// Hand a system-memory frame to the sink in the configured format.
    fn emit_cpu(&mut self, src: *const ff::AVFrame, frame_index: u32) -> Result<()> {
        unsafe {
            let (w, h) = ((*src).width, (*src).height);
            if self.output == Output::Bgra {
                let mut out = vec![0u8; (w * h * 4) as usize];
                self.scale(
                    src,
                    ff::AVPixelFormat::AV_PIX_FMT_BGRA,
                    [out.as_mut_ptr(), ptr::null_mut()],
                    [w * 4, 0],
                )?;
                self.push(FrameImage::Bgra(out), w, h, frame_index);
                return Ok(());
            }
            // NV12: copy the planes straight through when the frame already is NV12
            // (hardware transfers), otherwise let swscale interleave the chroma.
            let (cw, ch) = ((w + 1) / 2, (h + 1) / 2);
            let (y_stride, uv_stride) = (w as usize, (cw * 2) as usize);
            let mut y = vec![0u8; y_stride * h as usize];
            let mut uv = vec![0u8; uv_stride * ch as usize];
            if (*src).format == ff::AVPixelFormat::AV_PIX_FMT_NV12 as c_int {
                for (plane, dst, stride, rows) in [
                    (0usize, &mut y, y_stride, h as usize),
                    (1, &mut uv, uv_stride, ch as usize),
                ] {
                    let line = (*src).linesize[plane] as usize;
                    for r in 0..rows {
                        let from =
                            std::slice::from_raw_parts((*src).data[plane].add(r * line), stride);
                        dst[r * stride..(r + 1) * stride].copy_from_slice(from);
                    }
                }
            } else {
                self.scale(
                    src,
                    ff::AVPixelFormat::AV_PIX_FMT_NV12,
                    [y.as_mut_ptr(), uv.as_mut_ptr()],
                    [y_stride as c_int, uv_stride as c_int],
                )?;
            }
            self.push(
                FrameImage::Nv12 {
                    y,
                    y_stride: y_stride as u32,
                    uv,
                    uv_stride: uv_stride as u32,
                },
                w,
                h,
                frame_index,
            );
        }
        Ok(())
    }

    fn decode_inner(&mut self, au: &AccessUnit) -> Result<()> {
        unsafe {
            let pkt = self.packet;
            (*pkt).data = au.data.as_ptr() as *mut u8;
            (*pkt).size = au.data.len() as c_int;
            (*pkt).pts = au.rtp_timestamp as i64;
            (*pkt).flags = if au.is_idr { ff::AV_PKT_FLAG_KEY } else { 0 };
            let r = ff::avcodec_send_packet(self.ctx, pkt);
            (*pkt).data = ptr::null_mut();
            (*pkt).size = 0;
            if r < 0 {
                return Err(Error::Decoder(format!(
                    "avcodec_send_packet: {}",
                    av_err(r)
                )));
            }
            loop {
                let r = ff::avcodec_receive_frame(self.ctx, self.frame);
                if r == ff::AVERROR(ff::EAGAIN) || r == ff::AVERROR_EOF {
                    return Ok(());
                }
                if r < 0 {
                    return Err(Error::Decoder(format!(
                        "avcodec_receive_frame: {}",
                        av_err(r)
                    )));
                }
                let is_hw = (*self.frame).format == self.choice.hw_format as c_int;
                if !self.reported {
                    self.reported = true;
                    tracing::info!(hardware = is_hw, output = ?self.output, "first frame decoded");
                }
                let res = if is_hw {
                    #[cfg(target_os = "windows")]
                    if self.choice.shader_readable {
                        // Zero-copy: hand the renderer this decoder surface (texture + slice).
                        let frame = self.frame;
                        let (w, h) = ((*frame).width, (*frame).height);
                        let texture = (*frame).data[0] as usize;
                        let array_index = (*frame).data[1] as usize as u32;
                        let owner = d3d11::FrameRef(ff::av_frame_clone(frame));
                        self.push(
                            FrameImage::D3d11 {
                                texture,
                                array_index,
                                owner: Box::new(owner),
                            },
                            w,
                            h,
                            au.frame_index,
                        );
                        ff::av_frame_unref(self.frame);
                        continue;
                    }
                    // Copy the hardware surface back to system memory (NV12).
                    let r = ff::av_hwframe_transfer_data(self.sw_frame, self.frame, 0);
                    if r < 0 {
                        Err(Error::Decoder(format!(
                            "av_hwframe_transfer_data: {}",
                            av_err(r)
                        )))
                    } else {
                        (*self.sw_frame).color_range = (*self.frame).color_range;
                        self.emit_cpu(self.sw_frame, au.frame_index)
                    }
                } else {
                    self.emit_cpu(self.frame, au.frame_index)
                };
                ff::av_frame_unref(self.frame);
                ff::av_frame_unref(self.sw_frame);
                res?;
            }
        }
    }
}

impl VideoDecoder for FfmpegDecoder {
    fn setup(&mut self, format: VideoFormats, width: u32, height: u32, fps: u32) -> Result<()> {
        self.close();
        let id = if is_av1(format) {
            ff::AVCodecID::AV_CODEC_ID_AV1
        } else if is_hevc(format) {
            ff::AVCodecID::AV_CODEC_ID_HEVC
        } else {
            ff::AVCodecID::AV_CODEC_ID_H264
        };
        self.params = Some((format, width, height, fps));
        unsafe {
            // Open the hardware device first: whether it exists decides the decoder.
            let mut dev: *mut ff::AVBufferRef = ptr::null_mut();
            self.choice.shader_readable = false;
            #[cfg(target_os = "windows")]
            if let (true, Output::D3d11 { device }) = (self.prefer_hw, self.output)
                && device != 0
                && let Some(buf) = d3d11::device_from_renderer(device)
            {
                dev = buf;
                self.choice.shader_readable = true;
            }
            if dev.is_null()
                && let (true, Some((dev_type, _))) = (self.prefer_hw, HW_DEVICE)
            {
                let r =
                    ff::av_hwdevice_ctx_create(&mut dev, dev_type, ptr::null(), ptr::null_mut(), 0);
                if r < 0 {
                    tracing::info!(
                        "no {dev_type:?} device ({}); using software decoding",
                        av_err(r)
                    );
                    dev = ptr::null_mut();
                }
            }
            // For AV1 with a hardware device, FFmpeg's native `av1` decoder is the one
            // that drives hwaccels; the default (libdav1d) is software-only — but the
            // native one can't decode in software, so it's only chosen with a device.
            let mut codec = ptr::null();
            self.native_av1_hw = false;
            if id == ff::AVCodecID::AV_CODEC_ID_AV1 && !dev.is_null() {
                codec = ff::avcodec_find_decoder_by_name(c"av1".as_ptr());
                self.native_av1_hw = !codec.is_null();
            }
            if codec.is_null() {
                codec = ff::avcodec_find_decoder(id);
            }
            if codec.is_null() {
                ff::av_buffer_unref(&mut dev);
                return Err(Error::Unsupported(format!(
                    "FFmpeg has no decoder for {format:?}"
                )));
            }
            self.ctx = ff::avcodec_alloc_context3(codec);
            let ctx = self.ctx;
            (*ctx).flags |= ff::AV_CODEC_FLAG_LOW_DELAY as c_int;
            (*ctx).flags2 |= ff::AV_CODEC_FLAG2_FAST as c_int;
            // Slice threads add no latency; frame threads would add a frame per thread.
            (*ctx).thread_type = ff::FF_THREAD_SLICE as c_int;
            (*ctx).thread_count = 0;
            (*ctx).width = width as c_int;
            (*ctx).height = height as c_int;

            self.hardware = false;
            if let (false, Some((_, pix))) = (dev.is_null(), HW_DEVICE) {
                self.choice.hw_format = pix;
                (*ctx).hw_device_ctx = ff::av_buffer_ref(dev);
                ff::av_buffer_unref(&mut dev);
                (*ctx).opaque = &*self.choice as *const FormatChoice as *mut _;
                (*ctx).get_format = Some(get_format);
                self.hardware = true;
            }
            let r = ff::avcodec_open2(ctx, codec, ptr::null_mut());
            if r < 0 {
                return Err(Error::Decoder(format!("avcodec_open2: {}", av_err(r))));
            }
            self.packet = ff::av_packet_alloc();
            self.frame = ff::av_frame_alloc();
            self.sw_frame = ff::av_frame_alloc();
            let name = CStr::from_ptr((*codec).name).to_string_lossy();
            tracing::info!(decoder = %name, hardware = self.hardware, zero_copy = self.choice.shader_readable, width, height, fps, "FFmpeg decoder ready");
        }
        Ok(())
    }

    /// FFmpeg's decoders handle multi-reference HEVC/AV1 streams (moonlight-qt enables RFI for these too).
    fn supports_rfi(&self, format: VideoFormats) -> bool {
        is_hevc(format) || is_av1(format)
    }

    fn decode(&mut self, au: &AccessUnit) -> bool {
        let mut result = self.decode_inner(au);
        if result.is_err() && self.native_av1_hw && !self.reported {
            // The GPU can't do AV1 after all: reopen with libdav1d (software) and retry.
            tracing::info!("hardware AV1 decode unavailable; falling back to software");
            self.prefer_hw = false;
            if let Some((f, w, h, fps)) = self.params
                && self.setup(f, w, h, fps).is_ok()
            {
                result = self.decode_inner(au);
            }
        }
        match result {
            Ok(()) => true,
            Err(e) => {
                tracing::debug!("decode error: {e}");
                false
            }
        }
    }
}

impl Drop for FfmpegDecoder {
    fn drop(&mut self) {
        self.close();
    }
}
