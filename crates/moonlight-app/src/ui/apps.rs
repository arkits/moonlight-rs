use gpui::prelude::FluentBuilder;
use gpui::{Context, linear_color_stop, linear_gradient, FontWeight, InteractiveElement, IntoElement, ObjectFit, ParentElement, StatefulInteractiveElement, Styled, StyledImage, div, img, px};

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
            let name = host.saved.name.clone();
            let error = host.apps_error.clone();
            let retry_uuid = uuid.to_owned();
            let (heading, body) = match (&error, loading) {
                (_, true) => (format!("Loading {name}'s library…"), "Asking the computer which apps it can stream.".to_string()),
                (Some(_), false) => (format!("Couldn't reach {name}"), "Make sure it's awake and on this network, then try again.".to_string()),
                (None, false) => ("No apps yet".to_string(), format!("Add games or apps in Sunshine or Moonlight Host on {name}, then refresh.")),
            };
            return div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .p(px(PAD))
                .child(enter(
                    card()
                        .w(px(420.))
                        .max_w_full()
                        .p(px(28.))
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px(10.))
                        .child(div().pb(px(6.)).child(monitor_icon(36., if error.is_some() { c(DIM) } else { c(MUTED) })))
                        .child(div().text_size(px(T_LG)).font_weight(FontWeight::MEDIUM).text_center().child(heading))
                        .child(div().text_size(px(T_BASE)).text_color(c(MUTED)).text_center().line_height(px(20.)).child(body))
                        .when_some(error, |el, e| {
                            el.child(
                                div()
                                    .mt(px(4.))
                                    .w_full()
                                    .px(px(10.))
                                    .py(px(8.))
                                    .rounded(px(R_MD))
                                    .bg(ca(0x000000, 0.25))
                                    .border_1()
                                    .border_color(line())
                                    .font_family(MONO)
                                    .text_size(px(T_XS))
                                    .text_color(c(DIM))
                                    .child(e),
                            )
                        })
                        .when(loading, |el| el.child(div().pt(px(4.)).child(status("apps-loading", "Loading", MUTED, true))))
                        .when(!loading, |el| {
                            el.child(div().pt(px(8.)).child(btn("apps-retry", "Try again", Tone::Secondary).on_click(cx.listener(move |this, _, _, cx| {
                                this.load_apps(&retry_uuid, cx);
                                cx.notify();
                            }))))
                        }),
                    "apps-empty",
                    0,
                ))
                .into_any_element();
        }

        let running = host.running_app();
        let hero_app = host.apps.iter().find(|a| Some(a.id) == running).or(host.apps.first()).cloned().unwrap();
        let hero_art = host.box_art.get(&hero_app.id).cloned();
        let is_running = running == Some(hero_app.id);
        let host_name = host.saved.name.clone();
        let (play_uuid, quit_uuid) = (uuid.to_owned(), uuid.to_owned());
        let play_app = hero_app.clone();

        let hero = card()
            .p(px(20.))
            .flex()
            .gap(px(20.))
            .child(
                div()
                    .w(px(ART_W))
                    .h(px(ART_H))
                    .flex_none()
                    .rounded(px(R_LG))
                    .overflow_hidden()
                    .bg(c(SURFACE_2))
                    .border_1()
                    .border_color(ca(0xffffff, 0.1))
                    .shadow(card_shadow())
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
                            .rounded(px(R_LG))
                            .overflow_hidden()
                            .bg(linear_gradient(137., linear_color_stop(c(0x1c1c20), 0.05), linear_color_stop(c(0x121214), 0.76)))
                            .border_1()
                            .border_color(ca(0xffffff, 0.08))
                            .shadow({
                                let mut s = card_shadow();
                                if focused == Some(ix) {
                                    s.extend(focus_ring());
                                }
                                s
                            })
                            .hover(|s| s.border_color(ca(0xffffff, 0.22)))
                            .map(|el| match art {
                                Some(image) => el.child(img(image).size_full().object_fit(ObjectFit::Cover)),
                                None => el.flex().items_center().justify_center().p(px(12.)).child(div().text_center().text_color(c(MUTED)).font_weight(FontWeight::MEDIUM).child(app.title.clone())),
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
