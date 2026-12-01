use gpui::prelude::FluentBuilder;
use gpui::{Context, FontWeight, InteractiveElement, IntoElement, ParentElement, StatefulInteractiveElement, Styled, div, linear_color_stop, linear_gradient, px};

use super::style::*;
use crate::app::MoonlightApp;
use crate::model::{HostEntry, HostStatus};

const CARD_W: f32 = 264.;
const GAP: f32 = 18.;
const PAD: f32 = 32.;

/// `(label, colour, animate)` for a host's state.
fn status(host: &HostEntry) -> (&'static str, u32, bool) {
    match (host.status, host.is_paired(), host.running_app()) {
        (HostStatus::Offline, _, _) => ("Offline", DIM, false),
        (HostStatus::Unknown, _, _) => ("Connecting…", WARN, true),
        (_, _, Some(_)) => ("Streaming", ACCENT, true),
        (_, true, _) => ("Online", OK, true),
        (_, false, _) => ("Not paired", WARN, false),
    }
}

/// Columns that fit `width` (used by keyboard/controller navigation too).
pub fn host_columns(width: f32) -> usize {
    (((width - PAD * 2. + GAP) / (CARD_W + GAP)).floor() as usize).max(1)
}

impl MoonlightApp {
    pub(super) fn render_hosts(&mut self, width: f32, cx: &mut Context<Self>) -> impl IntoElement {
        self.grid_cols = host_columns(width);
        if self.hosts.is_empty() {
            return div()
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_4()
                .child(pulse_dot("searching", ACCENT, true))
                .child(div().text_xl().font_weight(FontWeight::SEMIBOLD).child("Looking for computers on your network…"))
                .child(div().text_sm().text_color(c(MUTED)).child("Make sure Sunshine or moonlight-host is running, or add a computer by address."))
                .child(btn("empty-add", "+  Add computer", Tone::Primary).on_click(cx.listener(|this, _, window, cx| this.open_add_host(window, cx))))
                .into_any_element();
        }

        // Feature the host that's streaming, else the first paired online one.
        let featured = self
            .hosts
            .iter()
            .position(|h| h.running_app().is_some())
            .or_else(|| self.hosts.iter().position(|h| h.status == HostStatus::Online && h.is_paired()))
            .unwrap_or(0);
        let hero = self.render_host_hero(featured, cx);

        let focused = self.nav_active.then_some(self.nav);
        let mut cards = Vec::with_capacity(self.hosts.len());
        for (ix, host) in self.hosts.iter().enumerate() {
            cards.push(self.render_host_card(ix, host, focused == Some(ix), cx));
        }

        div()
            .id("hosts-scroll")
            .size_full()
            .overflow_y_scroll()
            .px(px(PAD))
            .pt_6()
            .pb_10()
            .flex()
            .flex_col()
            .gap_8()
            .child(enter(hero, "hosts-hero", 0))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(eyebrow(format!("Computers · {}", self.hosts.len())))
                    .child(div().flex().flex_wrap().gap(px(GAP)).children(cards.into_iter().enumerate().map(|(ix, card)| enter(card, ("host-enter", ix), 60 + ix as u64 * 45)))),
            )
            .into_any_element()
    }

    fn render_host_hero(&self, ix: usize, cx: &mut Context<Self>) -> gpui::AnyElement {
        let host = &self.hosts[ix];
        let (label, color, animated) = status(host);
        let uuid = host.uuid().to_owned();
        let running = host.running_app().and_then(|id| host.apps.iter().find(|a| a.id == id).map(|a| a.title.clone()));
        let address = host.addresses().first().map(|a| a.to_string()).unwrap_or_default();
        let gpu: Option<String> = None;
        let can_wake = host.status == HostStatus::Offline && host.saved.mac.is_some();
        let cta = if let Some(title) = &running {
            btn("hero-resume", format!("▶  Resume {title}"), Tone::Go).into_any_element()
        } else if host.status == HostStatus::Online && host.is_paired() {
            btn("hero-open", "▶  Open library", Tone::Go).into_any_element()
        } else if host.status == HostStatus::Online {
            btn("hero-pair", "Pair this computer", Tone::Primary).into_any_element()
        } else if can_wake {
            btn("hero-wake", "Wake computer", Tone::Primary).into_any_element()
        } else {
            btn("hero-wait", "Waiting for the computer…", Tone::Ghost).into_any_element()
        };
        let (open_uuid, wake_uuid) = (uuid.clone(), uuid.clone());

        glass()
            .id("host-hero")
            .relative()
            .overflow_hidden()
            .p_8()
            .flex()
            .items_center()
            .gap_8()
            .shadow(glow(color, 0.14, 48.))
            .child(
                // Big glowing "screen".
                div()
                    .w(px(220.))
                    .h(px(132.))
                    .flex_none()
                    .rounded_xl()
                    .border_1()
                    .border_color(ca(color, 0.45))
                    .bg(linear_gradient(150., linear_color_stop(ca(color, 0.35), 0.), linear_color_stop(ca(0x0b1220, 0.9), 1.)))
                    .shadow(glow(color, 0.45, 40.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(54.))
                    .child("🖥"),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .min_w_0()
                    .child(div().flex().items_center().gap_2().child(pulse_dot("hero-dot", color, animated)).child(div().text_sm().text_color(c(color)).font_weight(FontWeight::SEMIBOLD).child(label)))
                    .child(div().text_size(px(34.)).font_weight(FontWeight::BOLD).text_color(c(0xffffff)).truncate().child(host.saved.name.clone()))
                    .child(
                        div()
                            .text_sm()
                            .text_color(c(MUTED))
                            .child(match (&running, &gpu) {
                                (Some(t), _) => format!("Now playing {t} · {address}"),
                                (None, Some(g)) => format!("{g} · {address}"),
                                _ => address.clone(),
                            }),
                    )
                    .child(div().pt_2().flex().gap_2().child(div().id("hero-cta").on_click(cx.listener(move |this, _, _, cx| {
                        if this.host(&open_uuid).is_some_and(|h| h.status == HostStatus::Offline) {
                            this.wake_host(&wake_uuid, cx);
                        } else {
                            this.open_host(&open_uuid, cx);
                        }
                    })).child(cta))),
            )
            .into_any_element()
    }

    fn render_host_card(&self, ix: usize, host: &HostEntry, focused: bool, cx: &mut Context<Self>) -> gpui::AnyElement {
        let (label, color, animated) = status(host);
        let uuid = host.uuid().to_owned();
        let address = host.addresses().first().map(|a| a.to_string()).unwrap_or_default();
        let paired = host.saved.server_cert_pem.is_some();
        let can_wake = host.status == HostStatus::Offline && host.saved.mac.is_some();
        let (open_uuid, wake_uuid, unpair_uuid, remove_uuid) = (uuid.clone(), uuid.clone(), uuid.clone(), uuid.clone());
        let offline = host.status == HostStatus::Offline;

        glass()
            .id(("host", ix))
            .w(px(CARD_W))
            .p_4()
            .flex()
            .flex_col()
            .gap_3()
            .cursor_pointer()
            .when(focused, |el| el.shadow(focus_ring()))
            .hover(move |s| s.border_color(ca(color, 0.5)).shadow(glow(color, 0.3, 26.)))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.nav = ix;
                this.open_host(&open_uuid, cx)
            }))
            .child(
                div()
                    .h(px(108.))
                    .rounded_lg()
                    .border_1()
                    .border_color(ca(0xffffff, 0.06))
                    .bg(linear_gradient(160., linear_color_stop(ca(color, if offline { 0.08 } else { 0.24 }), 0.), linear_color_stop(ca(0x000000, 0.35), 1.)))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(42.))
                    .opacity(if offline { 0.55 } else { 1. })
                    .child("🖥"),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(div().font_weight(FontWeight::SEMIBOLD).text_color(c(0xffffff)).truncate().child(host.saved.name.clone()))
                    .child(div().flex().items_center().gap_2().child(pulse_dot(("card-dot", ix), color, animated)).child(div().text_xs().text_color(c(color)).child(label)))
                    .child(div().text_xs().text_color(c(DIM)).child(address)),
            )
            .child(
                div()
                    .flex()
                    .gap_2()
                    .when(can_wake, |el| {
                        el.child(btn(("wake", ix), "Wake", Tone::Ghost).on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.wake_host(&wake_uuid, cx);
                        })))
                    })
                    .when(paired, |el| {
                        el.child(btn(("unpair", ix), "Unpair", Tone::Ghost).on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.unpair(&unpair_uuid, cx);
                        })))
                    })
                    .child(btn(("remove", ix), "Remove", Tone::Danger).on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.remove_host(&remove_uuid, cx);
                    }))),
            )
            .into_any_element()
    }
}
