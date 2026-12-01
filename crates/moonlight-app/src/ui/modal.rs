use gpui::{
    AnyElement, Context, FontWeight, InteractiveElement, IntoElement, ParentElement, Styled,
    Window, div, px,
};
use gpuikit::elements::button::button;
use gpuikit::elements::loading_indicator::loading_indicator;
use gpuikit::elements::text_field::text_field;
use gpuikit::theme::{ActiveTheme, Themeable};

use crate::app::{Modal, MoonlightApp};

impl MoonlightApp {
    pub(super) fn render_modal(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let theme = cx.theme().clone();
        let content: AnyElement = match self.modal.as_ref()? {
            Modal::AddHost => div()
                .flex()
                .flex_col()
                .gap_4()
                .child(
                    div()
                        .text_lg()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("Add computer"),
                )
                .child(
                    div().text_sm().text_color(theme.fg_muted()).child(
                        "Enter the IP address or hostname of the computer running Sunshine.",
                    ),
                )
                .child(
                    text_field(&self.address_input, cx)
                        .placeholder("192.168.1.20 or gaming-pc.local")
                        .full_width(true),
                )
                .child(
                    div()
                        .flex()
                        .justify_end()
                        .gap_2()
                        .child(button("add-cancel", "Cancel").on_click(cx.listener(
                            |this, _, _, cx| {
                                this.modal = None;
                                cx.notify();
                            },
                        )))
                        .child(
                            button("add-confirm", "Add")
                                .on_click(cx.listener(|this, _, _, cx| this.submit_add_host(cx))),
                        ),
                )
                .into_any_element(),

            Modal::Pairing { pin, host_name, .. } => div()
                .flex()
                .flex_col()
                .items_center()
                .gap_4()
                .child(
                    div()
                        .text_lg()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(format!("Pair with {host_name}")),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(theme.fg_muted())
                        .text_center()
                        .child("Enter this PIN in Sunshine's web UI (PIN tab) on the host:"),
                )
                .child(
                    div()
                        .px_6()
                        .py_3()
                        .rounded_lg()
                        .bg(theme.surface_secondary())
                        .text_size(px(48.))
                        .font_weight(FontWeight::BOLD)
                        .font_family("Menlo")
                        .child(pin.chars().map(String::from).collect::<Vec<_>>().join(" ")),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(loading_indicator().dots())
                        .child("Waiting for the host…"),
                )
                .child(
                    button("pair-cancel", "Cancel")
                        .on_click(cx.listener(|this, _, _, cx| this.cancel_pairing(cx))),
                )
                .into_any_element(),

            Modal::Busy { message } => div()
                .flex()
                .flex_col()
                .items_center()
                .gap_3()
                .child(loading_indicator().dots())
                .child(message.clone())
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
                .bg(theme.overlay())
                // Swallow clicks so they don't reach the page underneath.
                .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    div()
                        .w(px(440.))
                        .p_6()
                        .rounded_xl()
                        .bg(theme.surface())
                        .border_1()
                        .border_color(theme.border())
                        .shadow_lg()
                        .child(content),
                )
                .into_any_element(),
        )
    }
}
