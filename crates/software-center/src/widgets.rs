//! The controls, drawn as the design has them. Each that can be pressed has
//! an element id (tests press it by that), a role and a label for screen
//! readers, and a place in the Tab order.

use std::path::PathBuf;

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::component::scroll::{Scrollbar, ScrollbarMode};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, Div, ElementId, Hsla, InteractiveElement, IntoElement,
    ObjectFit, ParentElement, Pixels, RenderOnce, ScrollHandle, SharedString,
    StatefulInteractiveElement, Styled, Window, div, img, px
};
use napled::prelude::{
    Alert, AlertVariant, Button, ButtonVariant, CommandSnippet, IconWell,
    ItemGroup, Link, Size, Toggle, ToggleGroup
};

use crate::model::{Category, Kind, Software};
use crate::theme;

/// The corners of cards and lists.
const CORNER: Pixels = px(12.);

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

/// A column in a dialog that scrolls once it is too tall. Its scrollbar is
/// always there then: what is asked about must not look like all there is.
#[derive(IntoElement)]
pub struct Scrolling {
    /// Its element id.
    id: ElementId,
    /// How tall it can be, in pixels.
    tallest: f32,
    /// What is in it.
    parts: Vec<AnyElement>
}

/// A [`Scrolling`] column that is at most `tallest` pixels tall.
pub fn scrolling(id: impl Into<ElementId>, tallest: f32) -> Scrolling {
    Scrolling {
        id: id.into(),
        tallest,
        parts: Vec::new()
    }
}

impl ParentElement for Scrolling {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.parts.extend(elements);
    }
}

impl RenderOnce for Scrolling {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let bar = ElementId::from((self.id.clone(), "bar"));
        let handle = window
            .use_keyed_state(bar.clone(), cx, |_, _| ScrollHandle::new())
            .read(cx)
            .clone();
        div()
            .relative()
            .flex_shrink_0()
            .child(
                div()
                    .id(self.id)
                    .max_h(px(self.tallest))
                    .overflow_y_scroll()
                    .track_scroll(&handle)
                    // Beside the scrollbar.
                    .child(column().pr(px(14.)).children(self.parts))
            )
            .child(
                div().absolute().inset_0().child(
                    Scrollbar::vertical(&handle)
                        .id(bar)
                        .mode(ScrollbarMode::Always)
                        .viewport_from_layout()
                )
            )
    }
}

/// Text of `size` pixels in `color`.
pub fn text(content: impl Into<SharedString>, size: f32, color: Hsla) -> Div {
    div()
        .text_size(px(size))
        .text_color(color)
        .child(content.into())
}

/// A page's heading.
pub fn heading(content: impl Into<SharedString>, size: f32) -> Div {
    text(content, size, theme::strong())
        .font_weight(theme::semibold())
        .line_height(px(size * 1.18))
        .when_some(theme::display(), gpui_kit::Styled::font_family)
}

/// What a button looks like.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Look {
    /// The main thing to do.
    Primary,
    /// Something else to do.
    Plain,
    /// Something that takes away.
    Danger,
    /// The small round button of a card: get it.
    Get,
    /// The small round button of a card: it is here.
    Open,
    /// The small round button of a card: there is a newer one.
    Update,
    /// In the colours of a picture: its background and its text.
    Tinted(Hsla, Hsla)
}

/// A button with `label`.
pub fn button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    look: Look
) -> Button {
    let button = Button::new(id).label(label);
    // The buttons of cards are small and round.
    let round = |button: Button| button.size(Size::Sm).rounded_full();
    match look {
        Look::Primary => button,
        Look::Plain => button.outline(),
        Look::Danger => button.destructive(),
        Look::Get => round(button)
            .bg(theme::tint(if theme::is_dark() { 0.22 } else { 0.12 }))
            .text_color(theme::link()),
        Look::Open => round(button.secondary()),
        Look::Update => round(button),
        Look::Tinted(bg, fg) => button.bg(bg).text_color(fg)
    }
}

/// A square button with only an icon; `label` says what it does.
pub fn icon_button(
    id: impl Into<ElementId>,
    name: IconName,
    label: &str
) -> Button {
    Button::new(id)
        .outline()
        .bg(theme::background())
        .icon(name)
        .aria_label(label.to_string())
}

/// A link.
pub fn link(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Link {
    Link::new(id, label).text_size(px(14.))
}

/// A link that screen readers read as `says`, where its text is too short
/// to be understood without what is around it.
pub fn short_link(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    says: impl Into<SharedString>
) -> Button {
    Button::new(id)
        .variant(ButtonVariant::Link)
        .size(Size::Xs)
        .label(label)
        .aria_label(says)
        .h(px(20.))
        .px(px(0.))
}

/// A card.
pub fn panel() -> Div {
    div()
        .bg(theme::card())
        .rounded(CORNER)
        .border_1()
        .border_color(theme::hairline())
}

/// A list: rows between hairlines, in a card.
pub fn list(rows: Vec<AnyElement>) -> ItemGroup {
    ItemGroup::new()
        .lines()
        .rounded(CORNER)
        .overflow_hidden()
        .children(rows)
}

/// `items` in `columns` columns of the same width.
pub fn grid(columns: usize, gap: f32, items: Vec<AnyElement>) -> Div {
    let mut rows: Vec<Div> = Vec::new();
    let mut items = items.into_iter().peekable();
    while items.peek().is_some() {
        let mut line = div().flex().flex_row().gap(px(gap));
        for _ in 0..columns {
            line = line.child(
                div()
                    .flex_1()
                    .min_w_0()
                    // An empty cell keeps the last row's width.
                    .children(items.next())
            );
        }
        rows.push(line);
    }
    column().gap(px(gap)).children(rows)
}

/// The colour a category is known by.
pub fn category_color(category: Category) -> Hsla {
    let rgb = match category {
        Category::Create => 0x00e0_559a,
        Category::Media => 0x009b_6bff,
        Category::Develop => 0x0000_ced1,
        Category::Internet => 0x004a_9dff,
        Category::Office => 0x00ff_9b3d,
        Category::Games => 0x004c_c26a,
        Category::Education => 0x00e3_b341,
        Category::System => 0x007d_8cff,
        Category::Utilities => 0x00a0_a4b8
    };
    gpui_kit::rgb(rgb).into()
}

/// The icon of a category.
pub fn category_icon(category: Category) -> IconName {
    match category {
        Category::Create => IconName::Paintbrush,
        Category::Media => IconName::Play,
        Category::Develop => IconName::CodeXml,
        Category::Internet => IconName::Globe,
        Category::Office => IconName::FileText,
        Category::Games => IconName::Gamepad2,
        Category::Education => IconName::GraduationCap,
        Category::System => IconName::Cpu,
        Category::Utilities => IconName::Wrench
    }
}

/// An icon on a tint of `color`, `size` pixels large.
pub fn well(name: IconName, size: f32, color: Hsla) -> IconWell {
    IconWell::new(name)
        .color(color)
        .size(px(size))
        .rounded(px((size * 0.24).max(8.)))
}

/// The icon of `software`: its own when `file` is here, else one for what
/// sort of software it is.
pub fn software_icon(
    software: &Software,
    file: Option<PathBuf>,
    size: f32
) -> AnyElement {
    let color = software
        .categories
        .first()
        .map_or_else(theme::primary, |c| category_color(*c));
    let name = match software.kind {
        Kind::App => IconName::AppWindow,
        Kind::Tool => IconName::Terminal,
        Kind::Library => IconName::Package
    };
    match file {
        Some(path) => img(path)
            .size(px(size))
            .flex_shrink_0()
            .object_fit(ObjectFit::Contain)
            .with_fallback(move || well(name, size, color).into_any_element())
            .into_any_element(),
        None => well(name, size, color).into_any_element()
    }
}

/// A rounded filter (`Apps`, `Terminal tools`), or one of some [`pills`].
pub fn pill(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    on: bool
) -> Toggle {
    Toggle::new(id)
        .label(label)
        .pressed(on)
        .outline()
        .px(px(14.))
        .rounded_full()
}

/// Pills that belong together: Tab goes to one of them, and the arrow keys
/// from there to the others.
pub fn pills(all: impl IntoIterator<Item = Toggle>) -> ToggleGroup {
    all.into_iter()
        .fold(ToggleGroup::new(), ToggleGroup::toggle)
        .gap(px(6.))
}

/// The ring of one of several choices, for rows that do more than choose:
/// in Napled's group the arrow keys choose at once.
pub fn radio(on: bool) -> Div {
    div().size(px(18.)).flex_shrink_0().rounded_full().map(|r| {
        if on {
            r.border(px(5.))
                .border_color(theme::palette().indicator)
                .bg(theme::on_primary())
        } else {
            r.border_1().border_color(theme::palette().control_border)
        }
    })
}

/// A notice: an icon, a heading and a line about it.
pub fn notice(
    id: impl Into<ElementId>,
    name: IconName,
    title: impl Into<SharedString>,
    line: impl Into<SharedString>,
    warning: bool
) -> Alert {
    Alert::new(id, title)
        .icon(name)
        .description(line)
        .variant(if warning {
            AlertVariant::Warning
        } else {
            AlertVariant::Info
        })
}

/// Something that stays in the terminal: a line about it, and the command,
/// already quoted for a shell, to copy.
pub fn terminal_note(
    id: impl Into<ElementId>,
    line: impl Into<SharedString>,
    command: impl Into<SharedString>
) -> Div {
    column()
        .items_start()
        .gap(px(7.))
        .child(text(line, 13.5, theme::muted_foreground()))
        .child(CommandSnippet::new(id, command))
}

/// Bytes as people read them.
#[must_use]
pub fn size(bytes: u64) -> String {
    let units = ["B", "KB", "MB", "GB", "TB"];
    let mut unit = 0;
    let mut whole = bytes;
    let mut tenths = 0;
    while whole >= 1000 && unit + 1 < units.len() {
        tenths = whole % 1000 / 100;
        whole /= 1000;
        unit += 1;
    }
    let name = units.get(unit).copied().unwrap_or_default();
    if whole < 10 && unit > 1 && tenths > 0 {
        format!("{whole}.{tenths} {name}")
    } else {
        format!("{whole} {name}")
    }
}

#[cfg(test)]
mod tests {
    use super::size;

    #[test]
    fn sizes_are_short() {
        assert_eq!(size(0), "0 B");
        assert_eq!(size(999), "999 B");
        assert_eq!(size(4_600), "4 KB");
        assert_eq!(size(1_693_781), "1.6 MB");
        assert_eq!(size(121_000_000), "121 MB");
        assert_eq!(size(2_000_000_000), "2 GB");
    }
}
