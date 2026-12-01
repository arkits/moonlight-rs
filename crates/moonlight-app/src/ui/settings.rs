use gpui::prelude::FluentBuilder;
use gpui::{AnyElement, Context, FontWeight, InteractiveElement, IntoElement, ParentElement, SharedString, StatefulInteractiveElement, Styled, div, px};
use moonlight_client::common::stream_config::{AudioConfig, StreamConfig, VideoFormats};
use moonlight_client::store::Settings;

use super::style::*;
use crate::app::MoonlightApp;

const RESOLUTIONS: &[(u32, u32, &str)] = &[(1280, 720, "720p"), (1920, 1080, "1080p"), (2560, 1440, "1440p"), (3840, 2160, "4K")];
const FRAME_RATES: &[u32] = &[30, 60, 90, 120, 144, 240];
const BITRATES: &[(Option<u32>, &str)] = &[
    (None, "Auto"),
    (Some(10_000), "10"),
    (Some(20_000), "20"),
    (Some(40_000), "40"),
    (Some(80_000), "80"),
    (Some(150_000), "150"),
];

type Toggle = (&'static str, &'static str, fn(&Settings) -> bool, fn(&mut Settings));

const TOGGLES: &[(&str, &[Toggle])] = &[
    (
        "Streaming",
        &[
            ("Full screen", "Enter full screen when a stream starts.", |s| s.fullscreen, |s| s.fullscreen = !s.fullscreen),
            ("V-Sync", "Off: frames go to the display without waiting for vertical sync (lowest latency in full screen, may tear).", |s| s.vsync, |s| s.vsync = !s.vsync),
            ("HDR (10-bit)", "Stream HDR games and desktops in 10-bit HEVC/AV1. Shown with extended dynamic range on XDR/HDR displays, tone-mapped elsewhere.", |s| s.hdr, |s| s.hdr = !s.hdr),
            ("Frame pacing", "Hold one extra frame so jittery networks don't drop frames. Adds at most one refresh of latency.", |s| s.frame_pacing, |s| s.frame_pacing = !s.frame_pacing),
            ("Pause AirDrop while streaming", "macOS: stops AWDL from taking the Wi-Fi radio off-channel (~100 ms stalls). Asks for your password.", |s| s.pause_awdl, |s| s.pause_awdl = !s.pause_awdl),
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

impl MoonlightApp {
    pub(super) fn render_settings(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let s = self.settings.clone();
        let auto_bitrate = StreamConfig::default_bitrate(s.width, s.height, s.fps);

        let row = |title: &'static str, hint: SharedString, control: AnyElement| -> AnyElement {
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_6()
                .py_3()
                .border_b_1()
                .border_color(ca(0xffffff, 0.05))
                .child(div().flex().flex_col().gap_1().min_w_0().child(div().font_weight(FontWeight::MEDIUM).child(title)).child(div().text_xs().text_color(c(MUTED)).child(hint)))
                .child(div().flex_none().child(control))
                .into_any_element()
        };
        let panel = |title: &'static str, rows: Vec<AnyElement>| glass().p_5().flex().flex_col().child(eyebrow(title)).children(rows).into_any_element();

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
            .map(|(ix, &(b, label))| {
                segment(("bitrate", ix), label, s.bitrate_kbps == b).on_click(cx.listener(move |this, _, _, cx| this.update_settings(|s| s.bitrate_kbps = b, cx))).into_any_element()
            })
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

        let video = panel(
            "Video",
            vec![
                row("Resolution", "Requested from the host at launch.".into(), segmented(resolution).into_any_element()),
                row("Frame rate", "Higher rates need a host display that supports them.".into(), segmented(fps).into_any_element()),
                row(
                    "Bitrate (Mbps)",
                    format!("Auto picks {:.0} Mbps for this resolution and frame rate.", auto_bitrate as f32 / 1000.).into(),
                    segmented(bitrate).into_any_element(),
                ),
                row("Codecs", "The host picks the best one both sides support.".into(), segmented(codecs).into_any_element()),
            ],
        );
        let io = panel(
            "Audio & input",
            vec![
                row("Channels", "Speaker layout requested from the host.".into(), segmented(audio).into_any_element()),
                row("Mouse", "Captured mode locks the pointer for games (Ctrl+Alt+Shift+Z releases it).".into(), segmented(mouse).into_any_element()),
            ],
        );
        let toggle_panels: Vec<AnyElement> = TOGGLES
            .iter()
            .enumerate()
            .map(|(p, (title, toggles))| {
                let rows = toggles
                    .iter()
                    .enumerate()
                    .map(|(i, &(label, hint, get, flip))| {
                        let on = get(&s);
                        row(
                            label,
                            hint.into(),
                            div()
                                .id(("toggle", p * 16 + i))
                                .cursor_pointer()
                                .child(switch(on))
                                .on_click(cx.listener(move |this, _, _, cx| this.update_settings(flip, cx)))
                                .into_any_element(),
                        )
                    })
                    .collect();
                panel(title, rows)
            })
            .collect();

        div()
            .id("settings-scroll")
            .size_full()
            .overflow_y_scroll()
            .px_8()
            .pt_6()
            .pb_10()
            .child(
                div()
                    .max_w(px(860.))
                    .flex()
                    .flex_col()
                    .gap_5()
                    .child(enter(div().text_size(px(28.)).font_weight(FontWeight::BOLD).text_color(c(0xffffff)).child("Settings"), "settings-title", 0))
                    .child(enter(video, "settings-video", 40))
                    .child(enter(io, "settings-io", 90))
                    .children(toggle_panels.into_iter().enumerate().map(|(i, p)| enter(p, ("settings-panel", i), 140 + i as u64 * 50)))
                    .when(cfg!(not(target_os = "macos")), |el| el),
            )
    }
}
