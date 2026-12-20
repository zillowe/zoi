//! The installer's controls, drawn as the mockups draw them: buttons, radio
//! cards, check boxes, switches, summary tiles, panels and badges.
//!
//! They are plain elements built here rather than library components, so
//! their sizes and colours are exactly the design's. Each clickable one
//! has an element id (tests click it by id) and an accessible role and
//! label.

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, ClickEvent, Div, ElementId, Hsla, InteractiveElement,
    IntoElement, ParentElement, Role, SharedString, Stateful,
    StatefulInteractiveElement, Styled, TestSupportExt as _, Toggled, Window,
    div, px, relative
};

use crate::theme;

/// A click handler.
pub type OnClick = Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>;

/// An icon of `size` pixels in `color`.
pub fn icon(name: IconName, size: f32, color: Hsla) -> Icon {
    Icon::new(name).size(px(size)).text_color(color)
}

/// A horizontal flex box.
pub fn row() -> Div {
    div().flex().flex_row()
}

/// A vertical flex box.
pub fn column() -> Div {
    div().flex().flex_col()
}

/// What a button looks like.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// The main action: filled with the primary colour.
    Primary,
    /// Other actions: a card with a border.
    Secondary,
    /// Minor actions: text only.
    Ghost,
    /// An action that erases: filled red.
    Danger
}

/// A button.
#[derive(IntoElement)]
pub struct Button {
    /// Its element id.
    id: ElementId,
    /// Its text.
    label: SharedString,
    /// How it looks.
    kind: Kind,
    /// An icon before the label.
    icon: Option<IconName>,
    /// An icon after the label.
    icon_after: Option<IconName>,
    /// It cannot be clicked.
    disabled: bool,
    /// Fills the width it is given, label centred.
    full_width: bool,
    /// What a click does.
    on_click: Option<OnClick>
}

/// A button with `label`.
pub fn button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>
) -> Button {
    Button {
        id: id.into(),
        label: label.into(),
        kind: Kind::Secondary,
        icon: None,
        icon_after: None,
        disabled: false,
        full_width: false,
        on_click: None
    }
}

impl Button {
    /// Looks like `kind`.
    #[must_use]
    pub fn kind(mut self, kind: Kind) -> Self {
        self.kind = kind;
        self
    }

    /// The main action.
    #[must_use]
    pub fn primary(self) -> Self {
        self.kind(Kind::Primary)
    }

    /// An action that erases.
    #[must_use]
    pub fn danger(self) -> Self {
        self.kind(Kind::Danger)
    }

    /// A text-only action.
    #[must_use]
    pub fn ghost(self) -> Self {
        self.kind(Kind::Ghost)
    }

    /// With `icon` before the label.
    #[must_use]
    pub fn icon(mut self, icon: IconName) -> Self {
        self.icon = Some(icon);
        self
    }

    /// With `icon` after the label.
    #[must_use]
    pub fn icon_after(mut self, icon: IconName) -> Self {
        self.icon_after = Some(icon);
        self
    }

    /// Cannot be clicked when `disabled`.
    #[must_use]
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Fills its width.
    #[must_use]
    pub fn full_width(mut self) -> Self {
        self.full_width = true;
        self
    }

    /// Runs `handler` when clicked.
    #[must_use]
    pub fn on_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static
    ) -> Self {
        self.on_click = Some(Box::new(handler));
        self
    }
}

impl RenderOnce for Button {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let (bg, border, fg, hover) = match self.kind {
            Kind::Primary => (
                theme::primary(),
                theme::primary(),
                theme::white(),
                theme::primary_tint(0.85)
            ),
            Kind::Secondary => (
                theme::card(),
                theme::border(),
                theme::foreground(),
                theme::secondary()
            ),
            Kind::Ghost => (
                gpui_kit::transparent_black(),
                gpui_kit::transparent_black(),
                theme::secondary_foreground(),
                theme::card()
            ),
            Kind::Danger => (
                theme::destructive(),
                theme::destructive(),
                theme::white(),
                theme::destructive_tint(0.85)
            )
        };
        let disabled = self.disabled;
        let mut element = div()
            .id(self.id)
            .role(Role::Button)
            .aria_label(self.label.clone())
            .h(px(36.))
            .px(px(16.))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.))
            .flex_shrink_0()
            .rounded(theme::radius())
            .border_1()
            .border_color(border)
            .bg(bg)
            .text_color(fg)
            .text_size(px(13.5))
            .font_weight(theme::semibold())
            .when(self.full_width, |b| b.w_full().justify_center())
            .when(disabled, |b| b.opacity(0.45))
            .when(!disabled, |b| {
                b.cursor_pointer().hover(move |s| s.bg(hover))
            })
            .when_some(self.icon, |b, name| b.child(icon(name, 15., fg)))
            .child(self.label)
            .when_some(self.icon_after, |b, name| b.child(icon(name, 16., fg)));
        if let Some(handler) = self.on_click.filter(|_| !disabled) {
            element = element.on_click(handler);
        }
        element.test_support()
    }
}

/// A radio card: a dot, a title and a description, outlined in the
/// primary colour when `selected`.
#[derive(IntoElement)]
pub struct RadioCard {
    /// Its element id.
    id: ElementId,
    /// Its title.
    title: SharedString,
    /// What choosing it means.
    description: SharedString,
    /// It is the one chosen.
    selected: bool,
    /// What a click does.
    on_click: Option<OnClick>
}

/// A radio card `id` with `title` and `description`.
pub fn radio_card(
    id: impl Into<ElementId>,
    title: impl Into<SharedString>,
    description: impl Into<SharedString>,
    selected: bool
) -> RadioCard {
    RadioCard {
        id: id.into(),
        title: title.into(),
        description: description.into(),
        selected,
        on_click: None
    }
}

impl RadioCard {
    /// Runs `handler` when the card is clicked.
    #[must_use]
    pub fn on_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static
    ) -> Self {
        self.on_click = Some(Box::new(handler));
        self
    }
}

impl RenderOnce for RadioCard {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let title = self.title;
        let description = self.description;
        let selected = self.selected;
        let card = div()
            .id(self.id)
            .role(Role::RadioButton)
            .aria_label(title.clone())
            .aria_toggled(if selected {
                Toggled::True
            } else {
                Toggled::False
            })
            .flex()
            .flex_row()
            .items_start()
            .gap(px(12.))
            .px(px(14.))
            .py(px(10.))
            .rounded(theme::radius())
            .cursor_pointer()
            .when(selected, |c| {
                c.bg(theme::primary_tint(0.08))
                    .border(px(1.5))
                    .border_color(theme::primary())
            })
            .when(!selected, |c| {
                c.bg(theme::card())
                    .border_1()
                    .border_color(theme::outline())
                    .hover(|s| s.border_color(theme::outline_hover()))
            })
            .child(radio_dot(selected))
            .child(
                column()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .text_size(px(13.5))
                            .font_weight(theme::semibold())
                            .child(title)
                    )
                    .when(!description.is_empty(), |c| {
                        c.child(
                            div()
                                .mt(px(2.))
                                .text_size(px(12.5))
                                .text_color(theme::muted_foreground())
                                .child(description)
                        )
                    })
            );
        let card = match self.on_click {
            Some(handler) => card.on_click(handler),
            None => card
        };
        card.test_support()
    }
}

/// The dot of a radio button.
pub fn radio_dot(selected: bool) -> Div {
    div()
        .mt(px(1.))
        .size(px(18.))
        .flex_shrink_0()
        .rounded_full()
        .border(px(1.5))
        .border_color(if selected {
            theme::primary()
        } else {
            theme::control_ring()
        })
        .flex()
        .items_center()
        .justify_center()
        .when(selected, |d| {
            d.child(div().size(px(8.)).rounded_full().bg(theme::primary()))
        })
}

/// A check box with a title and a description.
pub fn check_row(
    id: impl Into<ElementId>,
    title: impl Into<SharedString>,
    description: impl Into<SharedString>,
    checked: bool
) -> Stateful<Div> {
    let title = title.into();
    let description: SharedString = description.into();
    div()
        .id(id)
        .role(Role::CheckBox)
        .aria_label(title.clone())
        .aria_toggled(if checked {
            Toggled::True
        } else {
            Toggled::False
        })
        .flex()
        .flex_row()
        .items_start()
        .gap(px(10.))
        .cursor_pointer()
        .text_size(px(13.5))
        .child(check_box(checked))
        .child(
            column()
                .min_w_0()
                .child(div().font_weight(theme::semibold()).child(title))
                .when(!description.is_empty(), |c| {
                    c.child(
                        div()
                            .text_size(px(12.5))
                            .text_color(theme::muted_foreground())
                            .child(description)
                    )
                })
        )
}

/// A check box's box.
pub fn check_box(checked: bool) -> Div {
    div()
        .mt(px(1.))
        .size(px(18.))
        .flex_shrink_0()
        .rounded(px(5.))
        .border(px(1.5))
        .flex()
        .items_center()
        .justify_center()
        .when(checked, |b| {
            b.bg(theme::primary())
                .border_color(theme::primary())
                .child(icon(IconName::Check, 12., theme::white()))
        })
        .when(!checked, |b| b.border_color(theme::control_ring()))
}

/// A switch.
pub fn switch(
    id: impl Into<ElementId>,
    label: &str,
    on: bool
) -> Stateful<Div> {
    div()
        .id(id)
        .role(Role::Switch)
        .aria_label(SharedString::from(label.to_string()))
        .aria_toggled(if on { Toggled::True } else { Toggled::False })
        .w(px(36.))
        .h(px(20.))
        .flex_shrink_0()
        .rounded_full()
        .cursor_pointer()
        .bg(if on {
            theme::primary()
        } else {
            theme::secondary()
        })
        .relative()
        .child(
            div()
                .absolute()
                .top(px(2.))
                .left(if on { px(18.) } else { px(2.) })
                .size(px(16.))
                .rounded_full()
                .bg(if on {
                    theme::white()
                } else {
                    gpui_kit::rgb(0x00cf_d0da).into()
                })
        )
}

/// A card: the card colour, rounded, faintly outlined.
pub fn panel() -> Div {
    div()
        .bg(theme::card())
        .rounded(theme::radius())
        .border_1()
        .border_color(theme::outline())
}

/// A section heading: small, upper case, muted.
pub fn section_title(text: &str) -> Div {
    div()
        .text_size(px(11.))
        .font_weight(theme::heading())
        .text_color(theme::muted_foreground())
        .mb(px(7.))
        .child(text.to_uppercase())
}

/// A field's label.
pub fn label(text: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(12.5))
        .font_weight(theme::semibold())
        .text_color(theme::secondary_foreground())
        .child(text.into())
}

/// A hint under a field.
pub fn hint(text: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(12.5))
        .text_color(theme::muted_foreground())
        .child(text.into())
}

/// A field: a label above `control`.
pub fn field(text: impl Into<SharedString>, control: impl IntoElement) -> Div {
    column().gap(px(6.)).child(label(text)).child(control)
}

/// An error line, with an icon.
pub fn error_line(
    id: impl Into<ElementId>,
    text: impl Into<SharedString>
) -> impl IntoElement {
    let text = text.into();
    div()
        .id(id)
        .role(Role::Status)
        .aria_label(text.clone())
        .flex()
        .flex_row()
        .items_start()
        .gap(px(6.))
        .text_size(px(12.5))
        .text_color(theme::error_text())
        .child(div().mt(px(1.)).child(icon(
            IconName::CircleX,
            14.,
            theme::error_text()
        )))
        .child(div().flex_1().child(text))
        .test_support()
}

/// A line with an icon in `color`.
pub fn note_line(
    name: IconName,
    color: Hsla,
    text: impl Into<SharedString>
) -> Div {
    row()
        .items_start()
        .gap(px(6.))
        .text_size(px(12.5))
        .text_color(color)
        .child(div().mt(px(1.)).child(icon(name, 14., color)))
        .child(div().flex_1().child(text.into()))
}

/// How a badge or tag is coloured.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    /// Grey.
    Neutral,
    /// Orange: required.
    Warning,
    /// Red: erased or formatted.
    Danger,
    /// Purple: new.
    New
}

impl Tone {
    /// The background and text colours.
    fn colors(self) -> (Hsla, Hsla) {
        match self {
            Self::Neutral => {
                (theme::secondary(), theme::secondary_foreground())
            }
            Self::Warning => (theme::warning_tint(0.16), theme::warning_text()),
            Self::Danger => {
                (theme::destructive_tint(0.18), theme::error_text())
            }
            Self::New => {
                (theme::primary_tint(0.2), gpui_kit::rgb(0x00b4_b2ff).into())
            }
        }
    }
}

/// A rounded badge (`Required`, `sudo`).
pub fn badge(text: impl Into<SharedString>, tone: Tone) -> Div {
    let (bg, fg) = tone.colors();
    div()
        .flex_shrink_0()
        .px(px(6.))
        .py(px(1.))
        .rounded_full()
        .bg(bg)
        .text_color(fg)
        .text_size(px(10.5))
        .font_weight(theme::heading())
        .child(text.into())
}

/// A square tag (`ERASE`, `FORMAT btrfs`, `keep`).
pub fn tag(text: impl Into<SharedString>, tone: Tone) -> Div {
    let (bg, fg) = tone.colors();
    div()
        .flex_shrink_0()
        .px(px(6.))
        .py(px(1.))
        .rounded(px(4.))
        .bg(bg)
        .text_color(fg)
        .text_size(px(10.5))
        .font_weight(gpui_kit::FontWeight::BOLD)
        .child(text.into())
}

/// A keyboard-key-like inline code (`nvme0n1`).
pub fn kbd(text: impl Into<SharedString>) -> Div {
    div()
        .px(px(5.))
        .py(px(1.))
        .rounded(px(4.))
        .bg(theme::secondary())
        .text_color(theme::secondary_foreground())
        .text_size(px(12.))
        .font_family(theme::mono())
        .child(text.into())
}

/// A bar filled to `fraction` (0 to 1) in `color`, `height` pixels high.
pub fn meter(fraction: f32, color: Hsla, height: f32) -> Div {
    div()
        .h(px(height))
        .w_full()
        .rounded_full()
        .bg(theme::secondary())
        .overflow_hidden()
        .child(
            div()
                .h_full()
                .rounded_full()
                .bg(color)
                .w(relative(fraction.clamp(0., 1.)))
        )
}

/// An icon in a rounded well, as tiles and disk cards have.
pub fn icon_well(name: IconName, size: f32, well: Hsla, color: Hsla) -> Div {
    div()
        .size(px(size))
        .flex_shrink_0()
        .rounded(theme::radius())
        .bg(well)
        .flex()
        .items_center()
        .justify_center()
        .child(icon(name, size * 0.56, color))
}

/// A summary tile of the hub: an icon, a title and the current value;
/// outlined orange with a "Required" badge when `required`.
pub fn tile(
    id: impl Into<ElementId>,
    name: IconName,
    title: impl Into<SharedString>,
    value: impl Into<SharedString>,
    required: bool
) -> Stateful<Div> {
    let title = title.into();
    let value = value.into();
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(title.clone())
        .aria_description(value.clone())
        .relative()
        .flex()
        .flex_row()
        .items_start()
        .gap(px(12.))
        .px(px(12.))
        .py(px(9.))
        .min_w_0()
        .rounded(theme::radius())
        .bg(theme::card())
        .border_1()
        .cursor_pointer()
        .when(required, |t| t.border_color(theme::warning_tint(0.55)))
        .when(!required, |t| {
            t.border_color(theme::outline())
                .hover(|s| s.border_color(theme::outline_hover()))
        })
        .child(if required {
            icon_well(name, 32., theme::warning_tint(0.14), theme::warning())
        } else {
            icon_well(name, 32., theme::secondary(), theme::icon_tint())
        })
        .child(
            column()
                .flex_1()
                .min_w_0()
                .when(required, |c| c.pr(px(72.)))
                .child(
                    div()
                        .text_size(px(13.5))
                        .font_weight(theme::semibold())
                        .truncate()
                        .child(title)
                )
                .child(
                    div()
                        .mt(px(2.))
                        .text_size(px(12.5))
                        .text_color(if required {
                            theme::warning_text()
                        } else {
                            theme::muted_foreground()
                        })
                        .truncate()
                        .child(value)
                )
        )
        .when(required, |t| {
            t.child(
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .right(px(12.))
                    .flex()
                    .items_center()
                    .child(badge("Required", Tone::Warning))
            )
        })
}

/// A list row: `text` on the left, `meta` muted on the right; tinted with
/// a bar on the left when `selected`.
pub fn list_row(
    id: impl Into<ElementId>,
    text: impl Into<SharedString>,
    meta: impl Into<SharedString>,
    selected: bool
) -> Stateful<Div> {
    let text = text.into();
    div()
        .id(id)
        .role(Role::ListItem)
        .aria_label(text.clone())
        .aria_selected(selected)
        .flex()
        .flex_row()
        .justify_between()
        .items_center()
        .gap(px(8.))
        .px(px(12.))
        .py(px(8.))
        .text_size(px(13.5))
        .border_b_1()
        .border_color(theme::separator())
        .cursor_pointer()
        .when(selected, |r| {
            r.bg(theme::primary_tint(0.16))
                .text_color(theme::white())
                .border_l(px(3.))
                .border_color(theme::primary())
                .pl(px(9.))
        })
        .when(!selected, |r| r.hover(|s| s.bg(theme::primary_tint(0.06))))
        .child(div().truncate().child(text))
        .child(
            div()
                .flex_shrink_0()
                .text_size(px(12.5))
                .text_color(theme::muted_foreground())
                .child(meta.into())
        )
}

/// An information box: an icon and text in a panel.
pub fn info_box(text: impl Into<SharedString>) -> Div {
    panel()
        .px(px(14.))
        .py(px(12.))
        .flex()
        .flex_row()
        .items_start()
        .gap(px(10.))
        .child(icon(IconName::Info, 16., theme::link()))
        .child(
            div()
                .flex_1()
                .text_size(px(13.))
                .text_color(theme::muted_foreground())
                .child(text.into())
        )
}

/// A box of warnings (orange) or errors (red), one line each.
pub fn findings_box(
    id: impl Into<ElementId>,
    title: &str,
    lines: &[String],
    error: bool
) -> impl IntoElement {
    let (tint, outline, color, name) = if error {
        (
            theme::destructive_tint(0.08),
            theme::destructive_tint(0.45),
            theme::error_text(),
            IconName::CircleX
        )
    } else {
        (
            theme::warning_tint(0.06),
            theme::warning_tint(0.4),
            theme::warning_text(),
            IconName::TriangleAlert
        )
    };
    let title = SharedString::from(title.to_string());
    div()
        .id(id)
        .role(Role::Status)
        .aria_label(title.clone())
        .aria_description(SharedString::from(lines.join("\n")))
        .rounded(theme::radius())
        .bg(tint)
        .border_1()
        .border_color(outline)
        .px(px(14.))
        .py(px(10.))
        .flex()
        .flex_col()
        .gap(px(4.))
        .child(
            row()
                .items_center()
                .gap(px(8.))
                .text_size(px(13.))
                .font_weight(theme::heading())
                .text_color(color)
                .child(icon(name, 15., color))
                .child(title)
        )
        .children(lines.iter().map(|line| {
            div()
                .pl(px(23.))
                .text_size(px(12.5))
                .text_color(theme::foreground())
                .child(line.clone())
        }))
        .test_support()
}

/// `element` as an [`AnyElement`].
pub fn any(element: impl IntoElement) -> AnyElement {
    element.into_any_element()
}
