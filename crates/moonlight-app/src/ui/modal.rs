use gpui::{AnyElement, Context, FontWeight, InteractiveElement, IntoElement, ParentElement, StatefulInteractiveElement, Styled, Window, div, px};
use gpuikit::elements::text_field::text_field;

use super::style::*;
use crate::app::{Modal, MoonlightApp};

impl MoonlightApp {
    pub(super) fn render_modal(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let content: AnyElement = match self.modal.as_ref()? {
            Modal::AddHost => div()
                .flex()
                .flex_col()
                .gap_4()
                .child(div().text_xl().font_weight(FontWeight::BOLD).text_color(c(0xffffff)).child("Add a computer"))
                .child(div().text_sm().text_color(c(MUTED)).child("Enter the IP address or hostname of the computer running Sunshine or moonlight-host."))
                .child(text_field(&self.address_input, cx).placeholder("192.168.1.20 or gaming-pc.local").full_width(true))
                .child(
                    div()
                        .flex()
                        .justify_end()
                        .gap_2()
                        .child(btn("add-cancel", "Cancel", Tone::Ghost).on_click(cx.listener(|this, _, _, cx| {
                            this.modal = None;
                            cx.notify();
                        })))
                        .child(btn("add-confirm", "Add computer", Tone::Primary).on_click(cx.listener(|this, _, _, cx| this.submit_add_host(cx)))),
                )
                .into_any_element(),

            Modal::Pairing { pin, host_name, .. } => div()
                .flex()
                .flex_col()
                .items_center()
                .gap_5()
                .child(div().text_xl().font_weight(FontWeight::BOLD).text_color(c(0xffffff)).child(format!("Pair with {host_name}")))
                .child(div().text_sm().text_color(c(MUTED)).text_center().child("Enter this PIN on the host (Sunshine's web UI, or the moonlight-host window / terminal):"))
                .child(div().flex().gap_3().children(pin.chars().enumerate().map(|(i, d)| {
                    enter(
                        div()
                            .w(px(64.))
                            .h(px(80.))
                            .rounded_xl()
                            .flex()
                            .items_center()
                            .justify_center()
                            .bg(ca(ACCENT, 0.12))
                            .border_1()
                            .border_color(ca(ACCENT_SOFT, 0.55))
                            .shadow(glow(ACCENT, 0.45, 24.))
                            .text_size(px(44.))
                            .font_weight(FontWeight::BOLD)
                            .font_family("Menlo")
                            .text_color(c(0xffffff))
                            .child(d.to_string()),
                        ("pin-digit", i),
                        i as u64 * 70,
                    )
                })))
                .child(div().flex().items_center().gap_2().text_sm().text_color(c(MUTED)).child(pulse_dot("pair-wait", ACCENT, true)).child("Waiting for the host…"))
                .child(btn("pair-cancel", "Cancel", Tone::Ghost).on_click(cx.listener(|this, _, _, cx| this.cancel_pairing(cx))))
                .into_any_element(),

            Modal::Busy { message } => div()
                .flex()
                .flex_col()
                .items_center()
                .gap_4()
                .py_2()
                .child(pulse_dot("busy", ACCENT, true))
                .child(div().text_color(c(TEXT)).child(message.clone()))
                .into_any_element(),
        };

        Some(
            div()
                .id("modal-scrim")
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .bg(ca(0x000000, 0.55))
                // Swallow clicks so they don't reach the page underneath.
                .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(enter(glass_strong().w(px(480.)).p_7().shadow(glow(ACCENT, 0.18, 60.)).child(content), "modal-enter", 0))
                .into_any_element(),
        )
    }
}
