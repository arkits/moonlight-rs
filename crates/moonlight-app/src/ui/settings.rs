use gpui::prelude::FluentBuilder;
use gpui::{AnyElement, Context, FontWeight, InteractiveElement, IntoElement, ParentElement, SharedString, StatefulInteractiveElement, Styled, div, px};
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
fn row(title: impl Into<SharedString>, hint: impl Into<SharedString>, control: AnyElement) -> AnyElement {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(24.))
        .px(px(16.))
        .py(px(12.))
        .border_t_1()
        .border_color(line())
        .child(
            div()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(3.))
                .child(div().font_weight(FontWeight::MEDIUM).child(title.into()))
                .child(div().text_size(px(T_SM)).text_color(c(MUTED)).child(hint.into())),
        )
        .child(div().flex_none().child(control))
        .into_any_element()
}

/// A titled group of rows.
fn group(title: &'static str, rows: Vec<AnyElement>) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .gap(px(8.))
        .child(div().px(px(4.)).child(eyebrow(title)))
        .child(panel().overflow_hidden().flex().flex_col().children(rows.into_iter().enumerate().map(|(i, r)| {
            // The first row needs no top hairline.
            if i == 0 { div().mt(px(-1.)).child(r).into_any_element() } else { r }
        })))
        .into_any_element()
}

impl MoonlightApp {
    pub(super) fn render_settings(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let s = self.settings.clone();
        let auto_bitrate = StreamConfig::default_bitrate(s.width, s.height, s.fps);

        let seg = |items: Vec<AnyElement>| segmented(items).into_any_element();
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
        let network = group(
            "Wi-Fi",
            vec![div()
                .px(px(16.))
                .py(px(14.))
                .flex()
                .flex_col()
                .gap(px(10.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(24.))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(4.))
                                .child(div().flex().items_center().gap(px(8.)).child(div().font_weight(FontWeight::MEDIUM).child("Pause AirDrop while streaming")).child(badge("Needs admin password", WARN)))
                                .child(div().text_size(px(T_SM)).text_color(c(MUTED)).child(
                                    "AirDrop, Handoff and Universal Control make your Mac's Wi-Fi leave the network for ~100 ms about twice a second, which shows up as stutter.",
                                )),
                        )
                        .child(div().id("toggle-awdl").cursor_pointer().child(switch(awdl_on)).on_click(cx.listener(move |this, _, _, cx| {
                            if awdl_on {
                                this.update_settings(|s| s.pause_awdl = false, cx);
                            } else {
                                this.modal = Some(Modal::ConfirmAwdl);
                                cx.notify();
                            }
                        }))),
                )
                .child(
                    div()
                        .px(px(10.))
                        .py(px(8.))
                        .rounded(px(R_MD))
                        .bg(c(BG))
                        .border_1()
                        .border_color(line())
                        .text_size(px(T_SM))
                        .text_color(c(MUTED))
                        .child("Pausing them requires root (sudo): macOS asks for your administrator password each time a stream starts. They come back when the stream ends."),
                )
                .into_any_element()]
            .into_iter()
            .collect(),
        );

        div()
            .id("settings-scroll")
            .size_full()
            .overflow_y_scroll()
            .px(px(24.))
            .py(px(20.))
            .child(
                div()
                    .max_w(px(780.))
                    .flex()
                    .flex_col()
                    .gap(px(22.))
                    .child(enter(video, "settings-video", 0))
                    .child(enter(io, "settings-io", 30))
                    .children(toggles.into_iter().enumerate().map(|(i, p)| enter(p, ("settings-panel", i), 60 + i as u64 * 30)))
                    .when(cfg!(target_os = "macos"), |el| el.child(enter(network, "settings-network", 150))),
            )
    }
}
