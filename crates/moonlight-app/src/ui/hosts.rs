use gpui::prelude::FluentBuilder;
use gpui::{Context, FontWeight, InteractiveElement, IntoElement, ParentElement, StatefulInteractiveElement, Styled, div, px};

use super::style::*;
use crate::app::{Modal, MoonlightApp};
use crate::model::{HostEntry, HostStatus};

const GAP: f32 = 12.;
const PAD: f32 = 24.;

/// `(label, colour, live)` for a host's state.
fn status_of(host: &HostEntry) -> (&'static str, u32, bool) {
    match (host.status, host.is_paired(), host.running_app()) {
        (HostStatus::Offline, _, _) => ("Offline", DIM, false),
        (HostStatus::Unknown, _, _) => ("Connecting", MUTED, true),
        (_, _, Some(_)) => ("Playing", ACCENT, true),
        (_, true, _) => ("Online", OK, false),
        (_, false, _) => ("Not paired", WARN, false),
    }
}

/// Columns for keyboard/controller navigation: computers are one full-width
/// card per row.
pub fn host_columns(_width: f32) -> usize {
    1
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
                .gap(px(10.))
                .child(monitor_icon(44., c(DIM)))
                .child(div().pt(px(6.)).child(title("Looking for computers…", T_MD)))
                .child(caption("Start Sunshine or Moonlight Host on a computer on this network, or add one by address."))
                .child(div().pt(px(8.)).child(btn("empty-add", "Add computer", Tone::Primary).on_click(cx.listener(|this, _, window, cx| this.open_add_host(window, cx)))))
                .into_any_element();
        }

        // Feature the host that's playing, else the first paired online one.
        // With nothing reachable the hero would just repeat a card, so skip it.
        let featured = self
            .hosts
            .iter()
            .position(|h| h.running_app().is_some())
            .or_else(|| self.hosts.iter().position(|h| h.status == HostStatus::Online && h.is_paired()));
        let hero = featured.map(|ix| enter(self.render_host_hero(ix, cx), "hosts-hero", 0));
        let focused = self.nav_active.then_some(self.nav);
        let mut cards = Vec::with_capacity(self.hosts.len());
        for (ix, host) in self.hosts.iter().enumerate() {
            cards.push(enter(self.render_host_card(ix, host, focused == Some(ix), cx), ("host-enter", ix), 30 + ix as u64 * 25));
        }

        div()
            .id("hosts-scroll")
            .size_full()
            .overflow_y_scroll()
            .px(px(PAD))
            .py(px(20.))
            .flex()
            .flex_col()
            .gap(px(24.))
            .children(hero)
            .child(div().flex().flex_col().gap(px(10.)).child(eyebrow("Computers")).child(div().flex().flex_col().gap(px(GAP)).children(cards)))
            .into_any_element()
    }

    fn render_host_hero(&self, ix: usize, cx: &mut Context<Self>) -> gpui::AnyElement {
        let host = &self.hosts[ix];
        let (label, color, live) = status_of(host);
        let uuid = host.uuid().to_owned();
        let running = host.running_app().and_then(|id| host.apps.iter().find(|a| a.id == id).map(|a| a.title.clone()));
        let address = host.addresses().first().map(|a| a.host.clone()).unwrap_or_default();
        let can_wake = host.status == HostStatus::Offline && host.saved.mac.is_some();
        let (cta_label, tone) = if let Some(t) = &running {
            (format!("Resume {t}"), Tone::Primary)
        } else if host.status == HostStatus::Online && host.is_paired() {
            ("Open library".to_string(), Tone::Primary)
        } else if host.status == HostStatus::Online {
            ("Pair".to_string(), Tone::Primary)
        } else if can_wake {
            ("Wake".to_string(), Tone::Secondary)
        } else {
            ("Waiting…".to_string(), Tone::Secondary)
        };
        let (open_uuid, wake_uuid) = (uuid.clone(), uuid);

        card()
            .p(px(24.))
            .flex()
            .items_center()
            .gap(px(20.))
            .child(
                div()
                    .size(px(88.))
                    .flex_none()
                    .rounded(px(R_LG))
                    .bg(c(SURFACE_2))
                    .border_1()
                    .border_color(line())
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(monitor_icon(40., if host.status == HostStatus::Offline { c(DIM) } else { c(TEXT) })),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(status("hero-dot", label, color, live))
                    .child(div().text_size(px(T_XL)).font_weight(FontWeight::SEMIBOLD).truncate().child(host.saved.name.clone()))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .text_size(px(T_SM))
                            .text_color(c(MUTED))
                            .when_some(running.clone(), |el, t| el.child(format!("Playing {t}")).child(div().text_color(c(DIM)).child("·")))
                            .child(div().font_family(MONO).truncate().child(address)),
                    ),
            )
            .child(btn("hero-cta", cta_label, tone).on_click(cx.listener(move |this, _, _, cx| {
                if this.host(&open_uuid).is_some_and(|h| h.status == HostStatus::Offline) {
                    this.wake_host(&wake_uuid, cx);
                } else {
                    this.open_host(&open_uuid, cx);
                }
            })))
            .into_any_element()
    }

    fn render_host_card(&self, ix: usize, host: &HostEntry, focused: bool, cx: &mut Context<Self>) -> gpui::AnyElement {
        let (label, color, live) = status_of(host);
        let uuid = host.uuid().to_owned();
        let address = host.addresses().first().map(|a| a.host.clone()).unwrap_or_default();
        let offline = host.status == HostStatus::Offline;
        let can_wake = offline && host.saved.mac.is_some();
        let running = host.running_app().and_then(|id| host.apps.iter().find(|a| a.id == id).map(|a| a.title.clone()));
        let (blurb, action): (String, Option<&'static str>) = match host.status {
            HostStatus::Offline if can_wake => ("Asleep or switched off. Send a Wake-on-LAN packet to start it.".into(), Some("Wake")),
            HostStatus::Offline => ("Not reachable. Make sure it's on and on this network.".into(), None),
            HostStatus::Unknown => ("Checking whether this computer is reachable…".into(), None),
            _ if running.is_some() => (format!("Playing {}. Pick up where you left off.", running.as_deref().unwrap_or_default()), Some("Resume")),
            _ if host.is_paired() => ("Paired and ready to stream.".into(), Some("Open")),
            _ => ("Pair once with a PIN to start streaming from this computer.".into(), Some("Pair")),
        };
        let (open_uuid, act_uuid, opts_uuid) = (uuid.clone(), uuid.clone(), uuid);

        card()
            .id(("host", ix))
            .w_full()
            .px(px(24.))
            .py(px(20.))
            .flex()
            .items_center()
            .gap(px(20.))
            .cursor_pointer()
            .when(focused, |el| el.shadow({
                let mut s = card_shadow();
                s.extend(focus_ring());
                s
            }))
            .hover(card_hover)
            .on_click(cx.listener(move |this, _, _, cx| {
                this.nav = ix;
                this.open_host(&open_uuid, cx)
            }))
            // Icon tile.
            .child(
                div()
                    .size(px(56.))
                    .flex_none()
                    .rounded(px(R_LG))
                    .bg(ca(0xffffff, 0.03))
                    .border_1()
                    .border_color(line())
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(monitor_icon(26., if offline { c(DIM) } else { c(TEXT) })),
            )
            // Name + status, address, what to do next.
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(5.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(12.))
                            .child(div().min_w_0().text_size(px(T_LG)).font_weight(FontWeight::MEDIUM).truncate().child(host.saved.name.clone()))
                            .child(div().flex_none().font_family(MONO).child(status(("card-dot", ix), label.to_lowercase(), color, live))),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .text_size(px(T_SM))
                            .child(div().flex_none().font_family(MONO).text_color(c(DIM)).child(address))
                            .child(div().flex_none().text_color(c(DIM)).child("·"))
                            .child(div().min_w_0().text_color(c(MUTED)).truncate().child(blurb)),
                    ),
            )
            // Action link, overflow menu.
            .when_some(action, |el, action| {
                el.child(
                    div()
                        .id(("act", ix))
                        .flex_none()
                        .h(px(32.))
                        .px(px(12.))
                        .rounded(px(R_MD))
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .text_size(px(T_MD))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(c(TEXT))
                        .hover(|s| s.text_color(c(ACCENT)).bg(ca(0xffffff, 0.04)))
                        .child(action)
                        .child("→")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.nav = ix;
                            if this.host(&act_uuid).is_some_and(|h| h.status == HostStatus::Offline) {
                                this.wake_host(&act_uuid, cx);
                            } else {
                                this.open_host(&act_uuid, cx);
                            }
                        })),
                )
            })
            .child(
                div()
                    .id(("opts", ix))
                    .size(px(32.))
                    .flex_none()
                    .rounded(px(R_MD))
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap(px(3.))
                    .hover(|s| s.bg(ca(0xffffff, 0.06)))
                    .children((0..3).map(|_| div().size(px(3.5)).rounded_full().bg(c(MUTED))))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.modal = Some(Modal::HostOptions { uuid: opts_uuid.clone() });
                        cx.notify();
                    })),
            )
            .into_any_element()
    }
}
