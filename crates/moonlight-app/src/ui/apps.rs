use gpui::prelude::FluentBuilder;
use gpui::{Context, FontWeight, InteractiveElement, IntoElement, ObjectFit, ParentElement, StatefulInteractiveElement, Styled, StyledImage, div, img, px};

use super::style::*;
use crate::app::MoonlightApp;

/// GameStream box art is 628×888 (portrait).
const ART_W: f32 = 140.;
const ART_H: f32 = ART_W * 888. / 628.;
const GAP: f32 = 16.;
const PAD: f32 = 24.;

pub fn app_columns(width: f32) -> usize {
    (((width - PAD * 2. + GAP) / (ART_W + GAP)).floor() as usize).max(1)
}

impl MoonlightApp {
    pub(super) fn render_apps(&mut self, uuid: &str, width: f32, cx: &mut Context<Self>) -> impl IntoElement {
        self.grid_cols = app_columns(width);
        let focused = self.nav_active.then_some(self.nav);
        let Some(host) = self.host(uuid) else {
            return div().p(px(PAD)).child("Computer not found").into_any_element();
        };

        if host.apps.is_empty() {
            let loading = host.apps_loading;
            return div()
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(8.))
                .child(status("apps-loading", if loading { "Loading library" } else { "No apps on this computer" }, MUTED, loading))
                .into_any_element();
        }

        let running = host.running_app();
        let hero_app = host.apps.iter().find(|a| Some(a.id) == running).or(host.apps.first()).cloned().unwrap();
        let hero_art = host.box_art.get(&hero_app.id).cloned();
        let is_running = running == Some(hero_app.id);
        let host_name = host.saved.name.clone();
        let (play_uuid, quit_uuid) = (uuid.to_owned(), uuid.to_owned());
        let play_app = hero_app.clone();

        let hero = panel()
            .p(px(16.))
            .flex()
            .gap(px(20.))
            .child(
                div()
                    .w(px(ART_W))
                    .h(px(ART_H))
                    .flex_none()
                    .rounded(px(R_MD))
                    .overflow_hidden()
                    .bg(c(SURFACE_2))
                    .border_1()
                    .border_color(line())
                    .map(|el| match hero_art {
                        Some(art) => el.child(img(art).size_full().object_fit(ObjectFit::Cover)),
                        None => el.flex().items_center().justify_center().p(px(10.)).text_color(c(MUTED)).child(hero_app.title.clone()),
                    }),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .justify_end()
                    .gap(px(8.))
                    .py(px(4.))
                    .child(if is_running { status("hero-running", "Running", OK, true).into_any_element() } else { eyebrow(host_name.clone()).into_any_element() })
                    .child(div().text_size(px(T_XL)).font_weight(FontWeight::SEMIBOLD).child(hero_app.title.clone()))
                    .child(caption(if is_running { format!("Running on {host_name}") } else { format!("On {host_name}") }))
                    .child(
                        div()
                            .pt(px(8.))
                            .flex()
                            .gap(px(8.))
                            .child(btn("hero-play", if is_running { "Resume" } else { "Play" }, Tone::Primary).on_click(cx.listener(move |this, _, window, cx| {
                                this.launch(&play_uuid, play_app.clone(), window, cx)
                            })))
                            .when(running.is_some(), |el| el.child(btn("quit-running", "Quit app", Tone::Danger).on_click(cx.listener(move |this, _, _, cx| this.quit_app(&quit_uuid, cx))))),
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
                let card = div()
                    .id(("app", ix))
                    .w(px(ART_W))
                    .flex()
                    .flex_col()
                    .gap(px(8.))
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
                            .rounded(px(R_MD))
                            .overflow_hidden()
                            .bg(c(SURFACE_2))
                            .border_1()
                            .border_color(line())
                            .when(focused == Some(ix), |el| el.shadow(focus_ring()))
                            .hover(|s| s.border_color(ca(0xffffff, 0.3)))
                            .map(|el| match art {
                                Some(image) => el.child(img(image).size_full().object_fit(ObjectFit::Cover)),
                                None => el.flex().items_center().justify_center().p(px(10.)).child(div().text_color(c(MUTED)).font_weight(FontWeight::MEDIUM).child(app.title.clone())),
                            })
                            .when(is_running, |el| el.child(div().absolute().top(px(8.)).left(px(8.)).child(badge("Running", OK)))),
                    )
                    .child(div().text_size(px(T_SM)).text_color(if is_running { c(TEXT) } else { c(MUTED) }).truncate().child(app.title.clone()));
                enter(card, ("app-enter", ix), 30 + (ix as u64).min(20) * 20)
            })
            .collect();

        div()
            .id("apps-scroll")
            .size_full()
            .overflow_y_scroll()
            .px(px(PAD))
            .py(px(20.))
            .flex()
            .flex_col()
            .gap(px(24.))
            .child(enter(hero, "apps-hero", 0))
            .child(div().flex().flex_col().gap(px(10.)).child(eyebrow("Library")).child(div().flex().flex_wrap().gap(px(GAP)).children(cards)))
            .into_any_element()
    }
}
