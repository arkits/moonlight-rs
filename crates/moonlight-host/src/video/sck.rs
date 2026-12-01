//! ScreenCaptureKit screen capture (macOS 12.3+).
//!
//! WindowServer composites, scales to the stream size and converts to NV12 on
//! the GPU, handing over IOSurface-backed `CVPixelBuffer`s that go straight into
//! the VideoToolbox encoder — the CPU never touches a pixel. Needs the Screen
//! Recording permission for the host process (the terminal, when run from one).

use std::ffi::c_void;
use std::time::Duration;

use block2::RcBlock;
use crossbeam_channel::{Receiver, Sender};
use dispatch2::DispatchQueue;
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{AllocAnyThread, DefinedClass, define_class, msg_send};
use objc2_core_media::{CMSampleBuffer, CMTime, CMTimeFlags};
use objc2_foundation::{NSArray, NSError, NSObject, NSObjectProtocol};
use objc2_screen_capture_kit::{SCContentFilter, SCShareableContent, SCStream, SCStreamConfiguration, SCStreamOutput, SCStreamOutputType};

use super::capture::{Capture, Frame};
use super::encoder::Colorimetry;
use super::vt::{NV12_FULL, NV12_VIDEO, PixelBuffer};

#[link(name = "CoreMedia", kind = "framework")]
unsafe extern "C" {
    fn CMSampleBufferGetImageBuffer(sb: *const c_void) -> *mut c_void;
}

unsafe extern "C" {
    fn dlopen(path: *const i8, mode: i32) -> *mut c_void;
    fn dlsym(handle: *mut c_void, name: *const i8) -> *mut c_void;
}

struct Ivars {
    tx: Sender<PixelBuffer>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "MoonlightHostStreamOutput"]
    #[ivars = Ivars]
    struct OutputHandler;

    unsafe impl NSObjectProtocol for OutputHandler {}

    unsafe impl SCStreamOutput for OutputHandler {
        #[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
        unsafe fn did_output(&self, _stream: &SCStream, sample: &CMSampleBuffer, kind: SCStreamOutputType) {
            if kind != SCStreamOutputType::Screen {
                return;
            }
            // Idle/blank frames (nothing changed) carry no image.
            let image = unsafe { CMSampleBufferGetImageBuffer(sample as *const CMSampleBuffer as *const c_void) };
            if !image.is_null() {
                // Drop rather than block SCK's queue if the encoder is behind.
                let _ = self.ivars().tx.try_send(unsafe { PixelBuffer::retain(image) });
            }
        }
    }
);

impl OutputHandler {
    fn new(tx: Sender<PixelBuffer>) -> Retained<Self> {
        let this = Self::alloc().set_ivars(Ivars { tx });
        unsafe { msg_send![super(this), init] }
    }
}

struct SendPtr<T>(T);
unsafe impl<T> Send for SendPtr<T> {}

pub struct ScreenCaptureKit {
    stream: Retained<SCStream>,
    _handler: Retained<OutputHandler>,
    _queue: dispatch2::DispatchRetained<DispatchQueue>,
    rx: Receiver<PixelBuffer>,
    size: (u32, u32),
}

unsafe impl Send for ScreenCaptureKit {}

fn ns_error(e: *mut NSError) -> String {
    if e.is_null() {
        return "unknown error".into();
    }
    unsafe { (*e).localizedDescription().to_string() }
}

/// `kCGDisplayStreamYCbCrMatrix_*` constant, resolved at runtime.
fn cg_matrix(space: u32) -> Option<&'static objc2_core_foundation::CFString> {
    let name = if space == 1 { c"kCGDisplayStreamYCbCrMatrix_ITU_R_709_2" } else { c"kCGDisplayStreamYCbCrMatrix_ITU_R_601_4" };
    unsafe {
        let h = dlopen(c"/System/Library/Frameworks/CoreGraphics.framework/CoreGraphics".as_ptr(), 1);
        let p = dlsym(h, name.as_ptr()) as *const *const objc2_core_foundation::CFString;
        (!p.is_null() && !(*p).is_null()).then(|| &**p)
    }
}

impl ScreenCaptureKit {
    pub fn open(width: u32, height: u32, fps: u32, color: Colorimetry, display_id: Option<u32>) -> anyhow::Result<Self> {
        // 1. Find the main display (this is where the permission check happens).
        let (ctx, crx) = crossbeam_channel::bounded(1);
        let block = RcBlock::new(move |content: *mut SCShareableContent, err: *mut NSError| {
            let r = if content.is_null() { Err(ns_error(err)) } else { Ok(SendPtr(unsafe { Retained::retain(content).unwrap() })) };
            let _ = ctx.send(r);
        });
        unsafe { SCShareableContent::getShareableContentWithCompletionHandler(&block) };
        let content = crx
            .recv_timeout(Duration::from_secs(10))
            .map_err(|_| anyhow::anyhow!("timed out listing displays"))?
            .map_err(|e| anyhow::anyhow!("{e} (grant Screen Recording permission to the host process)"))?
            .0;
        let displays = unsafe { content.displays() };
        let display = match display_id {
            Some(id) => displays.iter().find(|d| unsafe { d.displayID() } == id).ok_or_else(|| anyhow::anyhow!("display {id} not found"))?,
            None => displays.firstObject().ok_or_else(|| anyhow::anyhow!("no displays"))?,
        };
        let (dw, dh) = unsafe { (display.width(), display.height()) };

        // 2. Configure: stream-sized NV12 at the client's frame rate.
        let filter = unsafe { SCContentFilter::initWithDisplay_excludingWindows(SCContentFilter::alloc(), &display, &NSArray::new()) };
        // HDR: Apple's HDR capture preset (10-bit, BT.2100 PQ) on macOS 15+.
        let hdr = color.hdr && objc2::available!(macos = 15.0);
        let config = if hdr {
            unsafe { SCStreamConfiguration::streamConfigurationWithPreset(objc2_screen_capture_kit::SCStreamConfigurationPreset::CaptureHDRStreamLocalDisplay) }
        } else {
            unsafe { SCStreamConfiguration::new() }
        };
        unsafe {
            config.setWidth(width as usize);
            config.setHeight(height as usize);
            if !hdr {
                config.setPixelFormat(if color.full_range { NV12_FULL } else { NV12_VIDEO });
            }
            config.setMinimumFrameInterval(CMTime { value: 1, timescale: fps.max(1) as i32, flags: CMTimeFlags::Valid, epoch: 0 });
            config.setQueueDepth(5);
            config.setShowsCursor(true);
            if !hdr && let Some(m) = cg_matrix(color.space) {
                config.setColorMatrix(m);
            }
        }

        // 3. Start the stream; frames arrive on a private serial queue.
        let (tx, rx) = crossbeam_channel::bounded(2);
        let handler = OutputHandler::new(tx);
        let queue = DispatchQueue::new("moonlight-host.capture", None);
        let stream = unsafe { SCStream::initWithFilter_configuration_delegate(SCStream::alloc(), &filter, &config, None) };
        unsafe { stream.addStreamOutput_type_sampleHandlerQueue_error(ProtocolObject::from_ref(&*handler), SCStreamOutputType::Screen, Some(&queue)) }
            .map_err(|e| anyhow::anyhow!("addStreamOutput: {}", e.localizedDescription()))?;
        let (stx, srx) = crossbeam_channel::bounded(1);
        let started = RcBlock::new(move |err: *mut NSError| {
            let _ = stx.send(if err.is_null() { Ok(()) } else { Err(ns_error(err)) });
        });
        unsafe { stream.startCaptureWithCompletionHandler(Some(&started)) };
        srx.recv_timeout(Duration::from_secs(10)).map_err(|_| anyhow::anyhow!("timed out starting capture"))?.map_err(|e| anyhow::anyhow!("start capture: {e}"))?;
        tracing::info!(display = format!("{dw}x{dh}"), stream = format!("{width}x{height}"), fps, "ScreenCaptureKit capture started");
        Ok(Self { stream, _handler: handler, _queue: queue, rx, size: (dw as u32, dh as u32) })
    }
}

impl Capture for ScreenCaptureKit {
    fn next_frame(&mut self) -> anyhow::Result<Option<Frame>> {
        match self.rx.recv_timeout(Duration::from_millis(100)) {
            Ok(pb) => Ok(Some(Frame::PixelBuffer(pb))),
            // A static screen produces no frames; the encoder repeats the last one.
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => Ok(None),
            Err(_) => anyhow::bail!("ScreenCaptureKit stream stopped"),
        }
    }
    fn size(&self) -> (u32, u32) {
        self.size
    }
}

impl Drop for ScreenCaptureKit {
    fn drop(&mut self) {
        unsafe { self.stream.stopCaptureWithCompletionHandler(None) };
    }
}
