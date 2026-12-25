//! The installer's controls: Napled's buttons, check boxes, switches, badges,
//! radio cards and alerts, and what it has no component for, drawn in its
//! colours: summary tiles, lists and panels.
//!
//! Each clickable one has an element id (tests click it by id) and an
//! accessible role and label.

use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, Context, Div, ElementId, Hsla, InteractiveElement,
    IntoElement, ParentElement, Role, SharedString, Stateful,
    StatefulInteractiveElement, Styled, TestSupportExt as _, Window, div, px,
    relative
};
use napled::prelude::{
    Alert, AlertVariant, Badge, BadgeVariant, Button, Checkbox, IconWell,
    RadioGroup, RadioItem, Switch
};

use crate::app::Installer;
use crate::theme;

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

/// `element`, reached with Tab, and outlined while it has the keyboard's
/// focus. Enter and Space click it.
pub fn reachable<E: InteractiveElement>(element: E) -> E {
    element.tab_index(0).focus_visible(|s| {
        s.border_color(theme::ring()).bg(theme::primary_tint(0.18))
    })
}

/// [`reachable`] for text without a border, underlined instead.
pub fn reachable_text<E: InteractiveElement>(element: E) -> E {
    element
        .tab_index(0)
        .focus_visible(|s| s.text_color(theme::strong()).underline())
}

/// A button with `label`: Napled's, with an outline until it is given
/// another look.
pub fn button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>
) -> Button {
    Button::new(id).label(label).outline()
}

/// A choice for [`choices`]: its title, and what choosing it means.
pub fn choice(
    title: impl Into<SharedString>,
    description: impl Into<SharedString>
) -> RadioItem {
    RadioItem::new(title).description(description)
}

/// Cards of which one is chosen, each with what it stands for. Tab goes to
/// the chosen one, and the arrow keys from there to the others.
///
/// They are below each other; [`columns`] puts them beside each other. The
/// element id of each is that of the group and its number.
pub fn choices<T: Clone + 'static>(
    id: &'static str,
    about: &'static str,
    items: Vec<(T, RadioItem)>,
    chosen: impl Fn(&T) -> bool,
    on_choice: impl Fn(&mut Installer, T, &mut Context<Installer>) + 'static,
    cx: &Context<Installer>
) -> RadioGroup {
    let selected = items.iter().position(|(value, _)| chosen(value));
    let (values, items): (Vec<T>, Vec<RadioItem>) = items.into_iter().unzip();
    items
        .into_iter()
        .fold(RadioGroup::new(id), RadioGroup::item)
        .aria_label(about)
        .cards()
        .selected(selected)
        .on_change(cx.listener(move |this, at: &usize, _, cx| {
            if let Some(value) = values.get(*at) {
                on_choice(this, value.clone(), cx);
            }
        }))
}

/// `group` with its cards in `count` columns.
pub fn columns(group: RadioGroup, count: u16) -> RadioGroup {
    group.grid().grid_cols(count)
}

/// What a change of a check box or a switch does.
type OnChange = Rc<dyn Fn(&bool, &mut Window, &mut App) + 'static>;

/// A check box with a title and a description.
#[derive(IntoElement)]
pub struct CheckRow {
    /// The check box's element id.
    id: ElementId,
    /// Its title.
    title: SharedString,
    /// What checking it means.
    description: SharedString,
    /// It is checked.
    checked: bool,
    /// What a change does.
    on_change: Option<OnChange>
}

/// The check box `id` with a title and a description.
pub fn check_row(
    id: impl Into<ElementId>,
    title: impl Into<SharedString>,
    description: impl Into<SharedString>,
    checked: bool
) -> CheckRow {
    CheckRow {
        id: id.into(),
        title: title.into(),
        description: description.into(),
        checked,
        on_change: None
    }
}

impl CheckRow {
    /// Runs `handler` when it is checked or unchecked.
    #[must_use]
    pub fn on_change(
        mut self,
        handler: impl Fn(&bool, &mut Window, &mut App) + 'static
    ) -> Self {
        self.on_change = Some(Rc::new(handler));
        self
    }
}

impl RenderOnce for CheckRow {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let checked = self.checked;
        let mut mark = Checkbox::new(self.id.clone())
            .checked(checked)
            .aria_label(self.title.clone());
        // The text beside it can be pressed as well.
        let mut words = column()
            .id(ElementId::from((self.id, "text")))
            .min_w_0()
            .cursor_pointer()
            .child(div().font_weight(theme::semibold()).child(self.title))
            .when(!self.description.is_empty(), |c| {
                c.child(
                    div()
                        .text_size(px(12.5))
                        .text_color(theme::muted_foreground())
                        .child(self.description)
                )
            });
        if let Some(handler) = self.on_change {
            let same = handler.clone();
            mark = mark.on_change(move |on, window, cx| same(on, window, cx));
            words = words.on_click(move |_, window, cx| {
                handler(&!checked, window, cx);
            });
        }
        row()
            .items_start()
            .gap(px(10.))
            .text_size(px(13.5))
            .child(div().mt(px(2.)).child(mark))
            .child(words)
    }
}

/// A switch.
pub fn switch(id: impl Into<ElementId>, label: &str, on: bool) -> Switch {
    Switch::new(id).aria_label(label.to_string()).checked(on)
}

/// A card: the card colour, rounded, faintly outlined.
pub fn panel() -> Div {
    div()
        .bg(theme::card())
        .rounded(theme::radius())
        .border_1()
        .border_color(theme::hairline())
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
    /// What Napled calls it.
    fn variant(self) -> BadgeVariant {
        match self {
            Self::Neutral => BadgeVariant::Secondary,
            Self::Warning => BadgeVariant::Warning,
            Self::Danger => BadgeVariant::Destructive,
            Self::New => BadgeVariant::Info
        }
    }
}

/// A rounded badge (`Required`, `sudo`).
pub fn badge(text: impl Into<SharedString>, tone: Tone) -> Badge {
    Badge::new(text).variant(tone.variant())
}

/// A square tag (`ERASE`, `FORMAT btrfs`, `keep`).
pub fn tag(text: impl Into<SharedString>, tone: Tone) -> Badge {
    badge(text, tone).rounded(px(4.))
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
    reachable(div().id(id))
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
            t.border_color(theme::hairline())
                .hover(|s| s.border_color(theme::outline_hover()))
        })
        .child(
            IconWell::new(name)
                .when(required, |well| well.color(theme::warning()))
        )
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
        .border_color(theme::hairline())
        .cursor_pointer()
        .when(selected, |r| {
            r.bg(theme::primary_tint(0.16))
                .text_color(theme::strong())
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
                .min_w_0()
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
    let (variant, name) = if error {
        (AlertVariant::Destructive, IconName::CircleX)
    } else {
        (AlertVariant::Warning, IconName::TriangleAlert)
    };
    div()
        .id(id)
        .aria_description(SharedString::from(lines.join("\n")))
        .child(
            Alert::new("alert", title.to_string())
                .variant(variant)
                .icon(name)
                .children(lines.iter().map(|line| {
                    div()
                        .text_size(px(12.5))
                        .text_color(theme::foreground())
                        .child(line.clone())
                }))
        )
        .test_support()
}

/// `element` as an [`AnyElement`].
pub fn any(element: impl IntoElement) -> AnyElement {
    element.into_any_element()
}
