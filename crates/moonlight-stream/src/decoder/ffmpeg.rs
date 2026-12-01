//! Cross-platform decoder on FFmpeg (`--features ffmpeg`): the path for
//! Windows and Linux, and a fallback elsewhere.
//!
//! Hardware decoding is used when available — D3D11VA on Windows, VAAPI on
//! Linux, VideoToolbox on macOS — with frames copied back to system memory;
//! otherwise FFmpeg's software decoders (libdav1d for AV1). Output is BGRA,
//! which any renderer can upload as a texture.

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

fn av_err(code: c_int) -> String {
    let mut buf = [0 as std::ffi::c_char; 128];
    unsafe {
        ff::av_strerror(code, buf.as_mut_ptr(), buf.len());
        CStr::from_ptr(buf.as_ptr()).to_string_lossy().into_owned()
    }
}

/// Picks the hardware surface format if the decoder offers it, else software.
unsafe extern "C" fn get_format(
    ctx: *mut ff::AVCodecContext,
    fmts: *const ff::AVPixelFormat,
) -> ff::AVPixelFormat {
    unsafe {
        let wanted = *((*ctx).opaque as *const ff::AVPixelFormat);
        let mut p = fmts;
        while *p != ff::AVPixelFormat::AV_PIX_FMT_NONE {
            if *p == wanted {
                return *p;
            }
            p = p.add(1);
        }
        tracing::warn!("hardware surface format unavailable; decoding in software");
        ff::avcodec_default_get_format(ctx, fmts)
    }
}

pub struct FfmpegDecoder {
    sink: Arc<FrameSink>,
    prefer_hw: bool,
    ctx: *mut ff::AVCodecContext,
    packet: *mut ff::AVPacket,
    frame: *mut ff::AVFrame,
    sw_frame: *mut ff::AVFrame,
    sws: *mut ff::SwsContext,
    hw_format: Box<ff::AVPixelFormat>,
    pub hardware: bool,
    reported: bool,
    native_av1_hw: bool,
    params: Option<(VideoFormats, u32, u32, u32)>,
}

// FFmpeg contexts are only touched from the decoder thread.
unsafe impl Send for FfmpegDecoder {}

impl FfmpegDecoder {
    pub fn new(sink: Arc<FrameSink>, prefer_hw: bool) -> Self {
        Self {
            sink,
            prefer_hw,
            ctx: ptr::null_mut(),
            packet: ptr::null_mut(),
            frame: ptr::null_mut(),
            sw_frame: ptr::null_mut(),
            sws: ptr::null_mut(),
            hw_format: Box::new(ff::AVPixelFormat::AV_PIX_FMT_NONE),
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

    fn emit(&mut self, src: *const ff::AVFrame, frame_index: u32) -> Result<()> {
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
                ff::AVPixelFormat::AV_PIX_FMT_BGRA,
                SWS_BILINEAR,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null(),
            );
            if self.sws.is_null() {
                return Err(Error::Decoder("sws_getCachedContext failed".into()));
            }
            // We ask the host for Rec. 601; honour full/limited range from the stream.
            let full = (*src).color_range == ff::AVColorRange::AVCOL_RANGE_JPEG;
            let coeffs = ff::sws_getCoefficients(ff::SWS_CS_ITU601);
            ff::sws_setColorspaceDetails(
                self.sws,
                coeffs,
                full as c_int,
                coeffs,
                1,
                0,
                1 << 16,
                1 << 16,
            );
            let mut out = vec![0u8; (w * h * 4) as usize];
            let dst = [
                out.as_mut_ptr(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            ];
            let dst_stride = [w * 4, 0, 0, 0];
            ff::sws_scale(
                self.sws,
                (*src).data.as_ptr() as *const *const u8,
                (*src).linesize.as_ptr(),
                0,
                h,
                dst.as_ptr(),
                dst_stride.as_ptr(),
            );
            self.sink.push(DecodedFrame {
                image: FrameImage::Bgra(out),
                frame_index,
                width: w as u32,
                height: h as u32,
                decoded_at: Instant::now(),
            });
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
                let is_hw = (*self.frame).format == *self.hw_format as c_int;
                if !self.reported {
                    self.reported = true;
                    tracing::info!(hardware = is_hw, "first frame decoded");
                }
                let src = if is_hw {
                    // Copy the hardware surface back to system memory (NV12).
                    let r = ff::av_hwframe_transfer_data(self.sw_frame, self.frame, 0);
                    if r < 0 {
                        return Err(Error::Decoder(format!(
                            "av_hwframe_transfer_data: {}",
                            av_err(r)
                        )));
                    }
                    self.sw_frame
                } else {
                    self.frame
                };
                let res = self.emit(src, au.frame_index);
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
            if let (true, Some((dev_type, _))) = (self.prefer_hw, HW_DEVICE) {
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
                *self.hw_format = pix;
                (*ctx).hw_device_ctx = ff::av_buffer_ref(dev);
                ff::av_buffer_unref(&mut dev);
                (*ctx).opaque = &*self.hw_format as *const ff::AVPixelFormat as *mut _;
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
            tracing::info!(decoder = %name, hardware = self.hardware, width, height, fps, "FFmpeg decoder ready");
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
