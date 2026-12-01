use gpui::{
    Context, FontWeight, InteractiveElement, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, div, px,
};
use gpuikit::theme::{ActiveTheme, Themeable};
use moonlight_client::common::stream_config::{AudioConfig, StreamConfig, VideoFormats};

use super::widgets::chip;
use crate::app::MoonlightApp;

const RESOLUTIONS: &[(u32, u32, &str)] = &[
    (1280, 720, "720p"),
    (1920, 1080, "1080p"),
    (2560, 1440, "1440p"),
    (3840, 2160, "4K"),
];
const FRAME_RATES: &[u32] = &[30, 60, 90, 120, 144, 240];
const BITRATES: &[(Option<u32>, &str)] = &[
    (None, "Auto"),
    (Some(10_000), "10 Mbps"),
    (Some(20_000), "20 Mbps"),
    (Some(40_000), "40 Mbps"),
    (Some(80_000), "80 Mbps"),
    (Some(150_000), "150 Mbps"),
];

impl MoonlightApp {
    pub(super) fn render_settings(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let s = self.settings.clone();
        let auto_bitrate = StreamConfig::default_bitrate(s.width, s.height, s.fps);

        let section = |title: &'static str, hint: SharedString, chips: Vec<gpui::AnyElement>| {
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(div().font_weight(FontWeight::SEMIBOLD).child(title))
                .child(div().text_xs().text_color(theme.fg_muted()).child(hint))
                .child(div().flex().flex_wrap().gap_2().children(chips))
        };

        let resolution = RESOLUTIONS
            .iter()
            .map(|&(w, h, label)| {
                chip(
                    ("res", w),
                    label,
                    s.width == w && s.height == h,
                    cx,
                    cx.listener(move |this, _, _, cx| {
                        this.update_settings(|s| (s.width, s.height) = (w, h), cx)
                    }),
                )
                .into_any_element()
            })
            .collect();
        let fps = FRAME_RATES
            .iter()
            .map(|&f| {
                chip(
                    ("fps", f),
                    format!("{f} FPS"),
                    s.fps == f,
                    cx,
                    cx.listener(move |this, _, _, cx| this.update_settings(|s| s.fps = f, cx)),
                )
                .into_any_element()
            })
            .collect();
        let bitrate = BITRATES
            .iter()
            .enumerate()
            .map(|(ix, &(b, label))| {
                chip(
                    ("bitrate", ix),
                    label,
                    s.bitrate_kbps == b,
                    cx,
                    cx.listener(move |this, _, _, cx| {
                        this.update_settings(|s| s.bitrate_kbps = b, cx)
                    }),
                )
                .into_any_element()
            })
            .collect();
        let codecs = [
            (VideoFormats::H264, "H.264"),
            (VideoFormats::H265, "HEVC"),
            (VideoFormats::AV1_MAIN8, "AV1"),
        ]
        .into_iter()
        .map(|(flag, label)| {
            chip(
                ("codec", flag.bits()),
                label,
                s.video_formats.contains(flag),
                cx,
                cx.listener(move |this, _, _, cx| {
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
                }),
            )
            .into_any_element()
        })
        .collect();
        let audio = [
            (AudioConfig::Stereo, "Stereo"),
            (AudioConfig::Surround51, "5.1"),
            (AudioConfig::Surround71, "7.1"),
        ]
        .into_iter()
        .enumerate()
        .map(|(ix, (a, label))| {
            chip(
                ("audio", ix),
                label,
                s.audio == a,
                cx,
                cx.listener(move |this, _, _, cx| this.update_settings(|s| s.audio = a, cx)),
            )
            .into_any_element()
        })
        .collect();
        let toggles = [
            ("Play audio on host", s.local_audio, 1usize),
            ("Optimize game settings", s.optimize_game_settings, 2),
            ("Fullscreen", s.fullscreen, 3),
            ("V-Sync", s.vsync, 4),
            ("Mute audio", s.mute_audio, 5),
            ("Statistics overlay", s.show_stats, 6),
            ("Frame pacing", s.frame_pacing, 7),
            ("Log statistics to file", s.log_stats, 8),
            ("Pause AirDrop while streaming", s.pause_awdl, 9),
        ]
        .into_iter()
        .map(|(label, on, ix)| {
            chip(
                ("toggle", ix),
                label,
                on,
                cx,
                cx.listener(move |this, _, _, cx| {
                    this.update_settings(
                        |s| match ix {
                            1 => s.local_audio = !s.local_audio,
                            2 => s.optimize_game_settings = !s.optimize_game_settings,
                            3 => s.fullscreen = !s.fullscreen,
                            4 => s.vsync = !s.vsync,
                            5 => s.mute_audio = !s.mute_audio,
                            6 => s.show_stats = !s.show_stats,
                            7 => s.frame_pacing = !s.frame_pacing,
                            8 => s.log_stats = !s.log_stats,
                            _ => s.pause_awdl = !s.pause_awdl,
                        },
                        cx,
                    )
                }),
            )
            .into_any_element()
        })
        .collect();

        let mouse = [
            (false, "Absolute (desktop)"),
            (true, "Relative / captured (games)"),
        ]
        .into_iter()
        .enumerate()
        .map(|(ix, (rel, label))| {
            chip(
                ("mouse", ix),
                label,
                s.relative_mouse == rel,
                cx,
                cx.listener(move |this, _, _, cx| {
                    this.update_settings(|s| s.relative_mouse = rel, cx)
                }),
            )
            .into_any_element()
        })
        .collect();

        div()
            .id("settings-scroll")
            .size_full()
            .overflow_y_scroll()
            .px_6()
            .pb_8()
            .child(
                div()
                    .max_w(px(720.))
                    .flex()
                    .flex_col()
                    .gap_6()
                    .child(section(
                        "Resolution",
                        "Requested from the host at launch.".into(),
                        resolution,
                    ))
                    .child(section(
                        "Frame rate",
                        "Higher rates need a host display that supports them.".into(),
                        fps,
                    ))
                    .child(section(
                        "Video bitrate",
                        format!(
                            "Auto picks {:.1} Mbps for the current resolution and frame rate.",
                            auto_bitrate as f32 / 1000.
                        )
                        .into(),
                        bitrate,
                    ))
                    .child(section(
                        "Video codecs",
                        "Codecs this client may receive. The host picks the best supported one."
                            .into(),
                        codecs,
                    ))
                    .child(section(
                        "Audio",
                        "Channel layout requested from the host.".into(),
                        audio,
                    ))
                    .child(section(
                        "Mouse",
                        "Relative mode captures the pointer (click the stream to capture, Ctrl+Alt+Shift+Z to release).".into(),
                        mouse,
                    ))
                    .child(section("Options", "".into(), toggles)),
            )
    }
}
