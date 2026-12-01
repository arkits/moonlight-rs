//! The in-stream view: renders decoded frames zero-copy and forwards input.
//!
//! Shortcuts (same as moonlight-qt):
//! - Ctrl+Alt+Shift+Q — disconnect (the app keeps running on the host)
//! - Ctrl+Alt+Shift+E — disconnect and quit the app on the host
//! - Ctrl+Alt+Shift+S — toggle the statistics overlay (with graphs)
//! - Ctrl+Alt+Shift+L — start/stop logging statistics to a CSV file
//! - Ctrl+Alt+Shift+Z — toggle mouse capture (relative mode)
//! - Ctrl+Alt+Shift+X — toggle fullscreen

use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::prelude::FluentBuilder;
use gpui::surface;
use gpui::{
    Context, FocusHandle, InteractiveElement, IntoElement, KeyDownEvent, KeyUpEvent, Modifiers,
    ModifiersChangedEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    NavigationDirection, ObjectFit, ParentElement, Pixels, Point, RenderImage, ScrollDelta,
    ScrollWheelEvent, Styled, StyledImage, Window, div, px, rgb,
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
    pub stats: crate::stats::Stats,
    /// The toolbar stays visible until this instant (mouse near the top edge).
    toolbar_until: Instant,
    /// Keeps AWDL paused while the stream runs (macOS, opt-in).
    #[cfg(target_os = "macos")]
    pub awdl: Option<platform::AwdlGuard>,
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
        log_stats: bool,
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
            stats: crate::stats::Stats::new(log_stats, 60),
            // Shown for the first few seconds so people learn it's there.
            toolbar_until: Instant::now() + Duration::from_secs(4),
            #[cfg(target_os = "macos")]
            awdl: None,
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
}

/// Height of the strip along the top edge that reveals the toolbar.
const TOOLBAR_ZONE: f32 = 72.0;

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
        if stream.gamepads.as_ref().is_some_and(|g| g.quit_combo.swap(false, std::sync::atomic::Ordering::Relaxed)) {
            self.end_stream(None, window, cx);
            return div().into_any_element();
        }
        let Some(stream) = self.stream.as_mut() else {
            return div().into_any_element();
        };
        let new_frame = stream.sink.take();
        stream.stats.on_paint(new_frame.is_some());
        if let Some(mut frame) = new_frame {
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
        if (stream.show_stats || stream.stats.logging())
            && let Some(session) = &stream.session
        {
            let size = stream.current.as_ref().map(|f| (f.width, f.height)).unwrap_or(stream.stream_size);
            stream.stats.tick(session, &stream.sink, size, stream.codec);
        }
        // Repaint every display refresh while streaming; each paint shows the newest decoded frame.
        window.request_animation_frame();

        let hint_visible = stream.started.elapsed() < Duration::from_secs(4);
        let toolbar_visible = Instant::now() < stream.toolbar_until;
        let (stats_on, logging, captured) = (stream.show_stats, stream.stats.logging(), stream.relative_mouse);
        let title = stream.app_title.clone();
        let stats_text = stream.show_stats.then(|| stream.stats.text.clone());
        let graphs = stream.show_stats.then(|| stream.stats.graphs());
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

        let mut root = Self::with_actions(div().id("stream"), cx)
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
            use crate::ui::style::*;
            el.child(
                floating()
                    .absolute()
                    .top(px(10.))
                    .right(px(10.))
                    .px(px(12.))
                    .py(px(10.))
                    .bg(ca(SURFACE_2, 0.9))
                    .text_color(c(TEXT))
                    .text_size(px(T_XS))
                    .font_family(MONO)
                    .child(if text.is_empty() { "Collecting statistics…".into() } else { text })
                    .children(graphs),
            )
        })
        .when(toolbar_visible, |el| el.child(Self::toolbar(stats_on, logging, captured, window.is_fullscreen(), cx)))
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
                        crate::ui::style::floating()
                            .px(px(14.))
                            .py(px(8.))
                            .font_family(crate::ui::style::FONT)
                            .text_size(px(crate::ui::style::T_SM))
                            .text_color(crate::ui::style::c(crate::ui::style::MUTED))
                            .child("Move the pointer to the top for controls  ·  Ctrl+Alt+Shift+Q disconnects  ·  +Z releases the mouse"),
                    ),
            )
        })
        .into_any_element()
    }

    /// Controls shown along the top edge while streaming.
    fn toolbar(stats_on: bool, logging: bool, captured: bool, fullscreen: bool, cx: &mut Context<Self>) -> impl IntoElement {
        use crate::menu::*;
        use crate::ui::style::*;
        let button = |id: &'static str, label: &'static str, active: bool, danger: bool, action: Box<dyn gpui::Action>, cx: &mut Context<Self>| {
            div()
                .id(id)
                .h(px(26.))
                .px(px(10.))
                .flex()
                .items_center()
                .rounded(px(R_SM))
                .cursor_pointer()
                .text_size(px(T_SM))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(if danger { c(DANGER) } else if active { c(TEXT) } else { c(MUTED) })
                .when(active, |el| el.bg(c(SURFACE_3)))
                .hover(|s| s.bg(c(SURFACE_3)).text_color(c(TEXT)))
                // Swallow the clicks so they don't reach the host.
                .on_mouse_down(MouseButton::Left, cx.listener(move |_, _: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    window.dispatch_action(action.boxed_clone(), cx);
                }))
                .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(label)
        };
        div().absolute().top(px(10.)).left_0().right_0().flex().justify_center().child(
            floating()
                .flex()
                .items_center()
                .gap(px(2.))
                .p(px(4.))
                .font_family(FONT)
                .child(button("tb-disconnect", "Disconnect", false, false, Box::new(Disconnect), cx))
                .child(button("tb-quit", "Quit app", false, true, Box::new(DisconnectAndQuitApp), cx))
                .child(div().mx(px(4.)).w(px(1.)).h(px(14.)).bg(line_strong()))
                .child(button("tb-stats", "Stats", stats_on, false, Box::new(ToggleStats), cx))
                .child(button("tb-log", "Log", logging, false, Box::new(ToggleStatsLog), cx))
                .child(button("tb-mouse", "Capture mouse", captured, false, Box::new(ToggleMouseCapture), cx))
                .child(button("tb-full", if fullscreen { "Exit full screen" } else { "Full screen" }, false, false, Box::new(ToggleFullscreen), cx)),
        )
    }

    pub(crate) fn toggle_stats(&mut self, cx: &mut Context<Self>) {
        if let Some(s) = &mut self.stream {
            s.show_stats = !s.show_stats;
            self.settings.show_stats = s.show_stats;
            self.save();
        } else {
            self.settings.show_stats = !self.settings.show_stats;
            self.save();
        }
        cx.notify();
    }

    pub(crate) fn toggle_stats_log(&mut self, cx: &mut Context<Self>) {
        if let Some(s) = &mut self.stream {
            let on = !s.stats.logging();
            s.stats.set_logging(on);
        }
        cx.notify();
    }

    pub(crate) fn toggle_mouse_capture(&mut self, cx: &mut Context<Self>) {
        if let Some(s) = &mut self.stream {
            s.relative_mouse = !s.relative_mouse;
            platform::set_mouse_captured(s.relative_mouse);
            platform::set_cursor_hidden(s.relative_mouse);
        }
        cx.notify();
    }

    /// Leave the stream and quit the app on the host.
    pub(crate) fn disconnect_and_quit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(uuid) = self.stream.as_ref().map(|s| s.uuid.clone()) else { return };
        self.end_stream(None, window, cx);
        self.quit_app(&uuid, cx);
    }

    fn stream_key_down(&mut self, ev: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let m = ev.keystroke.modifiers;
        // Ctrl+Alt+Shift+… are our shortcuts (dispatched as actions); never forward them.
        if m.control && m.alt && m.shift {
            return;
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
        let Some(s) = &mut self.stream else { return };
        let near_top = f32::from(ev.position.y) < TOOLBAR_ZONE;
        if near_top && !(s.relative_mouse && platform::is_mouse_captured()) {
            s.toolbar_until = Instant::now() + Duration::from_millis(2500);
        }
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
        // Keep our cursor visible over the toolbar so its buttons can be aimed at.
        platform::set_cursor_hidden(!near_top);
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
