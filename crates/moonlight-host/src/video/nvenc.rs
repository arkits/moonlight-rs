//! NVIDIA NVENC, driven directly (Windows: D3D11 textures from desktop
//! duplication, zero-copy; Linux: a CUDA context with system-memory input).
//!
//! Compared with FFmpeg's `*_nvenc`, this gives us `NvEncInvalidateRefFrames`:
//! when the client loses frames the encoder stops referencing them and the next
//! frame predicts from an older one — a small P-frame instead of a keyframe.

#![allow(non_upper_case_globals, non_camel_case_types, non_snake_case, dead_code, clippy::all)]

use std::collections::HashMap;
use std::ffi::{CString, c_int, c_void};
use std::ptr;

use ffmpeg_sys_next as ff;

use super::capture::{AvFrame, Frame};
use super::encoder::{Codec, EncodedFrame, EncoderConfig, Request, VideoEncoder};

#[allow(unused, unnecessary_transmutes, unsafe_op_in_unsafe_fn)]
mod sys {
    include!(concat!(env!("OUT_DIR"), "/nvenc.rs"));
}
use sys::*;

const API_VERSION: u32 = NVENCAPI_MAJOR_VERSION | (NVENCAPI_MINOR_VERSION << 24);
const fn struct_version(v: u32) -> u32 {
    API_VERSION | (v << 16) | (0x7 << 28)
}
const FUNCTION_LIST_VER: u32 = struct_version(2);
/// C enums are `i32` under MSVC but `u32` from bindgen on Linux.
#[allow(clippy::unnecessary_cast)]
const FORCE_IDR: u32 = (NV_ENC_PIC_FLAG_FORCEIDR | NV_ENC_PIC_FLAG_OUTPUT_SPSPPS) as u32;
const OPEN_SESSION_VER: u32 = struct_version(1);
const PRESET_CONFIG_VER: u32 = struct_version(4) | (1 << 31);
const CONFIG_VER: u32 = struct_version(8) | (1 << 31);
const INITIALIZE_VER: u32 = struct_version(5) | (1 << 31);
const PIC_PARAMS_VER: u32 = struct_version(6) | (1 << 31);
const LOCK_BITSTREAM_VER: u32 = struct_version(2);
const CREATE_BITSTREAM_VER: u32 = struct_version(1);
const CREATE_INPUT_VER: u32 = struct_version(1);
const LOCK_INPUT_VER: u32 = struct_version(1);
const REGISTER_RESOURCE_VER: u32 = struct_version(4);
const MAP_INPUT_VER: u32 = struct_version(4);
const CAPS_PARAM_VER: u32 = struct_version(1);
const INFINITE_GOP: u32 = 0xffff_ffff;

const fn guid(d1: u32, d2: u16, d3: u16, d4: [u8; 8]) -> GUID {
    GUID { Data1: d1 as _, Data2: d2, Data3: d3, Data4: d4 }
}
const CODEC_H264: GUID = guid(0x6bc82762, 0x4e63, 0x4ca4, [0xaa, 0x85, 0x1e, 0x50, 0xf3, 0x21, 0xf6, 0xbf]);
const CODEC_HEVC: GUID = guid(0x790cdc88, 0x4522, 0x4d7b, [0x94, 0x25, 0xbd, 0xa9, 0x97, 0x5f, 0x76, 0x3]);
const CODEC_AV1: GUID = guid(0x0a352289, 0x0aa7, 0x4759, [0x86, 0x2d, 0x5d, 0x15, 0xcd, 0x16, 0xd2, 0x54]);
const PRESET_P1: GUID = guid(0xfc0a8d3e, 0x45f8, 0x4cf8, [0x80, 0xc7, 0x29, 0x88, 0x71, 0x59, 0xe, 0xbf]);
const PROFILE_H264_HIGH: GUID = guid(0xe7cbc309, 0x4f7a, 0x4b89, [0xaf, 0x2a, 0xd5, 0x37, 0xc9, 0x2b, 0xe3, 0x10]);
const PROFILE_HEVC_MAIN10: GUID = guid(0xfa4d2b6c, 0x3a5b, 0x411a, [0x80, 0x18, 0x0a, 0x3f, 0x5e, 0x3c, 0x9b, 0xe5]);
const PROFILE_HEVC_MAIN: GUID = guid(0xb514c39a, 0xb55b, 0x40fa, [0x87, 0x8f, 0xf1, 0x25, 0x3b, 0x4d, 0xfd, 0xec]);
const PROFILE_AV1_MAIN: GUID = guid(0x5f2a39f5, 0xf14e, 0x4f95, [0x9a, 0x9e, 0xb7, 0x6d, 0x56, 0x8f, 0xcf, 0x97]);

// ---------------------------------------------------------------- dynamic loading

#[cfg(target_os = "windows")]
mod dl {
    use std::ffi::{CString, c_void};
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LoadLibraryA(name: *const i8) -> *mut c_void;
        fn GetProcAddress(module: *mut c_void, name: *const i8) -> *mut c_void;
    }
    pub fn open(name: &str) -> *mut c_void {
        let c = CString::new(name).unwrap();
        unsafe { LoadLibraryA(c.as_ptr()) }
    }
    pub fn sym(lib: *mut c_void, name: &str) -> *mut c_void {
        let c = CString::new(name).unwrap();
        unsafe { GetProcAddress(lib, c.as_ptr()) }
    }
}

#[cfg(target_os = "linux")]
mod dl {
    use std::ffi::{CString, c_void};
    pub fn open(name: &str) -> *mut c_void {
        let c = CString::new(name).unwrap();
        unsafe { libc::dlopen(c.as_ptr(), libc::RTLD_NOW) }
    }
    pub fn sym(lib: *mut c_void, name: &str) -> *mut c_void {
        let c = CString::new(name).unwrap();
        unsafe { libc::dlsym(lib, c.as_ptr()) }
    }
}

fn load_api() -> anyhow::Result<NV_ENCODE_API_FUNCTION_LIST> {
    let lib = dl::open(if cfg!(windows) { "nvEncodeAPI64.dll" } else { "libnvidia-encode.so.1" });
    if lib.is_null() {
        anyhow::bail!("NVIDIA encoder library not found (no NVIDIA GPU/driver)");
    }
    let max_ver = dl::sym(lib, "NvEncodeAPIGetMaxSupportedVersion");
    if !max_ver.is_null() {
        let f: unsafe extern "C" fn(*mut u32) -> NVENCSTATUS = unsafe { std::mem::transmute(max_ver) };
        let mut v = 0u32;
        unsafe { f(&mut v) };
        let need = (NVENCAPI_MAJOR_VERSION << 4) | NVENCAPI_MINOR_VERSION;
        if v < need {
            anyhow::bail!("NVIDIA driver too old for NVENC API {}.{} (driver supports {}.{})", NVENCAPI_MAJOR_VERSION, NVENCAPI_MINOR_VERSION, v >> 4, v & 0xf);
        }
    }
    let create = dl::sym(lib, "NvEncodeAPICreateInstance");
    if create.is_null() {
        anyhow::bail!("NvEncodeAPICreateInstance missing");
    }
    let create: unsafe extern "C" fn(*mut NV_ENCODE_API_FUNCTION_LIST) -> NVENCSTATUS = unsafe { std::mem::transmute(create) };
    let mut api: NV_ENCODE_API_FUNCTION_LIST = unsafe { std::mem::zeroed() };
    api.version = FUNCTION_LIST_VER;
    check(unsafe { create(&mut api) }, "NvEncodeAPICreateInstance")?;
    Ok(api)
}

fn check(status: NVENCSTATUS, what: &str) -> anyhow::Result<()> {
    if status == NV_ENC_SUCCESS { Ok(()) } else { anyhow::bail!("{what} failed (NVENCSTATUS {status})") }
}

macro_rules! call {
    ($api:expr, $f:ident ( $($arg:expr),* )) => {
        unsafe { ($api.$f.expect(stringify!($f)))($($arg),*) }
    };
}

// ---------------------------------------------------------------- devices

/// The device the session runs on.
enum Device {
    /// An `ID3D11Device*` owned by FFmpeg's capture graph (Windows).
    D3d11(*mut c_void),
    /// A CUDA context we created (Linux).
    Cuda { ctx: *mut c_void, lib: *mut c_void },
}

#[cfg(target_os = "linux")]
fn cuda_context() -> anyhow::Result<Device> {
    let lib = dl::open("libcuda.so.1");
    if lib.is_null() {
        anyhow::bail!("libcuda.so.1 not found");
    }
    unsafe {
        let init: unsafe extern "C" fn(u32) -> c_int = std::mem::transmute(dl::sym(lib, "cuInit"));
        let get: unsafe extern "C" fn(*mut c_int, c_int) -> c_int = std::mem::transmute(dl::sym(lib, "cuDeviceGet"));
        let create: unsafe extern "C" fn(*mut *mut c_void, u32, c_int) -> c_int = std::mem::transmute(dl::sym(lib, "cuCtxCreate_v2"));
        if init(0) != 0 {
            anyhow::bail!("cuInit failed");
        }
        let mut dev = 0;
        if get(&mut dev, 0) != 0 {
            anyhow::bail!("no CUDA device");
        }
        let mut ctx = ptr::null_mut();
        if create(&mut ctx, 0, dev) != 0 {
            anyhow::bail!("cuCtxCreate failed");
        }
        Ok(Device::Cuda { ctx, lib })
    }
}

/// `AVD3D11VADeviceContext` starts with the `ID3D11Device*`.
#[repr(C)]
struct D3d11DeviceContext {
    device: *mut c_void,
}

fn d3d11_device_of(frame: &AvFrame) -> Option<*mut c_void> {
    unsafe {
        let f = &*frame.as_ptr();
        if f.format != ff::AVPixelFormat::AV_PIX_FMT_D3D11 as c_int || f.hw_frames_ctx.is_null() {
            return None;
        }
        let frames = &*((*f.hw_frames_ctx).data as *const ff::AVHWFramesContext);
        let dev = &*((*frames.device_ref).data as *const ff::AVHWDeviceContext);
        let hw = dev.hwctx as *const D3d11DeviceContext;
        (!hw.is_null()).then(|| (*hw).device)
    }
}

// ---------------------------------------------------------------- encoder

pub struct NvEncoder {
    api: NV_ENCODE_API_FUNCTION_LIST,
    enc: *mut c_void,
    device: Device,
    codec: Codec,
    width: u32,
    height: u32,
    bitstream: NV_ENC_OUTPUT_PTR,
    /// Registered D3D11 textures by `(texture, array slice)`.
    registered: HashMap<(usize, u32), NV_ENC_REGISTERED_PTR>,
    /// System-memory input (Linux / CPU frames) and its scaler.
    input: Option<NV_ENC_INPUT_PTR>,
    sws: *mut ff::SwsContext,
    rfi: bool,
    name: String,
}

unsafe impl Send for NvEncoder {}

impl NvEncoder {
    /// Open for the first captured frame (D3D11 surfaces on Windows; anything on Linux).
    pub fn open(cfg: EncoderConfig, first: &Frame) -> anyhow::Result<Self> {
        let device = match first {
            Frame::Av(f) => match d3d11_device_of(f) {
                Some(d) => Device::D3d11(d),
                #[cfg(target_os = "linux")]
                None => cuda_context()?,
                #[cfg(not(target_os = "linux"))]
                None => anyhow::bail!("NVENC needs D3D11 frames on Windows"),
            },
            #[allow(unreachable_patterns)]
            _ => anyhow::bail!("unsupported frame type"),
        };
        let (w, h) = first.size();
        Self::open_on(cfg, device, w, h)
    }

    fn open_on(cfg: EncoderConfig, device: Device, width: u32, height: u32) -> anyhow::Result<Self> {
        let api = load_api()?;
        let mut params: NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS = unsafe { std::mem::zeroed() };
        params.version = OPEN_SESSION_VER;
        params.apiVersion = API_VERSION;
        let (dtype, dptr) = match &device {
            Device::D3d11(d) => (NV_ENC_DEVICE_TYPE_DIRECTX, *d),
            Device::Cuda { ctx, .. } => (NV_ENC_DEVICE_TYPE_CUDA, *ctx),
        };
        params.deviceType = dtype;
        params.device = dptr;
        let mut enc = ptr::null_mut();
        check(call!(api, nvEncOpenEncodeSessionEx(&mut params, &mut enc)), "nvEncOpenEncodeSessionEx")?;
        let mut me = Self {
            api,
            enc,
            device,
            codec: cfg.codec,
            width,
            height,
            bitstream: ptr::null_mut(),
            registered: HashMap::new(),
            input: None,
            sws: ptr::null_mut(),
            rfi: false,
            name: String::new(),
        };
        me.initialize(&cfg)?;
        Ok(me)
    }

    fn caps(&self, guid: GUID, cap: NV_ENC_CAPS) -> i32 {
        let mut p: NV_ENC_CAPS_PARAM = unsafe { std::mem::zeroed() };
        p.version = CAPS_PARAM_VER;
        p.capsToQuery = cap;
        let mut v = 0;
        let _ = call!(self.api, nvEncGetEncodeCaps(self.enc, guid, &mut p, &mut v));
        v
    }

    fn initialize(&mut self, cfg: &EncoderConfig) -> anyhow::Result<()> {
        let (codec_guid, profile) = match cfg.codec {
            Codec::H264 => (CODEC_H264, PROFILE_H264_HIGH),
            Codec::Hevc if cfg.color.hdr => (CODEC_HEVC, PROFILE_HEVC_MAIN10),
            Codec::Hevc => (CODEC_HEVC, PROFILE_HEVC_MAIN),
            Codec::Av1 => (CODEC_AV1, PROFILE_AV1_MAIN),
        };
        // Reference invalidation needs multiple references and driver support.
        self.rfi = cfg.max_ref_frames != 1 && self.caps(codec_guid, NV_ENC_CAPS_SUPPORT_REF_PIC_INVALIDATION) != 0;

        let mut preset: NV_ENC_PRESET_CONFIG = unsafe { std::mem::zeroed() };
        preset.version = PRESET_CONFIG_VER;
        preset.presetCfg.version = CONFIG_VER;
        check(
            call!(self.api, nvEncGetEncodePresetConfigEx(self.enc, codec_guid, PRESET_P1, NV_ENC_TUNING_INFO_ULTRA_LOW_LATENCY, &mut preset)),
            "nvEncGetEncodePresetConfigEx",
        )?;
        let mut config = preset.presetCfg;
        config.version = CONFIG_VER;
        config.profileGUID = profile;
        config.gopLength = INFINITE_GOP;
        config.frameIntervalP = 1;
        let bitrate = cfg.bitrate_kbps.saturating_mul(1000);
        let rc = &mut config.rcParams;
        rc.rateControlMode = NV_ENC_PARAMS_RC_CBR;
        rc.averageBitRate = bitrate;
        rc.maxBitRate = bitrate;
        // One frame of VBV: no frame may take longer than a frame interval to send.
        rc.vbvBufferSize = bitrate / cfg.fps.max(1);
        rc.vbvInitialDelay = rc.vbvBufferSize;
        let refs = if self.rfi { 5 } else { 1 };
        let full = cfg.color.full_range as u32;
        let (prim, trc, matrix) = match cfg.color.space {
            _ if cfg.color.hdr => (9, 16, 9), // BT.2020 + PQ (SMPTE ST 2084)
            1 => (1, 1, 1),  // BT.709
            2 => (9, 14, 9), // BT.2020
            _ => (6, 6, 6),  // SMPTE 170M (BT.601)
        };
        unsafe {
            match cfg.codec {
                Codec::H264 => {
                    let h = &mut config.encodeCodecConfig.h264Config;
                    h.set_repeatSPSPPS(1);
                    h.idrPeriod = INFINITE_GOP;
                    h.maxNumRefFrames = refs;
                    let vui = &mut h.h264VUIParameters;
                    vui.videoSignalTypePresentFlag = 1;
                    vui.videoFormat = NV_ENC_VUI_VIDEO_FORMAT_UNSPECIFIED;
                    vui.videoFullRangeFlag = full;
                    vui.colourDescriptionPresentFlag = 1;
                    vui.colourPrimaries = prim;
                    vui.transferCharacteristics = trc;
                    vui.colourMatrix = matrix;
                }
                Codec::Hevc => {
                    let h = &mut config.encodeCodecConfig.hevcConfig;
                    h.set_repeatSPSPPS(1);
                    if cfg.color.hdr {
                        h.set_pixelBitDepthMinus8(2);
                    }
                    h.idrPeriod = INFINITE_GOP;
                    h.maxNumRefFramesInDPB = refs;
                    let vui = &mut h.hevcVUIParameters;
                    vui.videoSignalTypePresentFlag = 1;
                    vui.videoFormat = NV_ENC_VUI_VIDEO_FORMAT_UNSPECIFIED;
                    vui.videoFullRangeFlag = full;
                    vui.colourDescriptionPresentFlag = 1;
                    vui.colourPrimaries = prim;
                    vui.transferCharacteristics = trc;
                    vui.colourMatrix = matrix;
                }
                Codec::Av1 => {
                    let a = &mut config.encodeCodecConfig.av1Config;
                    a.set_repeatSeqHdr(1);
                    a.idrPeriod = INFINITE_GOP;
                    a.maxNumRefFramesInDPB = refs;
                    a.colorPrimaries = prim;
                    a.transferCharacteristics = trc;
                    a.matrixCoefficients = matrix;
                    a.colorRange = full;
                }
            }
        }

        let mut init: NV_ENC_INITIALIZE_PARAMS = unsafe { std::mem::zeroed() };
        init.version = INITIALIZE_VER;
        init.encodeGUID = codec_guid;
        init.presetGUID = PRESET_P1;
        init.tuningInfo = NV_ENC_TUNING_INFO_ULTRA_LOW_LATENCY;
        init.encodeWidth = self.width;
        init.encodeHeight = self.height;
        init.darWidth = self.width;
        init.darHeight = self.height;
        init.maxEncodeWidth = self.width;
        init.maxEncodeHeight = self.height;
        init.frameRateNum = cfg.fps.max(1);
        init.frameRateDen = 1;
        init.enablePTD = 1;
        init.encodeConfig = &mut config;
        check(call!(self.api, nvEncInitializeEncoder(self.enc, &mut init)), "nvEncInitializeEncoder")?;

        let mut bs: NV_ENC_CREATE_BITSTREAM_BUFFER = unsafe { std::mem::zeroed() };
        bs.version = CREATE_BITSTREAM_VER;
        check(call!(self.api, nvEncCreateBitstreamBuffer(self.enc, &mut bs)), "nvEncCreateBitstreamBuffer")?;
        self.bitstream = bs.bitstreamBuffer;

        let dev = if matches!(self.device, Device::D3d11(_)) { "D3D11" } else { "CUDA" };
        let codec = match cfg.codec {
            Codec::H264 => "h264",
            Codec::Hevc => "hevc",
            Codec::Av1 => "av1",
        };
        self.name = format!("nvenc {codec} (direct, {dev}){}", if self.rfi { " + RFI" } else { "" });
        Ok(())
    }

    /// Map a D3D11 texture slice as encoder input (registering it on first use).
    fn map_d3d11(&mut self, frame: &AvFrame) -> anyhow::Result<(NV_ENC_INPUT_PTR, NV_ENC_BUFFER_FORMAT)> {
        let f = unsafe { &*frame.as_ptr() };
        let texture = f.data[0] as usize;
        let slice = f.data[1] as usize as u32;
        let sw = unsafe {
            let frames = &*((*f.hw_frames_ctx).data as *const ff::AVHWFramesContext);
            frames.sw_format
        };
        let fmt = match sw {
            ff::AVPixelFormat::AV_PIX_FMT_NV12 => NV_ENC_BUFFER_FORMAT_NV12,
            ff::AVPixelFormat::AV_PIX_FMT_P010LE => NV_ENC_BUFFER_FORMAT_YUV420_10BIT,
            // ddagrab's 10-bit (HDR) output.
            ff::AVPixelFormat::AV_PIX_FMT_X2BGR10LE => NV_ENC_BUFFER_FORMAT_ABGR10,
            _ => NV_ENC_BUFFER_FORMAT_ARGB,
        };
        let registered = match self.registered.get(&(texture, slice)) {
            Some(&r) => r,
            None => {
                let mut r: NV_ENC_REGISTER_RESOURCE = unsafe { std::mem::zeroed() };
                r.version = REGISTER_RESOURCE_VER;
                r.resourceType = NV_ENC_INPUT_RESOURCE_TYPE_DIRECTX;
                r.width = f.width as u32;
                r.height = f.height as u32;
                r.subResourceIndex = slice;
                r.resourceToRegister = texture as *mut c_void;
                r.bufferFormat = fmt;
                r.bufferUsage = NV_ENC_INPUT_IMAGE;
                check(call!(self.api, nvEncRegisterResource(self.enc, &mut r)), "nvEncRegisterResource")?;
                self.registered.insert((texture, slice), r.registeredResource);
                r.registeredResource
            }
        };
        let mut m: NV_ENC_MAP_INPUT_RESOURCE = unsafe { std::mem::zeroed() };
        m.version = MAP_INPUT_VER;
        m.registeredResource = registered;
        check(call!(self.api, nvEncMapInputResource(self.enc, &mut m)), "nvEncMapInputResource")?;
        Ok((m.mappedResource, m.mappedBufferFmt))
    }

    /// Copy a CPU frame (any format) into the NV12 system-memory input buffer.
    fn upload(&mut self, frame: &AvFrame) -> anyhow::Result<NV_ENC_INPUT_PTR> {
        let input = match self.input {
            Some(i) => i,
            None => {
                let mut c: NV_ENC_CREATE_INPUT_BUFFER = unsafe { std::mem::zeroed() };
                c.version = CREATE_INPUT_VER;
                c.width = self.width;
                c.height = self.height;
                c.bufferFmt = NV_ENC_BUFFER_FORMAT_NV12;
                check(call!(self.api, nvEncCreateInputBuffer(self.enc, &mut c)), "nvEncCreateInputBuffer")?;
                self.input = Some(c.inputBuffer);
                c.inputBuffer
            }
        };
        let mut lock: NV_ENC_LOCK_INPUT_BUFFER = unsafe { std::mem::zeroed() };
        lock.version = LOCK_INPUT_VER;
        lock.inputBuffer = input;
        check(call!(self.api, nvEncLockInputBuffer(self.enc, &mut lock)), "nvEncLockInputBuffer")?;
        unsafe {
            let src = &*frame.as_ptr();
            let (w, h) = (self.width as c_int, self.height as c_int);
            self.sws = ff::sws_getCachedContext(self.sws, src.width, src.height, frame.format(), w, h, ff::AVPixelFormat::AV_PIX_FMT_NV12, 2, ptr::null_mut(), ptr::null_mut(), ptr::null());
            let pitch = lock.pitch as c_int;
            let y = lock.bufferDataPtr as *mut u8;
            let uv = y.add(lock.pitch as usize * self.height as usize);
            let dst = [y, uv, ptr::null_mut(), ptr::null_mut()];
            let stride = [pitch, pitch, 0, 0];
            ff::sws_scale(self.sws, src.data.as_ptr() as *const *const u8, src.linesize.as_ptr(), 0, src.height, dst.as_ptr(), stride.as_ptr());
        }
        check(call!(self.api, nvEncUnlockInputBuffer(self.enc, input)), "nvEncUnlockInputBuffer")?;
        Ok(input)
    }
}

impl VideoEncoder for NvEncoder {
    fn name(&self) -> &str {
        &self.name
    }

    fn supports_rfi(&self) -> bool {
        self.rfi
    }

    fn encode(&mut self, frame: &Frame, index: u32, req: Request, out: &mut dyn FnMut(EncodedFrame)) -> anyhow::Result<()> {
        #[allow(irrefutable_let_patterns)]
        let Frame::Av(f) = frame else { anyhow::bail!("unsupported frame") };
        let mut recovering = false;
        let mut flags = 0u32;
        match req {
            Request::Idr => flags |= FORCE_IDR,
            Request::Invalidate { start, end } if self.rfi => {
                // Timestamps are frame indices, so invalidate exactly the lost range.
                for i in start..=end.min(start.saturating_add(16)) {
                    let _ = call!(self.api, nvEncInvalidateRefFrames(self.enc, i as u64));
                }
                recovering = true;
            }
            Request::Invalidate { .. } => flags |= FORCE_IDR,
            Request::None => {}
        }
        let (input, fmt, mapped) = match self.device {
            Device::D3d11(_) if f.format() == ff::AVPixelFormat::AV_PIX_FMT_D3D11 => {
                let (i, fmt) = self.map_d3d11(f)?;
                (i, fmt, true)
            }
            _ => (self.upload(f)?, NV_ENC_BUFFER_FORMAT_NV12, false),
        };
        let mut pic: NV_ENC_PIC_PARAMS = unsafe { std::mem::zeroed() };
        pic.version = PIC_PARAMS_VER;
        pic.inputWidth = self.width;
        pic.inputHeight = self.height;
        pic.inputBuffer = input;
        pic.bufferFmt = fmt;
        pic.outputBitstream = self.bitstream;
        pic.pictureStruct = NV_ENC_PIC_STRUCT_FRAME;
        pic.inputTimeStamp = index as u64;
        pic.encodePicFlags = flags;
        let status = call!(self.api, nvEncEncodePicture(self.enc, &mut pic));
        let result = (|| {
            check(status, "nvEncEncodePicture")?;
            let mut lock: NV_ENC_LOCK_BITSTREAM = unsafe { std::mem::zeroed() };
            lock.version = LOCK_BITSTREAM_VER;
            lock.outputBitstream = self.bitstream;
            check(call!(self.api, nvEncLockBitstream(self.enc, &mut lock)), "nvEncLockBitstream")?;
            let data = unsafe { std::slice::from_raw_parts(lock.bitstreamBufferPtr as *const u8, lock.bitstreamSizeInBytes as usize) };
            let keyframe = lock.pictureType == NV_ENC_PIC_TYPE_IDR || lock.pictureType == NV_ENC_PIC_TYPE_I;
            out(EncodedFrame { data, keyframe, recovery: recovering && !keyframe });
            check(call!(self.api, nvEncUnlockBitstream(self.enc, self.bitstream)), "nvEncUnlockBitstream")
        })();
        if mapped {
            let _ = call!(self.api, nvEncUnmapInputResource(self.enc, input));
        }
        result
    }
}

impl Drop for NvEncoder {
    fn drop(&mut self) {
        unsafe {
            for r in self.registered.drain().map(|(_, r)| r) {
                let _ = (self.api.nvEncUnregisterResource.unwrap())(self.enc, r);
            }
            if let Some(i) = self.input.take() {
                let _ = (self.api.nvEncDestroyInputBuffer.unwrap())(self.enc, i);
            }
            if !self.bitstream.is_null() {
                let _ = (self.api.nvEncDestroyBitstreamBuffer.unwrap())(self.enc, self.bitstream);
            }
            let _ = (self.api.nvEncDestroyEncoder.unwrap())(self.enc);
            if !self.sws.is_null() {
                ff::sws_freeContext(self.sws);
            }
            if let Device::Cuda { ctx, lib } = self.device {
                let destroy = dl::sym(lib, "cuCtxDestroy_v2");
                if !destroy.is_null() {
                    let f: unsafe extern "C" fn(*mut c_void) -> c_int = std::mem::transmute(destroy);
                    f(ctx);
                }
            }
        }
    }
}

/// Is direct NVENC with reference invalidation available? (Startup probe.)
pub fn probe_rfi() -> bool {
    #[cfg(target_os = "linux")]
    {
        let Ok(device) = cuda_context() else { return false };
        let cfg = EncoderConfig {
            codec: Codec::H264,
            width: 1280,
            height: 720,
            fps: 60,
            bitrate_kbps: 10_000,
            color: super::encoder::Colorimetry::from_csc_mode(0),
            max_ref_frames: 0,
        };
        return NvEncoder::open_on(cfg, device, 1280, 720).is_ok_and(|e| e.rfi);
    }
    #[cfg(target_os = "windows")]
    {
        // Needs a D3D11 device: just check the driver library is present; the real
        // capability is checked when the session opens.
        return load_api().is_ok();
    }
    #[allow(unreachable_code)]
    false
}

#[allow(unused)]
fn _cstr(s: &str) -> CString {
    CString::new(s).unwrap()
}
