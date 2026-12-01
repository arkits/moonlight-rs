//! Small shared building blocks.

use gpui::prelude::FluentBuilder;
use gpui::{
    App, ClickEvent, ElementId, InteractiveElement, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, Window, div,
};
use gpuikit::theme::{ActiveTheme, Themeable};

/// A selectable pill used for settings choices.
pub fn chip(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    selected: bool,
    cx: &App,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let theme = cx.theme();
    div()
        .id(id)
        .px_3()
        .py_1()
        .rounded_full()
        .border_1()
        .text_sm()
        .cursor_pointer()
        .map(|el| {
            if selected {
                el.bg(theme.accent())
                    .border_color(theme.accent())
                    .text_color(theme.bg())
            } else {
                el.bg(theme.surface())
                    .border_color(theme.border())
                    .hover(|s| s.bg(theme.surface_secondary()))
            }
        })
        .child(label.into())
        .on_click(on_click)
}

/// Small colored status dot + label.
pub fn status_pill(label: impl Into<SharedString>, color: gpui::Hsla) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .gap_1p5()
        .text_xs()
        .child(div().size_2().rounded_full().bg(color))
        .child(label.into())
}
