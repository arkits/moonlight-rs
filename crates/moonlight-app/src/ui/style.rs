//! Design system — quiet, precise, Raycast-like.
//!
//! - Neutral near-black surfaces separated by hairlines, not gradients or glow.
//! - One accent, "moon amber", reserved for the primary action, selection and focus.
//! - One typeface (Instrument Sans) at a fixed scale; JetBrains Mono for numbers,
//!   PINs, statistics and key caps.
//! - Depth only for things that float (modals, toasts, the stream toolbar).
//! - Motion is a short fade, nothing more.
//!
//! Shared by the client (`moonlight-app`) and the host app (`moonlight-host-app`).

use std::borrow::Cow;
use std::sync::Arc;
use std::time::Duration;

use gpui::prelude::FluentBuilder;
use gpui::{
    Animation, AnimationExt, AnyElement, App, BoxShadow, ElementId, FontWeight, Hsla, InteractiveElement, IntoElement, ParentElement, SharedString,
    Styled, div, linear_color_stop, linear_gradient, point, px, rgb,
};

// Tokens ---------------------------------------------------------------------

pub const FONT: &str = "Instrument Sans";
pub const MONO: &str = "JetBrains Mono";

/// Window background.
pub const BG: u32 = 0x0d0d0f;
/// Panels and cards.
pub const SURFACE: u32 = 0x151517;
/// Hover, inputs, raised controls.
pub const SURFACE_2: u32 = 0x1c1c1f;
/// Selected / pressed.
pub const SURFACE_3: u32 = 0x26262a;
pub const TEXT: u32 = 0xececef;
pub const MUTED: u32 = 0x9d9da6;
pub const DIM: u32 = 0x66666e;
/// Moon amber: primary action, selection, focus. Used sparingly.
pub const ACCENT: u32 = 0xf2b45c;
/// Text on the accent.
pub const ACCENT_INK: u32 = 0x1d1406;
pub const OK: u32 = 0x4cc38a;
pub const DANGER: u32 = 0xef6b6b;
pub const WARN: u32 = 0xe8a33d;

/// Hairlines (white at low alpha, so they work on any surface).
pub const LINE: f32 = 0.07;
pub const LINE_STRONG: f32 = 0.12;

// Type scale (px).
pub const T_XS: f32 = 11.;
pub const T_SM: f32 = 12.5;
pub const T_BASE: f32 = 13.5;
pub const T_MD: f32 = 15.;
pub const T_LG: f32 = 20.;
pub const T_XL: f32 = 28.;

// Radii (px).
pub const R_SM: f32 = 6.;
pub const R_MD: f32 = 8.;
pub const R_LG: f32 = 12.;
pub const R_XL: f32 = 16.;

pub fn c(hex: u32) -> Hsla {
    rgb(hex).into()
}

/// `hex` at `alpha` (0..=1).
pub fn ca(hex: u32, alpha: f32) -> Hsla {
    let mut h: Hsla = rgb(hex).into();
    h.a = alpha;
    h
}

pub fn line() -> Hsla {
    ca(0xffffff, LINE)
}

pub fn line_strong() -> Hsla {
    ca(0xffffff, LINE_STRONG)
}

// Setup ----------------------------------------------------------------------

/// Register the bundled fonts and theme gpuikit's controls (text fields) to match.
pub fn install(cx: &mut App) {
    let fonts: Vec<Cow<'static, [u8]>> = vec![
        Cow::Borrowed(include_bytes!("../../assets/fonts/InstrumentSans-Regular.ttf")),
        Cow::Borrowed(include_bytes!("../../assets/fonts/InstrumentSans-Medium.ttf")),
        Cow::Borrowed(include_bytes!("../../assets/fonts/InstrumentSans-SemiBold.ttf")),
        Cow::Borrowed(include_bytes!("../../assets/fonts/InstrumentSans-Bold.ttf")),
        Cow::Borrowed(include_bytes!("../../assets/fonts/JetBrainsMono-Regular.ttf")),
        Cow::Borrowed(include_bytes!("../../assets/fonts/JetBrainsMono-Bold.ttf")),
    ];
    if let Err(e) = cx.text_system().add_fonts(fonts) {
        tracing::warn!("bundled fonts: {e}");
    }
    let mut theme = gpuikit::theme::Theme::default();
    theme.name = "Moonlight".into();
    theme.fg_color = c(TEXT);
    theme.bg_color = c(BG);
    theme.surface_color = c(SURFACE);
    theme.border_color = line_strong();
    theme.accent_color = c(ACCENT);
    theme.fg_muted_color = Some(c(MUTED));
    theme.fg_disabled_color = Some(c(DIM));
    theme.surface_secondary_color = Some(c(SURFACE_2));
    theme.surface_tertiary_color = Some(c(SURFACE_3));
    theme.border_subtle_color = Some(line());
    theme.border_secondary_color = Some(ca(0xffffff, 0.18));
    theme.input_bg_color = Some(c(SURFACE_2));
    theme.input_border_color = Some(line_strong());
    theme.input_border_hover_color = Some(ca(0xffffff, 0.2));
    theme.input_border_focused_color = Some(c(ACCENT));
    theme.input_text_color = Some(c(TEXT));
    theme.input_placeholder_color = Some(c(DIM));
    theme.input_cursor_color = Some(c(ACCENT));
    theme.input_selection_color = Some(ca(ACCENT, 0.28));
    theme.selection_color = Some(ca(ACCENT, 0.28));
    theme.success_color = Some(c(OK));
    theme.danger_color = Some(c(DANGER));
    theme.warning_color = Some(c(WARN));
    theme.overlay_color = Some(ca(0x000000, 0.55));
    cx.set_global(gpuikit::theme::GlobalTheme(Arc::new(theme)));
}

// Surfaces -------------------------------------------------------------------

/// A panel: the same lit-edge card surface, for grouped content.
pub fn panel() -> gpui::Div {
    card()
}

/// Raycast-style card: a faint diagonal gradient, a hairline border, a lit top
/// edge (inset highlight) and a soft drop shadow so it sits just above the page.
pub fn card() -> gpui::Div {
    div()
        .bg(linear_gradient(137., linear_color_stop(c(0x18181b), 0.05), linear_color_stop(c(0x111113), 0.76)))
        .border_1()
        .border_color(ca(0xffffff, 0.08))
        .rounded(px(R_XL))
        .shadow(card_shadow())
}

pub fn card_shadow() -> Vec<BoxShadow> {
    vec![
        // Lit top edge.
        BoxShadow { color: ca(0xffffff, 0.07), offset: point(px(0.), px(1.)), blur_radius: px(0.), spread_radius: px(0.), inset: true },
        // Lift.
        BoxShadow { color: ca(0x000000, 0.35), offset: point(px(0.), px(8.)), blur_radius: px(24.), spread_radius: px(-8.), inset: false },
    ]
}

/// Card hover: a touch brighter surface and border.
pub fn card_hover(s: gpui::StyleRefinement) -> gpui::StyleRefinement {
    s.bg(linear_gradient(137., linear_color_stop(c(0x1e1e22), 0.05), linear_color_stop(c(0x141416), 0.76))).border_color(ca(0xffffff, 0.14))
}

/// Shadow for floating layers only (modal, toast, toolbar): lit top edge plus
/// a deep, soft drop.
pub fn float_shadow() -> Vec<BoxShadow> {
    vec![
        BoxShadow { color: ca(0xffffff, 0.09), offset: point(px(0.), px(1.)), blur_radius: px(0.), spread_radius: px(0.), inset: true },
        BoxShadow { color: ca(0x000000, 0.55), offset: point(px(0.), px(16.)), blur_radius: px(40.), spread_radius: px(-8.), inset: false },
        BoxShadow { color: ca(0x000000, 0.35), offset: point(px(0.), px(2.)), blur_radius: px(6.), spread_radius: px(0.), inset: false },
    ]
}

/// A floating layer: a lighter take on the card gradient so it reads above cards.
pub fn floating() -> gpui::Div {
    div()
        .bg(linear_gradient(137., linear_color_stop(c(0x222226), 0.0), linear_color_stop(c(0x18181b), 0.8)))
        .border_1()
        .border_color(ca(0xffffff, 0.1))
        .rounded(px(R_XL))
        .shadow(float_shadow())
}

/// Keyboard / controller focus: a crisp 2 px accent ring.
pub fn focus_ring() -> Vec<BoxShadow> {
    vec![BoxShadow { color: c(ACCENT), offset: point(px(0.), px(0.)), blur_radius: px(0.), spread_radius: px(2.), inset: false }]
}

// Type -----------------------------------------------------------------------

/// Small section label.
pub fn eyebrow(text: impl Into<SharedString>) -> impl IntoElement {
    div().text_size(px(T_XS)).font_weight(FontWeight::SEMIBOLD).text_color(c(DIM)).child(text.into().to_uppercase())
}

pub fn title(text: impl Into<SharedString>, size: f32) -> impl IntoElement {
    div().text_size(px(size)).font_weight(FontWeight::SEMIBOLD).text_color(c(TEXT)).child(text.into())
}

pub fn caption(text: impl Into<SharedString>) -> impl IntoElement {
    div().text_size(px(T_SM)).text_color(c(MUTED)).child(text.into())
}

// Motion ---------------------------------------------------------------------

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

/// A short fade-in. `key` must change when the content should replay.
pub fn enter(el: impl IntoElement + 'static, key: impl Into<ElementId>, delay_ms: u64) -> AnyElement {
    let el = div().child(el);
    if reduce_motion() {
        return el.into_any_element();
    }
    let fade = Animation::new(Duration::from_millis(180)).with_easing(gpui::ease_in_out);
    if delay_ms == 0 {
        return el.with_animation(key, fade, |el, t| el.opacity(t)).into_any_element();
    }
    el.with_animations(key, vec![Animation::new(Duration::from_millis(delay_ms)), fade], |el, step, t| el.opacity(if step == 0 { 0. } else { t }))
        .into_any_element()
}

// Status ---------------------------------------------------------------------

/// A status dot; `live` makes it breathe gently.
pub fn dot(id: impl Into<ElementId>, color: u32, live: bool) -> AnyElement {
    let d = div().size(px(6.)).rounded_full().bg(c(color));
    if !live || reduce_motion() {
        return d.into_any_element();
    }
    d.with_animation(id, Animation::new(Duration::from_millis(1800)).repeat().with_easing(gpui::pulsating_between(0.4, 1.0)), |el, t| el.opacity(t))
        .into_any_element()
}

/// Dot + label.
pub fn status(id: impl Into<ElementId>, label: impl Into<SharedString>, color: u32, live: bool) -> impl IntoElement {
    div().flex().items_center().gap(px(6.)).text_size(px(T_SM)).text_color(c(color)).child(dot(id, color, live)).child(label.into())
}

/// A quiet tinted pill.
pub fn badge(label: impl Into<SharedString>, color: u32) -> impl IntoElement {
    div()
        .px(px(6.))
        .py(px(1.))
        .rounded(px(R_SM))
        .text_size(px(T_XS))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(c(color))
        .bg(ca(color, 0.12))
        .child(label.into())
}

/// A key cap, e.g. `⏎`, `⌘,`, `esc`.
pub fn kbd(key: impl Into<SharedString>) -> impl IntoElement {
    div()
        .px(px(5.))
        .min_w(px(18.))
        .h(px(18.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(4.))
        .bg(ca(0xffffff, 0.06))
        .border_1()
        .border_color(line())
        .font_family(MONO)
        .text_size(px(10.5))
        .text_color(c(MUTED))
        .child(key.into())
}

// Controls -------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    /// Accent fill — one per view.
    Primary,
    /// Raised neutral.
    Secondary,
    /// Text only until hovered.
    Ghost,
    /// Destructive, quiet until hovered.
    Danger,
}

/// A button. Attach `.on_click(...)` to the result.
pub fn btn(id: impl Into<ElementId>, label: impl Into<SharedString>, tone: Tone) -> gpui::Stateful<gpui::Div> {
    let base = div()
        .id(id)
        .h(px(30.))
        .px(px(12.))
        .rounded(px(R_MD))
        .text_size(px(T_BASE))
        .font_weight(FontWeight::MEDIUM)
        .cursor_pointer()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .gap(px(8.))
        .child(label.into());
    match tone {
        Tone::Primary => base.bg(c(ACCENT)).text_color(c(ACCENT_INK)).hover(|s| s.bg(c(0xf6c47a))),
        Tone::Secondary => base.bg(c(SURFACE_2)).border_1().border_color(line_strong()).text_color(c(TEXT)).hover(|s| s.bg(c(SURFACE_3))),
        Tone::Ghost => base.text_color(c(MUTED)).hover(|s| s.bg(c(SURFACE_2)).text_color(c(TEXT))),
        Tone::Danger => base.border_1().border_color(line_strong()).text_color(c(DANGER)).hover(|s| s.bg(ca(DANGER, 0.1)).border_color(ca(DANGER, 0.4))),
    }
}

/// A switch.
pub fn switch(on: bool) -> impl IntoElement {
    div()
        .w(px(32.))
        .h(px(18.))
        .rounded_full()
        .p(px(2.))
        .flex()
        .when(on, |el| el.justify_end())
        .bg(if on { c(ACCENT) } else { c(SURFACE_3) })
        .border_1()
        .border_color(if on { ca(ACCENT, 0.0) } else { line_strong() })
        .child(div().size(px(12.)).rounded_full().bg(if on { c(ACCENT_INK) } else { c(MUTED) }))
}

/// One option of a segmented control.
pub fn segment(id: impl Into<ElementId>, label: impl Into<SharedString>, selected: bool) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .h(px(24.))
        .px(px(10.))
        .flex()
        .items_center()
        .rounded(px(R_SM))
        .text_size(px(T_SM))
        .cursor_pointer()
        .map(|el| {
            if selected {
                el.bg(c(SURFACE_3)).text_color(c(TEXT)).font_weight(FontWeight::MEDIUM).border_1().border_color(line_strong())
            } else {
                el.text_color(c(MUTED)).hover(|s| s.text_color(c(TEXT)))
            }
        })
        .child(label.into())
}

/// A row of segments in a recessed track. `wrap` lets it break onto more lines
/// (only when it has a constrained width: wrapping makes the layout reserve
/// height for the wrapped case).
pub fn segmented(children: Vec<AnyElement>, wrap: bool) -> impl IntoElement {
    div().flex().when(wrap, |el| el.flex_wrap()).gap(px(2.)).p(px(2.)).rounded(px(R_MD)).bg(c(BG)).border_1().border_color(line()).children(children)
}

/// A computer drawn with two rectangles (no emoji: they ignore the palette).
pub fn monitor_icon(size: f32, color: Hsla) -> impl IntoElement {
    let w = size;
    let h = size * 0.62;
    div()
        .flex()
        .flex_col()
        .items_center()
        .gap(px(size * 0.04))
        .child(div().w(px(w)).h(px(h)).rounded(px(size * 0.07)).border_2().border_color(color))
        .child(div().w(px(w * 0.34)).h(px((size * 0.05).max(1.5))).rounded_full().bg(color))
}

/// Raycast-style footer: available actions with their keys.
pub fn action_bar(items: Vec<(&'static str, &'static str)>, left: Option<AnyElement>) -> impl IntoElement {
    div()
        .h(px(38.))
        .flex_none()
        .px(px(16.))
        .flex()
        .items_center()
        .justify_between()
        .border_t_1()
        .border_color(line())
        .bg(c(BG))
        .child(div().flex().items_center().children(left))
        .child(div().flex().items_center().gap(px(14.)).children(items.into_iter().map(|(label, key)| {
            div().flex().items_center().gap(px(6.)).text_size(px(T_SM)).text_color(c(MUTED)).child(label).child(kbd(key))
        })))
}
