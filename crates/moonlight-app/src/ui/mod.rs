//! Rendering for [`MoonlightApp`]. Logic lives in `app.rs`; these modules only
//! turn state into elements and wire clicks back to it.

mod apps;
mod hosts;
mod modal;
mod settings;
pub mod style;

use gpui::prelude::FluentBuilder;
use gpui::{Context, FontWeight, InteractiveElement, IntoElement, KeyDownEvent, ParentElement, Render, StatefulInteractiveElement, Styled, Window, div, px};

use crate::app::{MoonlightApp, Nav, Screen};
use style::*;

impl Render for MoonlightApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.maybe_auto_stream(window, cx);
        if self.screen == Screen::Stream && self.stream.is_some() {
            return self.render_stream(window, cx).into_any_element();
        }
        self.ensure_menu_pad(window, cx);
        let width = f32::from(window.viewport_size().width);
        let body = match self.screen.clone() {
            Screen::Hosts => self.render_hosts(width, cx).into_any_element(),
            Screen::Apps { uuid } => self.render_apps(&uuid, width, cx).into_any_element(),
            Screen::Settings => self.render_settings(cx).into_any_element(),
            Screen::Stream => div().into_any_element(),
        };

        if window.focused(cx).is_none() {
            window.focus(&self.root_focus, cx);
        }
        Self::with_actions(div().id("root"), cx)
            .track_focus(&self.root_focus)
            .on_key_down(cx.listener(Self::root_key_down))
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .bg(backdrop())
            .text_color(c(TEXT))
            .font_family(".SystemUIFont")
            .child(ambient())
            .child(self.render_header(cx))
            .child(div().flex_1().min_h_0().relative().child(body))
            .when_some(self.banner.clone(), |el, banner| {
                let tone = if banner.is_error { DANGER } else { ACCENT };
                el.child(
                    div().absolute().bottom_6().left_0().right_0().flex().justify_center().child(enter(
                        glass_strong()
                            .id("toast")
                            .max_w(px(560.))
                            .px_4()
                            .py_3()
                            .flex()
                            .items_center()
                            .gap_3()
                            .shadow(glow(tone, 0.35, 28.))
                            .child(div().size(px(8.)).rounded_full().bg(c(tone)).shadow(glow(tone, 0.9, 10.)))
                            .child(div().flex_1().text_sm().child(banner.message))
                            .child(btn("dismiss-banner", "Dismiss", Tone::Ghost).on_click(cx.listener(|this, _, _, cx| {
                                this.banner = None;
                                cx.notify();
                            }))),
                        "toast-enter",
                        0,
                    )),
                )
            })
            .children(self.render_modal(window, cx))
            .into_any_element()
    }
}

impl MoonlightApp {
    fn root_key_down(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.modal.is_some() {
            if ev.keystroke.key == "escape" {
                self.modal = None;
                cx.notify();
            }
            return;
        }
        let nav = match ev.keystroke.key.as_str() {
            "left" => Nav::Left,
            "right" => Nav::Right,
            "up" => Nav::Up,
            "down" => Nav::Down,
            "enter" | "space" => Nav::Activate,
            "escape" | "backspace" => Nav::Back,
            _ => return,
        };
        self.navigate(nav, window, cx);
    }

    fn render_header(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let tab = |id: &'static str, label: &'static str, active: bool| {
            div()
                .id(id)
                .px_3()
                .py_1()
                .rounded_md()
                .text_sm()
                .font_weight(FontWeight::SEMIBOLD)
                .cursor_pointer()
                .text_color(if active { c(0xffffff) } else { c(MUTED) })
                .when(active, |el| el.bg(ca(0xffffff, 0.08)).border_b_2().border_color(c(ACCENT)))
                .hover(|s| s.text_color(c(TEXT)))
                .child(label)
        };
        let in_library = matches!(self.screen, Screen::Hosts | Screen::Apps { .. });
        let crumb = match &self.screen {
            Screen::Apps { uuid } => self.host(uuid).map(|h| h.saved.name.clone()),
            _ => None,
        };

        div()
            .h(px(56.))
            .flex_none()
            // Leave room for the macOS traffic lights in the transparent titlebar.
            .pl(px(if cfg!(target_os = "macos") { 92. } else { 24. }))
            .pr_6()
            .flex()
            .items_center()
            .justify_between()
            .border_b_1()
            .border_color(ca(0xffffff, 0.06))
            .bg(ca(0x000000, 0.18))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_6()
                    .child(
                        div()
                            .text_size(px(15.))
                            .font_weight(FontWeight::BLACK)
                            .text_color(c(0xffffff))
                            .child("MOONLIGHT")
                            .child(div().h(px(2.)).w(px(28.)).mt(px(2.)).rounded_full().bg(c(ACCENT)).shadow(glow(ACCENT, 0.9, 10.))),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(tab("tab-library", "LIBRARY", in_library).on_click(cx.listener(|this, _, _, cx| {
                                this.screen = Screen::Hosts;
                                this.nav = 0;
                                cx.notify();
                            })))
                            .child(tab("tab-settings", "SETTINGS", self.screen == Screen::Settings).on_click(cx.listener(|this, _, _, cx| {
                                this.screen = Screen::Settings;
                                cx.notify();
                            }))),
                    )
                    .when_some(crumb, |el, name| {
                        el.child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .text_sm()
                                .text_color(c(MUTED))
                                .child("›")
                                .child(div().text_color(c(TEXT)).font_weight(FontWeight::SEMIBOLD).child(name)),
                        )
                    }),
            )
            .child(
                div().flex().gap_2().when(self.screen == Screen::Hosts, |el| {
                    el.child(btn("add-host", "+  Add computer", Tone::Ghost).on_click(cx.listener(|this, _, window, cx| this.open_add_host(window, cx))))
                }),
            )
    }
}
