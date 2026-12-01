use gpui::prelude::FluentBuilder;
use gpui::{
    Context, FontWeight, InteractiveElement, IntoElement, ObjectFit, ParentElement, StatefulInteractiveElement, Styled, StyledImage, div, img,
    linear_color_stop, linear_gradient, px,
};

use super::style::*;
use crate::app::MoonlightApp;

/// GameStream box art is 628×888 (portrait).
const ART_W: f32 = 156.;
const ART_H: f32 = ART_W * 888. / 628.;
const GAP: f32 = 20.;
const PAD: f32 = 32.;

pub fn app_columns(width: f32) -> usize {
    (((width - PAD * 2. + GAP) / (ART_W + GAP)).floor() as usize).max(1)
}

impl MoonlightApp {
    pub(super) fn render_apps(&mut self, uuid: &str, width: f32, cx: &mut Context<Self>) -> impl IntoElement {
        self.grid_cols = app_columns(width);
        let focused = self.nav_active.then_some(self.nav);
        let Some(host) = self.host(uuid) else {
            return div().p_8().child("Host not found").into_any_element();
        };

        if host.apps.is_empty() {
            let loading = host.apps_loading;
            return div()
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_3()
                .child(pulse_dot("apps-loading", ACCENT, loading))
                .child(div().text_lg().child(if loading { "Loading library…" } else { "No apps found on this computer." }))
                .into_any_element();
        }

        let running = host.running_app();
        // Hero: the running app, else the first one.
        let hero_app = host.apps.iter().find(|a| Some(a.id) == running).or(host.apps.first()).cloned().unwrap();
        let hero_art = host.box_art.get(&hero_app.id).cloned();
        let is_running = running == Some(hero_app.id);
        let host_name = host.saved.name.clone();
        let (play_uuid, quit_uuid) = (uuid.to_owned(), uuid.to_owned());
        let play_app = hero_app.clone();

        let hero = div()
            .id("app-hero")
            .relative()
            .h(px(300.))
            .rounded_2xl()
            .overflow_hidden()
            .border_1()
            .border_color(ca(0xffffff, 0.08))
            .shadow(glow(if is_running { GO_TOP } else { ACCENT }, 0.16, 60.))
            // Ambient backdrop: the art, large and dim, under a gradient.
            .when_some(hero_art.clone(), |el, art| el.child(div().absolute().inset_0().opacity(0.4).child(img(art).size_full().object_fit(ObjectFit::Cover))))
            .child(div().absolute().inset_0().bg(linear_gradient(90., linear_color_stop(ca(BG_BOTTOM, 0.96), 0.), linear_color_stop(ca(BG_BOTTOM, 0.35), 1.))))
            .child(div().absolute().inset_0().bg(linear_gradient(180., linear_color_stop(ca(0x000000, 0.), 0.5), linear_color_stop(ca(BG_BOTTOM, 0.9), 1.))))
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .p_8()
                    .flex()
                    .items_center()
                    .gap_8()
                    .child(
                        div()
                            .w(px(ART_W * 1.15))
                            .h(px(ART_H * 1.15))
                            .flex_none()
                            .rounded_xl()
                            .overflow_hidden()
                            .border_1()
                            .border_color(ca(0xffffff, 0.16))
                            .bg(ca(0xffffff, 0.05))
                            .shadow(glow(if is_running { GO_TOP } else { ACCENT }, 0.4, 40.))
                            .map(|el| match hero_art {
                                Some(art) => el.child(img(art).size_full().object_fit(ObjectFit::Cover)),
                                None => el.flex().items_center().justify_center().p_3().text_center().child(hero_app.title.clone()),
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_3()
                            .min_w_0()
                            .child(div().flex().child(if is_running { badge("RUNNING", GO_BOTTOM).into_any_element() } else { eyebrow(host_name.clone()).into_any_element() }))
                            .child(div().text_size(px(36.)).font_weight(FontWeight::BOLD).text_color(c(0xffffff)).child(hero_app.title.clone()))
                            .child(div().text_sm().text_color(c(MUTED)).child(if is_running { format!("Running on {host_name}") } else { format!("On {host_name}") }))
                            .child(
                                div()
                                    .pt_2()
                                    .flex()
                                    .gap_2()
                                    .child(btn("hero-play", if is_running { "▶  Resume" } else { "▶  Play" }, Tone::Go).on_click(cx.listener(move |this, _, window, cx| {
                                        this.launch(&play_uuid, play_app.clone(), window, cx)
                                    })))
                                    .when(running.is_some(), |el| {
                                        el.child(btn("quit-running", "Quit", Tone::Danger).on_click(cx.listener(move |this, _, _, cx| this.quit_app(&quit_uuid, cx))))
                                    }),
                            ),
                    ),
            );

        let cards: Vec<_> = host
            .apps
            .iter()
            .enumerate()
            .map(|(ix, app)| {
                let art = host.box_art.get(&app.id).cloned();
                let is_running = running == Some(app.id);
                let launch_uuid = uuid.to_owned();
                let launch_app = app.clone();
                let accent = if is_running { GO_TOP } else { ACCENT };
                let card = div()
                    .id(("app", ix))
                    .w(px(ART_W))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.nav = ix;
                        this.launch(&launch_uuid, launch_app.clone(), window, cx)
                    }))
                    .child(
                        div()
                            .id(("art", ix))
                            .relative()
                            .w(px(ART_W))
                            .h(px(ART_H))
                            .rounded_lg()
                            .overflow_hidden()
                            .bg(ca(0xffffff, 0.05))
                            .border_1()
                            .border_color(if is_running { ca(GO_TOP, 0.8) } else { ca(0xffffff, 0.08) })
                            .shadow(if focused == Some(ix) { focus_ring() } else if is_running { glow(GO_TOP, 0.35, 22.) } else { depth() })
                            .hover(move |s| s.border_color(ca(accent, 0.9)).shadow(glow(accent, 0.5, 30.)))
                            .map(|el| match art {
                                Some(image) => el.child(img(image).size_full().object_fit(ObjectFit::Cover)),
                                None => el
                                    .bg(linear_gradient(160., linear_color_stop(ca(ACCENT, 0.25), 0.), linear_color_stop(ca(0x000000, 0.4), 1.)))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .p_3()
                                    .child(div().text_center().font_weight(FontWeight::SEMIBOLD).child(app.title.clone())),
                            })
                            // Glossy sheen across the top of the art.
                            .child(div().absolute().top_0().left_0().right_0().h(px(ART_H * 0.45)).bg(linear_gradient(180., linear_color_stop(ca(0xffffff, 0.10), 0.), linear_color_stop(ca(0xffffff, 0.), 1.))))
                            .when(is_running, |el| el.child(div().absolute().bottom_2().left_2().child(badge("RUNNING", GO_BOTTOM)))),
                    )
                    .child(div().text_sm().font_weight(FontWeight::MEDIUM).text_color(if is_running { c(0xffffff) } else { c(TEXT) }).truncate().child(app.title.clone()));
                enter(card, ("app-enter", ix), 80 + (ix as u64).min(24) * 30)
            })
            .collect();

        div()
            .id("apps-scroll")
            .size_full()
            .overflow_y_scroll()
            .px(px(PAD))
            .pt_6()
            .pb_10()
            .flex()
            .flex_col()
            .gap_8()
            .child(enter(hero, "apps-hero", 0))
            .child(div().flex().flex_col().gap_3().child(eyebrow(format!("Library · {}", host.apps.len()))).child(div().flex().flex_wrap().gap(px(GAP)).children(cards)))
            .into_any_element()
    }
}
