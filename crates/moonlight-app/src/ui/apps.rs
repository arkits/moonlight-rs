use gpui::prelude::FluentBuilder;
use gpui::{
    Context, FontWeight, InteractiveElement, IntoElement, ObjectFit, ParentElement,
    StatefulInteractiveElement, Styled, StyledImage, div, img, px,
};
use gpuikit::elements::button::button;
use gpuikit::elements::loading_indicator::loading_indicator;
use gpuikit::theme::{ActiveTheme, Themeable};

use crate::app::MoonlightApp;

/// GameStream box art is 628×888 (portrait).
const ART_W: f32 = 168.;
const ART_H: f32 = ART_W * 888. / 628.;

impl MoonlightApp {
    pub(super) fn render_apps(&mut self, uuid: &str, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let Some(host) = self.host(uuid) else {
            return div().child("Host not found").into_any_element();
        };

        if host.apps.is_empty() {
            return div()
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_3()
                .map(|el| {
                    if host.apps_loading {
                        el.child(loading_indicator().dots()).child("Loading apps…")
                    } else {
                        el.child("No apps found on this host.")
                    }
                })
                .into_any_element();
        }

        let running = host.running_app();
        let quit_uuid = uuid.to_owned();
        let cards = host.apps.iter().enumerate().map(|(ix, app)| {
            let art = host.box_art.get(&app.id).cloned();
            let is_running = running == Some(app.id);
            let launch_uuid = uuid.to_owned();
            let launch_app = app.clone();
            div()
                .id(("app", ix))
                .w(px(ART_W))
                .flex()
                .flex_col()
                .gap_2()
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.launch(&launch_uuid, launch_app.clone(), window, cx)
                }))
                .child(
                    div()
                        .relative()
                        .w(px(ART_W))
                        .h(px(ART_H))
                        .rounded_lg()
                        .overflow_hidden()
                        .bg(theme.surface_secondary())
                        .border_2()
                        .border_color(if is_running {
                            theme.accent()
                        } else {
                            theme.border_subtle()
                        })
                        .hover(|s| s.border_color(theme.accent()))
                        .map(|el| match art {
                            Some(image) => {
                                el.child(img(image).size_full().object_fit(ObjectFit::Cover))
                            }
                            None => el.flex().items_center().justify_center().p_3().child(
                                div()
                                    .text_center()
                                    .text_color(theme.fg_muted())
                                    .child(app.title.clone()),
                            ),
                        })
                        .when(is_running, |el| {
                            el.child(
                                div()
                                    .absolute()
                                    .bottom_2()
                                    .left_2()
                                    .px_2()
                                    .py_0p5()
                                    .rounded_sm()
                                    .bg(theme.accent())
                                    .text_color(theme.bg())
                                    .text_xs()
                                    .child("RUNNING"),
                            )
                        }),
                )
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .truncate()
                        .child(app.title.clone()),
                )
        });

        div()
            .id("apps-scroll")
            .size_full()
            .overflow_y_scroll()
            .px_6()
            .pb_6()
            .flex()
            .flex_col()
            .gap_4()
            .when(running.is_some(), |el| {
                el.child(
                    div().flex().items_center().gap_3().child(
                        button("quit-running", "Quit running app")
                            .destructive()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.quit_app(&quit_uuid, cx);
                            })),
                    ),
                )
            })
            .child(div().flex().flex_wrap().gap_5().children(cards))
            .into_any_element()
    }
}
