use gpui::prelude::FluentBuilder;
use gpui::{Context, FontWeight, InteractiveElement, IntoElement, ParentElement, StatefulInteractiveElement, Styled, div, px};

use super::style::*;
use crate::app::MoonlightApp;
use crate::model::{HostEntry, HostStatus};

const CARD_W: f32 = 240.;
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

/// Columns that fit `width` (keyboard/controller navigation uses this too).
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
                .gap(px(10.))
                .child(monitor_icon(44., c(DIM)))
                .child(div().pt(px(6.)).child(title("Looking for computers…", T_MD)))
                .child(caption("Start Sunshine or Moonlight Host on a computer on this network, or add one by address."))
                .child(div().pt(px(8.)).child(btn("empty-add", "Add computer", Tone::Primary).on_click(cx.listener(|this, _, window, cx| this.open_add_host(window, cx)))))
                .into_any_element();
        }

        // Feature the host that's playing, else the first paired online one.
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
            .child(enter(hero, "hosts-hero", 0))
            .child(div().flex().flex_col().gap(px(10.)).child(eyebrow("Computers")).child(div().flex().flex_wrap().gap(px(GAP)).children(cards)))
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

        panel()
            .p(px(20.))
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
                    .child(caption(match &running {
                        Some(t) => format!("Playing {t}  ·  {address}"),
                        None => address,
                    })),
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
        let paired = host.saved.server_cert_pem.is_some();
        let can_wake = host.status == HostStatus::Offline && host.saved.mac.is_some();
        let (open_uuid, wake_uuid, unpair_uuid, remove_uuid) = (uuid.clone(), uuid.clone(), uuid.clone(), uuid);
        let offline = host.status == HostStatus::Offline;

        panel()
            .id(("host", ix))
            .w(px(CARD_W))
            .p(px(14.))
            .flex()
            .flex_col()
            .gap(px(12.))
            .cursor_pointer()
            .when(focused, |el| el.shadow(focus_ring()))
            .hover(|s| s.bg(c(SURFACE_2)).border_color(line_strong()))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.nav = ix;
                this.open_host(&open_uuid, cx)
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .child(div().size(px(36.)).flex_none().rounded(px(R_MD)).bg(c(SURFACE_2)).flex().items_center().justify_center().child(monitor_icon(18., if offline { c(DIM) } else { c(MUTED) })))
                    .child(
                        div()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(div().font_weight(FontWeight::MEDIUM).truncate().child(host.saved.name.clone()))
                            .child(div().text_size(px(T_SM)).text_color(c(DIM)).font_family(MONO).truncate().child(address)),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(status(("card-dot", ix), label, color, live))
                    .child(
                        div()
                            .flex()
                            .gap(px(2.))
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
                            .child(btn(("remove", ix), "Remove", Tone::Ghost).on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.remove_host(&remove_uuid, cx);
                            }))),
                    ),
            )
            .into_any_element()
    }
}
