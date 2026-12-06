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
            Screen::Settings => self.render_settings(width, cx).into_any_element(),
            Screen::Stream => div().into_any_element(),
        };
        let footer = self.render_footer();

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
            .bg(ca(BG, 0.97))
            .text_color(c(TEXT))
            .text_size(px(T_BASE))
            .font_family(FONT)
            .child(self.render_header(cx))
            .child(div().flex_1().min_h_0().relative().child(body))
            .child(footer)
            .when_some(self.banner.clone(), |el, banner| {
                let tone = if banner.is_error { DANGER } else { OK };
                el.child(
                    div().absolute().bottom(px(54.)).left_0().right_0().px(px(16.)).flex().justify_center().child(enter(
                        floating()
                            .id("toast")
                            .w(px(440.))
                            .max_w_full()
                            .pl(px(12.))
                            .pr(px(8.))
                            .py(px(10.))
                            .flex()
                            .items_start()
                            .gap(px(12.))
                            // Tone glyph in a tinted circle.
                            .child(
                                div()
                                    .mt(px(1.))
                                    .size(px(20.))
                                    .flex_none()
                                    .rounded_full()
                                    .bg(ca(tone, 0.16))
                                    .border_1()
                                    .border_color(ca(tone, 0.35))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_size(px(T_XS))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(c(tone))
                                    .map(|el| if banner.is_error { el.child("!") } else { el.child(div().size(px(6.)).rounded_full().bg(c(tone))) }),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.))
                                    .child(div().text_size(px(T_BASE)).font_weight(FontWeight::MEDIUM).child(banner.title))
                                    .when_some(banner.detail, |el, d| el.child(div().text_size(px(T_SM)).text_color(c(MUTED)).child(d))),
                            )
                            .child(
                                div()
                                    .id("dismiss-banner")
                                    .size(px(22.))
                                    .flex_none()
                                    .rounded(px(R_SM))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_color(c(DIM))
                                    .cursor_pointer()
                                    .hover(|s| s.bg(ca(0xffffff, 0.08)).text_color(c(TEXT)))
                                    .child("×")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.banner = None;
                                        cx.notify();
                                    })),
                            ),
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
        // Screenshot / automation windows float over other apps: never act on stray keys.
        if std::env::var_os("MOONLIGHT_FLOATING").is_some() {
            return;
        }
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
                .h(px(26.))
                .px(px(10.))
                .flex()
                .items_center()
                .rounded(px(R_SM))
                .text_size(px(T_BASE))
                .font_weight(FontWeight::MEDIUM)
                .cursor_pointer()
                .map(|el| if active { el.bg(c(SURFACE_3)).text_color(c(TEXT)) } else { el.text_color(c(MUTED)).hover(|s| s.text_color(c(TEXT))) })
                .child(label)
        };
        let in_library = matches!(self.screen, Screen::Hosts | Screen::Apps { .. });
        let crumb = match &self.screen {
            Screen::Apps { uuid } => self.host(uuid).map(|h| h.saved.name.clone()),
            _ => None,
        };

        div()
            .h(px(48.))
            .flex_none()
            // Leave room for the macOS traffic lights in the transparent titlebar.
            .pl(px(if cfg!(target_os = "macos") { 86. } else { 16. }))
            .pr(px(12.))
            .flex()
            .items_center()
            .justify_between()
            .border_b_1()
            .border_color(line())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(14.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(7.))
                            .child(div().size(px(9.)).rounded_full().bg(c(ACCENT)))
                            .child(div().text_size(px(T_BASE)).font_weight(FontWeight::SEMIBOLD).child("Moonlight")),
                    )
                    .child(div().w(px(1.)).h(px(16.)).bg(line_strong()))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(2.))
                            .child(tab("tab-library", "Library", in_library).on_click(cx.listener(|this, _, _, cx| {
                                this.screen = Screen::Hosts;
                                this.nav = 0;
                                cx.notify();
                            })))
                            .child(tab("tab-settings", "Settings", self.screen == Screen::Settings).on_click(cx.listener(|this, _, _, cx| {
                                this.screen = Screen::Settings;
                                cx.notify();
                            }))),
                    )
                    .when_some(crumb, |el, name| {
                        el.child(div().flex().items_center().gap(px(8.)).text_color(c(DIM)).child("/").child(div().text_color(c(TEXT)).child(name)))
                    }),
            )
            .child(div().flex().gap(px(6.)).when(self.screen == Screen::Hosts, |el| {
                el.child(btn("add-host", "Add computer", Tone::Secondary).on_click(cx.listener(|this, _, window, cx| this.open_add_host(window, cx))))
            }))
    }

    /// Raycast-style footer: what Enter / Esc / ⌘, do right now.
    fn render_footer(&self) -> gpui::AnyElement {
        let (items, left): (Vec<(&'static str, &'static str)>, Option<String>) = match &self.screen {
            Screen::Hosts => (vec![("Open", "↵"), ("Settings", "⌘ ,")], Some(format!("{} computer{}", self.hosts.len(), if self.hosts.len() == 1 { "" } else { "s" }))),
            Screen::Apps { uuid } => (vec![("Play", "↵"), ("Back", "esc")], self.host(uuid).map(|h| format!("{} apps", h.apps.len()))),
            Screen::Settings => (vec![("Back", "esc")], Some("Changes apply to the next stream".into())),
            Screen::Stream => (vec![], None),
        };
        action_bar(items, left.map(|t| div().text_size(px(T_SM)).text_color(c(DIM)).child(t).into_any_element())).into_any_element()
    }
}
