//! What the pages are made of. Each thing that can be pressed has an element
//! id (tests press it by that), a role and a label for screen readers, and a
//! place in the Tab order: Napled's have all of that.

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Div, ElementId, FontWeight, Hsla, IntoElement, ParentElement,
    Role, SharedString, Styled, TestSupportExt as _, div, px
};
use napled::prelude::{Alert, AlertVariant, CopyButton};

use crate::theme;
use crate::words::Trouble;

/// An icon of `size` pixels in `color`.
pub fn icon(name: IconName, size: f32, color: Hsla) -> Icon {
    Icon::new(name)
        .size(px(size))
        .flex_shrink_0()
        .text_color(color)
}

/// A row.
pub fn row() -> Div {
    div().flex().flex_row().items_center()
}

/// A column.
pub fn column() -> Div {
    div().flex().flex_col()
}

/// Text of `size` pixels in `color`.
pub fn text(content: impl Into<SharedString>, size: f32, color: Hsla) -> Div {
    div()
        .text_size(px(size))
        .text_color(color)
        .child(content.into())
}

/// Text that is less important than what is around it.
pub fn muted(content: impl Into<SharedString>) -> Div {
    text(content, 14.5, theme::palette().muted_foreground)
}

/// A heading.
pub fn heading(
    id: impl Into<ElementId>,
    content: impl Into<SharedString>,
    size: f32
) -> impl IntoElement {
    let content = content.into();
    text(content.clone(), size, theme::palette().accent_foreground)
        .id(id)
        .role(Role::Heading)
        .aria_label(content)
        .font_weight(FontWeight::SEMIBOLD)
        .line_height(px(size * 1.2))
        .when_some(theme::display(), Styled::font_family)
        .test_support()
}

/// The heading of a part of a page.
pub fn label(content: impl Into<SharedString>) -> Div {
    text(content, 14., theme::palette().foreground)
        .font_weight(FontWeight::MEDIUM)
}

/// Something that was checked and is good.
pub fn good(
    id: impl Into<ElementId>,
    content: impl Into<SharedString>
) -> AnyElement {
    let content = content.into();
    row()
        .id(id)
        .role(Role::Label)
        .aria_label(content.clone())
        .gap(px(10.))
        .child(icon(
            IconName::CircleCheck,
            18.,
            theme::palette().success_text
        ))
        .child(text(content, 15., theme::palette().foreground))
        .test_support()
        .into_any_element()
}

/// `thing`, which tests find by `id`.
pub fn found(id: impl Into<ElementId>, thing: impl IntoElement) -> AnyElement {
    div()
        .id(id)
        .w_full()
        .child(thing)
        .test_support()
        .into_any_element()
}

/// A notice: a heading and a line about it.
pub fn notice(
    id: impl Into<ElementId>,
    title: impl Into<SharedString>,
    line: impl Into<SharedString>,
    variant: AlertVariant
) -> AnyElement {
    let id = id.into();
    found(id.clone(), alert(id, title, line, variant))
}

/// A [`notice`] that more is added to.
pub fn alert(
    id: impl Into<ElementId>,
    title: impl Into<SharedString>,
    line: impl Into<SharedString>,
    variant: AlertVariant
) -> Alert {
    Alert::new(id, title)
        .icon(match variant {
            AlertVariant::Warning | AlertVariant::Destructive => {
                IconName::TriangleAlert
            }
            AlertVariant::Success => IconName::CircleCheck,
            AlertVariant::Default | AlertVariant::Info => IconName::Info
        })
        .description(line)
        .variant(variant)
}

/// Something that went wrong, with what the program would tell its makers.
pub fn trouble(id: impl Into<ElementId>, trouble: &Trouble) -> AnyElement {
    let id = id.into();
    let alert = alert(
        id.clone(),
        trouble.title.clone(),
        trouble.text.clone(),
        AlertVariant::Destructive
    )
    .when_some(trouble.detail.clone(), |alert, detail| {
        alert.child(
            text(detail, 12.5, theme::palette().muted_foreground)
                .font_family(theme::mono())
                .mt(px(4.))
        )
    });
    found(id, alert)
}

/// A checksum with its name and a button to copy it.
pub fn checksum(name: &'static str, sum: &str) -> AnyElement {
    // In pieces, which wrap and are compared more easily.
    let pieces: Vec<&str> = sum
        .as_bytes()
        .chunks(16)
        .filter_map(|piece| std::str::from_utf8(piece).ok())
        .collect();
    row()
        .items_start()
        .gap(px(12.))
        .child(label(name).w(px(76.)).flex_shrink_0())
        .child(
            text(pieces.join(" "), 12.5, theme::palette().muted_foreground)
                .font_family(theme::mono())
                .flex_1()
                .min_w_0()
        )
        .child(
            CopyButton::new(name, sum.to_string())
                .aria_label(format!("Copy {name}"))
        )
        .into_any_element()
}
