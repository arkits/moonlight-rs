//! macOS native video path: IOSurface-backed `CVPixelBuffer`s straight into a
//! VideoToolbox compression session — no CPU copies, no colour conversion on the
//! CPU, the hardware encoder's low-latency rate control, and loss recovery
//! through long-term reference frames (LTR) instead of keyframes.
//!
//! Recovery: with LTR on, the encoder periodically marks a frame as a long-term
//! reference and tags it with a token. Tokens of frames the client has certainly
//! decoded (older than any loss it reported) are "acknowledged" back to the
//! encoder; when the client reports loss, the next frame is forced to predict
//! from an acknowledged LTR (`ForceLTRRefresh`) — a small P-frame instead of an IDR.

#![allow(non_upper_case_globals, non_snake_case)]

use std::collections::VecDeque;
use std::ffi::{CString, c_int, c_void};
use std::ptr;
use std::time::{Duration, Instant};

use core_foundation::array::CFArray;
use core_foundation::base::{CFType, TCFType};
use core_foundation::boolean::CFBoolean;
use core_foundation::dictionary::CFDictionary;
use core_foundation::number::CFNumber;
use core_foundation::string::{CFString, CFStringRef};
use ffmpeg_sys_next as ff;

use super::capture::{AvFrame, Capture, Frame, TestPattern};
use super::encoder::{Codec, EncodedFrame, EncoderConfig, Request, VideoEncoder};

type OSStatus = i32;
type CVPixelBufferRef = *mut c_void;
type CVPixelBufferPoolRef = *mut c_void;
type CMSampleBufferRef = *mut c_void;
type CMBlockBufferRef = *mut c_void;
type CMFormatDescriptionRef = *mut c_void;
type VTCompressionSessionRef = *mut c_void;
type CFDictionaryRef = *const c_void;
type CFArrayRef = *const c_void;
type CFTypeRef = *const c_void;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct CMTime {
    value: i64,
    timescale: i32,
    flags: u32,
    epoch: i64,
}

impl CMTime {
    fn new(value: i64, timescale: i32) -> Self {
        Self { value, timescale, flags: 1, epoch: 0 }
    }
    fn invalid() -> Self {
        Self { value: 0, timescale: 0, flags: 0, epoch: 0 }
    }
}

/// `'420f'`: NV12, full range.
pub const NV12_FULL: u32 = u32::from_be_bytes(*b"420f");
/// `'420v'`: NV12, video (limited) range.
pub const NV12_VIDEO: u32 = u32::from_be_bytes(*b"420v");
const BGRA: u32 = u32::from_be_bytes(*b"BGRA");
const CODEC_H264: u32 = u32::from_be_bytes(*b"avc1");
const CODEC_HEVC: u32 = u32::from_be_bytes(*b"hvc1");

type OutputCallback = extern "C" fn(*mut c_void, *mut c_void, OSStatus, u32, CMSampleBufferRef);

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRetain(cf: CFTypeRef) -> CFTypeRef;
    fn CFRelease(cf: CFTypeRef);
    fn CFArrayGetCount(a: CFArrayRef) -> isize;
    fn CFArrayGetValueAtIndex(a: CFArrayRef, i: isize) -> CFTypeRef;
    fn CFDictionaryGetValue(d: CFDictionaryRef, key: CFTypeRef) -> CFTypeRef;
    fn CFBooleanGetValue(b: CFTypeRef) -> u8;
    fn CFNumberGetValue(n: CFTypeRef, kind: isize, out: *mut c_void) -> u8;
}

#[link(name = "CoreVideo", kind = "framework")]
unsafe extern "C" {
    static kCVPixelBufferPixelFormatTypeKey: CFStringRef;
    static kCVPixelBufferWidthKey: CFStringRef;
    static kCVPixelBufferHeightKey: CFStringRef;
    static kCVPixelBufferIOSurfacePropertiesKey: CFStringRef;
    static kCVImageBufferYCbCrMatrixKey: CFStringRef;
    static kCVImageBufferYCbCrMatrix_ITU_R_601_4: CFStringRef;
    static kCVImageBufferYCbCrMatrix_ITU_R_709_2: CFStringRef;
    static kCVImageBufferYCbCrMatrix_ITU_R_2020: CFStringRef;
    static kCVImageBufferColorPrimariesKey: CFStringRef;
    static kCVImageBufferTransferFunctionKey: CFStringRef;
    fn CVPixelBufferPoolCreate(alloc: CFTypeRef, pool_attrs: CFDictionaryRef, pb_attrs: CFDictionaryRef, out: *mut CVPixelBufferPoolRef) -> i32;
    fn CVPixelBufferPoolCreatePixelBuffer(alloc: CFTypeRef, pool: CVPixelBufferPoolRef, out: *mut CVPixelBufferRef) -> i32;
    fn CVPixelBufferLockBaseAddress(pb: CVPixelBufferRef, flags: u64) -> i32;
    fn CVPixelBufferUnlockBaseAddress(pb: CVPixelBufferRef, flags: u64) -> i32;
    fn CVPixelBufferGetWidth(pb: CVPixelBufferRef) -> usize;
    fn CVPixelBufferGetHeight(pb: CVPixelBufferRef) -> usize;
    fn CVPixelBufferGetPixelFormatType(pb: CVPixelBufferRef) -> u32;
    fn CVPixelBufferGetBaseAddressOfPlane(pb: CVPixelBufferRef, plane: usize) -> *mut u8;
    fn CVPixelBufferGetBytesPerRowOfPlane(pb: CVPixelBufferRef, plane: usize) -> usize;
    fn CVPixelBufferGetBaseAddress(pb: CVPixelBufferRef) -> *mut u8;
    fn CVPixelBufferGetBytesPerRow(pb: CVPixelBufferRef) -> usize;
    fn CVBufferSetAttachment(buf: CVPixelBufferRef, key: CFStringRef, value: CFTypeRef, mode: u32);
}

#[link(name = "CoreMedia", kind = "framework")]
unsafe extern "C" {
    static kCMSampleAttachmentKey_NotSync: CFStringRef;
    fn CMSampleBufferGetDataBuffer(sb: CMSampleBufferRef) -> CMBlockBufferRef;
    fn CMSampleBufferGetFormatDescription(sb: CMSampleBufferRef) -> CMFormatDescriptionRef;
    fn CMSampleBufferGetSampleAttachmentsArray(sb: CMSampleBufferRef, create: u8) -> CFArrayRef;
    fn CMBlockBufferGetDataLength(bb: CMBlockBufferRef) -> usize;
    fn CMBlockBufferCopyDataBytes(bb: CMBlockBufferRef, offset: usize, len: usize, dest: *mut c_void) -> OSStatus;
    fn CMVideoFormatDescriptionGetH264ParameterSetAtIndex(d: CMFormatDescriptionRef, i: usize, ptr: *mut *const u8, size: *mut usize, count: *mut usize, nal_len: *mut c_int) -> OSStatus;
    fn CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(d: CMFormatDescriptionRef, i: usize, ptr: *mut *const u8, size: *mut usize, count: *mut usize, nal_len: *mut c_int) -> OSStatus;
}

#[link(name = "VideoToolbox", kind = "framework")]
unsafe extern "C" {
    fn VTCompressionSessionCreate(
        alloc: CFTypeRef,
        width: i32,
        height: i32,
        codec: u32,
        encoder_spec: CFDictionaryRef,
        source_attrs: CFDictionaryRef,
        compressed_alloc: CFTypeRef,
        callback: OutputCallback,
        refcon: *mut c_void,
        out: *mut VTCompressionSessionRef,
    ) -> OSStatus;
    fn VTSessionSetProperty(session: VTCompressionSessionRef, key: CFStringRef, value: CFTypeRef) -> OSStatus;
    fn VTCompressionSessionPrepareToEncodeFrames(session: VTCompressionSessionRef) -> OSStatus;
    fn VTCompressionSessionEncodeFrame(session: VTCompressionSessionRef, image: CVPixelBufferRef, pts: CMTime, duration: CMTime, props: CFDictionaryRef, refcon: *mut c_void, flags: *mut u32) -> OSStatus;
    fn VTCompressionSessionCompleteFrames(session: VTCompressionSessionRef, until: CMTime) -> OSStatus;
    fn VTCompressionSessionInvalidate(session: VTCompressionSessionRef);
}

unsafe extern "C" {
    fn dlopen(path: *const i8, mode: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, name: *const i8) -> *mut c_void;
}

/// Look up a `CFStringRef` constant by name (VideoToolbox keys differ across macOS
/// versions; resolving at runtime keeps older systems working).
fn vt_key(name: &str) -> Option<CFString> {
    static HANDLE: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    let h = *HANDLE.get_or_init(|| unsafe { dlopen(c"/System/Library/Frameworks/VideoToolbox.framework/VideoToolbox".as_ptr(), 1) as usize });
    if h == 0 {
        return None;
    }
    let cname = CString::new(name).unwrap();
    unsafe {
        let p = dlsym(h as *mut c_void, cname.as_ptr()) as *const CFStringRef;
        if p.is_null() || (*p).is_null() {
            return None;
        }
        Some(CFString::wrap_under_get_rule(*p))
    }
}

fn key(name: &str) -> CFString {
    vt_key(name).unwrap_or_else(|| panic!("VideoToolbox lacks {name}"))
}

// ---------------------------------------------------------------- pixel buffers

/// A retained `CVPixelBuffer`.
pub struct PixelBuffer(CVPixelBufferRef);

unsafe impl Send for PixelBuffer {}

impl PixelBuffer {
    /// Take ownership of a +1 reference.
    pub fn from_owned(pb: CVPixelBufferRef) -> Self {
        Self(pb)
    }
    /// Retain a borrowed reference.
    ///
    /// # Safety
    /// `pb` must be a valid `CVPixelBuffer`.
    pub unsafe fn retain(pb: CVPixelBufferRef) -> Self {
        unsafe { CFRetain(pb) };
        Self(pb)
    }
    pub fn as_ptr(&self) -> CVPixelBufferRef {
        self.0
    }
    pub fn size(&self) -> (u32, u32) {
        unsafe { (CVPixelBufferGetWidth(self.0) as u32, CVPixelBufferGetHeight(self.0) as u32) }
    }

    /// Copy into a system-memory `AVFrame` (for encoders that can't take IOSurfaces).
    pub fn to_avframe(&self) -> anyhow::Result<AvFrame> {
        unsafe {
            let fmt = CVPixelBufferGetPixelFormatType(self.0);
            let (w, h) = self.size();
            let av_fmt = match fmt {
                NV12_FULL | NV12_VIDEO => ff::AVPixelFormat::AV_PIX_FMT_NV12,
                BGRA => ff::AVPixelFormat::AV_PIX_FMT_BGRA,
                f => anyhow::bail!("unsupported pixel format {:?}", f.to_be_bytes()),
            };
            let f = ff::av_frame_alloc();
            (*f).format = av_fmt as c_int;
            (*f).width = w as c_int;
            (*f).height = h as c_int;
            if fmt == NV12_FULL {
                (*f).color_range = ff::AVColorRange::AVCOL_RANGE_JPEG;
            }
            ff::av_frame_get_buffer(f, 32);
            let out = AvFrame::new_ref(f);
            let mut f = f;
            ff::av_frame_free(&mut f);
            CVPixelBufferLockBaseAddress(self.0, 1);
            let planes: &[(usize, usize)] = if av_fmt == ff::AVPixelFormat::AV_PIX_FMT_NV12 { &[(0, h as usize), (1, h as usize / 2)] } else { &[(0, h as usize)] };
            let dst = &*out.as_ptr();
            for &(p, rows) in planes {
                let (src, sstride) = if av_fmt == ff::AVPixelFormat::AV_PIX_FMT_NV12 {
                    (CVPixelBufferGetBaseAddressOfPlane(self.0, p), CVPixelBufferGetBytesPerRowOfPlane(self.0, p))
                } else {
                    (CVPixelBufferGetBaseAddress(self.0), CVPixelBufferGetBytesPerRow(self.0))
                };
                let dstride = dst.linesize[p] as usize;
                let row = sstride.min(dstride);
                for y in 0..rows {
                    ptr::copy_nonoverlapping(src.add(y * sstride), dst.data[p].add(y * dstride), row);
                }
            }
            CVPixelBufferUnlockBaseAddress(self.0, 1);
            Ok(out)
        }
    }
}

impl Clone for PixelBuffer {
    fn clone(&self) -> Self {
        // SAFETY: we hold a reference to a valid buffer.
        unsafe { Self::retain(self.0) }
    }
}

impl Drop for PixelBuffer {
    fn drop(&mut self) {
        unsafe { CFRelease(self.0) };
    }
}

/// A pool of IOSurface-backed pixel buffers.
pub struct PixelBufferPool(CVPixelBufferPoolRef);

unsafe impl Send for PixelBufferPool {}

impl PixelBufferPool {
    pub fn new(width: u32, height: u32, format: u32) -> anyhow::Result<Self> {
        let attrs = unsafe {
            CFDictionary::from_CFType_pairs(&[
                (CFString::wrap_under_get_rule(kCVPixelBufferPixelFormatTypeKey).as_CFType(), CFNumber::from(format as i32).as_CFType()),
                (CFString::wrap_under_get_rule(kCVPixelBufferWidthKey).as_CFType(), CFNumber::from(width as i32).as_CFType()),
                (CFString::wrap_under_get_rule(kCVPixelBufferHeightKey).as_CFType(), CFNumber::from(height as i32).as_CFType()),
                (CFString::wrap_under_get_rule(kCVPixelBufferIOSurfacePropertiesKey).as_CFType(), CFDictionary::<CFType, CFType>::from_CFType_pairs(&[]).as_CFType()),
            ])
        };
        let mut pool = ptr::null_mut();
        let r = unsafe { CVPixelBufferPoolCreate(ptr::null(), ptr::null(), attrs.as_concrete_TypeRef() as CFDictionaryRef, &mut pool) };
        if r != 0 || pool.is_null() {
            anyhow::bail!("CVPixelBufferPoolCreate failed ({r})");
        }
        Ok(Self(pool))
    }

    pub fn get(&self) -> anyhow::Result<PixelBuffer> {
        let mut pb = ptr::null_mut();
        let r = unsafe { CVPixelBufferPoolCreatePixelBuffer(ptr::null(), self.0, &mut pb) };
        if r != 0 || pb.is_null() {
            anyhow::bail!("CVPixelBufferPoolCreatePixelBuffer failed ({r})");
        }
        Ok(PixelBuffer::from_owned(pb))
    }
}

impl Drop for PixelBufferPool {
    fn drop(&mut self) {
        unsafe { CFRelease(self.0) };
    }
}

/// The test pattern delivered the way ScreenCaptureKit delivers the screen:
/// NV12 in IOSurfaces from a pool.
pub struct PixelBufferPattern {
    pattern: super::capture::PacedPattern,
    pool: PixelBufferPool,
    sws: *mut ff::SwsContext,
    size: (u32, u32),
}

unsafe impl Send for PixelBufferPattern {}

impl PixelBufferPattern {
    pub fn new(width: u32, height: u32, fps: u32) -> anyhow::Result<Self> {
        Self::with(super::capture::PacedPattern::new(width, height, fps), width, height)
    }

    /// Deliver `pattern` (of size `width` × `height`) in IOSurfaces.
    pub fn with(pattern: super::capture::PacedPattern, width: u32, height: u32) -> anyhow::Result<Self> {
        Ok(Self { pattern, pool: PixelBufferPool::new(width, height, NV12_FULL)?, sws: ptr::null_mut(), size: (width, height) })
    }
}

impl Capture for PixelBufferPattern {
    fn next_frame(&mut self) -> anyhow::Result<Option<Frame>> {
        let src = self.pattern.tick();
        let pb = self.pool.get()?;
        let (w, h) = (self.size.0 as c_int, self.size.1 as c_int);
        unsafe {
            self.sws = ff::sws_getCachedContext(self.sws, w, h, ff::AVPixelFormat::AV_PIX_FMT_BGRA, w, h, ff::AVPixelFormat::AV_PIX_FMT_NV12, 2, ptr::null_mut(), ptr::null_mut(), ptr::null());
            let cs = ff::sws_getCoefficients(ff::SWS_CS_ITU601 as c_int);
            ff::sws_setColorspaceDetails(self.sws, cs, 1, cs, 1, 0, 1 << 16, 1 << 16);
            CVPixelBufferLockBaseAddress(pb.as_ptr(), 0);
            let dst = [CVPixelBufferGetBaseAddressOfPlane(pb.as_ptr(), 0), CVPixelBufferGetBaseAddressOfPlane(pb.as_ptr(), 1), ptr::null_mut(), ptr::null_mut()];
            let stride = [CVPixelBufferGetBytesPerRowOfPlane(pb.as_ptr(), 0) as c_int, CVPixelBufferGetBytesPerRowOfPlane(pb.as_ptr(), 1) as c_int, 0, 0];
            ff::sws_scale(self.sws, (*src).data.as_ptr() as *const *const u8, (*src).linesize.as_ptr(), 0, h, dst.as_ptr(), stride.as_ptr());
            CVPixelBufferUnlockBaseAddress(pb.as_ptr(), 0);
            CVBufferSetAttachment(pb.as_ptr(), kCVImageBufferYCbCrMatrixKey, kCVImageBufferYCbCrMatrix_ITU_R_601_4 as CFTypeRef, 1);
        }
        Ok(Some(Frame::PixelBuffer(pb)))
    }
    fn size(&self) -> (u32, u32) {
        self.size
    }
}

impl Drop for PixelBufferPattern {
    fn drop(&mut self) {
        if !self.sws.is_null() {
            unsafe { ff::sws_freeContext(self.sws) };
        }
    }
}

/// `'x420'`: 10-bit biplanar 4:2:0, video range.
pub const P010_VIDEO: u32 = u32::from_be_bytes(*b"x420");

/// An HDR10 test pattern in 10-bit IOSurfaces: PQ grey bars at 100 / 203 / 400 /
/// 1000 nits, a 0–1000 nit ramp, and a moving 1000-nit block.
pub struct HdrPattern {
    pool: PixelBufferPool,
    size: (u32, u32),
    n: u64,
    interval: Duration,
    next: Instant,
}

unsafe impl Send for HdrPattern {}

/// Nits → 10-bit limited-range PQ luma code, stored in the high bits of a u16.
fn pq_code(nits: f32) -> u16 {
    let (m1, m2, c1, c2, c3) = (0.159_301_76f32, 78.84375f32, 0.835_937_5f32, 18.851_563f32, 18.6875f32);
    let y = (nits / 10000.).clamp(0., 1.).powf(m1);
    let e = ((c1 + c2 * y) / (1. + c3 * y)).powf(m2);
    ((64. + e * 876.).round() as u16) << 6
}

impl HdrPattern {
    pub fn new(width: u32, height: u32, fps: u32) -> anyhow::Result<Self> {
        Ok(Self { pool: PixelBufferPool::new(width, height, P010_VIDEO)?, size: (width, height), n: 0, interval: Duration::from_secs_f64(1. / fps.max(1) as f64), next: Instant::now() })
    }
}

impl Capture for HdrPattern {
    fn next_frame(&mut self) -> anyhow::Result<Option<Frame>> {
        crate::rt::sleep_until(self.next);
        self.next = self.next.max(Instant::now() - self.interval) + self.interval;
        self.n += 1;
        let pb = self.pool.get()?;
        let (w, h) = (self.size.0 as usize, self.size.1 as usize);
        unsafe {
            CVPixelBufferLockBaseAddress(pb.as_ptr(), 0);
            let y = CVPixelBufferGetBaseAddressOfPlane(pb.as_ptr(), 0) as *mut u16;
            let ys = CVPixelBufferGetBytesPerRowOfPlane(pb.as_ptr(), 0) / 2;
            let uv = CVPixelBufferGetBaseAddressOfPlane(pb.as_ptr(), 1) as *mut u16;
            let uvs = CVPixelBufferGetBytesPerRowOfPlane(pb.as_ptr(), 1) / 2;
            let bars = [5.0f32, 100., 203., 400., 1000.];
            let block = (h / 5).max(8);
            let bx = ((self.n as usize * 10) % (w.saturating_sub(block).max(1) * 2)).min(2 * w.saturating_sub(block)) as isize;
            let bx = if bx as usize > w.saturating_sub(block) { 2 * w.saturating_sub(block) as isize - bx } else { bx } as usize;
            for row in 0..h {
                let line = std::slice::from_raw_parts_mut(y.add(row * ys), w);
                for (x, px) in line.iter_mut().enumerate() {
                    let nits = if row >= h * 2 / 3 && row < h * 2 / 3 + block && x >= bx && x < bx + block {
                        1000.
                    } else if row < h / 2 {
                        bars[x * bars.len() / w]
                    } else {
                        x as f32 / w as f32 * 1000.
                    };
                    *px = pq_code(nits);
                }
            }
            for row in 0..h / 2 {
                std::slice::from_raw_parts_mut(uv.add(row * uvs), w).fill(512 << 6);
            }
            CVPixelBufferUnlockBaseAddress(pb.as_ptr(), 0);
            for (key, value) in [
                (kCVImageBufferYCbCrMatrixKey, kCVImageBufferYCbCrMatrix_ITU_R_2020),
            ] {
                CVBufferSetAttachment(pb.as_ptr(), key, value as CFTypeRef, 1);
            }
            if let (Some(p), Some(t)) = (cv_key("kCVImageBufferColorPrimaries_ITU_R_2020"), cv_key("kCVImageBufferTransferFunction_SMPTE_ST_2084_PQ")) {
                CVBufferSetAttachment(pb.as_ptr(), kCVImageBufferColorPrimariesKey, p.as_concrete_TypeRef() as CFTypeRef, 1);
                CVBufferSetAttachment(pb.as_ptr(), kCVImageBufferTransferFunctionKey, t.as_concrete_TypeRef() as CFTypeRef, 1);
            }
        }
        Ok(Some(Frame::PixelBuffer(pb)))
    }
    fn size(&self) -> (u32, u32) {
        self.size
    }
}

// Keep TestPattern reachable for the CPU fallback in tests.
#[allow(dead_code)]
fn _uses(_: &TestPattern) {}

// ---------------------------------------------------------------- encoder

/// What the output callback hands back for one frame.
struct Output {
    data: Vec<u8>,
    keyframe: bool,
    ltr_token: Option<i64>,
}

struct CallbackState {
    codec: Codec,
    out: Vec<Output>,
    error: Option<OSStatus>,
}

extern "C" fn on_encoded(refcon: *mut c_void, _frame: *mut c_void, status: OSStatus, _flags: u32, sb: CMSampleBufferRef) {
    let state = unsafe { &mut *(refcon as *mut CallbackState) };
    if status != 0 {
        state.error = Some(status);
        return;
    }
    if sb.is_null() {
        // The rate controller dropped this frame (content far above the bitrate):
        // nothing to send, and the next frame still predicts from the last one sent.
        return;
    }
    unsafe {
        let mut keyframe = true;
        let mut ltr_token = None;
        let attachments = CMSampleBufferGetSampleAttachmentsArray(sb, 0);
        if !attachments.is_null() && CFArrayGetCount(attachments) > 0 {
            let dict = CFArrayGetValueAtIndex(attachments, 0);
            let not_sync = CFDictionaryGetValue(dict, kCMSampleAttachmentKey_NotSync as CFTypeRef);
            keyframe = not_sync.is_null() || CFBooleanGetValue(not_sync) == 0;
            if let Some(k) = vt_key("kVTSampleAttachmentKey_RequireLTRAcknowledgementToken") {
                let t = CFDictionaryGetValue(dict, k.as_concrete_TypeRef() as CFTypeRef);
                if !t.is_null() {
                    let mut v: i64 = 0;
                    CFNumberGetValue(t, 4 /* kCFNumberSInt64Type */, &mut v as *mut i64 as *mut c_void);
                    ltr_token = Some(v);
                }
            }
        }
        let mut data = Vec::new();
        let desc = CMSampleBufferGetFormatDescription(sb);
        // Annex B: parameter sets in front of every keyframe.
        if keyframe && !desc.is_null() {
            let mut i = 0;
            loop {
                let (mut p, mut size, mut count, mut nal_len) = (ptr::null(), 0usize, 0usize, 0);
                let r = match state.codec {
                    Codec::Hevc => CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(desc, i, &mut p, &mut size, &mut count, &mut nal_len),
                    _ => CMVideoFormatDescriptionGetH264ParameterSetAtIndex(desc, i, &mut p, &mut size, &mut count, &mut nal_len),
                };
                if r != 0 {
                    break;
                }
                data.extend_from_slice(&[0, 0, 0, 1]);
                data.extend_from_slice(std::slice::from_raw_parts(p, size));
                i += 1;
                if i >= count {
                    break;
                }
            }
        }
        // AVCC/HVCC (4-byte big-endian lengths) → Annex B start codes.
        let bb = CMSampleBufferGetDataBuffer(sb);
        let len = CMBlockBufferGetDataLength(bb);
        let mut avcc = vec![0u8; len];
        CMBlockBufferCopyDataBytes(bb, 0, len, avcc.as_mut_ptr() as *mut c_void);
        let mut o = 0;
        while o + 4 <= avcc.len() {
            let n = u32::from_be_bytes(avcc[o..o + 4].try_into().unwrap()) as usize;
            o += 4;
            if o + n > avcc.len() {
                break;
            }
            data.extend_from_slice(&[0, 0, 0, 1]);
            data.extend_from_slice(&avcc[o..o + n]);
            o += n;
        }
        state.out.push(Output { data, keyframe, ltr_token });
    }
}

/// Long-term reference bookkeeping.
#[derive(Default)]
struct Ltr {
    /// `(token, frame index, encoded at)` of LTR frames not yet acknowledged.
    pending: VecDeque<(i64, u32, Instant)>,
    /// Tokens to acknowledge on the next encode.
    to_ack: Vec<i64>,
    /// Some LTR has been acknowledged, so a refresh can avoid a keyframe.
    have_acked: bool,
}

/// Implicitly acknowledge LTRs this old: any loss would have been reported by then.
const LTR_ACK_AFTER: Duration = Duration::from_millis(300);

pub struct VtEncoder {
    session: VTCompressionSessionRef,
    state: Box<CallbackState>,
    name: String,
    fps: u32,
    pts: i64,
    ltr: Option<Ltr>,
    size: (u32, u32),
    cfg: EncoderConfig,
    /// Opened with low-latency rate control (needed for LTR, but slower per frame).
    low_latency: bool,
    /// Consecutive frames that took longer to encode than the frame interval.
    slow_frames: u32,
}

unsafe impl Send for VtEncoder {}

impl VtEncoder {
    /// Set the average bitrate, and cap any one second at 1.5× it so keyframes can't
    /// blow the client's buffer. Returns whether VideoToolbox accepted both.
    fn apply_bitrate(&self, kbps: u32) -> bool {
        let set = |name: &str, value: CFType| -> OSStatus {
            match vt_key(name) {
                Some(k) => unsafe { VTSessionSetProperty(self.session, k.as_concrete_TypeRef(), value.as_CFTypeRef()) },
                None => -1,
            }
        };
        let bytes_per_sec = kbps as f64 * 1000.0 / 8.0;
        let limits = CFArray::from_CFTypes(&[CFNumber::from(bytes_per_sec * 1.5).as_CFType(), CFNumber::from(1.0f64).as_CFType()]);
        let a = set("kVTCompressionPropertyKey_AverageBitRate", CFNumber::from(kbps as i64 * 1000).as_CFType());
        let b = set("kVTCompressionPropertyKey_DataRateLimits", limits.as_CFType());
        a == 0 && b == 0
    }

    pub fn open(cfg: EncoderConfig) -> anyhow::Result<Self> {
        // Low-latency rate control is what enables long-term references (loss recovery
        // without keyframes), but it encodes ~2 ms slower per frame on Apple silicon.
        // Use it when the client can take advantage of LTR (it allows more than one
        // reference frame); otherwise the plain real-time encoder is faster.
        let wants_ltr = cfg.max_ref_frames != 1;
        let order = if wants_ltr { [true, false] } else { [false, true] };
        let mut last = None;
        for low_latency in order {
            match Self::open_with(cfg, low_latency) {
                Ok(e) => return Ok(e),
                Err(e) => {
                    tracing::debug!(low_latency, "VideoToolbox: {e:#}");
                    last = Some(e);
                }
            }
        }
        Err(last.unwrap())
    }

    fn open_with(cfg: EncoderConfig, low_latency: bool) -> anyhow::Result<Self> {
        let codec = match cfg.codec {
            Codec::H264 => CODEC_H264,
            Codec::Hevc => CODEC_HEVC,
            Codec::Av1 => anyhow::bail!("VideoToolbox has no AV1 encoder"),
        };
        let mut spec: Vec<(CFType, CFType)> = vec![(key("kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder").as_CFType(), CFBoolean::true_value().as_CFType())];
        if low_latency {
            let k = vt_key("kVTVideoEncoderSpecification_EnableLowLatencyRateControl").ok_or_else(|| anyhow::anyhow!("no low-latency key"))?;
            spec.push((k.as_CFType(), CFBoolean::true_value().as_CFType()));
        }
        let spec = CFDictionary::from_CFType_pairs(&spec);
        let mut state = Box::new(CallbackState { codec: cfg.codec, out: Vec::new(), error: None });
        let mut session = ptr::null_mut();
        let r = unsafe {
            VTCompressionSessionCreate(
                ptr::null(),
                cfg.width as i32,
                cfg.height as i32,
                codec,
                spec.as_concrete_TypeRef() as CFDictionaryRef,
                ptr::null(),
                ptr::null(),
                on_encoded,
                &mut *state as *mut CallbackState as *mut c_void,
                &mut session,
            )
        };
        if r != 0 || session.is_null() {
            anyhow::bail!("VTCompressionSessionCreate failed ({r})");
        }
        let mut enc = Self { session, state, name: String::new(), fps: cfg.fps.max(1), pts: 0, ltr: None, size: (cfg.width, cfg.height), cfg, low_latency, slow_frames: 0 };
        let set = |name: &str, value: CFType| -> OSStatus {
            match vt_key(name) {
                Some(k) => unsafe { VTSessionSetProperty(session, k.as_concrete_TypeRef(), value.as_CFTypeRef()) },
                None => -1,
            }
        };
        let t = CFBoolean::true_value().as_CFType();
        let f = CFBoolean::false_value().as_CFType();
        set("kVTCompressionPropertyKey_RealTime", t.clone());
        set("kVTCompressionPropertyKey_AllowFrameReordering", f.clone());
        set("kVTCompressionPropertyKey_ExpectedFrameRate", CFNumber::from(cfg.fps as i32).as_CFType());
        enc.apply_bitrate(cfg.bitrate_kbps);
        set("kVTCompressionPropertyKey_MaxKeyFrameInterval", CFNumber::from(i32::MAX).as_CFType());
        set("kVTCompressionPropertyKey_MaxFrameDelayCount", CFNumber::from(0).as_CFType());
        set("kVTCompressionPropertyKey_PrioritizeEncodingSpeedOverQuality", t.clone());
        set("kVTCompressionPropertyKey_MaximizePowerEfficiency", f.clone());
        let profile = match cfg.codec {
            Codec::Hevc if cfg.color.hdr => "kVTProfileLevel_HEVC_Main10_AutoLevel",
            Codec::Hevc => "kVTProfileLevel_HEVC_Main_AutoLevel",
            _ => "kVTProfileLevel_H264_High_AutoLevel",
        };
        if let Some(p) = vt_key(profile) {
            set("kVTCompressionPropertyKey_ProfileLevel", p.as_CFType());
        }
        let (prim, tf, matrix) = match cfg.color.space {
            _ if cfg.color.hdr => ("kCVImageBufferColorPrimaries_ITU_R_2020", "kCVImageBufferTransferFunction_SMPTE_ST_2084_PQ", unsafe { kCVImageBufferYCbCrMatrix_ITU_R_2020 }),
            1 => ("kCVImageBufferColorPrimaries_ITU_R_709_2", "kCVImageBufferTransferFunction_ITU_R_709_2", unsafe { kCVImageBufferYCbCrMatrix_ITU_R_709_2 }),
            _ => ("kCVImageBufferColorPrimaries_SMPTE_C", "kCVImageBufferTransferFunction_ITU_R_709_2", unsafe { kCVImageBufferYCbCrMatrix_ITU_R_601_4 }),
        };
        if let (Some(p), Some(t)) = (cv_key(prim), cv_key(tf)) {
            set("kVTCompressionPropertyKey_ColorPrimaries", p.as_CFType());
            set("kVTCompressionPropertyKey_TransferFunction", t.as_CFType());
        }
        set("kVTCompressionPropertyKey_YCbCrMatrix", unsafe { CFString::wrap_under_get_rule(matrix) }.as_CFType());
        // Clients that can't invalidate references ask for a single reference frame;
        // the rest let us keep a long-term reference to recover from loss with.
        if cfg.max_ref_frames == 1 {
            set("kVTCompressionPropertyKey_ReferenceBufferCount", CFNumber::from(1).as_CFType());
        } else if set("kVTCompressionPropertyKey_EnableLTR", t.clone()) == 0 {
            enc.ltr = Some(Ltr::default());
        }
        let r = unsafe { VTCompressionSessionPrepareToEncodeFrames(session) };
        if r != 0 {
            anyhow::bail!("VTCompressionSessionPrepareToEncodeFrames failed ({r})");
        }
        let codec_name = if cfg.codec == Codec::Hevc { "hevc" } else { "h264" };
        enc.name = format!("videotoolbox {codec_name}{}{}", if low_latency { " (low latency)" } else { "" }, if enc.ltr.is_some() { " + LTR" } else { "" });
        Ok(enc)
    }

    /// The low-latency encoder is slower per frame than the standard one (on an
    /// M3 Pro: 27 ms against 15 ms for 4K HEVC, 9 ms against 5 ms for 1080p). When
    /// it can't keep up with the frame rate, frame rate matters more than recovering
    /// from loss without keyframes: reopen in standard mode. One-way, so it can't flap.
    fn switch_to_standard_if_too_slow(&mut self, took: Duration) {
        if !self.low_latency {
            return;
        }
        if took.as_secs_f64() * self.fps as f64 <= 1.0 {
            self.slow_frames = 0;
            return;
        }
        self.slow_frames += 1;
        if self.slow_frames < (self.fps / 2).max(15) {
            return;
        }
        self.slow_frames = 0;
        match Self::open_with(self.cfg, false) {
            Ok(standard) => {
                tracing::warn!(
                    encode_ms = format!("{:.1}", took.as_secs_f64() * 1e3),
                    fps = self.fps,
                    "the low-latency encoder can't keep up with the frame rate; switching to {} (loss recovery will use keyframes)",
                    standard.name
                );
                // The new session starts with a keyframe.
                *self = standard;
            }
            Err(e) => {
                tracing::debug!("standard VideoToolbox encoder unavailable: {e:#}");
                // Don't try again.
                self.low_latency = false;
            }
        }
    }

    fn encode_buffer(&mut self, pb: &PixelBuffer, index: u32, req: Request, out: &mut dyn FnMut(EncodedFrame)) -> anyhow::Result<()> {
        let started = Instant::now();
        let mut props: Vec<(CFType, CFType)> = Vec::new();
        let t = CFBoolean::true_value().as_CFType();
        let mut refreshing = false;
        match req {
            Request::Idr => props.push((key("kVTEncodeFrameOptionKey_ForceKeyFrame").as_CFType(), t.clone())),
            Request::Invalidate { start, .. } => match &mut self.ltr {
                Some(ltr) => {
                    // Frames before `start` reached the client; anything from `start` on is suspect.
                    ltr.pending.retain(|&(token, idx, _)| {
                        if idx < start {
                            ltr.to_ack.push(token);
                            ltr.have_acked = true;
                        }
                        false
                    });
                    if ltr.have_acked || !ltr.to_ack.is_empty() {
                        props.push((key("kVTEncodeFrameOptionKey_ForceLTRRefresh").as_CFType(), t.clone()));
                        refreshing = true;
                    } else {
                        props.push((key("kVTEncodeFrameOptionKey_ForceKeyFrame").as_CFType(), t.clone()));
                    }
                }
                None => props.push((key("kVTEncodeFrameOptionKey_ForceKeyFrame").as_CFType(), t.clone())),
            },
            Request::None => {}
        }
        if let Some(ltr) = &mut self.ltr {
            while let Some(&(token, _, at)) = ltr.pending.front() {
                if at.elapsed() < LTR_ACK_AFTER {
                    break;
                }
                ltr.to_ack.push(token);
                ltr.have_acked = true;
                ltr.pending.pop_front();
            }
            if !ltr.to_ack.is_empty() {
                let tokens: Vec<CFType> = ltr.to_ack.drain(..).map(|t| CFNumber::from(t).as_CFType()).collect();
                props.push((key("kVTEncodeFrameOptionKey_AcknowledgedLTRTokens").as_CFType(), CFArray::from_CFTypes(&tokens).as_CFType()));
            }
        }
        let props = CFDictionary::from_CFType_pairs(&props);
        let pts = CMTime::new(self.pts, self.fps as i32);
        self.pts += 1;
        self.state.out.clear();
        self.state.error = None;
        unsafe {
            let r = VTCompressionSessionEncodeFrame(self.session, pb.as_ptr(), pts, CMTime::new(1, self.fps as i32), props.as_concrete_TypeRef() as CFDictionaryRef, ptr::null_mut(), ptr::null_mut());
            if r != 0 {
                anyhow::bail!("VTCompressionSessionEncodeFrame failed ({r})");
            }
            // Low-latency mode delivers immediately; this just waits for the callback.
            VTCompressionSessionCompleteFrames(self.session, CMTime::invalid());
        }
        // Time the encoder alone, not what `out` does with the frame.
        let took = started.elapsed();
        if let Some(e) = self.state.error {
            anyhow::bail!("VideoToolbox encode error {e}");
        }
        for o in self.state.out.drain(..) {
            if let (Some(ltr), Some(token)) = (&mut self.ltr, o.ltr_token) {
                ltr.pending.push_back((token, index, Instant::now()));
            }
            if refreshing && !o.keyframe {
                tracing::debug!(index, "recovered with an LTR refresh instead of a keyframe");
            }
            out(EncodedFrame { data: &o.data, keyframe: o.keyframe, recovery: refreshing && !o.keyframe });
        }
        self.switch_to_standard_if_too_slow(took);
        Ok(())
    }
}

fn cv_key(name: &str) -> Option<CFString> {
    static HANDLE: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    let h = *HANDLE.get_or_init(|| unsafe { dlopen(c"/System/Library/Frameworks/CoreVideo.framework/CoreVideo".as_ptr(), 1) as usize });
    let cname = CString::new(name).unwrap();
    unsafe {
        let p = dlsym(h as *mut c_void, cname.as_ptr()) as *const CFStringRef;
        (!p.is_null() && !(*p).is_null()).then(|| CFString::wrap_under_get_rule(*p))
    }
}

impl VideoEncoder for VtEncoder {
    fn name(&self) -> &str {
        &self.name
    }
    fn set_bitrate(&mut self, kbps: u32) -> bool {
        // VideoToolbox takes rate-control changes between frames.
        self.cfg.bitrate_kbps = kbps;
        self.apply_bitrate(kbps)
    }
    fn encode(&mut self, frame: &Frame, index: u32, req: Request, out: &mut dyn FnMut(EncodedFrame)) -> anyhow::Result<()> {
        match frame {
            Frame::PixelBuffer(pb) => self.encode_buffer(pb, index, req, out),
            Frame::Av(f) => {
                // CPU frames (AVFoundation fallback): upload into a pooled IOSurface.
                let pb = av_to_pixel_buffer(f, self.size)?;
                self.encode_buffer(&pb, index, req, out)
            }
        }
    }
    fn supports_rfi(&self) -> bool {
        self.ltr.is_some()
    }
}

impl Drop for VtEncoder {
    fn drop(&mut self) {
        unsafe {
            VTCompressionSessionInvalidate(self.session);
            CFRelease(self.session);
        }
    }
}

/// Convert/scale a CPU frame into an NV12 IOSurface of `size`.
fn av_to_pixel_buffer(f: &AvFrame, size: (u32, u32)) -> anyhow::Result<PixelBuffer> {
    thread_local! {
        static POOL: std::cell::RefCell<Option<((u32, u32), PixelBufferPool, usize)>> = const { std::cell::RefCell::new(None) };
    }
    POOL.with(|cell| {
        let mut cell = cell.borrow_mut();
        if cell.as_ref().is_none_or(|(s, _, _)| *s != size) {
            *cell = Some((size, PixelBufferPool::new(size.0, size.1, NV12_FULL)?, 0));
        }
        let (_, pool, sws_slot) = cell.as_mut().unwrap();
        let pb = pool.get()?;
        unsafe {
            let src = &*f.as_ptr();
            let sws = ff::sws_getCachedContext(*sws_slot as *mut ff::SwsContext, src.width, src.height, f.format(), size.0 as c_int, size.1 as c_int, ff::AVPixelFormat::AV_PIX_FMT_NV12, 2, ptr::null_mut(), ptr::null_mut(), ptr::null());
            *sws_slot = sws as usize;
            let cs = ff::sws_getCoefficients(ff::SWS_CS_ITU601 as c_int);
            ff::sws_setColorspaceDetails(sws, cs, 1, cs, 1, 0, 1 << 16, 1 << 16);
            CVPixelBufferLockBaseAddress(pb.as_ptr(), 0);
            let dst = [CVPixelBufferGetBaseAddressOfPlane(pb.as_ptr(), 0), CVPixelBufferGetBaseAddressOfPlane(pb.as_ptr(), 1), ptr::null_mut(), ptr::null_mut()];
            let stride = [CVPixelBufferGetBytesPerRowOfPlane(pb.as_ptr(), 0) as c_int, CVPixelBufferGetBytesPerRowOfPlane(pb.as_ptr(), 1) as c_int, 0, 0];
            ff::sws_scale(sws, src.data.as_ptr() as *const *const u8, src.linesize.as_ptr(), 0, src.height, dst.as_ptr(), stride.as_ptr());
            CVPixelBufferUnlockBaseAddress(pb.as_ptr(), 0);
        }
        Ok(pb)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::video::encoder::Colorimetry;

    fn cfg(codec: Codec, max_ref_frames: u32) -> EncoderConfig {
        EncoderConfig { codec, width: 640, height: 360, fps: 60, bitrate_kbps: 4000, color: Colorimetry::from_csc_mode(1), max_ref_frames }
    }

    fn run(enc: &mut VtEncoder, frames: u32, reqs: &[(u32, Request)]) -> Vec<(Vec<u8>, bool, bool)> {
        let mut src = PixelBufferPattern::new(640, 360, 240).unwrap();
        let mut aus = Vec::new();
        for i in 0..frames {
            let Some(f) = src.next_frame().unwrap() else { continue };
            let req = reqs.iter().find(|(at, _)| *at == i).map(|r| r.1).unwrap_or(if i == 0 { Request::Idr } else { Request::None });
            enc.encode(&f, i + 1, req, &mut |e| aus.push((e.data.to_vec(), e.keyframe, e.recovery))).unwrap();
        }
        aus
    }

    #[test]
    fn encodes_annexb_with_parameter_sets() {
        for codec in [Codec::H264, Codec::Hevc] {
            let Ok(mut enc) = VtEncoder::open(cfg(codec, 1)) else {
                eprintln!("no hardware {codec:?} encoder (CI VM?); skipping");
                continue;
            };
            let aus = run(&mut enc, 30, &[(20, Request::Idr)]);
            assert_eq!(aus.len(), 30, "{codec:?}: one AU per frame");
            assert!(aus[0].1 && aus[20].1, "{codec:?}: requested keyframes");
            assert!(aus[1..20].iter().all(|a| !a.1), "{codec:?}: no unrequested keyframes");
            let sps = |d: &[u8]| d.windows(5).any(|w| w[..4] == [0, 0, 0, 1] && if codec == Codec::Hevc { (w[4] >> 1) & 0x3F == 33 } else { w[4] & 0x1F == 7 });
            assert!(sps(&aus[0].0), "{codec:?}: SPS on keyframe");
        }
    }

    #[test]
    fn ltr_refresh_recovers_without_a_keyframe() {
        let Ok(mut enc) = VtEncoder::open(cfg(Codec::H264, 0)) else {
            eprintln!("no hardware H.264 encoder (CI VM?); skipping");
            return;
        };
        if !enc.supports_rfi() {
            eprintln!("LTR not supported by this VideoToolbox encoder; skipping");
            return;
        }
        // Let some LTRs age past the implicit-ack window, then report a loss.
        let mut src = PixelBufferPattern::new(640, 360, 60).unwrap();
        let mut aus = Vec::new();
        for i in 0..60u32 {
            let f = src.next_frame().unwrap().unwrap();
            let req = match i {
                0 => Request::Idr,
                50 => Request::Invalidate { start: 45, end: 50 },
                _ => Request::None,
            };
            enc.encode(&f, i + 1, req, &mut |e| aus.push((e.keyframe, e.recovery, e.data.len()))).unwrap();
        }
        println!("{}: frame 50 keyframe={} recovery={} size={} (P avg {})", enc.name(), aus[50].0, aus[50].1, aus[50].2, aus[40..50].iter().map(|a| a.2).sum::<usize>() / 10);
        assert!(!aus[50].0 && aus[50].1, "loss should be repaired with an LTR refresh, not a keyframe");
    }
}

#[cfg(test)]
mod bench {
    use super::*;
    use crate::video::encoder::Colorimetry;

    #[test]
    #[ignore = "timing experiment"]
    fn encode_latency() {
        for (w, h) in [(1920u32, 1080u32), (3840, 2160)] {
            for ll in [true, false] {
                let cfg = EncoderConfig { codec: Codec::H264, width: w, height: h, fps: 60, bitrate_kbps: 20000, color: Colorimetry::from_csc_mode(1), max_ref_frames: 1 };
                let Ok(mut enc) = VtEncoder::open_with(cfg, ll) else { continue };
                let paced = std::env::var_os("UNPACED").is_none();
                let mut src = PixelBufferPattern::new(w, h, if paced { 60 } else { 10_000 }).unwrap();
                let mut times = Vec::new();
                for i in 0..120u32 {
                    let f = src.next_frame().unwrap().unwrap();
                    let t = Instant::now();
                    enc.encode(&f, i + 1, if i == 0 { Request::Idr } else { Request::None }, &mut |_| {}).unwrap();
                    // Measure the mode that was asked for: never fall back to standard.
                    enc.slow_frames = 0;
                    times.push(t.elapsed().as_secs_f64() * 1000.0);
                }
                times.sort_by(f64::total_cmp);
                println!("{w}x{h} low_latency={ll}: median {:.2} ms, p95 {:.2} ms", times[60], times[114]);
            }
        }
    }
}

#[cfg(test)]
mod ltr_probe {
    use super::*;
    use crate::video::encoder::Colorimetry;

    #[test]
    #[ignore = "capability probe"]
    fn ltr_without_low_latency() {
        for codec in [Codec::H264, Codec::Hevc] {
            for ll in [false, true] {
                let cfg = EncoderConfig { codec, width: 1280, height: 720, fps: 60, bitrate_kbps: 10000, color: Colorimetry::from_csc_mode(1), max_ref_frames: 0 };
                match VtEncoder::open_with(cfg, ll) {
                    Ok(e) => println!("{codec:?} low_latency={ll}: {}", e.name()),
                    Err(e) => println!("{codec:?} low_latency={ll}: {e:#}"),
                }
            }
        }
    }
}

#[cfg(test)]
mod pipeline_probe {
    use super::*;
    use crate::video::encoder::Colorimetry;

    /// Does the hardware encoder overlap frames when we don't wait for each one?
    #[test]
    #[ignore = "timing experiment"]
    fn pipelined_throughput() {
        for codec in [Codec::H264, Codec::Hevc] {
            for (w, h) in [(1920u32, 1080u32), (3840, 2160)] {
                for ll in [true, false] {
                    let cfg = EncoderConfig { codec, width: w, height: h, fps: 60, bitrate_kbps: 40000, color: Colorimetry::from_csc_mode(1), max_ref_frames: 1 };
                    let Ok(mut enc) = VtEncoder::open_with(cfg, ll) else { continue };
                    let mut src = PixelBufferPattern::new(w, h, 10_000).unwrap();
                    let frames: Vec<Frame> = (0..8).map(|_| src.next_frame().unwrap().unwrap()).collect();
                    // Synchronous: wait for every frame.
                    let t = Instant::now();
                    for i in 0..60u32 {
                        enc.encode(&frames[i as usize % 8], i + 1, if i == 0 { Request::Idr } else { Request::None }, &mut |_| {}).unwrap();
                        // Measure the mode that was asked for: never fall back to standard.
                        enc.slow_frames = 0;
                    }
                    let sync_ms = t.elapsed().as_secs_f64() * 1000.0 / 60.0;
                    // Pipelined: submit everything, then wait once.
                    let t = Instant::now();
                    for i in 0..120i64 {
                        let Frame::PixelBuffer(pb) = &frames[i as usize % 8] else { unreachable!() };
                        let pts = CMTime::new(1000 + i, 60);
                        let r = unsafe { VTCompressionSessionEncodeFrame(enc.session, pb.as_ptr(), pts, CMTime::new(1, 60), ptr::null(), ptr::null_mut(), ptr::null_mut()) };
                        assert_eq!(r, 0);
                    }
                    let submitted = t.elapsed().as_secs_f64() * 1000.0 / 120.0;
                    unsafe { VTCompressionSessionCompleteFrames(enc.session, CMTime::invalid()) };
                    let piped_ms = t.elapsed().as_secs_f64() * 1000.0 / 120.0;
                    println!("{codec:?} {w}x{h} low_latency={ll}: sync {sync_ms:.2} ms/frame, pipelined {piped_ms:.2} ms/frame (submit {submitted:.2}), out={}", enc.state.out.len());
                }
            }
        }
    }
}
