//! Intel Quick Sync, driven directly through oneVPL / Media SDK (H.264 and HEVC,
//! 8-bit). The library is loaded at run time: the oneVPL dispatcher (`libvpl`)
//! when installed, else the GPU runtime itself (`libmfx-gen`, `libmfxhw64`).
//! Input is system-memory NV12; on Linux the session runs on a VA display opened
//! on the render node.
//!
//! Compared with FFmpeg's `*_qsv`, this gives per-frame reference list control
//! (`mfxExtAVCRefListCtrl`), which FFmpeg doesn't expose: frames are periodically
//! marked long-term, and after a loss the next frame predicts from one the client
//! still has (see [`super::ltr`]) — a small P-frame instead of a keyframe.

#![allow(non_upper_case_globals, non_camel_case_types, non_snake_case, dead_code, clippy::all)]

use std::ffi::c_void;
use std::ptr;

use super::capture::{AvFrame, Frame};
use super::dl;
use super::encoder::{Codec, EncodedFrame, EncoderConfig, Request, VideoEncoder};
use super::ltr::{Ltr, Plan};
use super::nv12::Nv12Writer;

#[allow(unused, unnecessary_transmutes, unsafe_op_in_unsafe_fn)]
mod sys {
    include!(concat!(env!("OUT_DIR"), "/vpl.rs"));
}
use sys::*;

/// Long-term reference slots.
const LTR_SLOTS: usize = 2;
const SYNC_TIMEOUT_MS: u32 = 1000;

#[cfg(target_os = "windows")]
const LIBRARIES: &[&str] = &["libvpl.dll", "libmfx64-gen.dll", "libmfxhw64.dll"];
#[cfg(target_os = "linux")]
const LIBRARIES: &[&str] = &["libvpl.so.2", "libmfx-gen.so.1.2", "libmfxhw64.so.1", "libmfx.so.1"];

#[cfg(target_os = "windows")]
const VIA: mfxIMPL = MFX_IMPL_VIA_D3D11 as mfxIMPL;
#[cfg(target_os = "linux")]
const VIA: mfxIMPL = MFX_IMPL_VIA_VAAPI as mfxIMPL;

/// `MFX_FRAMEORDER_UNKNOWN`: an unused reference-list entry.
const FRAMEORDER_UNKNOWN: u32 = u32::MAX;

// ---------------------------------------------------------------- library

struct Api {
    init: unsafe extern "C" fn(mfxIMPL, *mut mfxVersion, *mut mfxSession) -> mfxStatus,
    close: unsafe extern "C" fn(mfxSession) -> mfxStatus,
    set_handle: unsafe extern "C" fn(mfxSession, mfxHandleType, mfxHDL) -> mfxStatus,
    encode_init: unsafe extern "C" fn(mfxSession, *mut mfxVideoParam) -> mfxStatus,
    encode_close: unsafe extern "C" fn(mfxSession) -> mfxStatus,
    get_video_param: unsafe extern "C" fn(mfxSession, *mut mfxVideoParam) -> mfxStatus,
    encode_async: unsafe extern "C" fn(mfxSession, *mut mfxEncodeCtrl, *mut mfxFrameSurface1, *mut mfxBitstream, *mut mfxSyncPoint) -> mfxStatus,
    sync: unsafe extern "C" fn(mfxSession, mfxSyncPoint, mfxU32) -> mfxStatus,
}

fn load() -> anyhow::Result<(Api, &'static str)> {
    let found = dl::open_any(LIBRARIES);
    // Windows: FFmpeg's QSV support links the dispatcher statically, and it finds the
    // runtime in the driver store, which isn't on the search path. Have FFmpeg load
    // it, then take it from the process.
    #[cfg(target_os = "windows")]
    let found = found.or_else(|| {
        // Once per process; leaked on purpose: freeing it would unload the runtime.
        static PINNED: std::sync::Once = std::sync::Once::new();
        PINNED.call_once(|| {
            let mut dev = ptr::null_mut();
            unsafe { ffmpeg_sys_next::av_hwdevice_ctx_create(&mut dev, ffmpeg_sys_next::AVHWDeviceType::AV_HWDEVICE_TYPE_QSV, ptr::null(), ptr::null_mut(), 0) };
        });
        ["libmfx64-gen.dll", "libmfxhw64.dll"].into_iter().find_map(|n| {
            let h = dl::loaded(n);
            (!h.is_null()).then_some((h, n))
        })
    });
    let Some((lib, name)) = found else { anyhow::bail!("no oneVPL / Media SDK library (no Intel GPU runtime)") };
    let sym = |s: &str| -> anyhow::Result<*mut c_void> {
        let p = dl::sym(lib, s);
        anyhow::ensure!(!p.is_null(), "{name} has no {s}");
        Ok(p)
    };
    unsafe {
        Ok((
            Api {
                init: std::mem::transmute(sym("MFXInit")?),
                close: std::mem::transmute(sym("MFXClose")?),
                set_handle: std::mem::transmute(sym("MFXVideoCORE_SetHandle")?),
                encode_init: std::mem::transmute(sym("MFXVideoENCODE_Init")?),
                encode_close: std::mem::transmute(sym("MFXVideoENCODE_Close")?),
                get_video_param: std::mem::transmute(sym("MFXVideoENCODE_GetVideoParam")?),
                encode_async: std::mem::transmute(sym("MFXVideoENCODE_EncodeFrameAsync")?),
                sync: std::mem::transmute(sym("MFXVideoCORE_SyncOperation")?),
            },
            name,
        ))
    }
}

fn check(status: mfxStatus, what: &str) -> anyhow::Result<()> {
    // Warnings (> 0) mean "adjusted" or "partially accelerated": fine.
    if status >= MFX_ERR_NONE { Ok(()) } else { anyhow::bail!("{what} failed (mfxStatus {status})") }
}

// ---------------------------------------------------------------- VA display (Linux)

#[cfg(target_os = "linux")]
struct VaDisplay {
    display: *mut c_void,
    fd: i32,
    terminate: unsafe extern "C" fn(*mut c_void) -> i32,
}

#[cfg(target_os = "linux")]
impl VaDisplay {
    fn open() -> anyhow::Result<Self> {
        let node = std::env::var("MOONLIGHT_HOST_RENDER_NODE").unwrap_or_else(|_| "/dev/dri/renderD128".into());
        let va = dl::open("libva.so.2");
        let va_drm = dl::open("libva-drm.so.2");
        anyhow::ensure!(!va.is_null() && !va_drm.is_null(), "libva / libva-drm not installed");
        let get = dl::sym(va_drm, "vaGetDisplayDRM");
        let init = dl::sym(va, "vaInitialize");
        let terminate = dl::sym(va, "vaTerminate");
        anyhow::ensure!(!get.is_null() && !init.is_null() && !terminate.is_null(), "libva symbols missing");
        let path = std::ffi::CString::new(node.clone()).unwrap();
        let fd = unsafe { libc::open(path.as_ptr(), libc::O_RDWR | libc::O_CLOEXEC) };
        anyhow::ensure!(fd >= 0, "cannot open {node}: {}", std::io::Error::last_os_error());
        unsafe {
            let get: unsafe extern "C" fn(i32) -> *mut c_void = std::mem::transmute(get);
            let init: unsafe extern "C" fn(*mut c_void, *mut i32, *mut i32) -> i32 = std::mem::transmute(init);
            let display = get(fd);
            let (mut major, mut minor) = (0, 0);
            if display.is_null() || init(display, &mut major, &mut minor) != 0 {
                libc::close(fd);
                anyhow::bail!("vaInitialize failed on {node}");
            }
            Ok(Self { display, fd, terminate: std::mem::transmute(terminate) })
        }
    }
}

#[cfg(target_os = "linux")]
impl Drop for VaDisplay {
    fn drop(&mut self) {
        unsafe {
            (self.terminate)(self.display);
            libc::close(self.fd);
        }
    }
}

// ---------------------------------------------------------------- encoder

const fn fourcc(s: &[u8; 4]) -> u32 {
    s[0] as u32 | (s[1] as u32) << 8 | (s[2] as u32) << 16 | (s[3] as u32) << 24
}

fn header<T>(id: u32) -> mfxExtBuffer {
    mfxExtBuffer { BufferId: id, BufferSz: std::mem::size_of::<T>() as u32 }
}

/// One NV12 system-memory input surface.
struct Surface {
    surface: Box<mfxFrameSurface1>,
    _buffer: Vec<u8>,
}

/// Reference-list extension, filled per frame.
#[repr(C)]
struct Control {
    ctrl: mfxEncodeCtrl,
    refs: mfxExtAVCRefListCtrl,
    ext: [*mut mfxExtBuffer; 1],
}

/// Initialisation-time extension buffers (must outlive `MFXVideoENCODE_Init`).
struct InitExt {
    co: mfxExtCodingOption,
    co2: mfxExtCodingOption2,
    co3: mfxExtCodingOption3,
    vsi: mfxExtVideoSignalInfo,
    list: [*mut mfxExtBuffer; 4],
}

pub struct QsvEncoder {
    api: Api,
    session: mfxSession,
    #[cfg(target_os = "linux")]
    _va: VaDisplay,
    width: u32,
    height: u32,
    surfaces: Vec<Surface>,
    bitstream: mfxBitstream,
    _bits: Vec<u8>,
    control: Box<Control>,
    nv12: Nv12Writer,
    ltr: Option<Ltr>,
    name: String,
}

unsafe impl Send for QsvEncoder {}

impl QsvEncoder {
    pub fn open(cfg: EncoderConfig) -> anyhow::Result<Self> {
        anyhow::ensure!(cfg.codec != Codec::Av1, "direct Quick Sync does H.264 and HEVC");
        anyhow::ensure!(!cfg.color.hdr, "direct Quick Sync is 8-bit only");
        let (api, lib) = load()?;
        #[cfg(target_os = "linux")]
        let va = VaDisplay::open()?;
        let mut session: mfxSession = ptr::null_mut();
        let mut version: mfxVersion = unsafe { std::mem::zeroed() };
        version.__bindgen_anon_1.Major = 1;
        version.__bindgen_anon_1.Minor = 0;
        let mut status = unsafe { (api.init)(MFX_IMPL_HARDWARE_ANY as mfxIMPL | VIA, &mut version, &mut session) };
        if status < MFX_ERR_NONE {
            // The GPU runtime called directly only knows the plain hardware implementation.
            status = unsafe { (api.init)(MFX_IMPL_HARDWARE as mfxIMPL | VIA, &mut version, &mut session) };
        }
        check(status, "MFXInit")?;
        let mut me = Self {
            api,
            session,
            #[cfg(target_os = "linux")]
            _va: va,
            width: cfg.width,
            height: cfg.height,
            surfaces: Vec::new(),
            bitstream: unsafe { std::mem::zeroed() },
            _bits: Vec::new(),
            control: Box::new(unsafe { std::mem::zeroed() }),
            nv12: Nv12Writer::new(cfg.color),
            ltr: None,
            name: String::new(),
        };
        #[cfg(target_os = "linux")]
        check(unsafe { (me.api.set_handle)(me.session, MFX_HANDLE_VA_DISPLAY, me._va.display) }, "MFXVideoCORE_SetHandle(VA display)")?;
        me.initialize(&cfg)?;
        let codec = if cfg.codec == Codec::H264 { "h264" } else { "hevc" };
        me.name = format!("qsv {codec} (direct, {lib}){}", if me.ltr.is_some() { " + LTR" } else { "" });
        Ok(me)
    }

    fn initialize(&mut self, cfg: &EncoderConfig) -> anyhow::Result<()> {
        let align = |v: u32, a: u32| (v + a - 1) / a * a;
        let (aw, ah) = (align(self.width, 16), align(self.height, 16));
        let wants_ltr = cfg.max_ref_frames != 1;
        let refs = if wants_ltr { 1 + LTR_SLOTS as u16 } else { 1 };

        let mut p: mfxVideoParam = unsafe { std::mem::zeroed() };
        p.AsyncDepth = 1;
        p.IOPattern = MFX_IOPATTERN_IN_SYSTEM_MEMORY as u16;
        // Bitrates are 16-bit kbps fields scaled by BRCParamMultiplier.
        let kbps = cfg.bitrate_kbps.max(1);
        let mult = kbps.div_ceil(u16::MAX as u32).max(1);
        let buffer_kb = (kbps / 8 / cfg.fps.max(1)).max(1);
        unsafe {
            let m = &mut p.__bindgen_anon_1.mfx;
            m.BRCParamMultiplier = mult as u16;
            m.CodecId = if cfg.codec == Codec::H264 { MFX_CODEC_AVC as u32 } else { fourcc(b"HEVC") };
            m.CodecProfile = if cfg.codec == Codec::H264 { MFX_PROFILE_AVC_HIGH as u16 } else { MFX_PROFILE_HEVC_MAIN as u16 };
            let e = &mut m.__bindgen_anon_1.__bindgen_anon_1;
            e.TargetUsage = MFX_TARGETUSAGE_BEST_SPEED as u16;
            // Keyframes only when asked for; no B-frames.
            e.GopPicSize = u16::MAX;
            e.GopRefDist = 1;
            e.GopOptFlag = (MFX_GOP_CLOSED | MFX_GOP_STRICT) as u16;
            e.IdrInterval = 0;
            e.RateControlMethod = MFX_RATECONTROL_CBR as u16;
            e.__bindgen_anon_2.TargetKbps = (kbps / mult) as u16;
            e.__bindgen_anon_3.MaxKbps = (kbps / mult) as u16;
            // One frame of buffer, as with the other encoders.
            e.BufferSizeInKB = (buffer_kb.div_ceil(mult)).max(1) as u16;
            e.__bindgen_anon_1.InitialDelayInKB = (buffer_kb.div_ceil(mult) / 2).max(1) as u16;
            e.NumSlice = 1;
            e.NumRefFrame = refs;
            let fi = &mut m.FrameInfo;
            fi.FourCC = MFX_FOURCC_NV12 as u32;
            fi.ChromaFormat = MFX_CHROMAFORMAT_YUV420 as u16;
            fi.PicStruct = MFX_PICSTRUCT_PROGRESSIVE as u16;
            fi.FrameRateExtN = cfg.fps.max(1);
            fi.FrameRateExtD = 1;
            let r = &mut fi.__bindgen_anon_1.__bindgen_anon_1;
            r.Width = aw as u16;
            r.Height = ah as u16;
            r.CropW = self.width as u16;
            r.CropH = self.height as u16;
        }

        let mut ext: Box<InitExt> = Box::new(unsafe { std::mem::zeroed() });
        ext.co.Header = header::<mfxExtCodingOption>(fourcc(b"CDOP"));
        ext.co.MaxDecFrameBuffering = refs;
        ext.co.AUDelimiter = MFX_CODINGOPTION_OFF as u16;
        ext.co.PicTimingSEI = MFX_CODINGOPTION_OFF as u16;
        ext.co2.Header = header::<mfxExtCodingOption2>(fourcc(b"CDO2"));
        ext.co2.RepeatPPS = MFX_CODINGOPTION_ON as u16;
        ext.co2.LookAheadDepth = 0;
        ext.co2.AdaptiveI = MFX_CODINGOPTION_OFF as u16;
        ext.co2.AdaptiveB = MFX_CODINGOPTION_OFF as u16;
        ext.co3.Header = header::<mfxExtCodingOption3>(fourcc(b"CDO3"));
        ext.co3.ScenarioInfo = MFX_SCENARIO_REMOTE_GAMING as u16;
        let (prim, trc, matrix) = match cfg.color.space {
            1 => (1, 1, 1),  // BT.709
            2 => (9, 14, 9), // BT.2020
            _ => (6, 6, 6),  // SMPTE 170M (BT.601)
        };
        ext.vsi.Header = header::<mfxExtVideoSignalInfo>(fourcc(b"VSIN"));
        ext.vsi.VideoFormat = 5; // unspecified
        ext.vsi.VideoFullRange = cfg.color.full_range as u16;
        ext.vsi.ColourDescriptionPresent = 1;
        ext.vsi.ColourPrimaries = prim;
        ext.vsi.TransferCharacteristics = trc;
        ext.vsi.MatrixCoefficients = matrix;
        ext.list = [
            &mut ext.co as *mut _ as *mut mfxExtBuffer,
            &mut ext.co2 as *mut _ as *mut mfxExtBuffer,
            &mut ext.co3 as *mut _ as *mut mfxExtBuffer,
            &mut ext.vsi as *mut _ as *mut mfxExtBuffer,
        ];
        p.ExtParam = ext.list.as_mut_ptr();
        p.NumExtParam = ext.list.len() as u16;
        check(unsafe { (self.api.encode_init)(self.session, &mut p) }, "MFXVideoENCODE_Init")?;

        // What the encoder settled on: the DPB size decides whether LTRs fit.
        let mut got: mfxVideoParam = unsafe { std::mem::zeroed() };
        let granted_refs = if unsafe { (self.api.get_video_param)(self.session, &mut got) } >= MFX_ERR_NONE {
            unsafe { got.__bindgen_anon_1.mfx.__bindgen_anon_1.__bindgen_anon_1.NumRefFrame }
        } else {
            refs
        };
        let buffer_bytes = unsafe { got.__bindgen_anon_1.mfx.__bindgen_anon_1.__bindgen_anon_1.BufferSizeInKB } as usize * 1000 * mult as usize;
        if wants_ltr && granted_refs > LTR_SLOTS as u16 {
            self.ltr = Some(Ltr::for_fps(LTR_SLOTS, cfg.fps));
        } else if wants_ltr {
            tracing::debug!(granted_refs, "Quick Sync: too few reference frames for long-term references; loss recovery uses keyframes");
        }

        // Two input surfaces: one may still be locked by the encoder.
        let pitch = align(aw, 64) as usize;
        for _ in 0..2 {
            let mut buffer = vec![0u8; pitch * ah as usize * 3 / 2];
            let mut s: Box<mfxFrameSurface1> = Box::new(unsafe { std::mem::zeroed() });
            unsafe {
                s.Info = p.__bindgen_anon_1.mfx.FrameInfo;
                let d = &mut s.Data;
                d.__bindgen_anon_2.PitchLow = pitch as u16;
                d.PitchHigh = (pitch >> 16) as u16;
                d.__bindgen_anon_3.Y = buffer.as_mut_ptr();
                d.__bindgen_anon_4.UV = buffer.as_mut_ptr().add(pitch * ah as usize);
            }
            self.surfaces.push(Surface { surface: s, _buffer: buffer });
        }
        // Room for a keyframe well past the one-frame buffer.
        let max = (buffer_bytes * 4).max(self.width as usize * self.height as usize * 3 / 2).max(1 << 20);
        self._bits = vec![0u8; max];
        self.bitstream.Data = self._bits.as_mut_ptr();
        self.bitstream.MaxLength = max as u32;
        Ok(())
    }

    fn free_surface(&mut self) -> anyhow::Result<usize> {
        self.surfaces.iter().position(|s| s.surface.Data.Locked == 0).ok_or_else(|| anyhow::anyhow!("all Quick Sync input surfaces are busy"))
    }

    /// Fill the per-frame controls for `plan`; returns whether any were set.
    fn controls(&mut self, index: u32, req: Request, plan: &Plan, before: &[Option<u32>]) -> bool {
        let c = &mut *self.control;
        unsafe {
            c.ctrl = std::mem::zeroed();
            c.refs = std::mem::zeroed();
        }
        c.refs.Header = header::<mfxExtAVCRefListCtrl>(MFX_EXTBUFF_AVC_REFLIST_CTRL as u32);
        // Unused entries must say so: a zeroed one names frame 0.
        for e in c.refs.PreferredRefList.iter_mut().chain(c.refs.RejectedRefList.iter_mut()).chain(c.refs.LongTermRefList.iter_mut()) {
            e.FrameOrder = FRAMEORDER_UNKNOWN;
        }
        let progressive = MFX_PICSTRUCT_PROGRESSIVE as u16;
        let entry = |frame: u32, idx: u16| mfxExtAVCRefListCtrl__bindgen_ty_1 { FrameOrder: frame, PicStruct: progressive, ViewId: 0, LongTermIdx: idx, reserved: [0; 3] };
        let mut used = false;
        if plan.idr {
            c.ctrl.FrameType = (MFX_FRAMETYPE_I | MFX_FRAMETYPE_IDR | MFX_FRAMETYPE_REF) as u16;
            used = true;
        }
        // Unmark long-term references that were dropped or are being replaced.
        let mut rejected = 0;
        if let Some(ltr) = &self.ltr {
            for (k, old) in before.iter().enumerate() {
                if let Some(old) = *old {
                    if ltr.slot(k) != Some(old) && rejected < 16 {
                        c.refs.RejectedRefList[rejected] = entry(old, 0);
                        rejected += 1;
                    }
                }
            }
        }
        if let Some(k) = plan.reference {
            let frame = self.ltr.as_ref().and_then(|l| l.slot(k)).unwrap_or(0);
            c.refs.PreferredRefList[0] = entry(frame, k as u16);
            c.refs.NumRefIdxL0Active = 1;
            // And the recent short-term frames from the loss on, which the client
            // doesn't have (not ones still held as long-term references).
            let start = if let Request::Invalidate { start, .. } = req { start } else { index };
            let held = |f: u32| self.ltr.as_ref().is_some_and(|l| (0..l.slots()).any(|k| l.slot(k) == Some(f)));
            for f in (start.max(index.saturating_sub(4))..index).rev() {
                if rejected < 16 && !held(f) {
                    c.refs.RejectedRefList[rejected] = entry(f, 0);
                    rejected += 1;
                }
            }
        }
        if let Some(k) = plan.mark {
            c.refs.LongTermRefList[0] = entry(index, k as u16);
            c.refs.ApplyLongTermIdx = 1;
        }
        let refs_used = plan.mark.is_some() || plan.reference.is_some() || rejected > 0;
        if refs_used {
            c.ext[0] = &mut c.refs as *mut _ as *mut mfxExtBuffer;
            c.ctrl.ExtParam = c.ext.as_mut_ptr();
            c.ctrl.NumExtParam = 1;
        }
        used || refs_used
    }
}

impl VideoEncoder for QsvEncoder {
    fn name(&self) -> &str {
        &self.name
    }

    fn supports_rfi(&self) -> bool {
        self.ltr.is_some()
    }

    fn encode(&mut self, frame: &Frame, index: u32, req: Request, out: &mut dyn FnMut(EncodedFrame)) -> anyhow::Result<()> {
        #[allow(irrefutable_let_patterns)]
        let Frame::Av(f) = frame else { anyhow::bail!("unsupported frame") };
        let before: Vec<Option<u32>> = self.ltr.as_ref().map(|l| (0..l.slots()).map(|k| l.slot(k)).collect()).unwrap_or_default();
        let plan = match &mut self.ltr {
            Some(ltr) => ltr.plan(index, req),
            None => Plan { idr: req != Request::None, ..Plan::default() },
        };
        let i = self.free_surface()?;
        self.upload(i, f)?;
        let s = &mut *self.surfaces[i].surface;
        s.Data.FrameOrder = index;
        s.Data.TimeStamp = index as u64;
        let has_ctrl = self.controls(index, req, &plan, &before);
        let ctrl: *mut mfxEncodeCtrl = if has_ctrl { &mut self.control.ctrl } else { ptr::null_mut() };
        self.bitstream.DataOffset = 0;
        self.bitstream.DataLength = 0;
        let surface: *mut mfxFrameSurface1 = &mut *self.surfaces[i].surface;
        let mut sync: mfxSyncPoint = ptr::null_mut();
        let busy_until = std::time::Instant::now() + std::time::Duration::from_millis(SYNC_TIMEOUT_MS as u64);
        let mut status;
        loop {
            status = unsafe { (self.api.encode_async)(self.session, ctrl, surface, &mut self.bitstream, &mut sync) };
            if status == MFX_WRN_DEVICE_BUSY && std::time::Instant::now() < busy_until {
                std::thread::sleep(std::time::Duration::from_micros(500));
                continue;
            }
            break;
        }
        anyhow::ensure!(status != MFX_WRN_DEVICE_BUSY, "Quick Sync device stayed busy");
        if status == MFX_ERR_MORE_DATA {
            return Ok(()); // buffered (shouldn't happen without B-frames / lookahead)
        }
        check(status, "EncodeFrameAsync")?;
        check(unsafe { (self.api.sync)(self.session, sync, SYNC_TIMEOUT_MS) }, "SyncOperation")?;
        let bs = &self.bitstream;
        let data = unsafe { std::slice::from_raw_parts(bs.Data.add(bs.DataOffset as usize), bs.DataLength as usize) };
        let keyframe = bs.FrameType & (MFX_FRAMETYPE_IDR as u16) != 0;
        out(EncodedFrame { data, keyframe, recovery: plan.reference.is_some() && !keyframe });
        if keyframe && !plan.idr {
            if let Some(ltr) = &mut self.ltr {
                ltr.keyframe(index);
            }
        }
        Ok(())
    }
}

impl QsvEncoder {
    fn upload(&mut self, i: usize, frame: &AvFrame) -> anyhow::Result<()> {
        let s = &self.surfaces[i].surface;
        let d = &s.Data;
        let pitch = unsafe { d.__bindgen_anon_2.PitchLow } as usize | (d.PitchHigh as usize) << 16;
        let (y, uv) = unsafe { (d.__bindgen_anon_3.Y, d.__bindgen_anon_4.UV) };
        unsafe { self.nv12.write(frame, self.width, self.height, y, pitch, uv, pitch) }
    }
}

impl Drop for QsvEncoder {
    fn drop(&mut self) {
        unsafe {
            (self.api.encode_close)(self.session);
            (self.api.close)(self.session);
        }
    }
}

/// Can this machine encode with long-term references through Quick Sync? (Startup probe.)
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
    match QsvEncoder::open(cfg) {
        Ok(e) => e.ltr.is_some(),
        Err(e) => {
            tracing::debug!("direct Quick Sync unavailable: {e:#}");
            false
        }
    }
}
