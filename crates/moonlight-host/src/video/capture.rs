//! Frame sources: a synthetic test pattern and real screen capture.
//!
//! | platform | screen capture |
//! |---|---|
//! | Windows | DXGI desktop duplication (`ddagrab`), scaled + converted to NV12 on the GPU (`scale_d3d11`); `gdigrab` fallback |
//! | macOS | ScreenCaptureKit → IOSurface NV12 at the stream size (see `sck`); AVFoundation fallback |
//! | Linux | `x11grab` |
//!
//! Frames are reference-counted, so the capture thread can hand them to the
//! encoder thread without copying pixels.

use std::ffi::{CString, c_int};
use std::ptr;

use ffmpeg_sys_next as ff;

/// An owned, reference-counted `AVFrame` (system memory or a hardware surface).
pub struct AvFrame(*mut ff::AVFrame);

// AVFrames are reference counted and immutable once handed over.
unsafe impl Send for AvFrame {}

impl AvFrame {
    /// Take a new reference to `src`'s buffers.
    ///
    /// # Safety
    /// `src` must point to a valid, reference-counted `AVFrame`.
    pub unsafe fn new_ref(src: *const ff::AVFrame) -> Self {
        unsafe {
            let f = ff::av_frame_alloc();
            ff::av_frame_ref(f, src);
            Self(f)
        }
    }
    pub fn as_ptr(&self) -> *mut ff::AVFrame {
        self.0
    }
    pub fn size(&self) -> (u32, u32) {
        unsafe { ((*self.0).width as u32, (*self.0).height as u32) }
    }
    pub fn format(&self) -> ff::AVPixelFormat {
        unsafe { std::mem::transmute::<c_int, ff::AVPixelFormat>((*self.0).format) }
    }
    pub fn clone_ref(&self) -> Self {
        // SAFETY: we own a valid frame reference.
        unsafe { Self::new_ref(self.0) }
    }
}

impl Drop for AvFrame {
    fn drop(&mut self) {
        unsafe { ff::av_frame_free(&mut self.0) };
    }
}

/// A captured frame.
pub enum Frame {
    Av(AvFrame),
    /// IOSurface-backed `CVPixelBuffer` (ScreenCaptureKit / test pattern) for VideoToolbox.
    #[cfg(target_os = "macos")]
    PixelBuffer(super::vt::PixelBuffer),
}

impl Frame {
    pub fn clone_ref(&self) -> Self {
        match self {
            Frame::Av(f) => Frame::Av(f.clone_ref()),
            #[cfg(target_os = "macos")]
            Frame::PixelBuffer(p) => Frame::PixelBuffer(p.clone()),
        }
    }
    pub fn size(&self) -> (u32, u32) {
        match self {
            Frame::Av(f) => f.size(),
            #[cfg(target_os = "macos")]
            Frame::PixelBuffer(p) => p.size(),
        }
    }
}

/// A source of video frames (any pixel format / size; the encoder scales).
pub trait Capture: Send {
    /// Wait (up to ~100 ms) for the next frame; `None` if nothing changed meanwhile.
    fn next_frame(&mut self) -> anyhow::Result<Option<Frame>>;
    /// Size of the captured surface (for absolute mouse mapping).
    fn size(&self) -> (u32, u32);
}

/// Colour bars with a moving block and a frame-counter strip, in BGRA.
/// Motion makes every frame differ so encoders produce real P-frames.
pub struct TestPattern {
    frame: *mut ff::AVFrame,
    width: u32,
    height: u32,
    /// Random bytes for the `noise` pattern (see [`TestPattern::with_noise`]).
    noise: Vec<u8>,
}

unsafe impl Send for TestPattern {}

const BARS: [[u8; 4]; 8] = [
    [235, 235, 235, 255],
    [16, 235, 235, 255],
    [235, 235, 16, 255],
    [16, 235, 16, 255],
    [235, 16, 235, 255],
    [16, 16, 235, 255],
    [235, 16, 16, 255],
    [16, 16, 16, 255],
];

impl TestPattern {
    pub fn new(width: u32, height: u32) -> Self {
        unsafe {
            let frame = ff::av_frame_alloc();
            (*frame).format = ff::AVPixelFormat::AV_PIX_FMT_BGRA as c_int;
            (*frame).width = width as c_int;
            (*frame).height = height as c_int;
            ff::av_frame_get_buffer(frame, 32);
            let s = Self { frame, width, height, noise: Vec::new() };
            let stride = (*frame).linesize[0] as usize;
            let data = std::slice::from_raw_parts_mut((*frame).data[0], stride * height as usize);
            for y in 0..height as usize {
                let row = &mut data[y * stride..y * stride + width as usize * 4];
                for (x, px) in row.chunks_exact_mut(4).enumerate() {
                    px.copy_from_slice(&BARS[x * 8 / width as usize]);
                }
            }
            s
        }
    }

    /// The pattern with a strip of noise along the top that changes every frame.
    /// Noise can't be predicted or compressed, so the encoder spends its whole
    /// bitrate budget — what benchmarks need to load the transport. (A strip, not
    /// the full frame: noise everywhere is beyond any bitrate, and encoders then
    /// drop frames instead.)
    pub fn with_noise(width: u32, height: u32) -> Self {
        let mut s = Self::new(width, height);
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        s.noise = (0..(width as usize * 4 * 64).max(1 << 20) / 8)
            .flat_map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                x.to_le_bytes()
            })
            .collect();
        s
    }

    /// Draw frame `n`. The returned pointer stays valid until the next call; frames
    /// handed out with [`AvFrame::new_ref`] are never drawn over (copy-on-write).
    pub fn next_frame(&mut self, n: u64) -> *const ff::AVFrame {
        unsafe {
            ff::av_frame_make_writable(self.frame);
            let f = &mut *self.frame;
            let (w, h) = (self.width as usize, self.height as usize);
            let stride = f.linesize[0] as usize;
            let data = std::slice::from_raw_parts_mut(f.data[0], stride * h);
            if !self.noise.is_empty() {
                // Each row is a different slice of the noise buffer, at an offset that
                // changes per frame, so there is no motion for the encoder to track.
                let row_len = w * 4;
                let span = self.noise.len() - row_len;
                let mut seed = n.wrapping_mul(0x2545_F491_4F6C_DD1D) | 1;
                for y in 0..h / 8 {
                    seed ^= seed << 13;
                    seed ^= seed >> 7;
                    seed ^= seed << 17;
                    let off = seed as usize % span;
                    data[y * stride..y * stride + row_len].copy_from_slice(&self.noise[off..off + row_len]);
                }
            }
            let block = (h / 6).max(8);
            let band_top = h / 2 - block / 2;
            // Redraw the band the block travels through.
            for y in band_top..band_top + block {
                let row = &mut data[y * stride..y * stride + w * 4];
                for (x, px) in row.chunks_exact_mut(4).enumerate() {
                    px.copy_from_slice(&BARS[x * 8 / w]);
                }
            }
            let span = w.saturating_sub(block).max(1);
            let pos = (n as usize * 8) % (2 * span);
            let x0 = if pos < span { pos } else { 2 * span - pos };
            for y in band_top..band_top + block {
                let row = &mut data[y * stride + x0 * 4..y * stride + (x0 + block) * 4];
                for px in row.chunks_exact_mut(4) {
                    px.copy_from_slice(&[255, 255, 255, 255]);
                }
            }
            // Binary frame counter along the bottom: 32 cells.
            let cell = (w / 32).max(1);
            let top = h - (h / 20).max(4);
            for y in top..h {
                for bit in 0..32usize.min(w / cell) {
                    let v = if n >> (31 - bit) & 1 == 1 { 255 } else { 0 };
                    let row = &mut data[y * stride + bit * cell * 4..y * stride + (bit + 1) * cell * 4];
                    for px in row.chunks_exact_mut(4) {
                        px.copy_from_slice(&[v, v, v, 255]);
                    }
                }
            }
            self.frame
        }
    }
}

impl Drop for TestPattern {
    fn drop(&mut self) {
        unsafe { ff::av_frame_free(&mut self.frame) };
    }
}

/// Paced test pattern (sleeps to the frame rate).
pub struct PacedPattern {
    pattern: TestPattern,
    interval: std::time::Duration,
    next: std::time::Instant,
    n: u64,
}

impl PacedPattern {
    pub fn new(width: u32, height: u32, fps: u32) -> Self {
        Self::with(TestPattern::new(width, height), fps)
    }

    /// The noise pattern (see [`TestPattern::with_noise`]).
    pub fn noise(width: u32, height: u32, fps: u32) -> Self {
        Self::with(TestPattern::with_noise(width, height), fps)
    }

    fn with(pattern: TestPattern, fps: u32) -> Self {
        Self { pattern, interval: std::time::Duration::from_secs_f64(1.0 / fps.max(1) as f64), next: std::time::Instant::now(), n: 0 }
    }

    /// Wait for the next tick and draw; returns the (reused) CPU frame.
    pub fn tick(&mut self) -> *const ff::AVFrame {
        crate::rt::sleep_until(self.next);
        let now = std::time::Instant::now();
        self.next = self.next.max(now - self.interval) + self.interval;
        self.n += 1;
        self.pattern.next_frame(self.n)
    }
}

impl Capture for PacedPattern {
    fn next_frame(&mut self) -> anyhow::Result<Option<Frame>> {
        // SAFETY: the pattern owns a valid frame.
        Ok(Some(Frame::Av(unsafe { AvFrame::new_ref(self.tick()) })))
    }
    fn size(&self) -> (u32, u32) {
        (self.pattern.width, self.pattern.height)
    }
}

/// Screen capture through libavdevice.
pub struct ScreenCapture {
    fmt_ctx: *mut ff::AVFormatContext,
    dec: *mut ff::AVCodecContext,
    pkt: *mut ff::AVPacket,
    frame: *mut ff::AVFrame,
    stream: c_int,
    size: (u32, u32),
}

unsafe impl Send for ScreenCapture {}

fn platform_device(display: Option<&str>) -> (&'static str, String, Vec<(&'static str, String)>) {
    if cfg!(target_os = "macos") {
        let dev = display.map(str::to_string).unwrap_or_else(|| "Capture screen 0".into());
        ("avfoundation", dev, vec![("capture_cursor", "1".into()), ("pixel_format", "bgr0".into())])
    } else if cfg!(target_os = "windows") {
        ("gdigrab", display.unwrap_or("desktop").to_string(), vec![("draw_mouse", "1".into())])
    } else {
        let dev = display.map(str::to_string).or_else(|| std::env::var("DISPLAY").ok()).unwrap_or_else(|| ":0".into());
        ("x11grab", dev, vec![("draw_mouse", "1".into())])
    }
}

impl ScreenCapture {
    pub fn open(display: Option<&str>, fps: u32) -> anyhow::Result<Self> {
        let (format, device, extra) = platform_device(display);
        unsafe {
            ff::avdevice_register_all();
            let cfmt = CString::new(format).unwrap();
            let input = ff::av_find_input_format(cfmt.as_ptr());
            if input.is_null() {
                anyhow::bail!("FFmpeg has no {format} capture device");
            }
            let mut opts: *mut ff::AVDictionary = ptr::null_mut();
            let mut set = |k: &str, v: &str| {
                let (k, v) = (CString::new(k).unwrap(), CString::new(v).unwrap());
                ff::av_dict_set(&mut opts, k.as_ptr(), v.as_ptr(), 0);
            };
            set("framerate", &fps.to_string());
            for (k, v) in &extra {
                set(k, v);
            }
            let mut fmt_ctx = ff::avformat_alloc_context();
            let cdev = CString::new(device.clone()).unwrap();
            let r = ff::avformat_open_input(&mut fmt_ctx, cdev.as_ptr(), input as _, &mut opts);
            ff::av_dict_free(&mut opts);
            if r < 0 {
                anyhow::bail!("opening {format} '{device}' failed ({r}); on macOS grant Screen Recording permission");
            }
            if ff::avformat_find_stream_info(fmt_ctx, ptr::null_mut()) < 0 {
                ff::avformat_close_input(&mut fmt_ctx);
                anyhow::bail!("no stream info from {format}");
            }
            let stream = ff::av_find_best_stream(fmt_ctx, ff::AVMediaType::AVMEDIA_TYPE_VIDEO, -1, -1, ptr::null_mut(), 0);
            if stream < 0 {
                ff::avformat_close_input(&mut fmt_ctx);
                anyhow::bail!("{format} has no video stream");
            }
            let par = (**(*fmt_ctx).streams.add(stream as usize)).codecpar;
            let codec = ff::avcodec_find_decoder((*par).codec_id);
            let dec = ff::avcodec_alloc_context3(codec);
            ff::avcodec_parameters_to_context(dec, par);
            if ff::avcodec_open2(dec, codec, ptr::null_mut()) < 0 {
                anyhow::bail!("cannot decode {format} frames");
            }
            let size = ((*par).width as u32, (*par).height as u32);
            tracing::info!(format, device, ?size, "screen capture open");
            Ok(Self { fmt_ctx, dec, pkt: ff::av_packet_alloc(), frame: ff::av_frame_alloc(), stream, size })
        }
    }
}

impl Capture for ScreenCapture {
    fn next_frame(&mut self) -> anyhow::Result<Option<Frame>> {
        unsafe {
            let mut failures = 0;
            loop {
                let r = ff::av_read_frame(self.fmt_ctx, self.pkt);
                if r < 0 {
                    // Transient (EAGAIN on some devices): retry shortly.
                    failures += 1;
                    if failures > 2000 {
                        anyhow::bail!("screen capture stopped delivering frames ({r})");
                    }
                    std::thread::sleep(std::time::Duration::from_millis(1));
                    continue;
                }
                if (*self.pkt).stream_index != self.stream {
                    ff::av_packet_unref(self.pkt);
                    continue;
                }
                ff::avcodec_send_packet(self.dec, self.pkt);
                ff::av_packet_unref(self.pkt);
                if ff::avcodec_receive_frame(self.dec, self.frame) == 0 {
                    let out = AvFrame::new_ref(self.frame);
                    ff::av_frame_unref(self.frame);
                    return Ok(Some(Frame::Av(out)));
                }
            }
        }
    }
    fn size(&self) -> (u32, u32) {
        self.size
    }
}

impl Drop for ScreenCapture {
    fn drop(&mut self) {
        unsafe {
            ff::av_frame_free(&mut self.frame);
            ff::av_packet_free(&mut self.pkt);
            ff::avcodec_free_context(&mut self.dec);
            ff::avformat_close_input(&mut self.fmt_ctx);
        }
    }
}

/// Open the configured source: `test` (pattern at the client's size), `noise`
/// (incompressible test pattern, for benchmarks) or `screen`.
pub fn open(kind: &str, display: Option<&str>, width: u32, height: u32, fps: u32, color: super::encoder::Colorimetry) -> anyhow::Result<Box<dyn Capture>> {
    if kind == "test" || kind == "noise" {
        let pattern = || if kind == "noise" { PacedPattern::noise(width, height, fps) } else { PacedPattern::new(width, height, fps) };
        #[cfg(target_os = "macos")]
        if color.hdr {
            if kind == "noise" {
                tracing::warn!("capture: no HDR noise source; using the plain HDR test pattern");
            }
            return Ok(Box::new(super::vt::HdrPattern::new(width, height, fps)?));
        }
        #[cfg(target_os = "macos")]
        if std::env::var_os("MOONLIGHT_HOST_CPU_FRAMES").is_none() {
            // Same IOSurface path ScreenCaptureKit uses, so VideoToolbox gets zero-copy input.
            return Ok(Box::new(super::vt::PixelBufferPattern::with(pattern(), width, height)?));
        }
        return Ok(Box::new(pattern()));
    }
    #[cfg(target_os = "macos")]
    if display.is_none_or(|d| d.parse::<u32>().is_ok()) {
        match super::sck::ScreenCaptureKit::open(width, height, fps, color, display.and_then(|d| d.parse().ok())) {
            Ok(c) => return Ok(Box::new(c)),
            Err(e) => tracing::warn!("ScreenCaptureKit unavailable ({e:#}); falling back to AVFoundation"),
        }
    }
    #[cfg(target_os = "windows")]
    if display.is_none_or(|d| d.parse::<u32>().is_ok()) {
        let output = display.and_then(|d| d.parse::<u32>().ok()).unwrap_or(0);
        // HDR: 10-bit duplication (BT.2100 PQ when Windows HDR is on), straight to NVENC.
        if color.hdr {
            let desc = format!("ddagrab=output_idx={output}:framerate={fps}:draw_mouse=1:output_fmt=10bit");
            match FilterCapture::open(&desc) {
                Ok(c) => return Ok(Box::new(c)),
                Err(e) => tracing::warn!("{desc}: {e:#}; falling back to SDR capture"),
            }
        }
        // GPU path first: duplication + scale/convert on the GPU, NV12 straight to the encoder.
        for desc in [
            format!("ddagrab=output_idx={output}:framerate={fps}:draw_mouse=1,scale_d3d11=width={width}:height={height}:format=nv12"),
            format!("ddagrab=output_idx={output}:framerate={fps}:draw_mouse=1"),
        ] {
            match FilterCapture::open(&desc) {
                Ok(c) => return Ok(Box::new(c)),
                Err(e) => tracing::warn!("{desc}: {e:#}"),
            }
        }
        tracing::warn!("desktop duplication unavailable; falling back to gdigrab (slow)");
    }
    let _ = (width, height, color);
    Ok(Box::new(ScreenCapture::open(display, fps)?))
}

#[cfg_attr(not(windows), allow(dead_code))]
/// Capture through a libavfilter source graph (e.g. `ddagrab` → `scale_d3d11`);
/// frames stay on the GPU when the graph produces hardware frames.
pub struct FilterCapture {
    graph: *mut ff::AVFilterGraph,
    sink: *mut ff::AVFilterContext,
    frame: *mut ff::AVFrame,
    size: (u32, u32),
}

unsafe impl Send for FilterCapture {}

#[cfg_attr(not(windows), allow(dead_code))]
impl FilterCapture {
    pub fn open(desc: &str) -> anyhow::Result<Self> {
        unsafe {
            let mut graph = ff::avfilter_graph_alloc();
            let fail = |graph: &mut *mut ff::AVFilterGraph, msg: String| -> anyhow::Result<Self> {
                ff::avfilter_graph_free(graph);
                anyhow::bail!(msg)
            };
            let sink_filter = ff::avfilter_get_by_name(c"buffersink".as_ptr());
            let mut sink = ptr::null_mut();
            if ff::avfilter_graph_create_filter(&mut sink, sink_filter, c"out".as_ptr(), ptr::null(), ptr::null_mut(), graph) < 0 {
                return fail(&mut graph, "buffersink".into());
            }
            let mut inputs = ff::avfilter_inout_alloc();
            (*inputs).name = ff::av_strdup(c"out".as_ptr());
            (*inputs).filter_ctx = sink;
            (*inputs).pad_idx = 0;
            (*inputs).next = ptr::null_mut();
            let mut outputs: *mut ff::AVFilterInOut = ptr::null_mut();
            let cdesc = CString::new(desc).unwrap();
            let r = ff::avfilter_graph_parse_ptr(graph, cdesc.as_ptr(), &mut inputs, &mut outputs, ptr::null_mut());
            ff::avfilter_inout_free(&mut inputs);
            ff::avfilter_inout_free(&mut outputs);
            if r < 0 {
                return fail(&mut graph, format!("graph parse failed ({r})"));
            }
            let r = ff::avfilter_graph_config(graph, ptr::null_mut());
            if r < 0 {
                return fail(&mut graph, format!("graph config failed ({r})"));
            }
            let mut me = Self { graph, sink, frame: ff::av_frame_alloc(), size: (0, 0) };
            // Pull one frame to learn the output size (and prove capture works).
            let f = me.pull()?;
            me.size = f.size();
            tracing::info!(desc, size = ?me.size, format = ?f.format(), "GPU screen capture open");
            Ok(me)
        }
    }

    fn pull(&mut self) -> anyhow::Result<AvFrame> {
        unsafe {
            let r = ff::av_buffersink_get_frame(self.sink, self.frame);
            if r < 0 {
                anyhow::bail!("capture graph ended ({r})");
            }
            let out = AvFrame::new_ref(self.frame);
            ff::av_frame_unref(self.frame);
            Ok(out)
        }
    }
}

impl Capture for FilterCapture {
    fn next_frame(&mut self) -> anyhow::Result<Option<Frame>> {
        Ok(Some(Frame::Av(self.pull()?)))
    }
    fn size(&self) -> (u32, u32) {
        self.size
    }
}

impl Drop for FilterCapture {
    fn drop(&mut self) {
        unsafe {
            ff::av_frame_free(&mut self.frame);
            ff::avfilter_graph_free(&mut self.graph);
        }
    }
}
