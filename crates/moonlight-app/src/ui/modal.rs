use gpui::prelude::FluentBuilder;
use gpui::{AnyElement, Context, FontWeight, InteractiveElement, IntoElement, ParentElement, StatefulInteractiveElement, Styled, Window, div, px};
use gpuikit::elements::text_field::text_field;

use super::style::*;
use crate::app::{Modal, MoonlightApp};

impl MoonlightApp {
    pub(super) fn render_modal(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let actions = |items: Vec<AnyElement>| div().pt(px(6.)).flex().justify_end().gap(px(8.)).children(items);
        let content: AnyElement = match self.modal.as_ref()? {
            Modal::AddHost => div()
                .flex()
                .flex_col()
                .gap(px(12.))
                .child(title("Add a computer", T_LG))
                .child(caption("The IP address or hostname of a computer running Sunshine or Moonlight Host."))
                .child(div().pt(px(4.)).child(text_field(&self.address_input, cx).placeholder("192.168.1.20 or gaming-pc.local").full_width(true)))
                .child(actions(vec![
                    btn("add-cancel", "Cancel", Tone::Ghost)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.modal = None;
                            cx.notify();
                        }))
                        .into_any_element(),
                    btn("add-confirm", "Add computer", Tone::Primary).on_click(cx.listener(|this, _, _, cx| this.submit_add_host(cx))).into_any_element(),
                ]))
                .into_any_element(),

            Modal::Pairing { pin, host_name, .. } => div()
                .flex()
                .flex_col()
                .gap(px(14.))
                .child(title(format!("Pair with {host_name}"), T_LG))
                .child(caption("Enter this PIN on the host — in Sunshine's web UI, or in the Moonlight Host window."))
                .child(div().py(px(6.)).flex().gap(px(8.)).children(pin.chars().map(|d| {
                    div()
                        .w(px(56.))
                        .h(px(64.))
                        .rounded(px(R_MD))
                        .flex()
                        .items_center()
                        .justify_center()
                        .bg(c(BG))
                        .border_1()
                        .border_color(line_strong())
                        .font_family(MONO)
                        .text_size(px(32.))
                        .font_weight(FontWeight::BOLD)
                        .child(d.to_string())
                })))
                .child(div().flex().items_center().justify_between().child(status("pair-wait", "Waiting for the host", MUTED, true)).child(btn("pair-cancel", "Cancel", Tone::Ghost).on_click(cx.listener(|this, _, _, cx| this.cancel_pairing(cx)))))
                .into_any_element(),

            Modal::ConfirmAwdl => div()
                .flex()
                .flex_col()
                .gap(px(12.))
                .child(div().flex().items_center().gap(px(8.)).child(title("Pause AirDrop while streaming?", T_LG)))
                .child(div().child(badge("Requires administrator password", WARN)))
                .child(caption(
                    "Turning off AWDL (the radio behind AirDrop, Handoff, Universal Control and Sidecar) needs root. Each time a stream starts, macOS will ask for your password, then keep AWDL off until the stream ends.",
                ))
                .child(caption("If you cancel the password prompt, the stream still starts — just without the Wi-Fi fix."))
                .child(actions(vec![
                    btn("awdl-cancel", "Not now", Tone::Ghost)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.modal = None;
                            cx.notify();
                        }))
                        .into_any_element(),
                    btn("awdl-enable", "Enable", Tone::Primary)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.modal = None;
                            this.update_settings(|s| s.pause_awdl = true, cx);
                        }))
                        .into_any_element(),
                ]))
                .into_any_element(),

            Modal::HostOptions { uuid } => {
                let uuid = uuid.clone();
                let host = self.host(&uuid)?;
                let address = host.addresses().first().map(|a| a.host.clone()).unwrap_or_default();
                let paired = host.saved.server_cert_pem.is_some();
                let (unpair_uuid, remove_uuid) = (uuid.clone(), uuid);
                div()
                    .flex()
                    .flex_col()
                    .gap(px(12.))
                    .child(title(host.saved.name.clone(), T_LG))
                    .child(div().text_size(px(T_SM)).text_color(c(MUTED)).font_family(MONO).truncate().child(address))
                    .child(caption(if paired {
                        "Unpairing revokes this device's access; you'll need a new PIN to stream again. Removing also forgets the computer."
                    } else {
                        "Removing forgets this computer. It will reappear if it's found on the network again."
                    }))
                    .child(
                        div()
                            .pt(px(6.))
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(btn("opt-remove", "Remove", Tone::Danger).on_click(cx.listener(move |this, _, _, cx| {
                                this.modal = None;
                                this.remove_host(&remove_uuid, cx);
                            })))
                            .child(
                                div()
                                    .flex()
                                    .gap(px(8.))
                                    .when(paired, |el| {
                                        el.child(btn("opt-unpair", "Unpair", Tone::Secondary).on_click(cx.listener(move |this, _, _, cx| {
                                            this.modal = None;
                                            this.unpair(&unpair_uuid, cx);
                                        })))
                                    })
                                    .child(btn("opt-done", "Done", Tone::Primary).on_click(cx.listener(|this, _, _, cx| {
                                        this.modal = None;
                                        cx.notify();
                                    }))),
                            ),
                    )
                    .into_any_element()
            }

            Modal::Busy { message } => div().flex().items_center().gap(px(10.)).child(dot("busy", ACCENT, true)).child(div().child(message.clone())).into_any_element(),
        };

        Some(
            div()
                .id("modal-scrim")
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .p(px(16.))
                .bg(ca(0x000000, 0.6))
                // Swallow clicks so they don't reach the page underneath.
                .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(enter(floating().w(px(440.)).max_w_full().p(px(24.)).child(content), "modal-enter", 0))
                .into_any_element(),
        )
    }
}
