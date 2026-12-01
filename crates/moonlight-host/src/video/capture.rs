//! Frame sources: a synthetic test pattern and real screen capture through
//! FFmpeg's capture devices (AVFoundation, x11grab, gdigrab).

use std::ffi::{CString, c_int};
use std::ptr;

use ffmpeg_sys_next as ff;

/// A source of video frames (any pixel format / size; the encoder scales).
pub trait Capture: Send {
    /// Block until the next frame is available. `frame_number` counts from 0.
    fn next_frame(&mut self, frame_number: u64) -> *const ff::AVFrame;
    /// Size of the captured surface (for absolute mouse mapping).
    fn size(&self) -> (u32, u32);
}

/// Colour bars with a moving block and a frame-counter strip, in BGRA.
/// Motion makes every frame differ so encoders produce real P-frames.
pub struct TestPattern {
    frame: *mut ff::AVFrame,
    width: u32,
    height: u32,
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
            let s = Self { frame, width, height };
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

    pub fn next_frame(&mut self, n: u64) -> *const ff::AVFrame {
        unsafe {
            let f = &mut *self.frame;
            let (w, h) = (self.width as usize, self.height as usize);
            let stride = f.linesize[0] as usize;
            let data = std::slice::from_raw_parts_mut(f.data[0], stride * h);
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
}

impl PacedPattern {
    pub fn new(width: u32, height: u32, fps: u32) -> Self {
        Self { pattern: TestPattern::new(width, height), interval: std::time::Duration::from_secs_f64(1.0 / fps.max(1) as f64), next: std::time::Instant::now() }
    }
}

impl Capture for PacedPattern {
    fn next_frame(&mut self, n: u64) -> *const ff::AVFrame {
        let now = std::time::Instant::now();
        if self.next > now {
            std::thread::sleep(self.next - now);
        }
        self.next = self.next.max(now - self.interval) + self.interval;
        self.pattern.next_frame(n)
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
    fn next_frame(&mut self, _n: u64) -> *const ff::AVFrame {
        unsafe {
            loop {
                let r = ff::av_read_frame(self.fmt_ctx, self.pkt);
                if r < 0 {
                    // Transient (EAGAIN on some devices): retry shortly; keep the last frame.
                    std::thread::sleep(std::time::Duration::from_millis(2));
                    if !(*self.frame).data[0].is_null() {
                        return self.frame;
                    }
                    continue;
                }
                if (*self.pkt).stream_index != self.stream {
                    ff::av_packet_unref(self.pkt);
                    continue;
                }
                ff::avcodec_send_packet(self.dec, self.pkt);
                ff::av_packet_unref(self.pkt);
                if ff::avcodec_receive_frame(self.dec, self.frame) == 0 {
                    return self.frame;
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

/// Open the configured source: `test` (pattern at the client's size) or `screen`.
pub fn open(kind: &str, display: Option<&str>, width: u32, height: u32, fps: u32) -> anyhow::Result<Box<dyn Capture>> {
    match kind {
        "test" => Ok(Box::new(PacedPattern::new(width, height, fps))),
        _ => Ok(Box::new(ScreenCapture::open(display, fps)?)),
    }
}
