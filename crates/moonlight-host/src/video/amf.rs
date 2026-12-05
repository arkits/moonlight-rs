//! AMD AMF (VCN), driven directly. The runtime (`amfrt64.dll`) ships with the
//! AMD driver. Input is D3D11 textures from desktop duplication, zero-copy, on the
//! capture's own device; anything else is converted into host-memory NV12.
//!
//! Compared with FFmpeg's `*_amf`, this gives per-frame control of long-term
//! references, which FFmpeg doesn't expose: frames are periodically marked as
//! LTRs, and after a loss the next frame predicts from one the client still has
//! (see [`super::ltr`]) — a small P-frame instead of a keyframe.

#![allow(non_upper_case_globals, non_camel_case_types, non_snake_case, dead_code, clippy::all)]

use std::ffi::c_void;
use std::ptr;

use ffmpeg_sys_next as ff;

use super::capture::{AvFrame, Frame};
use super::dl;
use super::encoder::{Codec, EncodedFrame, EncoderConfig, Request, VideoEncoder};
use super::ltr::{Ltr, Plan};
use super::nv12::Nv12Writer;

#[allow(unused, unnecessary_transmutes, unsafe_op_in_unsafe_fn)]
mod sys {
    include!(concat!(env!("OUT_DIR"), "/amf.rs"));
}
use sys::*;

/// Long-term reference slots (VCN's AVC encoder allows two at most on older parts).
const LTR_SLOTS: usize = 2;
/// How long one `QueryOutput` call may wait for the frame just submitted.
const QUERY_TIMEOUT_MS: i64 = 50;

const fn full_version() -> u64 {
    ((AMF_VERSION_MAJOR as u64) << 48) | ((AMF_VERSION_MINOR as u64) << 32) | ((AMF_VERSION_RELEASE as u64) << 16) | AMF_VERSION_BUILD_NUM as u64
}

const IID_AMF_BUFFER: AMFGuid = AMFGuid {
    data1: 0xb04b7248,
    data2: 0xb6f0,
    data3: 0x4321,
    data41: 0xb6,
    data42: 0x91,
    data43: 0xba,
    data44: 0xa4,
    data45: 0x74,
    data46: 0x0f,
    data47: 0x9f,
    data48: 0xcb,
};

/// `ID3D11Texture2D` private-data key that tells AMF which array slice to encode
/// (the same one FFmpeg uses).
#[repr(C)]
struct Guid {
    d1: u32,
    d2: u16,
    d3: u16,
    d4: [u8; 8],
}
const TEXTURE_ARRAY_INDEX: Guid = Guid { d1: 0x28115527, d2: 0xe7c3, d3: 0x4b66, d4: [0x99, 0xd3, 0x4f, 0x2a, 0xe6, 0xb4, 0x7f, 0xaf] };

/// NUL-terminated UTF-16 for AMF's `wchar_t` names.
fn w(s: &str) -> Vec<wchar_t> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

macro_rules! vcall {
    ($obj:expr, $f:ident ( $($arg:expr),* )) => {{
        let o = $obj;
        #[allow(unused_unsafe)]
        let r = unsafe { ((*(*o).pVtbl).$f.expect(stringify!($f)))(o $(, $arg)*) };
        r
    }};
}

fn check(r: AMF_RESULT, what: &str) -> anyhow::Result<()> {
    if r == AMF_OK { Ok(()) } else { anyhow::bail!("{what} failed (AMF_RESULT {r})") }
}

// ---------------------------------------------------------------- variants

fn variant(t: AMF_VARIANT_TYPE, fill: impl FnOnce(&mut AMFVariantStruct__bindgen_ty_1)) -> AMFVariantStruct {
    let mut v: AMFVariantStruct = unsafe { std::mem::zeroed() };
    v.type_ = t;
    fill(&mut v.__bindgen_anon_1);
    v
}
fn int(v: i64) -> AMFVariantStruct {
    variant(AMF_VARIANT_INT64, |u| u.int64Value = v)
}
fn boolean(v: bool) -> AMFVariantStruct {
    variant(AMF_VARIANT_BOOL, |u| u.boolValue = v as amf_bool)
}
fn size(width: u32, height: u32) -> AMFVariantStruct {
    variant(AMF_VARIANT_SIZE, |u| u.sizeValue = AMFSize { width: width as i32, height: height as i32 })
}
fn rate(num: u32, den: u32) -> AMFVariantStruct {
    variant(AMF_VARIANT_RATE, |u| u.rateValue = AMFRate { num, den })
}

// ---------------------------------------------------------------- property names

/// The per-codec spellings of the properties we use (AVC has no prefix, HEVC
/// `Hevc…`, AV1 `Av1…`).
struct Names {
    component: &'static str,
    usage: (&'static str, i64),
    profile: &'static str,
    quality: (&'static str, i64),
    rc: (&'static str, i64),
    target: &'static str,
    peak: &'static str,
    vbv: &'static str,
    frame_size: &'static str,
    frame_rate: &'static str,
    max_refs: &'static str,
    max_ltr: &'static str,
    ltr_mode: (&'static str, i64),
    query_timeout: &'static str,
    full_range: &'static str,
    color_profile: &'static str,
    transfer: &'static str,
    primaries: &'static str,
    /// What the input is (RGB textures are converted with this matrix and range).
    in_color: [&'static str; 3],
    bit_depth: &'static str,
    enforce_hrd: &'static str,
    filler: &'static str,
    /// Per frame.
    force_key: (&'static str, i64),
    insert_headers: &'static [&'static str],
    mark_ltr: &'static str,
    force_ltr: &'static str,
    /// On the output buffer, and which values are keyframes.
    output_type: (&'static str, &'static [i64]),
}

const AVC: Names = Names {
    component: "AMFVideoEncoderVCE_AVC",
    usage: ("Usage", AMF_VIDEO_ENCODER_USAGE_ULTRA_LOW_LATENCY as i64),
    profile: "Profile",
    quality: ("QualityPreset", AMF_VIDEO_ENCODER_QUALITY_PRESET_SPEED as i64),
    rc: ("RateControlMethod", AMF_VIDEO_ENCODER_RATE_CONTROL_METHOD_CBR as i64),
    target: "TargetBitrate",
    peak: "PeakBitrate",
    vbv: "VBVBufferSize",
    frame_size: "FrameSize",
    frame_rate: "FrameRate",
    max_refs: "MaxNumRefFrames",
    max_ltr: "MaxOfLTRFrames",
    ltr_mode: ("LTRMode", AMF_VIDEO_ENCODER_LTR_MODE_KEEP_UNUSED as i64),
    query_timeout: "QueryTimeout",
    full_range: "FullRangeColor",
    color_profile: "OutColorProfile",
    transfer: "OutColorTransferChar",
    primaries: "OutColorPrimaries",
    in_color: ["InColorProfile", "InColorTransferChar", "InColorPrimaries"],
    bit_depth: "ColorBitDepth",
    enforce_hrd: "EnforceHRD",
    filler: "FillerDataEnable",
    force_key: ("ForcePictureType", AMF_VIDEO_ENCODER_PICTURE_TYPE_IDR as i64),
    insert_headers: &["InsertSPS", "InsertPPS"],
    mark_ltr: "MarkCurrentWithLTRIndex",
    force_ltr: "ForceLTRReferenceBitfield",
    output_type: ("OutputDataType", &[AMF_VIDEO_ENCODER_OUTPUT_DATA_TYPE_IDR as i64, AMF_VIDEO_ENCODER_OUTPUT_DATA_TYPE_I as i64]),
};

const HEVC: Names = Names {
    component: "AMFVideoEncoderHW_HEVC",
    usage: ("HevcUsage", AMF_VIDEO_ENCODER_HEVC_USAGE_ULTRA_LOW_LATENCY as i64),
    profile: "HevcProfile",
    quality: ("HevcQualityPreset", AMF_VIDEO_ENCODER_HEVC_QUALITY_PRESET_SPEED as i64),
    rc: ("HevcRateControlMethod", AMF_VIDEO_ENCODER_HEVC_RATE_CONTROL_METHOD_CBR as i64),
    target: "HevcTargetBitrate",
    peak: "HevcPeakBitrate",
    vbv: "HevcVBVBufferSize",
    frame_size: "HevcFrameSize",
    frame_rate: "HevcFrameRate",
    max_refs: "HevcMaxNumRefFrames",
    max_ltr: "HevcMaxOfLTRFrames",
    ltr_mode: ("HevcLTRMode", AMF_VIDEO_ENCODER_HEVC_LTR_MODE_KEEP_UNUSED as i64),
    query_timeout: "HevcQueryTimeout",
    full_range: "HevcNominalRange",
    color_profile: "HevcOutColorProfile",
    transfer: "HevcOutColorTransferChar",
    primaries: "HevcOutColorPrimaries",
    in_color: ["HevcInColorProfile", "HevcInColorTransferChar", "HevcInColorPrimaries"],
    bit_depth: "HevcColorBitDepth",
    enforce_hrd: "HevcEnforceHRD",
    filler: "HevcFillerDataEnable",
    force_key: ("HevcForcePictureType", AMF_VIDEO_ENCODER_HEVC_PICTURE_TYPE_IDR as i64),
    insert_headers: &["HevcInsertHeader"],
    mark_ltr: "HevcMarkCurrentWithLTRIndex",
    force_ltr: "HevcForceLTRReferenceBitfield",
    output_type: ("HevcOutputDataType", &[AMF_VIDEO_ENCODER_HEVC_OUTPUT_DATA_TYPE_IDR as i64, AMF_VIDEO_ENCODER_HEVC_OUTPUT_DATA_TYPE_I as i64]),
};

const AV1: Names = Names {
    component: "AMFVideoEncoderHW_AV1",
    usage: ("Av1Usage", AMF_VIDEO_ENCODER_AV1_USAGE_ULTRA_LOW_LATENCY as i64),
    profile: "Av1Profile",
    quality: ("Av1QualityPreset", AMF_VIDEO_ENCODER_AV1_QUALITY_PRESET_SPEED as i64),
    rc: ("Av1RateControlMethod", AMF_VIDEO_ENCODER_AV1_RATE_CONTROL_METHOD_CBR as i64),
    target: "Av1TargetBitrate",
    peak: "Av1PeakBitrate",
    vbv: "Av1VBVBufferSize",
    frame_size: "Av1FrameSize",
    frame_rate: "Av1FrameRate",
    max_refs: "Av1MaxNumRefFrames",
    max_ltr: "Av1MaxNumLTRFrames",
    ltr_mode: ("Av1LTRMode", AMF_VIDEO_ENCODER_AV1_LTR_MODE_KEEP_UNUSED as i64),
    query_timeout: "Av1QueryTimeout",
    full_range: "Av1NominalRange",
    color_profile: "Av1OutputColorProfile",
    transfer: "Av1OutputColorTransferChar",
    primaries: "Av1OutputColorPrimaries",
    in_color: ["Av1InputColorProfile", "Av1InputColorTransferChar", "Av1InputColorPrimaries"],
    bit_depth: "Av1ColorBitDepth",
    enforce_hrd: "Av1EnforceHRD",
    filler: "Av1FillerData",
    force_key: ("Av1ForceFrameType", AMF_VIDEO_ENCODER_AV1_FORCE_FRAME_TYPE_KEY as i64),
    insert_headers: &["Av1ForceInsertSequenceHeader"],
    mark_ltr: "Av1MarkCurrentWithLTRIndex",
    force_ltr: "Av1ForceLTRReferenceBitfield",
    output_type: ("Av1OutputFrameType", &[AMF_VIDEO_ENCODER_AV1_OUTPUT_FRAME_TYPE_KEY as i64, AMF_VIDEO_ENCODER_AV1_OUTPUT_FRAME_TYPE_INTRA_ONLY as i64]),
};

// ---------------------------------------------------------------- runtime

struct Runtime {
    factory: *mut AMFFactory,
}

fn runtime() -> anyhow::Result<Runtime> {
    let lib = dl::open("amfrt64.dll");
    if lib.is_null() {
        anyhow::bail!("AMD AMF runtime not found (no AMD GPU/driver)");
    }
    let init = dl::sym(lib, "AMFInit");
    if init.is_null() {
        anyhow::bail!("AMFInit missing");
    }
    let init: unsafe extern "C" fn(u64, *mut *mut AMFFactory) -> AMF_RESULT = unsafe { std::mem::transmute(init) };
    let mut factory = ptr::null_mut();
    check(unsafe { init(full_version(), &mut factory) }, "AMFInit")?;
    Ok(Runtime { factory })
}

// ---------------------------------------------------------------- encoder

pub struct AmfEncoder {
    context: *mut AMFContext,
    encoder: *mut AMFComponent,
    names: &'static Names,
    width: u32,
    height: u32,
    format: AMF_SURFACE_FORMAT,
    /// The context runs on the capture's D3D11 device, so its textures go straight in.
    shared_device: bool,
    nv12: Nv12Writer,
    ltr: Option<Ltr>,
    frame_duration: i64,
    name: String,
}

unsafe impl Send for AmfEncoder {}

/// The AMF surface format for a D3D11 frame's texture format.
fn surface_format(frame: &AvFrame) -> Option<AMF_SURFACE_FORMAT> {
    unsafe {
        let f = &*frame.as_ptr();
        if f.format != ff::AVPixelFormat::AV_PIX_FMT_D3D11 as i32 || f.hw_frames_ctx.is_null() {
            return None;
        }
        let frames = &*((*f.hw_frames_ctx).data as *const ff::AVHWFramesContext);
        Some(match frames.sw_format {
            ff::AVPixelFormat::AV_PIX_FMT_NV12 => AMF_SURFACE_NV12,
            ff::AVPixelFormat::AV_PIX_FMT_P010LE => AMF_SURFACE_P010,
            ff::AVPixelFormat::AV_PIX_FMT_BGRA => AMF_SURFACE_BGRA,
            ff::AVPixelFormat::AV_PIX_FMT_X2BGR10LE => AMF_SURFACE_R10G10B10A2,
            _ => return None,
        })
    }
}

impl AmfEncoder {
    pub fn open(cfg: EncoderConfig, first: &Frame) -> anyhow::Result<Self> {
        #[allow(irrefutable_let_patterns)]
        let Frame::Av(f) = first else { anyhow::bail!("unsupported frame type") };
        let device = super::nvenc::d3d11_device_of(f);
        let gpu_format = device.and(surface_format(f));
        let (width, height) = match gpu_format {
            Some(_) => first.size(),
            None => (cfg.width, cfg.height),
        };
        match gpu_format {
            Some(format) => Self::open_on(cfg, device, format, width, height).or_else(|e| {
                // The capture's device isn't an AMD adapter (hybrid graphics): run on a
                // device of AMF's own and copy frames through host memory.
                tracing::debug!("AMF on the capture's device: {e:#}; trying host-memory input");
                Self::open_on(cfg, None, AMF_SURFACE_NV12, cfg.width, cfg.height)
            }),
            None => Self::open_on(cfg, None, AMF_SURFACE_NV12, width, height),
        }
    }

    fn open_on(cfg: EncoderConfig, device: Option<*mut c_void>, format: AMF_SURFACE_FORMAT, width: u32, height: u32) -> anyhow::Result<Self> {
        let rt = runtime()?;
        let names: &'static Names = match cfg.codec {
            Codec::H264 => &AVC,
            Codec::Hevc => &HEVC,
            Codec::Av1 => &AV1,
        };
        let mut context = ptr::null_mut();
        check(vcall!(rt.factory, CreateContext(&mut context)), "CreateContext")?;
        let mut me = Self {
            context,
            encoder: ptr::null_mut(),
            names,
            width,
            height,
            format,
            shared_device: device.is_some(),
            nv12: Nv12Writer::new(cfg.color),
            ltr: None,
            frame_duration: 10_000_000 / cfg.fps.max(1) as i64,
            name: String::new(),
        };
        // AMF_DX11_1 with the capture's device, or a device of AMF's own for CPU frames.
        check(vcall!(context, InitDX11(device.unwrap_or(ptr::null_mut()), AMF_DX11_1)), "InitDX11")?;
        let id = w(names.component);
        check(vcall!(rt.factory, CreateComponent(context, id.as_ptr(), &mut me.encoder)), "CreateComponent")?;
        me.configure(&cfg)?;
        check(vcall!(me.encoder, Init(format, width as i32, height as i32)), "encoder Init")?;
        let codec = match cfg.codec {
            Codec::H264 => "h264",
            Codec::Hevc => "hevc",
            Codec::Av1 => "av1",
        };
        let input = if me.shared_device { "D3D11" } else { "host memory" };
        me.name = format!("amf {codec} (direct, {input}){}", if me.ltr.is_some() { " + LTR" } else { "" });
        Ok(me)
    }

    fn set(&self, name: &str, value: AMFVariantStruct) -> AMF_RESULT {
        let n = w(name);
        vcall!(self.encoder, SetProperty(n.as_ptr(), value))
    }

    /// Static properties, before `Init`. Usage goes first: it resets the rest.
    fn configure(&mut self, cfg: &EncoderConfig) -> anyhow::Result<()> {
        let n = self.names;
        check(self.set(n.usage.0, int(n.usage.1)), "usage ultra-low-latency")?;
        let profile = match cfg.codec {
            Codec::H264 => AMF_VIDEO_ENCODER_PROFILE_HIGH as i64,
            Codec::Hevc if cfg.color.hdr => AMF_VIDEO_ENCODER_HEVC_PROFILE_MAIN_10 as i64,
            Codec::Hevc => AMF_VIDEO_ENCODER_HEVC_PROFILE_MAIN as i64,
            Codec::Av1 => AMF_VIDEO_ENCODER_AV1_PROFILE_MAIN as i64,
        };
        self.set(n.profile, int(profile));
        self.set(n.quality.0, int(n.quality.1));
        check(self.set(n.frame_size, size(self.width, self.height)), "frame size")?;
        self.set(n.frame_rate, rate(cfg.fps.max(1), 1));
        let bitrate = cfg.bitrate_kbps as i64 * 1000;
        self.set(n.rc.0, int(n.rc.1));
        self.set(n.target, int(bitrate));
        self.set(n.peak, int(bitrate));
        // One frame of VBV, as with the other encoders.
        self.set(n.vbv, int(bitrate / cfg.fps.max(1) as i64));
        self.set(n.enforce_hrd, boolean(true));
        self.set(n.filler, boolean(false));
        self.set(n.query_timeout, int(QUERY_TIMEOUT_MS));
        // Infinite GOP, no B-frames, parameter sets with every keyframe.
        match cfg.codec {
            Codec::H264 => {
                self.set("IDRPeriod", int(0));
                self.set("BPicturesPattern", int(0));
                self.set("LowLatencyInternal", boolean(true));
            }
            Codec::Hevc => {
                self.set("HevcGOPSize", int(0));
                self.set("HevcGOPSPerIDR", int(0));
                self.set("HevcHeaderInsertionMode", int(AMF_VIDEO_ENCODER_HEVC_HEADER_INSERTION_MODE_IDR_ALIGNED as i64));
                self.set("LowLatencyInternal", boolean(true));
            }
            Codec::Av1 => {
                self.set("Av1GOPSize", int(0));
                self.set("Av1HeaderInsertionMode", int(AMF_VIDEO_ENCODER_AV1_HEADER_INSERTION_MODE_KEY_FRAME_ALIGNED as i64));
                self.set("Av1EncodingLatencyMode", int(AMF_VIDEO_ENCODER_AV1_ENCODING_LATENCY_MODE_LOWEST_LATENCY as i64));
                // Otherwise the stream is padded to 64×16 and the client sees the padding.
                self.set("Av1AlignmentMode", int(AMF_VIDEO_ENCODER_AV1_ALIGNMENT_MODE_NO_RESTRICTIONS as i64));
            }
        }
        if cfg.color.hdr {
            self.set(n.bit_depth, int(AMF_COLOR_BIT_DEPTH_10 as i64));
        }
        let full = cfg.color.full_range;
        let (profile, primaries, transfer) = match cfg.color.space {
            _ if cfg.color.hdr => (if full { AMF_VIDEO_CONVERTER_COLOR_PROFILE_FULL_2020 } else { AMF_VIDEO_CONVERTER_COLOR_PROFILE_2020 }, AMF_COLOR_PRIMARIES_BT2020, AMF_COLOR_TRANSFER_CHARACTERISTIC_SMPTE2084),
            1 => (if full { AMF_VIDEO_CONVERTER_COLOR_PROFILE_FULL_709 } else { AMF_VIDEO_CONVERTER_COLOR_PROFILE_709 }, AMF_COLOR_PRIMARIES_BT709, AMF_COLOR_TRANSFER_CHARACTERISTIC_BT709),
            2 => (if full { AMF_VIDEO_CONVERTER_COLOR_PROFILE_FULL_2020 } else { AMF_VIDEO_CONVERTER_COLOR_PROFILE_2020 }, AMF_COLOR_PRIMARIES_BT2020, AMF_COLOR_TRANSFER_CHARACTERISTIC_BT2020_10),
            _ => (if full { AMF_VIDEO_CONVERTER_COLOR_PROFILE_FULL_601 } else { AMF_VIDEO_CONVERTER_COLOR_PROFILE_601 }, AMF_COLOR_PRIMARIES_SMPTE170M, AMF_COLOR_TRANSFER_CHARACTERISTIC_SMPTE170M),
        };
        self.set(n.full_range, boolean(full));
        self.set(n.color_profile, int(profile as i64));
        self.set(n.primaries, int(primaries as i64));
        self.set(n.transfer, int(transfer as i64));
        // The input is the same colour space: captured RGB or NV12 scaled to it.
        for (&name, v) in n.in_color.iter().zip([profile as i64, transfer as i64, primaries as i64]) {
            self.set(name, int(v));
        }

        // Clients that can't invalidate references ask for exactly one; keep to it.
        if cfg.max_ref_frames == 1 {
            self.set(n.max_refs, int(1));
        } else {
            let ltr = self.set(n.max_ltr, int(LTR_SLOTS as i64)) == AMF_OK && self.set(n.ltr_mode.0, int(n.ltr_mode.1)) == AMF_OK;
            self.set(n.max_refs, int(if ltr { 1 + LTR_SLOTS as i64 } else { 1 }));
            if ltr {
                self.ltr = Some(Ltr::for_fps(LTR_SLOTS, cfg.fps));
            } else {
                tracing::debug!("AMF: no long-term references on this encoder; loss recovery uses keyframes");
            }
        }
        Ok(())
    }

    /// Wrap a D3D11 texture slice (zero-copy) or copy the frame into a host surface.
    fn surface(&mut self, frame: &AvFrame) -> anyhow::Result<*mut AMFSurface> {
        let mut surface = ptr::null_mut();
        if self.shared_device && surface_format(frame) == Some(self.format) {
            let f = unsafe { &*frame.as_ptr() };
            let texture = f.data[0] as *mut c_void;
            let index = f.data[1] as usize as u32;
            // ID3D11DeviceChild::SetPrivateData (vtable slot 5).
            unsafe {
                type SetPrivateData = unsafe extern "system" fn(*mut c_void, *const Guid, u32, *const c_void) -> i32;
                let vtbl = *(texture as *const *const *const c_void);
                let set: SetPrivateData = std::mem::transmute(*vtbl.add(5));
                set(texture, &TEXTURE_ARRAY_INDEX, 4, (&index as *const u32).cast());
            }
            check(vcall!(self.context, CreateSurfaceFromDX11Native(texture, &mut surface, ptr::null_mut())), "CreateSurfaceFromDX11Native")?;
            return Ok(surface);
        }
        check(vcall!(self.context, AllocSurface(AMF_MEMORY_HOST, AMF_SURFACE_NV12, self.width as i32, self.height as i32, &mut surface)), "AllocSurface")?;
        let result = (|| unsafe {
            let y = vcall!(surface, GetPlaneAt(0));
            let uv = vcall!(surface, GetPlaneAt(1));
            anyhow::ensure!(!y.is_null() && !uv.is_null(), "host surface has no NV12 planes");
            let (yp, uvp) = (vcall!(y, GetNative()) as *mut u8, vcall!(uv, GetNative()) as *mut u8);
            let (ys, uvs) = (vcall!(y, GetHPitch()) as usize, vcall!(uv, GetHPitch()) as usize);
            self.nv12.write(frame, self.width, self.height, yp, ys, uvp, uvs)
        })();
        if let Err(e) = result {
            vcall!(surface, Release());
            return Err(e);
        }
        Ok(surface)
    }

    fn set_on(surface: *mut AMFSurface, name: &str, value: AMFVariantStruct) {
        let n = w(name);
        let _ = vcall!(surface, SetProperty(n.as_ptr(), value));
    }

    fn get_int(buffer: *mut AMFBuffer, name: &str) -> Option<i64> {
        let n = w(name);
        let mut v: AMFVariantStruct = unsafe { std::mem::zeroed() };
        (vcall!(buffer, GetProperty(n.as_ptr(), &mut v)) == AMF_OK && v.type_ == AMF_VARIANT_INT64).then(|| unsafe { v.__bindgen_anon_1.int64Value })
    }

    /// Wait for the frame just submitted (ultra-low-latency mode returns it before the next).
    fn query(&mut self) -> anyhow::Result<*mut AMFData> {
        let start = std::time::Instant::now();
        loop {
            let mut data = ptr::null_mut();
            let r = vcall!(self.encoder, QueryOutput(&mut data));
            if r == AMF_OK && !data.is_null() {
                return Ok(data);
            }
            if r != AMF_OK && r != AMF_REPEAT && r != AMF_NEED_MORE_INPUT {
                check(r, "QueryOutput")?;
            }
            if start.elapsed() > std::time::Duration::from_secs(1) {
                anyhow::bail!("AMF produced no output for a second");
            }
            if r != AMF_OK {
                // Runtimes without QueryTimeout return at once.
                std::thread::sleep(std::time::Duration::from_micros(200));
            }
        }
    }
}

impl VideoEncoder for AmfEncoder {
    fn name(&self) -> &str {
        &self.name
    }

    fn supports_rfi(&self) -> bool {
        self.ltr.is_some()
    }

    fn encode(&mut self, frame: &Frame, index: u32, req: Request, out: &mut dyn FnMut(EncodedFrame)) -> anyhow::Result<()> {
        #[allow(irrefutable_let_patterns)]
        let Frame::Av(f) = frame else { anyhow::bail!("unsupported frame") };
        let plan = match &mut self.ltr {
            Some(ltr) => ltr.plan(index, req),
            None => Plan { idr: req != Request::None, ..Plan::default() },
        };
        let surface = self.surface(f)?;
        let n = self.names;
        vcall!(surface, SetPts(index as i64 * self.frame_duration));
        if plan.idr {
            Self::set_on(surface, n.force_key.0, int(n.force_key.1));
            for h in n.insert_headers {
                Self::set_on(surface, h, boolean(true));
            }
        }
        if let Some(k) = plan.mark {
            Self::set_on(surface, n.mark_ltr, int(k as i64));
        }
        if let Some(k) = plan.reference {
            Self::set_on(surface, n.force_ltr, int(1 << k));
        }
        let submitted = vcall!(self.encoder, SubmitInput(surface as *mut AMFData));
        vcall!(surface, Release());
        check(submitted, "SubmitInput")?;
        let data = self.query()?;
        let mut buffer: *mut c_void = ptr::null_mut();
        let r = vcall!(data, QueryInterface(&IID_AMF_BUFFER, &mut buffer));
        vcall!(data, Release());
        check(r, "output QueryInterface(AMFBuffer)")?;
        let buffer = buffer as *mut AMFBuffer;
        let keyframe = Self::get_int(buffer, n.output_type.0).is_some_and(|t| n.output_type.1.contains(&t));
        let bytes = unsafe { std::slice::from_raw_parts(vcall!(buffer, GetNative()) as *const u8, vcall!(buffer, GetSize())) };
        out(EncodedFrame { data: bytes, keyframe, recovery: plan.reference.is_some() && !keyframe });
        vcall!(buffer, Release());
        if keyframe && !plan.idr {
            if let Some(ltr) = &mut self.ltr {
                ltr.keyframe(index);
            }
        }
        Ok(())
    }
}

impl Drop for AmfEncoder {
    fn drop(&mut self) {
        if !self.encoder.is_null() {
            vcall!(self.encoder, Terminate());
            vcall!(self.encoder, Release());
        }
        if !self.context.is_null() {
            vcall!(self.context, Terminate());
            vcall!(self.context, Release());
        }
    }
}

/// Can this machine encode with long-term references through AMF? Opens an
/// H.264 session on a device of AMF's own (startup probe).
pub fn probe_rfi() -> bool {
    let cfg = EncoderConfig {
        codec: Codec::H264,
        width: 1280,
        height: 720,
        fps: 60,
        bitrate_kbps: 10_000,
        color: super::encoder::Colorimetry::from_csc_mode(0),
        max_ref_frames: 0,
    };
    match AmfEncoder::open_on(cfg, None, AMF_SURFACE_NV12, 1280, 720) {
        Ok(e) => e.ltr.is_some(),
        Err(e) => {
            tracing::debug!("direct AMF unavailable: {e:#}");
            false
        }
    }
}
