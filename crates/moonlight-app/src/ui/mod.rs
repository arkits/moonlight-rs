//! Rendering for [`MoonlightApp`]. Logic lives in `app.rs`; these modules only
//! turn state into elements and wire clicks back to it.

mod apps;
mod hosts;
mod modal;
mod settings;
mod widgets;

use gpui::prelude::FluentBuilder;
use gpui::{Context, FontWeight, IntoElement, ParentElement, Render, Styled, Window, div, px};
use gpuikit::elements::button::button;
use gpuikit::theme::{ActiveTheme, Themeable};

use crate::app::{MoonlightApp, Screen};

impl Render for MoonlightApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.maybe_auto_stream(window, cx);
        if self.screen == Screen::Stream && self.stream.is_some() {
            return self.render_stream(window, cx).into_any_element();
        }
        let theme = cx.theme().clone();
        let body = match self.screen.clone() {
            Screen::Hosts => self.render_hosts(cx).into_any_element(),
            Screen::Apps { uuid } => self.render_apps(&uuid, cx).into_any_element(),
            Screen::Settings => self.render_settings(cx).into_any_element(),
            Screen::Stream => div().into_any_element(),
        };

        use gpui::InteractiveElement;
        if window.focused(cx).is_none() {
            window.focus(&self.root_focus, cx);
        }
        Self::with_actions(div().id("root"), cx)
            .track_focus(&self.root_focus)
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.bg())
            .text_color(theme.fg())
            .font_family(".SystemUIFont")
            .child(self.render_header(cx))
            .when_some(self.banner.clone(), |el, banner| {
                el.child(
                    div()
                        .mx_6()
                        .mb_2()
                        .px_4()
                        .py_2()
                        .rounded_md()
                        .flex()
                        .items_center()
                        .justify_between()
                        .bg(if banner.is_error {
                            theme.danger().opacity(0.15)
                        } else {
                            theme.surface_secondary()
                        })
                        .border_1()
                        .border_color(if banner.is_error {
                            theme.danger()
                        } else {
                            theme.border()
                        })
                        .text_sm()
                        .child(banner.message)
                        .child(button("dismiss-banner", "Dismiss").on_click(cx.listener(
                            |this, _, _, cx| {
                                this.banner = None;
                                cx.notify();
                            },
                        ))),
                )
            })
            .child(div().flex_1().min_h_0().child(body))
            .children(self.render_modal(window, cx))
            .into_any_element()
    }
}

impl MoonlightApp {
    fn render_header(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let title = match &self.screen {
            Screen::Hosts => "Computers".to_string(),
            Screen::Apps { uuid } => self
                .host(uuid)
                .map(|h| h.saved.name.clone())
                .unwrap_or_default(),
            Screen::Settings => "Settings".to_string(),
            Screen::Stream => String::new(),
        };
        let on_root = self.screen == Screen::Hosts;

        div()
            .h(px(52.))
            // Leave room for the macOS traffic lights in the transparent titlebar.
            .pl(px(if cfg!(target_os = "macos") { 84. } else { 24. }))
            .pr_6()
            .flex()
            .items_center()
            .justify_between()
            .border_b_1()
            .border_color(theme.border_subtle())
            .mb_4()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .when(!on_root, |el| {
                        el.child(button("back", "‹ Back").on_click(cx.listener(
                            |this, _, _, cx| {
                                this.screen = Screen::Hosts;
                                cx.notify();
                            },
                        )))
                    })
                    .child(
                        div()
                            .text_lg()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title),
                    ),
            )
            .child(
                div()
                    .flex()
                    .gap_2()
                    .when(on_root, |el| {
                        el.child(button("add-host", "Add computer").on_click(cx.listener(
                            |this, _, window, cx| {
                                this.open_add_host(window, cx);
                            },
                        )))
                    })
                    .when(self.screen != Screen::Settings, |el| {
                        el.child(button("settings", "Settings").on_click(cx.listener(
                            |this, _, _, cx| {
                                this.screen = Screen::Settings;
                                cx.notify();
                            },
                        )))
                    }),
            )
    }
}
