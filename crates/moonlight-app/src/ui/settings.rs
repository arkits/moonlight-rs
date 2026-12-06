use gpui::prelude::FluentBuilder;
use gpui::{AnyElement, Context, FontWeight, InteractiveElement, IntoElement, ObjectFit, ParentElement, SharedString, StatefulInteractiveElement, Styled, StyledImage, div, img, px};
use moonlight_client::common::stream_config::{AudioConfig, StreamConfig, VideoFormats};
use moonlight_client::store::Settings;

use super::style::*;
use crate::app::{Modal, MoonlightApp};

const RESOLUTIONS: &[(u32, u32, &str)] = &[(1280, 720, "720p"), (1920, 1080, "1080p"), (2560, 1440, "1440p"), (3840, 2160, "4K")];
const FRAME_RATES: &[u32] = &[30, 60, 90, 120, 144, 240];
const BITRATES: &[(Option<u32>, &str)] = &[(None, "Auto"), (Some(10_000), "10"), (Some(20_000), "20"), (Some(40_000), "40"), (Some(80_000), "80"), (Some(150_000), "150")];

type Toggle = (&'static str, &'static str, fn(&Settings) -> bool, fn(&mut Settings));

const TOGGLES: &[(&str, &[Toggle])] = &[
    (
        "Streaming",
        &[
            ("HDR", "10-bit HEVC/AV1. Extended dynamic range on XDR and HDR displays, tone-mapped elsewhere.", |s| s.hdr, |s| s.hdr = !s.hdr),
            ("Full screen", "Enter full screen when a stream starts.", |s| s.fullscreen, |s| s.fullscreen = !s.fullscreen),
            ("V-Sync", "Off sends frames to the display immediately: lowest latency in full screen, may tear.", |s| s.vsync, |s| s.vsync = !s.vsync),
            ("Frame pacing", "Hold one extra frame so network jitter doesn't drop frames. At most one refresh of latency.", |s| s.frame_pacing, |s| s.frame_pacing = !s.frame_pacing),
            ("Optimize game settings", "Let the host adjust supported games to the stream resolution.", |s| s.optimize_game_settings, |s| s.optimize_game_settings = !s.optimize_game_settings),
        ],
    ),
    (
        "Audio",
        &[
            ("Play audio on host", "Keep sound coming out of the host's speakers too.", |s| s.local_audio, |s| s.local_audio = !s.local_audio),
            ("Mute audio", "Don't play the stream's audio on this computer.", |s| s.mute_audio, |s| s.mute_audio = !s.mute_audio),
        ],
    ),
    (
        "Diagnostics",
        &[
            ("Statistics overlay", "Frame rate, latency and network graphs on top of the stream.", |s| s.show_stats, |s| s.show_stats = !s.show_stats),
            ("Log statistics to file", "One CSV row per second, for troubleshooting.", |s| s.log_stats, |s| s.log_stats = !s.log_stats),
        ],
    ),
];

/// A settings row: label + description on the left, control on the right.
/// Column width below which a row puts its control under the label.
const STACK_BELOW: f32 = 560.;
/// Window width from which settings use two columns.
const TWO_COLUMNS_FROM: f32 = 1180.;

thread_local! {
    /// Rows stack (control below the label) at this render's column width.
    static STACKED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn row(title: impl Into<SharedString>, hint: impl Into<SharedString>, control: AnyElement) -> AnyElement {
    row_el(div().font_weight(FontWeight::MEDIUM).child(title.into()).into_any_element(), hint, control)
}

/// [`row`] with a custom title element (e.g. a label plus a badge).
fn row_el(title: AnyElement, hint: impl Into<SharedString>, control: AnyElement) -> AnyElement {
    let stacked = STACKED.with(|s| s.get());
    div()
        .flex()
        .when(stacked, |el| el.flex_col().items_start())
        .when(!stacked, |el| el.items_center().justify_between())
        .gap(px(if stacked { 10. } else { 24. }))
        .px(px(16.))
        .py(px(12.))
        .border_t_1()
        .border_color(line())
        .child(
            div()
                // flex_1: the label takes exactly the space the control leaves, so its
                // measured and final widths agree (otherwise it's measured wrapped and
                // the panel keeps the extra height).
                .when(!stacked, |el| el.flex_1())
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(3.))
                .child(title)
                .child(div().text_size(px(T_SM)).text_color(c(MUTED)).child(hint.into())),
        )
        .child(div().when(!stacked, |el| el.flex_none()).max_w_full().child(control))
        .into_any_element()
}

/// A titled group of rows.
fn group(title: &'static str, rows: Vec<AnyElement>) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .gap(px(8.))
        .child(div().px(px(4.)).child(eyebrow(title)))
        .child(panel().overflow_hidden().flex().flex_col().on_children_prepainted(move |b, _, _| if title == "Wi-Fi" { tracing::info!(?b, "DBG wifi panel rows") }).children(rows.into_iter().enumerate().map(|(i, r)| {
            // The first row needs no top hairline.
            if i == 0 { div().mt(px(-1.)).child(r).into_any_element() } else { r }
        })))
        .into_any_element()
}

impl MoonlightApp {
    pub(super) fn render_settings(&mut self, width: f32, cx: &mut Context<Self>) -> impl IntoElement {
        // Layout: two columns on wide windows, one centred column otherwise; rows
        // stack their controls under the label when the column gets narrow.
        const PAD: f32 = 24.;
        const COL_GAP: f32 = 20.;
        let two_columns = width >= TWO_COLUMNS_FROM;
        let content = (width - PAD * 2.).max(0.);
        let column = if two_columns { ((content.min(1400.) - COL_GAP) / 2.).max(0.) } else { content.min(820.) };
        STACKED.with(|s| s.set(column < STACK_BELOW));
        // Debug / screenshots: MOONLIGHT_SCROLL=bottom opens settings scrolled to the end.
        if std::env::var("MOONLIGHT_SCROLL").as_deref() == Ok("bottom") {
            self.settings_scroll.scroll_to_bottom();
            tracing::info!(max = ?self.settings_scroll.max_offset(), viewport = ?self.settings_scroll.bounds(), content = ?self.settings_scroll.bounds_for_item(0), "settings scroll");
        }
        let s = self.settings.clone();
        let auto_bitrate = StreamConfig::default_bitrate(s.width, s.height, s.fps);

        let stacked = column < STACK_BELOW;
        let seg = |items: Vec<AnyElement>| segmented(items, stacked).into_any_element();
        let resolution = RESOLUTIONS
            .iter()
            .map(|&(w, h, label)| {
                segment(("res", w), label, s.width == w && s.height == h)
                    .on_click(cx.listener(move |this, _, _, cx| this.update_settings(|s| (s.width, s.height) = (w, h), cx)))
                    .into_any_element()
            })
            .collect();
        let fps = FRAME_RATES
            .iter()
            .map(|&f| segment(("fps", f), f.to_string(), s.fps == f).on_click(cx.listener(move |this, _, _, cx| this.update_settings(|s| s.fps = f, cx))).into_any_element())
            .collect();
        let bitrate = BITRATES
            .iter()
            .enumerate()
            .map(|(ix, &(b, label))| segment(("bitrate", ix), label, s.bitrate_kbps == b).on_click(cx.listener(move |this, _, _, cx| this.update_settings(|s| s.bitrate_kbps = b, cx))).into_any_element())
            .collect();
        let codecs = [(VideoFormats::H264, "H.264"), (VideoFormats::H265, "HEVC"), (VideoFormats::AV1_MAIN8, "AV1")]
            .into_iter()
            .map(|(flag, label)| {
                segment(("codec", flag.bits()), label, s.video_formats.contains(flag))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.update_settings(
                            |s| {
                                s.video_formats.toggle(flag);
                                // H.264 is the universal fallback; never allow an empty set.
                                if s.video_formats.is_empty() {
                                    s.video_formats = VideoFormats::H264;
                                }
                            },
                            cx,
                        )
                    }))
                    .into_any_element()
            })
            .collect();
        let audio = [(AudioConfig::Stereo, "Stereo"), (AudioConfig::Surround51, "5.1"), (AudioConfig::Surround71, "7.1")]
            .into_iter()
            .enumerate()
            .map(|(ix, (a, label))| segment(("audio", ix), label, s.audio == a).on_click(cx.listener(move |this, _, _, cx| this.update_settings(|s| s.audio = a, cx))).into_any_element())
            .collect();
        let mouse = [(false, "Absolute"), (true, "Captured")]
            .into_iter()
            .enumerate()
            .map(|(ix, (rel, label))| segment(("mouse", ix), label, s.relative_mouse == rel).on_click(cx.listener(move |this, _, _, cx| this.update_settings(|s| s.relative_mouse = rel, cx))).into_any_element())
            .collect();

        let video = group(
            "Video",
            vec![
                row("Resolution", "Requested from the host at launch.", seg(resolution)),
                row("Frame rate", "Higher rates need a host display that supports them.", seg(fps)),
                row("Bitrate (Mbps)", format!("Auto starts at {:.0} Mbps and adapts to each computer's network.", auto_bitrate as f32 / 1000.), seg(bitrate)),
                row("Codecs", "The host picks the best one both sides support.", seg(codecs)),
            ],
        );
        let io = group(
            "Audio & input",
            vec![
                row("Channels", "Speaker layout requested from the host.", seg(audio)),
                row("Mouse", "Captured locks the pointer for games. Ctrl+Alt+Shift+Z releases it.", seg(mouse)),
            ],
        );
        let toggles: Vec<AnyElement> = TOGGLES
            .iter()
            .enumerate()
            .map(|(p, (title, items))| {
                let rows = items
                    .iter()
                    .enumerate()
                    .map(|(i, &(label, hint, get, flip))| {
                        row(label, hint, div().id(("toggle", p * 16 + i)).cursor_pointer().child(switch(get(&s))).on_click(cx.listener(move |this, _, _, cx| this.update_settings(flip, cx))).into_any_element())
                    })
                    .collect();
                group(title, rows)
            })
            .collect();

        // AirDrop pause: needs an administrator password, so it gets its own,
        // explicit section and a confirmation before it's turned on.
        let awdl_on = s.pause_awdl;
        let toggle_awdl = div()
            .id("toggle-awdl")
            .cursor_pointer()
            .child(switch(awdl_on))
            .on_click(cx.listener(move |this, _, _, cx| {
                if awdl_on {
                    this.update_settings(|s| s.pause_awdl = false, cx);
                } else {
                    this.modal = Some(Modal::ConfirmAwdl);
                    cx.notify();
                }
            }))
            .into_any_element();
        let network = group(
            "Wi-Fi",
            vec![
                row_el(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(8.))
                        .child(div().font_weight(FontWeight::MEDIUM).child("Pause AirDrop while streaming"))
                        .child(badge("Needs admin password", WARN))
                        .into_any_element(),
                    "AirDrop, Handoff and Universal Control make your Mac's Wi-Fi leave the network for ~100 ms about twice a second, which shows up as stutter.",
                    toggle_awdl,
                ),
                // A full-width note under the row. w_full gives the text a definite
                // width to measure against, so the panel's height matches what's drawn.
                div()
                    .px(px(16.))
                    .pb(px(14.))
                    .child(
                        div()
                            .w_full()
                            .px(px(10.))
                            .py(px(8.))
                            .rounded(px(R_MD))
                            .bg(ca(0x000000, 0.25))
                            .border_1()
                            .border_color(line())
                            .text_size(px(T_SM))
                            .text_color(c(MUTED))
                            .child("Pausing them requires root (sudo): macOS asks for your administrator password each time a stream starts. They come back when the stream ends."),
                    )
                    .into_any_element(),
            ],
        );

        // App icon picker. Windows has no API for it here, so it's hidden there.
        let icons = crate::icon::ICONS.iter().zip(crate::icon::THUMBNAILS.iter()).enumerate().map(|(ix, (&(id, name, _), thumb))| {
            let selected = s.app_icon == id;
            div()
                .id(("app-icon", ix))
                .w(px(crate::icon::THUMB + 16.))
                .flex()
                .flex_col()
                .items_center()
                .gap(px(4.))
                .p(px(6.))
                .rounded(px(R_LG))
                .cursor_pointer()
                .border_1()
                .border_color(if selected { c(ACCENT) } else { gpui::transparent_black() })
                .when(selected, |el| el.bg(ca(ACCENT, 0.08)))
                .hover(|el| el.bg(ca(0xffffff, 0.04)))
                .child(img(thumb.clone()).size(px(crate::icon::THUMB)).object_fit(ObjectFit::Contain))
                .child(div().text_size(px(T_XS)).text_color(c(if selected { TEXT } else { MUTED })).text_center().child(name))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.update_settings(|s| s.app_icon = id.into(), cx);
                    crate::icon::apply(id);
                }))
                .into_any_element()
        });
        let appearance = group(
            "Appearance",
            vec![
                div()
                    .px(px(16.))
                    .py(px(12.))
                    .flex()
                    .flex_col()
                    .gap(px(10.))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(3.))
                            .child(div().font_weight(FontWeight::MEDIUM).child("App icon"))
                            .child(div().text_size(px(T_SM)).text_color(c(MUTED)).child(if cfg!(target_os = "macos") {
                                "Shown in the Dock and the app switcher."
                            } else {
                                "Shown on the window. Takes effect the next time Moonlight starts."
                            })),
                    )
                    .child(div().flex().flex_wrap().gap(px(4.)).children(icons))
                    .into_any_element(),
            ],
        );

        let column_div = || div().flex_1().min_w_0().flex().flex_col().gap(px(22.));
        let left = column_div().child(enter(video, "settings-video", 0)).child(enter(io, "settings-io", 30))
            .when(!cfg!(target_os = "windows"), |el| el.child(enter(appearance, "settings-appearance", 45)));
        let right = column_div().on_children_prepainted(|b, _, _| tracing::info!(?b, "DBG right column children"))
            .children(toggles.into_iter().enumerate().map(|(i, p)| enter(p, ("settings-panel", i), 60 + i as u64 * 30)))
            .when(cfg!(target_os = "macos"), |el| el.child(enter(network, "settings-network", 150)));

        div()
            .id("settings-scroll")
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.settings_scroll)
            .px(px(PAD))
            .py(px(20.))
            // Column + items_center (not a centred row): in a row the content is
            // stretched to the viewport height, so it never overflows and can't scroll.
            // flex_none: don't let the content shrink to the viewport either.
            .flex()
            .flex_col()
            .items_center()
            .child(if two_columns {
                div().flex_none().w_full().max_w(px(1400.)).flex().items_start().gap(px(COL_GAP)).child(left).child(right)
            } else {
                div().flex_none().w_full().max_w(px(820.)).flex().flex_col().gap(px(22.)).on_children_prepainted(|b, _, _| tracing::info!(?b, "DBG columns")).child(left).child(right)
            })
    }
}
