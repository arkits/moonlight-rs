//! Visual language: a dark, Steam-like palette with frosted "liquid glass"
//! panels, soft glows and small entrance animations.
//!
//! gpui has no backdrop blur per element, so glass is layered: the window itself
//! uses macOS vibrancy (the desktop shows through, blurred), panels are
//! translucent gradients with a bright 1 px top edge, and depth comes from
//! large, soft, coloured shadows ("glow").

use std::time::Duration;

use gpui::prelude::FluentBuilder;
use gpui::{
    Animation, AnimationExt, AnyElement, BoxShadow, ElementId, Hsla, InteractiveElement, IntoElement, ParentElement, SharedString,
    Styled, div, linear_color_stop, linear_gradient, point, px, rgb,
};

// Palette ---------------------------------------------------------------

pub const BG_TOP: u32 = 0x0f1724;
pub const BG_BOTTOM: u32 = 0x07090e;
pub const TEXT: u32 = 0xe3e8ef;
pub const MUTED: u32 = 0x8d98a8;
pub const DIM: u32 = 0x56606f;
/// Steam-ish blue.
pub const ACCENT: u32 = 0x1a9fff;
pub const ACCENT_SOFT: u32 = 0x66c0f4;
/// "Play" green.
pub const GO_TOP: u32 = 0x75c822;
pub const GO_BOTTOM: u32 = 0x4c9a14;
pub const WARN: u32 = 0xf5b041;
pub const DANGER: u32 = 0xf26b6b;
pub const OK: u32 = 0x5ee07d;

pub fn c(hex: u32) -> Hsla {
    rgb(hex).into()
}

/// `hex` with alpha (0..=1).
pub fn ca(hex: u32, alpha: f32) -> Hsla {
    let mut h: Hsla = rgb(hex).into();
    h.a = alpha;
    h
}

// Effects ---------------------------------------------------------------

/// The bright 1 px top edge of glass (inset).
fn sheen() -> BoxShadow {
    BoxShadow { color: ca(0xffffff, 0.14), offset: point(px(0.), px(1.)), blur_radius: px(0.), spread_radius: px(0.), inset: true }
}

/// A soft coloured halo around an element.
pub fn glow(color: u32, alpha: f32, radius: f32) -> Vec<BoxShadow> {
    vec![
        sheen(),
        BoxShadow { color: ca(color, alpha), offset: point(px(0.), px(0.)), blur_radius: px(radius), spread_radius: px(0.), inset: false },
        BoxShadow { color: ca(0x000000, 0.45), offset: point(px(0.), px(8.)), blur_radius: px(24.), spread_radius: px(-6.), inset: false },
    ]
}

/// Depth shadow for floating glass (no colour).
pub fn depth() -> Vec<BoxShadow> {
    vec![sheen(), BoxShadow { color: ca(0x000000, 0.5), offset: point(px(0.), px(12.)), blur_radius: px(36.), spread_radius: px(-8.), inset: false }]
}

/// Frosted glass panel: translucent vertical gradient, hairline border, bright top edge.
pub fn glass() -> gpui::Div {
    div()
        .bg(linear_gradient(180., linear_color_stop(ca(0xffffff, 0.075), 0.), linear_color_stop(ca(0xffffff, 0.025), 1.)))
        .border_1()
        .border_color(ca(0xffffff, 0.09))
        .rounded_xl()
        .shadow(depth())
}

/// Darker, denser glass for modals and toolbars.
pub fn glass_strong() -> gpui::Div {
    div()
        .bg(linear_gradient(180., linear_color_stop(ca(0x1b2433, 0.92), 0.), linear_color_stop(ca(0x0d121b, 0.94), 1.)))
        .border_1()
        .border_color(ca(0xffffff, 0.10))
        .rounded_2xl()
        .shadow(depth())
}

/// The window background: deep navy to near-black.
pub fn backdrop() -> gpui::Background {
    linear_gradient(180., linear_color_stop(ca(BG_TOP, 0.94), 0.), linear_color_stop(ca(BG_BOTTOM, 0.97), 1.))
}

// Animations ------------------------------------------------------------

/// Skip motion (macOS "Reduce motion", or `MOONLIGHT_REDUCE_MOTION=1`).
pub fn reduce_motion() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        if std::env::var_os("MOONLIGHT_REDUCE_MOTION").is_some() {
            return true;
        }
        #[cfg(target_os = "macos")]
        {
            std::process::Command::new("defaults")
                .args(["read", "com.apple.universalaccess", "reduceMotion"])
                .output()
                .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).trim() == "1")
        }
        #[cfg(not(target_os = "macos"))]
        false
    })
}

/// Fade + rise into place. `key` must change when the content should replay.
pub fn enter(el: impl IntoElement + 'static, key: impl Into<ElementId>, delay_ms: u64) -> AnyElement {
    let el = div().relative().child(el);
    if reduce_motion() {
        return el.into_any_element();
    }
    if delay_ms == 0 {
        return el
            .with_animation(key, Animation::new(Duration::from_millis(320)).with_easing(gpui::ease_out_quint()), |el, t| {
                el.opacity(t).top(px((1. - t) * 14.))
            })
            .into_any_element();
    }
    el.with_animations(
        key,
        vec![Animation::new(Duration::from_millis(delay_ms)), Animation::new(Duration::from_millis(320)).with_easing(gpui::ease_out_quint())],
        |el, step, t| if step == 0 { el.opacity(0.) } else { el.opacity(t).top(px((1. - t) * 14.)) },
    )
    .into_any_element()
}

/// A softly breathing status dot.
pub fn pulse_dot(id: impl Into<ElementId>, color: u32, animated: bool) -> AnyElement {
    let dot = div().size(px(8.)).rounded_full().bg(c(color)).shadow(glow(color, 0.8, 8.));
    if !animated || reduce_motion() {
        return dot.into_any_element();
    }
    dot.with_animation(
        id,
        Animation::new(Duration::from_millis(1600)).repeat().with_easing(gpui::pulsating_between(0.45, 1.0)),
        |el, t| el.opacity(t),
    )
    .into_any_element()
}

// Controls --------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    /// Green call to action (Play / Stream).
    Go,
    /// Blue primary.
    Primary,
    /// Glass secondary.
    Ghost,
    Danger,
}

/// A button. Attach `.on_click(...)` to the result.
pub fn btn(id: impl Into<ElementId>, label: impl Into<SharedString>, tone: Tone) -> gpui::Stateful<gpui::Div> {
    let base = div()
        .id(id)
        .px_4()
        .py(px(7.))
        .rounded_lg()
        .text_sm()
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .cursor_pointer()
        .flex()
        .items_center()
        .justify_center()
        .gap_2()
        .child(label.into());
    match tone {
        Tone::Go => base
            .text_color(c(0xffffff))
            .bg(linear_gradient(180., linear_color_stop(c(GO_TOP), 0.), linear_color_stop(c(GO_BOTTOM), 1.)))
            .border_1()
            .border_color(ca(0xc8ff8a, 0.35))
            .shadow(glow(GO_TOP, 0.35, 18.))
            .hover(|s| s.shadow(glow(GO_TOP, 0.65, 26.))),
        Tone::Primary => base
            .text_color(c(0xffffff))
            .bg(linear_gradient(180., linear_color_stop(c(0x3bb0ff), 0.), linear_color_stop(c(0x1478d4), 1.)))
            .border_1()
            .border_color(ca(0xa8dcff, 0.35))
            .shadow(glow(ACCENT, 0.30, 16.))
            .hover(|s| s.shadow(glow(ACCENT, 0.6, 24.))),
        Tone::Ghost => base
            .text_color(c(TEXT))
            .bg(ca(0xffffff, 0.06))
            .border_1()
            .border_color(ca(0xffffff, 0.10))
            .hover(|s| s.bg(ca(0xffffff, 0.12)).border_color(ca(0xffffff, 0.2))),
        Tone::Danger => base
            .text_color(c(0xffd6d6))
            .bg(ca(DANGER, 0.14))
            .border_1()
            .border_color(ca(DANGER, 0.35))
            .hover(|s| s.bg(ca(DANGER, 0.24)).shadow(glow(DANGER, 0.35, 16.))),
    }
}

/// An iOS-style switch with a glowing track when on.
pub fn switch(on: bool) -> impl IntoElement {
    div()
        .w(px(38.))
        .h(px(22.))
        .rounded_full()
        .p(px(2.))
        .flex()
        .when(on, |el| el.justify_end())
        .bg(if on { c(ACCENT) } else { ca(0xffffff, 0.14) })
        .when(on, |el| el.shadow(glow(ACCENT, 0.45, 12.)))
        .child(div().size(px(18.)).rounded_full().bg(c(0xffffff)).shadow(depth()))
}

/// One option of a segmented control.
pub fn segment(id: impl Into<ElementId>, label: impl Into<SharedString>, selected: bool) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .px_3()
        .py(px(6.))
        .rounded_md()
        .text_sm()
        .cursor_pointer()
        .map(|el| {
            if selected {
                el.text_color(c(0xffffff))
                    .bg(linear_gradient(180., linear_color_stop(ca(ACCENT, 0.9), 0.), linear_color_stop(ca(0x1478d4, 0.9), 1.)))
                    .shadow(glow(ACCENT, 0.35, 12.))
            } else {
                el.text_color(c(MUTED)).hover(|s| s.bg(ca(0xffffff, 0.07)).text_color(c(TEXT)))
            }
        })
        .child(label.into())
}

/// A row of segments in a glass track.
pub fn segmented(children: Vec<AnyElement>) -> impl IntoElement {
    div().flex().flex_wrap().gap_1().p_1().rounded_lg().bg(ca(0x000000, 0.25)).border_1().border_color(ca(0xffffff, 0.06)).children(children)
}

/// Small uppercase section label.
pub fn eyebrow(text: impl Into<SharedString>) -> impl IntoElement {
    div().text_xs().font_weight(gpui::FontWeight::BOLD).text_color(c(MUTED)).child(text.into().to_uppercase())
}

/// Keyboard / controller focus ring.
pub fn focus_ring() -> Vec<BoxShadow> {
    vec![
        BoxShadow { color: ca(ACCENT_SOFT, 0.95), offset: point(px(0.), px(0.)), blur_radius: px(0.), spread_radius: px(2.), inset: false },
        BoxShadow { color: ca(ACCENT, 0.55), offset: point(px(0.), px(0.)), blur_radius: px(28.), spread_radius: px(2.), inset: false },
    ]
}

/// Ambient glow blobs that drift slowly behind the content.
pub fn ambient() -> impl IntoElement {
    // A tiny element with a huge blur reads as a soft light, not a disc.
    let blob = |id: &'static str, color: u32, size: f32, x: f32, y: f32, drift: f32, secs: u64| {
        let el = div()
            .absolute()
            .left(px(x + size / 2.))
            .top(px(y + size / 2.))
            .size(px(2.))
            .rounded_full()
            .shadow(vec![BoxShadow { color: ca(color, 0.16), offset: point(px(0.), px(0.)), blur_radius: px(size * 0.6), spread_radius: px(size * 0.32), inset: false }]);
        if reduce_motion() {
            return el.into_any_element();
        }
        el.with_animation(id, Animation::new(Duration::from_secs(secs)).repeat().with_easing(gpui::bounce(gpui::ease_in_out)), move |el, t| {
            el.left(px(x + size / 2. + drift * t)).top(px(y + size / 2. + drift * 0.4 * t))
        })
        .into_any_element()
    };
    div()
        .absolute()
        .inset_0()
        .overflow_hidden()
        .child(blob("amb-1", ACCENT, 420., -120., -160., 140., 18))
        .child(blob("amb-2", 0x7b5cff, 360., 760., 380., -160., 23))
        .child(blob("amb-3", 0x23d5c3, 280., 380., 640., 120., 29))
}

/// Badge / pill.
pub fn badge(label: impl Into<SharedString>, color: u32) -> impl IntoElement {
    div()
        .px_2()
        .py(px(2.))
        .rounded_md()
        .text_xs()
        .font_weight(gpui::FontWeight::BOLD)
        .text_color(c(0xffffff))
        .bg(ca(color, 0.85))
        .shadow(glow(color, 0.5, 10.))
        .child(label.into())
}
