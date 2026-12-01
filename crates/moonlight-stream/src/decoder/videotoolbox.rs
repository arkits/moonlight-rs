//! Hardware H.264 / HEVC decoding with VideoToolbox.
//!
//! Output is IOSurface-backed, Metal-compatible NV12 (`420f`, full range) —
//! exactly what gpui's `surface()` element samples, so frames go from the
//! hardware decoder to the compositor without a CPU copy.

#![allow(non_upper_case_globals, non_snake_case)]

use std::ffi::c_void;
use std::sync::Arc;
use std::time::Instant;

use core_foundation::base::{CFType, TCFType};
use core_foundation::boolean::CFBoolean;
use core_foundation::dictionary::CFDictionary;
use core_foundation::number::CFNumber;
use core_foundation::string::{CFString, CFStringRef};
use moonlight_common::stream_config::VideoFormats;

use super::{DecodedFrame, FrameImage, FrameSink, PixelBuffer};
use crate::video::av1;
use crate::video::depacketizer::{is_av1, is_hevc, nal_units};
use crate::video::{AccessUnit, VideoDecoder};
use crate::{Error, Result};

type OSStatus = i32;
type CFAllocatorRef = *const c_void;
type CMFormatDescriptionRef = *mut c_void;
type CMBlockBufferRef = *mut c_void;
type CMSampleBufferRef = *mut c_void;
type VTDecompressionSessionRef = *mut c_void;
type CVImageBufferRef = *mut c_void;
type CFDictionaryRef = *const c_void;

#[repr(C)]
#[derive(Clone, Copy)]
struct CMTime {
    value: i64,
    timescale: i32,
    flags: u32,
    epoch: i64,
}

#[repr(C)]
struct CMSampleTimingInfo {
    duration: CMTime,
    presentation: CMTime,
    decode: CMTime,
}

type OutputCallback =
    extern "C" fn(*mut c_void, *mut c_void, OSStatus, u32, CVImageBufferRef, CMTime, CMTime);

#[repr(C)]
struct VTDecompressionOutputCallbackRecord {
    callback: OutputCallback,
    ref_con: *mut c_void,
}

#[link(name = "CoreMedia", kind = "framework")]
unsafe extern "C" {
    fn CMVideoFormatDescriptionCreateFromH264ParameterSets(
        allocator: CFAllocatorRef,
        count: usize,
        pointers: *const *const u8,
        sizes: *const usize,
        nal_unit_header_length: i32,
        out: *mut CMFormatDescriptionRef,
    ) -> OSStatus;
    fn CMVideoFormatDescriptionCreateFromHEVCParameterSets(
        allocator: CFAllocatorRef,
        count: usize,
        pointers: *const *const u8,
        sizes: *const usize,
        nal_unit_header_length: i32,
        extensions: CFDictionaryRef,
        out: *mut CMFormatDescriptionRef,
    ) -> OSStatus;
    fn CMVideoFormatDescriptionCreate(
        allocator: CFAllocatorRef,
        codec_type: u32,
        width: i32,
        height: i32,
        extensions: CFDictionaryRef,
        out: *mut CMFormatDescriptionRef,
    ) -> OSStatus;
    static kCMFormatDescriptionExtension_SampleDescriptionExtensionAtoms: CFStringRef;
    fn CMBlockBufferCreateWithMemoryBlock(
        structure_allocator: CFAllocatorRef,
        memory_block: *mut c_void,
        block_length: usize,
        block_allocator: CFAllocatorRef,
        custom_block_source: *const c_void,
        offset_to_data: usize,
        data_length: usize,
        flags: u32,
        out: *mut CMBlockBufferRef,
    ) -> OSStatus;
    fn CMBlockBufferReplaceDataBytes(
        source: *const c_void,
        dest: CMBlockBufferRef,
        offset: usize,
        len: usize,
    ) -> OSStatus;
    fn CMSampleBufferCreateReady(
        allocator: CFAllocatorRef,
        data_buffer: CMBlockBufferRef,
        format_description: CMFormatDescriptionRef,
        num_samples: isize,
        num_timing_entries: isize,
        timing: *const CMSampleTimingInfo,
        num_size_entries: isize,
        sizes: *const usize,
        out: *mut CMSampleBufferRef,
    ) -> OSStatus;
}

#[link(name = "VideoToolbox", kind = "framework")]
unsafe extern "C" {
    fn VTDecompressionSessionCreate(
        allocator: CFAllocatorRef,
        format: CMFormatDescriptionRef,
        decoder_spec: CFDictionaryRef,
        image_buffer_attributes: CFDictionaryRef,
        callback: *const VTDecompressionOutputCallbackRecord,
        out: *mut VTDecompressionSessionRef,
    ) -> OSStatus;
    fn VTDecompressionSessionDecodeFrame(
        session: VTDecompressionSessionRef,
        sample: CMSampleBufferRef,
        flags: u32,
        frame_ref_con: *mut c_void,
        info_out: *mut u32,
    ) -> OSStatus;
    fn VTDecompressionSessionInvalidate(session: VTDecompressionSessionRef);
    fn VTIsHardwareDecodeSupported(codec: u32) -> u8;
    fn VTSessionSetProperty(
        session: *mut c_void,
        key: CFStringRef,
        value: *const c_void,
    ) -> OSStatus;
    static kVTDecompressionPropertyKey_RealTime: CFStringRef;
    static kVTVideoDecoderSpecification_EnableHardwareAcceleratedVideoDecoder: CFStringRef;
}

#[link(name = "CoreVideo", kind = "framework")]
unsafe extern "C" {
    static kCVPixelBufferPixelFormatTypeKey: CFStringRef;
    static kCVPixelBufferIOSurfacePropertiesKey: CFStringRef;
    static kCVPixelBufferMetalCompatibilityKey: CFStringRef;
    fn CVPixelBufferGetWidth(pb: CVImageBufferRef) -> usize;
    fn CVPixelBufferGetHeight(pb: CVImageBufferRef) -> usize;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRetain(cf: *const c_void) -> *const c_void;
    fn CFRelease(cf: *const c_void);
}

/// `kCVPixelFormatType_420YpCbCr8BiPlanarFullRange` ('420f')
const PIXEL_FORMAT_NV12_FULL: i32 = 0x3432_3066;
/// `'x420'`: 10-bit biplanar 4:2:0, video range (HDR10 / Main10 output).
const PIXEL_FORMAT_P010_VIDEO: i32 = i32::from_be_bytes(*b"x420");

struct CallbackCtx {
    sink: Arc<FrameSink>,
}

extern "C" fn on_decoded(
    ref_con: *mut c_void,
    frame_ref: *mut c_void,
    status: OSStatus,
    _flags: u32,
    image: CVImageBufferRef,
    _pts: CMTime,
    _dur: CMTime,
) {
    let ctx = unsafe { &*(ref_con as *const CallbackCtx) };
    let frame_index = frame_ref as usize as u32;
    if status != 0 || image.is_null() {
        tracing::debug!(status, frame_index, "VideoToolbox decode failed");
        return;
    }
    unsafe { CFRetain(image) };
    let (width, height) = unsafe {
        (
            CVPixelBufferGetWidth(image) as u32,
            CVPixelBufferGetHeight(image) as u32,
        )
    };
    ctx.sink.push(DecodedFrame {
        image: FrameImage::PixelBuffer(PixelBuffer(image)),
        frame_index,
        width,
        height,
        decoded_at: Instant::now(),
    });
}

/// Codecs this decoder can handle on this machine.
pub fn supported_formats() -> VideoFormats {
    const AVC1: u32 = u32::from_be_bytes(*b"avc1");
    const HVC1: u32 = u32::from_be_bytes(*b"hvc1");
    const AV01: u32 = u32::from_be_bytes(*b"av01");
    let mut f = VideoFormats::empty();
    if unsafe { VTIsHardwareDecodeSupported(AVC1) } != 0 {
        f |= VideoFormats::H264;
    }
    // Hardware HEVC / AV1 decoders on Macs that have them all handle Main10 too.
    if unsafe { VTIsHardwareDecodeSupported(HVC1) } != 0 {
        f |= VideoFormats::H265 | VideoFormats::H265_MAIN10;
    }
    if unsafe { VTIsHardwareDecodeSupported(AV01) } != 0 {
        f |= VideoFormats::AV1_MAIN8 | VideoFormats::AV1_MAIN10;
    }
    // Software H.264 always works.
    f | VideoFormats::H264
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Codec {
    H264,
    Hevc,
    Av1,
}

pub struct VideoToolboxDecoder {
    sink: Arc<FrameSink>,
    ctx: Box<CallbackCtx>,
    codec: Codec,
    /// 10-bit stream: decode into 10-bit buffers so HDR survives to the renderer.
    ten_bit: bool,
    session: VTDecompressionSessionRef,
    format: CMFormatDescriptionRef,
    param_sets: Vec<Vec<u8>>,
    avcc: Vec<u8>,
}

// The raw handles are only touched from the decoder thread.
unsafe impl Send for VideoToolboxDecoder {}

impl VideoToolboxDecoder {
    pub fn new(sink: Arc<FrameSink>) -> Self {
        Self {
            ctx: Box::new(CallbackCtx { sink: sink.clone() }),
            sink,
            codec: Codec::H264,
            ten_bit: false,
            session: std::ptr::null_mut(),
            format: std::ptr::null_mut(),
            param_sets: Vec::new(),
            avcc: Vec::with_capacity(1 << 20),
        }
    }

    pub fn sink(&self) -> &Arc<FrameSink> {
        &self.sink
    }

    fn destroy_session(&mut self) {
        unsafe {
            if !self.session.is_null() {
                VTDecompressionSessionInvalidate(self.session);
                CFRelease(self.session);
                self.session = std::ptr::null_mut();
            }
            if !self.format.is_null() {
                CFRelease(self.format);
                self.format = std::ptr::null_mut();
            }
        }
    }

    fn create_session(&mut self) -> Result<()> {
        self.destroy_session();
        let ptrs: Vec<*const u8> = self.param_sets.iter().map(|p| p.as_ptr()).collect();
        let sizes: Vec<usize> = self.param_sets.iter().map(Vec::len).collect();
        let mut format = std::ptr::null_mut();
        let status = unsafe {
            if self.codec == Codec::Av1 {
                let obu = &self.param_sets[0];
                let seq = av1::obus(obu)
                    .next()
                    .and_then(|o| av1::parse_sequence_header(o.payload))
                    .ok_or_else(|| Error::Decoder("unparseable AV1 sequence header".into()))?;
                let config = core_foundation::data::CFData::from_buffer(&av1::av1c(&seq, obu));
                let atoms: CFDictionary<CFString, CFType> =
                    CFDictionary::from_CFType_pairs(&[(CFString::new("av1C"), config.as_CFType())]);
                let ext: CFDictionary<CFString, CFType> = CFDictionary::from_CFType_pairs(&[(
                    CFString::wrap_under_get_rule(
                        kCMFormatDescriptionExtension_SampleDescriptionExtensionAtoms,
                    ),
                    atoms.as_CFType(),
                )]);
                CMVideoFormatDescriptionCreate(
                    std::ptr::null(),
                    u32::from_be_bytes(*b"av01"),
                    seq.max_width as i32,
                    seq.max_height as i32,
                    ext.as_concrete_TypeRef() as CFDictionaryRef,
                    &mut format,
                )
            } else if self.codec == Codec::Hevc {
                CMVideoFormatDescriptionCreateFromHEVCParameterSets(
                    std::ptr::null(),
                    ptrs.len(),
                    ptrs.as_ptr(),
                    sizes.as_ptr(),
                    4,
                    std::ptr::null(),
                    &mut format,
                )
            } else {
                CMVideoFormatDescriptionCreateFromH264ParameterSets(
                    std::ptr::null(),
                    ptrs.len(),
                    ptrs.as_ptr(),
                    sizes.as_ptr(),
                    4,
                    &mut format,
                )
            }
        };
        if status != 0 {
            return Err(Error::Decoder(format!(
                "format description creation failed: {status}"
            )));
        }
        self.format = format;

        let attrs: CFDictionary<CFString, CFType> = unsafe {
            CFDictionary::from_CFType_pairs(&[
                (
                    CFString::wrap_under_get_rule(kCVPixelBufferPixelFormatTypeKey),
                    CFNumber::from(if self.ten_bit { PIXEL_FORMAT_P010_VIDEO } else { PIXEL_FORMAT_NV12_FULL }).as_CFType(),
                ),
                (
                    CFString::wrap_under_get_rule(kCVPixelBufferIOSurfacePropertiesKey),
                    CFDictionary::<CFString, CFType>::from_CFType_pairs(&[]).as_CFType(),
                ),
                (
                    CFString::wrap_under_get_rule(kCVPixelBufferMetalCompatibilityKey),
                    CFBoolean::true_value().as_CFType(),
                ),
            ])
        };
        let spec: CFDictionary<CFString, CFType> = unsafe {
            CFDictionary::from_CFType_pairs(&[(
                CFString::wrap_under_get_rule(
                    kVTVideoDecoderSpecification_EnableHardwareAcceleratedVideoDecoder,
                ),
                CFBoolean::true_value().as_CFType(),
            )])
        };
        let record = VTDecompressionOutputCallbackRecord {
            callback: on_decoded,
            ref_con: &*self.ctx as *const CallbackCtx as *mut c_void,
        };
        let mut session = std::ptr::null_mut();
        let status = unsafe {
            VTDecompressionSessionCreate(
                std::ptr::null(),
                self.format,
                spec.as_concrete_TypeRef() as CFDictionaryRef,
                attrs.as_concrete_TypeRef() as CFDictionaryRef,
                &record,
                &mut session,
            )
        };
        if status != 0 {
            return Err(Error::Decoder(format!(
                "VTDecompressionSessionCreate failed: {status}"
            )));
        }
        unsafe {
            VTSessionSetProperty(
                session,
                kVTDecompressionPropertyKey_RealTime,
                CFBoolean::true_value().as_CFTypeRef(),
            );
        }
        self.session = session;
        tracing::info!(codec = ?self.codec, "VideoToolbox session created");
        Ok(())
    }

    fn decode_inner(&mut self, au: &AccessUnit) -> Result<()> {
        // Parameter sets configure the session; everything else becomes one sample.
        let mut new_params: Vec<Vec<u8>> = Vec::new();
        self.avcc.clear();
        if self.codec == Codec::Av1 {
            for obu in av1::obus(&au.data) {
                match obu.obu_type {
                    av1::OBU_TEMPORAL_DELIMITER | av1::OBU_PADDING => {}
                    t => {
                        if t == av1::OBU_SEQUENCE_HEADER {
                            new_params = vec![obu.raw.to_vec()];
                        }
                        self.avcc.extend_from_slice(obu.raw);
                    }
                }
            }
        } else {
            let hevc = self.codec == Codec::Hevc;
            for nal in nal_units(&au.data) {
                let is_param = if hevc {
                    matches!((nal[0] >> 1) & 0x3F, 32..=34)
                } else {
                    matches!(nal[0] & 0x1F, 7 | 8)
                };
                let is_aud = if hevc {
                    (nal[0] >> 1) & 0x3F == 35
                } else {
                    nal[0] & 0x1F == 9
                };
                if is_param {
                    new_params.push(nal.to_vec());
                } else if !is_aud {
                    self.avcc
                        .extend_from_slice(&(nal.len() as u32).to_be_bytes());
                    self.avcc.extend_from_slice(nal);
                }
            }
        }
        if !new_params.is_empty() && new_params != self.param_sets {
            self.param_sets = new_params;
            self.create_session()?;
        }
        if self.session.is_null() {
            return Err(Error::Decoder("no parameter sets received yet".into()));
        }
        if self.avcc.is_empty() {
            return Ok(());
        }

        unsafe {
            let mut block = std::ptr::null_mut();
            let st = CMBlockBufferCreateWithMemoryBlock(
                std::ptr::null(),
                std::ptr::null_mut(),
                self.avcc.len(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                self.avcc.len(),
                1,
                &mut block,
            );
            if st != 0 {
                return Err(Error::Decoder(format!("CMBlockBufferCreate: {st}")));
            }
            let st = CMBlockBufferReplaceDataBytes(
                self.avcc.as_ptr() as *const c_void,
                block,
                0,
                self.avcc.len(),
            );
            if st != 0 {
                CFRelease(block);
                return Err(Error::Decoder(format!(
                    "CMBlockBufferReplaceDataBytes: {st}"
                )));
            }
            let pts = CMTime {
                value: au.rtp_timestamp as i64,
                timescale: 90_000,
                flags: 1,
                epoch: 0,
            };
            let invalid = CMTime {
                value: 0,
                timescale: 0,
                flags: 0,
                epoch: 0,
            };
            let timing = CMSampleTimingInfo {
                duration: invalid,
                presentation: pts,
                decode: invalid,
            };
            let size = self.avcc.len();
            let mut sample = std::ptr::null_mut();
            let st = CMSampleBufferCreateReady(
                std::ptr::null(),
                block,
                self.format,
                1,
                1,
                &timing,
                1,
                &size,
                &mut sample,
            );
            CFRelease(block);
            if st != 0 {
                return Err(Error::Decoder(format!("CMSampleBufferCreateReady: {st}")));
            }
            let mut info = 0u32;
            // Synchronous decode: the output callback runs before this returns.
            let st = VTDecompressionSessionDecodeFrame(
                self.session,
                sample,
                0,
                au.frame_index as usize as *mut c_void,
                &mut info,
            );
            CFRelease(sample);
            if st != 0 {
                // -12903 / -12909: session invalidated or bad data — rebuild on next IDR.
                if st == -12903 {
                    self.param_sets.clear();
                }
                return Err(Error::Decoder(format!(
                    "VTDecompressionSessionDecodeFrame: {st}"
                )));
            }
        }
        Ok(())
    }
}

impl VideoDecoder for VideoToolboxDecoder {
    fn setup(&mut self, format: VideoFormats, width: u32, height: u32, fps: u32) -> Result<()> {
        self.codec = if is_av1(format) {
            Codec::Av1
        } else if is_hevc(format) {
            Codec::Hevc
        } else {
            Codec::H264
        };
        self.ten_bit = format.intersects(VideoFormats::MASK_10BIT);
        tracing::info!(?format, width, height, fps, ten_bit = self.ten_bit, "video decoder setup");
        Ok(())
    }

    /// Same policy as moonlight-qt: VideoToolbox copes with HEVC/AV1 reference
    /// invalidation, but H.264 RFI streams are unreliable on it.
    fn supports_rfi(&self, format: VideoFormats) -> bool {
        is_hevc(format) || is_av1(format)
    }

    fn decode(&mut self, au: &AccessUnit) -> bool {
        match self.decode_inner(au) {
            Ok(()) => true,
            Err(e) => {
                tracing::debug!("decode error: {e}");
                false
            }
        }
    }
}

impl Drop for VideoToolboxDecoder {
    fn drop(&mut self) {
        self.destroy_session();
    }
}

impl Drop for PixelBuffer {
    fn drop(&mut self) {
        unsafe { CFRelease(self.0) }
    }
}

impl PixelBuffer {
    /// A retained `CVPixelBuffer` for rendering (e.g. gpui's `surface()`).
    pub fn to_cv_pixel_buffer(&self) -> core_video::pixel_buffer::CVPixelBuffer {
        unsafe {
            core_video::pixel_buffer::CVPixelBuffer::wrap_under_get_rule(
                self.0 as core_video::pixel_buffer::CVPixelBufferRef,
            )
        }
    }
}

impl PixelBuffer {
    /// Grayscale (luma plane) snapshot as a binary PGM image — for debugging and tests.
    pub fn luma_pgm(&self) -> Vec<u8> {
        let pb = self.to_cv_pixel_buffer();
        pb.lock_base_address(1); // kCVPixelBufferLock_ReadOnly
        let (w, h, stride) = (
            pb.get_width_of_plane(0),
            pb.get_height_of_plane(0),
            pb.get_bytes_per_row_of_plane(0),
        );
        let base = unsafe { pb.get_base_address_of_plane(0) } as *const u8;
        let mut out = format!("P5\n{w} {h}\n255\n").into_bytes();
        for y in 0..h {
            let row = unsafe { std::slice::from_raw_parts(base.add(y * stride), w) };
            out.extend_from_slice(row);
        }
        pb.unlock_base_address(1);
        out
    }
}
