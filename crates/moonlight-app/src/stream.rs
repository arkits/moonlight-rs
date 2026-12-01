//! The in-stream view: renders decoded frames zero-copy and forwards input.
//!
//! Shortcuts (same as moonlight-qt):
//! - Ctrl+Alt+Shift+Q — disconnect (the app keeps running on the host)
//! - Ctrl+Alt+Shift+S — toggle the statistics overlay
//! - Ctrl+Alt+Shift+Z — toggle mouse capture (relative mode)
//! - Ctrl+Alt+Shift+X — toggle fullscreen

use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};

use gpui::prelude::FluentBuilder;
use gpui::surface;
use gpui::{
    Context, FocusHandle, InteractiveElement, IntoElement, KeyDownEvent, KeyUpEvent, Modifiers,
    ModifiersChangedEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    NavigationDirection, ObjectFit, ParentElement, Pixels, Point, RenderImage, ScrollDelta,
    ScrollWheelEvent, SharedString, Styled, StyledImage, Window, div, rgb,
};
use moonlight_stream::Session;
use moonlight_stream::decoder::{DecodedFrame, FrameImage, FrameSink};
use moonlight_stream::input::{MouseButton as HostButton, modifiers as host_mods};

use crate::app::MoonlightApp;
use crate::gamepad::GamepadPoller;
use crate::keymap::{VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN, vk_for_key};
use crate::platform;

pub struct ActiveStream {
    pub uuid: String,
    pub app_title: String,
    pub session: Option<Session>,
    pub sink: Arc<FrameSink>,
    pub current: Option<DecodedFrame>,
    /// Texture for CPU-decoded (FFmpeg) frames.
    cpu_image: Option<Arc<RenderImage>>,
    /// GPU video surface for the current frame (Windows / Linux).
    #[cfg(not(target_os = "macos"))]
    video: Option<Arc<gpui::VideoFrame>>,
    pub focus: FocusHandle,
    pub stream_size: (u32, u32),
    pub codec: &'static str,
    pub relative_mouse: bool,
    pub show_stats: bool,
    pub entered_fullscreen: bool,
    pub started: Instant,
    mods: Modifiers,
    scroll_accum: f32,
    pub gamepads: Option<GamepadPoller>,
    stats: StatsSampler,
}

#[derive(Default)]
struct StatsSampler {
    at: Option<Instant>,
    received: u64,
    decoded: u64,
    presented: u64,
    bytes: u64,
    decode_us: u64,
    host_latency: u64,
    text: SharedString,
}

impl ActiveStream {
    pub fn new(
        uuid: String,
        app_title: String,
        session: Session,
        sink: Arc<FrameSink>,
        focus: FocusHandle,
        stream_size: (u32, u32),
        relative_mouse: bool,
        show_stats: bool,
    ) -> Self {
        let codec = match session.negotiated.video_format {
            f if f.intersects(
                moonlight_stream::VideoFormats::H265 | moonlight_stream::VideoFormats::H265_MAIN10,
            ) =>
            {
                "HEVC"
            }
            f if f.contains(moonlight_stream::VideoFormats::H264) => "H.264",
            _ => "AV1",
        };
        let gamepads = Some(GamepadPoller::start(session.input.clone()));
        Self {
            uuid,
            app_title,
            session: Some(session),
            sink,
            current: None,
            cpu_image: None,
            #[cfg(not(target_os = "macos"))]
            video: None,
            focus,
            stream_size,
            codec,
            relative_mouse,
            show_stats,
            entered_fullscreen: false,
            started: Instant::now(),
            mods: Modifiers::default(),
            scroll_accum: 0.0,
            gamepads,
            stats: StatsSampler::default(),
        }
    }

    fn input(&self) -> Option<&moonlight_stream::InputSender> {
        self.session.as_ref().map(|s| &s.input)
    }

    fn host_mods(m: &Modifiers) -> u8 {
        (if m.shift { host_mods::SHIFT } else { 0 })
            | (if m.control { host_mods::CTRL } else { 0 })
            | (if m.alt { host_mods::ALT } else { 0 })
            | (if m.platform { host_mods::META } else { 0 })
    }

    fn update_stats(&mut self) {
        let Some(session) = &self.session else { return };
        let now = Instant::now();
        let s = &session.stats;
        let (received, decoded, dropped, bytes, decode_us, host_latency) = (
            s.frames_received.load(Relaxed),
            s.frames_decoded.load(Relaxed),
            s.frames_dropped.load(Relaxed),
            s.bytes_received.load(Relaxed),
            s.decode_time_us_total.load(Relaxed),
            s.host_latency_100us_total.load(Relaxed),
        );
        let presented = self.sink.frames_presented.load(Relaxed);
        let Some(at) = self.stats.at else {
            self.stats = StatsSampler {
                at: Some(now),
                received,
                decoded,
                presented,
                bytes,
                decode_us,
                host_latency,
                text: "".into(),
            };
            return;
        };
        let dt = now.duration_since(at).as_secs_f64();
        if dt < 1.0 {
            return;
        }
        let d_recv = received - self.stats.received;
        let d_dec = decoded - self.stats.decoded;
        let per = |v: u64, n: u64| if n == 0 { 0.0 } else { v as f64 / n as f64 };
        self.stats.text = format!(
            "{}x{} {} · {:.0} fps in / {:.0} decoded / {:.0} shown\n{:.1} Mbps · dropped {} · host encode {:.1} ms · net+decode {:.1} ms\nRTT {} ms (±{} ms) · audio FEC-recovered {} / concealed {}",
            self.current.as_ref().map(|f| f.width).unwrap_or(self.stream_size.0),
            self.current.as_ref().map(|f| f.height).unwrap_or(self.stream_size.1),
            self.codec,
            d_recv as f64 / dt,
            d_dec as f64 / dt,
            (presented - self.stats.presented) as f64 / dt,
            (bytes - self.stats.bytes) as f64 * 8.0 / dt / 1e6,
            dropped,
            per(host_latency - self.stats.host_latency, d_recv) / 10.0,
            per(decode_us - self.stats.decode_us, d_dec) / 1000.0,
            s.rtt_ms.load(Relaxed),
            s.rtt_var_ms.load(Relaxed),
            s.audio_recovered.load(Relaxed),
            s.audio_concealed.load(Relaxed),
        )
        .into();
        self.stats = StatsSampler {
            at: Some(now),
            received,
            decoded,
            presented,
            bytes,
            decode_us,
            host_latency,
            text: self.stats.text.clone(),
        };
    }
}

/// Where the video lands inside `viewport` (letterboxed, aspect preserved).
fn video_rect(viewport: gpui::Size<Pixels>, stream: (u32, u32)) -> (f32, f32, f32, f32) {
    let (vw, vh) = (f32::from(viewport.width), f32::from(viewport.height));
    let (sw, sh) = (stream.0 as f32, stream.1 as f32);
    let scale = (vw / sw).min(vh / sh);
    let (w, h) = (sw * scale, sh * scale);
    ((vw - w) / 2.0, (vh - h) / 2.0, w, h)
}

impl MoonlightApp {
    pub(crate) fn render_stream(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let Some(stream) = self.stream.as_mut() else {
            return div().into_any_element();
        };
        if let Some(mut frame) = stream.sink.take() {
            // NV12 / D3D11 frames become a GPU video surface (Windows, Linux).
            #[cfg(not(target_os = "macos"))]
            {
                let image = std::mem::replace(&mut frame.image, FrameImage::Bgra(Vec::new()));
                stream.video = match image {
                    FrameImage::Nv12 {
                        y,
                        y_stride,
                        uv,
                        uv_stride,
                    } => Some(Arc::new(gpui::VideoFrame::new(
                        frame.width,
                        frame.height,
                        gpui::VideoFrameData::Nv12 {
                            y,
                            y_stride,
                            uv,
                            uv_stride,
                        },
                    ))),
                    #[cfg(target_os = "windows")]
                    FrameImage::D3d11 {
                        texture,
                        array_index,
                        owner,
                    } => Some(Arc::new(gpui::VideoFrame::new(
                        frame.width,
                        frame.height,
                        gpui::VideoFrameData::D3D11 {
                            texture,
                            array_index,
                            owner,
                        },
                    ))),
                    other => {
                        frame.image = other;
                        None
                    }
                };
            }
            // CPU (BGRA) frames become a gpui image; the previous one must be
            // evicted from the sprite atlas or GPU memory grows every frame.
            if let FrameImage::Bgra(px) = &mut frame.image
                && !px.is_empty()
            {
                let buf = image::RgbaImage::from_raw(frame.width, frame.height, std::mem::take(px));
                if let Some(buf) = buf {
                    let new = Arc::new(RenderImage::new(vec![image::Frame::new(buf)]));
                    if let Some(old) = stream.cpu_image.replace(new) {
                        let _ = window.drop_image(old);
                    }
                }
            }
            stream.current = Some(frame);
        }
        if stream.show_stats {
            stream.update_stats();
        }
        // Repaint every display refresh while streaming; each paint shows the newest decoded frame.
        window.request_animation_frame();

        let hint_visible = stream.started.elapsed() < Duration::from_secs(4);
        let title = stream.app_title.clone();
        let stats_text = stream.show_stats.then(|| stream.stats.text.clone());
        let focus = stream.focus.clone();
        let frame: Option<gpui::AnyElement> = match stream.current.as_ref().map(|f| &f.image) {
            #[cfg(target_os = "macos")]
            Some(FrameImage::PixelBuffer(pb)) => Some(
                surface(pb.to_cv_pixel_buffer())
                    .size_full()
                    .object_fit(ObjectFit::Contain)
                    .into_any_element(),
            ),
            #[cfg(not(target_os = "macos"))]
            _ if stream.video.is_some() => Some(
                surface(stream.video.clone().unwrap())
                    .size_full()
                    .object_fit(ObjectFit::Contain)
                    .into_any_element(),
            ),
            Some(FrameImage::Bgra(_)) => stream.cpu_image.clone().map(|img| {
                gpui::img(gpui::ImageSource::Render(img))
                    .size_full()
                    .object_fit(ObjectFit::Contain)
                    .into_any_element()
            }),
            _ => None,
        };

        let mut root = div()
            .id("stream")
            .size_full()
            .relative()
            .bg(rgb(0x000000))
            .track_focus(&focus)
            .key_context("Stream")
            .on_key_down(cx.listener(Self::stream_key_down))
            .on_key_up(cx.listener(Self::stream_key_up))
            .on_modifiers_changed(cx.listener(Self::stream_modifiers_changed))
            .on_mouse_move(cx.listener(Self::stream_mouse_move))
            .on_scroll_wheel(cx.listener(Self::stream_scroll));
        for button in [
            MouseButton::Left,
            MouseButton::Right,
            MouseButton::Middle,
            MouseButton::Navigate(NavigationDirection::Back),
            MouseButton::Navigate(NavigationDirection::Forward),
        ] {
            root = root
                .on_mouse_down(button, cx.listener(Self::stream_mouse_down))
                .on_mouse_up(button, cx.listener(Self::stream_mouse_up));
        }

        root.map(|el| match frame {
            Some(video) => el.child(video),
            None => el.child(
                div().size_full().flex().items_center().justify_center().text_color(rgb(0x9a9a9a)).child(format!("Waiting for video from {title}…")),
            ),
        })
        .when_some(stats_text, |el, text| {
            el.child(
                div()
                    .absolute()
                    .top_2()
                    .left_2()
                    .px_3()
                    .py_2()
                    .rounded_md()
                    .bg(gpui::rgba(0x000000aa))
                    .text_color(rgb(0xe6e6e6))
                    .text_xs()
                    .font_family("Menlo")
                    .child(if text.is_empty() { "Collecting statistics…".into() } else { text }),
            )
        })
        .when(hint_visible, |el| {
            el.child(
                div()
                    .absolute()
                    .bottom_4()
                    .left_0()
                    .right_0()
                    .flex()
                    .justify_center()
                    .child(
                        div()
                            .px_4()
                            .py_2()
                            .rounded_lg()
                            .bg(gpui::rgba(0x000000b0))
                            .text_color(rgb(0xe6e6e6))
                            .text_sm()
                            .child("Ctrl+Alt+Shift+Q to disconnect · +S stats · +Z mouse capture · +X fullscreen"),
                    ),
            )
        })
        .into_any_element()
    }

    fn stream_key_down(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let m = ev.keystroke.modifiers;
        if m.control && m.alt && m.shift {
            match ev.keystroke.key.as_str() {
                "q" => {
                    self.end_stream(None, window, cx);
                    return;
                }
                "s" => {
                    if let Some(s) = &mut self.stream {
                        s.show_stats = !s.show_stats;
                        s.stats = StatsSampler::default();
                        self.settings.show_stats = s.show_stats;
                        self.save();
                    }
                    return;
                }
                "z" => {
                    if let Some(s) = &mut self.stream {
                        s.relative_mouse = !s.relative_mouse;
                        platform::set_mouse_captured(s.relative_mouse);
                    }
                    return;
                }
                "x" => {
                    window.toggle_fullscreen();
                    return;
                }
                _ => {}
            }
        }
        let Some(s) = &self.stream else { return };
        if let (Some(input), Some(vk)) = (s.input(), vk_for_key(&ev.keystroke.key)) {
            input.key(vk, true, ActiveStream::host_mods(&m));
        }
        cx.stop_propagation();
    }

    fn stream_key_up(&mut self, ev: &KeyUpEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(s) = &self.stream else { return };
        if let (Some(input), Some(vk)) = (s.input(), vk_for_key(&ev.keystroke.key)) {
            input.key(vk, false, ActiveStream::host_mods(&ev.keystroke.modifiers));
        }
        cx.stop_propagation();
    }

    fn stream_modifiers_changed(
        &mut self,
        ev: &ModifiersChangedEvent,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        let Some(s) = &mut self.stream else { return };
        let (old, new) = (s.mods, ev.modifiers);
        s.mods = new;
        let Some(input) = s.input() else { return };
        let flags = ActiveStream::host_mods(&new);
        for (was, is, vk) in [
            (old.shift, new.shift, VK_LSHIFT),
            (old.control, new.control, VK_LCONTROL),
            (old.alt, new.alt, VK_LMENU),
            (old.platform, new.platform, VK_LWIN),
        ] {
            if was != is {
                input.key(vk, is, flags);
            }
        }
    }

    fn stream_mouse_move(
        &mut self,
        ev: &MouseMoveEvent,
        window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        let Some(s) = &self.stream else { return };
        let Some(input) = s.input() else { return };
        if s.relative_mouse && platform::is_mouse_captured() {
            let (dx, dy) = platform::last_mouse_delta();
            input.mouse_move(
                dx.clamp(-32768, 32767) as i16,
                dy.clamp(-32768, 32767) as i16,
            );
            return;
        }
        let (x0, y0, w, h) = video_rect(window.viewport_size(), s.stream_size);
        let Point { x, y } = ev.position;
        let (px_, py_) = (f32::from(x) - x0, f32::from(y) - y0);
        if px_ < 0.0 || py_ < 0.0 || px_ > w || py_ > h {
            platform::set_cursor_hidden(false);
            return;
        }
        platform::set_cursor_hidden(true);
        let (sw, sh) = s.stream_size;
        let hx = (px_ / w * sw as f32) as i16;
        let hy = (py_ / h * sh as f32) as i16;
        input.mouse_position(hx, hy, sw as i16, sh as i16);
    }

    fn host_button(b: MouseButton) -> Option<HostButton> {
        Some(match b {
            MouseButton::Left => HostButton::Left,
            MouseButton::Right => HostButton::Right,
            MouseButton::Middle => HostButton::Middle,
            MouseButton::Navigate(NavigationDirection::Back) => HostButton::X1,
            MouseButton::Navigate(NavigationDirection::Forward) => HostButton::X2,
        })
    }

    fn stream_mouse_down(
        &mut self,
        ev: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(s) = &self.stream else { return };
        window.focus(&s.focus.clone(), cx);
        if s.relative_mouse && !platform::is_mouse_captured() {
            // First click (re)captures the pointer instead of clicking on the host.
            platform::set_mouse_captured(true);
            platform::set_cursor_hidden(true);
            return;
        }
        if let (Some(input), Some(b)) = (s.input(), Self::host_button(ev.button)) {
            input.mouse_button(b, true);
        }
    }

    fn stream_mouse_up(
        &mut self,
        ev: &MouseUpEvent,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        let Some(s) = &self.stream else { return };
        if let (Some(input), Some(b)) = (s.input(), Self::host_button(ev.button)) {
            input.mouse_button(b, false);
        }
    }

    fn stream_scroll(
        &mut self,
        ev: &ScrollWheelEvent,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        let Some(s) = &mut self.stream else { return };
        // 120 units = one wheel notch. Trackpads report pixels; ~24px per notch feels right.
        let amount = match ev.delta {
            ScrollDelta::Lines(p) => p.y * 120.0,
            ScrollDelta::Pixels(p) => f32::from(p.y) * 5.0,
        };
        s.scroll_accum += amount;
        let whole = s.scroll_accum.trunc();
        s.scroll_accum -= whole;
        if let Some(input) = s.input() {
            input.scroll(whole.clamp(-32768.0, 32767.0) as i16);
        }
    }
}
