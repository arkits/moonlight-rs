use gpui::prelude::FluentBuilder;
use gpui::{
    Context, FontWeight, InteractiveElement, IntoElement, ParentElement,
    StatefulInteractiveElement, Styled, div, px,
};
use gpuikit::elements::button::button;
use gpuikit::elements::loading_indicator::loading_indicator;
use gpuikit::theme::{ActiveTheme, Themeable};

use super::widgets::status_pill;
use crate::app::MoonlightApp;
use crate::model::HostStatus;

impl MoonlightApp {
    pub(super) fn render_hosts(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();

        if self.hosts.is_empty() {
            return div()
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_3()
                .child(loading_indicator().dots())
                .child(
                    div()
                        .text_lg()
                        .child("Searching for computers on your network…"),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(theme.fg_muted())
                        .child("Make sure Sunshine is running, or add a computer by IP address."),
                )
                .into_any_element();
        }

        let cards = self.hosts.iter().enumerate().map(|(ix, host)| {
            let uuid = host.uuid().to_owned();
            let (status_label, status_color) =
                match (host.status, host.is_paired(), host.running_app()) {
                    (HostStatus::Offline, _, _) => ("Offline", theme.fg_disabled()),
                    (HostStatus::Unknown, _, _) => ("Connecting…", theme.warning()),
                    (_, _, Some(_)) => ("Streaming", theme.info()),
                    (_, true, _) => ("Online", theme.success()),
                    (_, false, _) => ("Not paired", theme.warning()),
                };
            let address = host
                .addresses()
                .first()
                .map(|a| a.to_string())
                .unwrap_or_default();
            let paired = host.saved.server_cert_pem.is_some();
            let can_wake = host.status == HostStatus::Offline && host.saved.mac.is_some();
            let wake_uuid = uuid.clone();
            let open_uuid = uuid.clone();
            let unpair_uuid = uuid.clone();
            let remove_uuid = uuid.clone();

            div()
                .id(("host", ix))
                .w(px(240.))
                .p_4()
                .flex()
                .flex_col()
                .gap_3()
                .rounded_lg()
                .bg(theme.surface())
                .border_1()
                .border_color(theme.border())
                .cursor_pointer()
                .hover(|s| s.border_color(theme.accent()))
                .on_click(cx.listener(move |this, _, _, cx| this.open_host(&open_uuid, cx)))
                .child(
                    // Monitor glyph
                    div()
                        .h(px(96.))
                        .rounded_md()
                        .bg(theme.surface_secondary())
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(40.))
                        .text_color(if host.status == HostStatus::Offline {
                            theme.fg_disabled()
                        } else {
                            theme.accent()
                        })
                        .child("🖥"),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .truncate()
                                .child(host.saved.name.clone()),
                        )
                        .child(div().text_xs().text_color(theme.fg_muted()).child(address))
                        .child(status_pill(status_label, status_color)),
                )
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .when(can_wake, |el| {
                            el.child(button(("wake", ix), "Wake").on_click(cx.listener(
                                move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.wake_host(&wake_uuid, cx);
                                },
                            )))
                        })
                        .when(paired, |el| {
                            el.child(button(("unpair", ix), "Unpair").on_click(cx.listener(
                                move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.unpair(&unpair_uuid, cx);
                                },
                            )))
                        })
                        .child(button(("remove", ix), "Remove").destructive().on_click(
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.remove_host(&remove_uuid, cx);
                            }),
                        )),
                )
        });

        div()
            .id("hosts-scroll")
            .size_full()
            .overflow_y_scroll()
            .px_6()
            .pb_6()
            .child(div().flex().flex_wrap().gap_4().children(cards))
            .into_any_element()
    }
}
