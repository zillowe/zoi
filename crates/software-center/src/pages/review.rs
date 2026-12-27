//! What is read before software is installed or removed: what comes or goes
//! with it, how much that is, what its packages leave to choose, and what
//! Zoi would warn of. It is Zoi's own plan, made in the background.

use gpui_kit::assets::IconName;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, ClipboardItem, Context, Div, InteractiveElement, IntoElement,
    ParentElement, Role, SharedString, Stateful, StatefulInteractiveElement,
    Styled, TestSupportExt as _, px
};
use napled::prelude::{Checkbox, RadioGroup, RadioItem, Spinner};
use zoi_core::types::Scope;

use super::dialogs::{buttons, line, sheet};
use crate::app::{Dialog, Load, Reviewed, SoftwareCenter};
use crate::model::Software;
use crate::plan::{Choice, Offer, Part, Planned};
use crate::theme;
use crate::widgets::{
    Look, button, column, heading, icon, link, row, size, text
};

/// `count` of `what`, in words.
fn counted(count: usize, what: &str) -> String {
    if count == 1 {
        format!("1 other {what}")
    } else {
        format!("{count} other {what}s")
    }
}

/// `names` as a sentence has them ("a, b and c"), not more than a few.
pub fn listed(names: &[String]) -> String {
    /// How many are named.
    const NAMED: usize = 4;
    if names.len() > NAMED + 1 {
        let some = names.get(..NAMED).unwrap_or_default().join(", ");
        return format!("{some} and {} more", names.len() - NAMED);
    }
    match names.split_last() {
        Some((last, rest)) if !rest.is_empty() => {
            format!("{} and {last}", rest.join(", "))
        }
        Some((last, _)) => last.clone(),
        None => String::new()
    }
}

/// A line that warns of something.
pub(super) fn warning(content: String) -> Div {
    row()
        .items_start()
        .gap(px(11.))
        .px(px(3.))
        .py(px(5.))
        .child(
            icon(IconName::TriangleAlert, 16., theme::error_text()).mt(px(3.))
        )
        .child(text(content, 14., theme::foreground()).flex_1().min_w_0())
}

/// A box whose text scrolls when there is much of it.
pub(super) fn boxed(id: &'static str, lines: Vec<Div>) -> Stateful<Div> {
    column()
        .id(id)
        .flex_shrink_0()
        .max_h(px(150.))
        .overflow_y_scroll()
        .gap(px(6.))
        .px(px(14.))
        .py(px(10.))
        .my(px(6.))
        .rounded(theme::radius())
        .bg(theme::code())
        .border_1()
        .border_color(theme::hairline())
        .children(lines)
}

/// The heading over choices.
pub(super) fn asks(content: String) -> Div {
    text(content, 14.5, theme::strong())
        .font_weight(theme::semibold())
        .mt(px(12.))
        .mb(px(6.))
}

/// Something to add or leave out, and what it is for.
fn extra(id: String, offer: &Offer) -> (Checkbox, Option<Div>) {
    let about = offer.about.clone();
    let check = Checkbox::new(SharedString::from(id))
        .checked(offer.picked)
        .label(offer.name.clone())
        .aria_label(about.as_ref().map_or_else(
            || offer.name.clone(),
            |about| format!("{}: {about}", offer.name)
        ));
    let about = about
        .map(|about| text(about, 13.5, theme::muted_foreground()).pl(px(24.)));
    (check, about)
}

impl SoftwareCenter {
    /// Where to install to: one of `offered`, of which `chosen` is.
    fn scope_choices(
        &self,
        offered: Vec<Scope>,
        chosen: Scope,
        cx: &mut Context<Self>
    ) -> RadioGroup {
        let choice = |scope: &Scope| {
            if *scope == Scope::System {
                RadioItem::new("For everyone on this PC")
                    .icon(IconName::Users)
                    .description(if self.options.snapshots {
                        "Part of the system, and in its snapshots. Asks for \
                         your password."
                    } else {
                        "Part of the system. Asks for your password."
                    })
            } else {
                RadioItem::new("Only for me")
                    .icon(IconName::User)
                    .description(
                        "Goes in your home folder. No password needed."
                    )
            }
        };
        offered
            .iter()
            .map(choice)
            .fold(RadioGroup::new("scope"), RadioGroup::item)
            .aria_label("Where to install it")
            .cards()
            .selected(offered.iter().position(|scope| *scope == chosen))
            .on_change(cx.listener(move |this, at: &usize, _, cx| {
                if let Some(Dialog::Install { scope, .. }) = &mut this.dialog
                    && let Some(picked) = offered.get(*at)
                {
                    *scope = *picked;
                }
                this.look_at(cx);
                cx.notify();
            }))
            .mb(px(12.))
    }

    /// The packages that come or go too, behind a line that opens them.
    fn render_others(
        others: &[Part],
        removes: bool,
        open: bool,
        cx: &mut Context<Self>
    ) -> Vec<AnyElement> {
        if others.is_empty() {
            return Vec::new();
        }
        let says = format!(
            "{} {}",
            if removes {
                "Also removes"
            } else {
                "Also installs"
            },
            counted(others.len(), "package")
        );
        let mut parts = vec![
            row()
                .gap(px(11.))
                .px(px(3.))
                .py(px(5.))
                .child(icon(IconName::Package, 16., theme::muted_foreground()))
                .child(text(says, 14., theme::foreground()))
                .child(
                    link("others", if open { "Hide" } else { "Show" })
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(review) = &mut this.review {
                                review.listed = !review.listed;
                            }
                            cx.notify();
                        }))
                )
                .into_any_element(),
        ];
        if open {
            let lines = others
                .iter()
                .map(|part| {
                    row()
                        .gap(px(9.))
                        .child(
                            text(part.name.clone(), 13.5, theme::foreground())
                                .min_w_0()
                                .truncate()
                        )
                        .child(text(
                            part.version.clone(),
                            13.,
                            theme::muted_foreground()
                        ))
                })
                .collect();
            parts.push(
                boxed("others-list", lines)
                    .test_support()
                    .into_any_element()
            );
        }
        parts
    }

    /// Choice `at` that a package leaves open.
    fn render_choice(
        at: usize,
        choice: &Choice,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let asked = asks(choice.question.clone());
        if choice.many {
            let options =
                choice.options.iter().enumerate().map(|(i, offer)| {
                    let (check, about) =
                        extra(format!("option-{at}-{i}"), offer);
                    column()
                        .items_start()
                        .py(px(4.))
                        .px(px(3.))
                        .child(check.on_change(cx.listener(
                            move |this, _: &bool, _, cx| {
                                this.change_plan(|plan| plan.pick(at, i), cx);
                            }
                        )))
                        .children(about)
                });
            return column().child(asked).children(options).into_any_element();
        }
        let group = choice
            .options
            .iter()
            .map(|offer| {
                let item = RadioItem::new(offer.name.clone());
                match &offer.about {
                    Some(about) => item.description(about.clone()),
                    None => item
                }
            })
            .fold(
                RadioGroup::new(SharedString::from(format!("option-{at}"))),
                RadioGroup::item
            )
            .aria_label(choice.question.clone())
            .selected(choice.options.iter().position(|offer| offer.picked))
            .on_change(cx.listener(move |this, option: &usize, _, cx| {
                let option = *option;
                this.change_plan(|plan| plan.pick(at, option), cx);
            }));
        column()
            .child(asked)
            .child(group.px(px(3.)))
            .into_any_element()
    }

    /// Why what was picked last cannot be had.
    fn render_refused(reason: String) -> Div {
        let reason = text(reason, 13.5, theme::foreground());
        column()
            .flex_shrink_0()
            .mt(px(8.))
            .child(warning("What you picked last is not possible:".to_string()))
            .child(boxed("refused", vec![reason]).max_h(px(90.)).test_support())
    }

    /// What there is to read first: what `plan` warns of.
    fn render_warnings(plan: &Planned) -> Vec<AnyElement> {
        let mut parts = Vec::new();
        if let Some((needed, free)) = plan.short {
            parts.push(
                warning(format!(
                    "There is not enough space: it needs {}, and {} are free.",
                    size(needed),
                    size(free)
                ))
                .into_any_element()
            );
        }
        if let Some(asked) = &plan.asked {
            parts.push(
                warning(
                    "Zoi knows of something you should read first:".to_string()
                )
                .into_any_element()
            );
            let lines = asked
                .lines
                .iter()
                .map(|l| text(l.clone(), 14., theme::foreground()))
                .collect();
            parts.push(boxed("warned", lines).into_any_element());
        }
        parts
    }

    /// What is asked and offered in `plan`.
    fn render_plan(
        plan: &Planned,
        open: bool,
        cx: &mut Context<Self>
    ) -> Vec<AnyElement> {
        let mut parts = vec![
            line(
                IconName::Download,
                false,
                if plan.download == 0 {
                    format!("{} on disk", size(plan.disk))
                } else {
                    format!(
                        "{} to download, {} on disk",
                        size(plan.download),
                        size(plan.disk)
                    )
                }
            )
            .into_any_element(),
        ];
        parts.extend(Self::render_others(&plan.others, false, open, cx));
        if !plan.foreign.is_empty() {
            parts.push(
                line(
                    IconName::Info,
                    false,
                    format!(
                        "Other package managers install {}",
                        listed(&plan.foreign)
                    )
                )
                .into_any_element()
            );
        }
        for (at, choice) in plan.choices.iter().enumerate() {
            parts.push(Self::render_choice(at, choice, cx));
        }
        if !plan.extras.is_empty() {
            // How many: some may be further down.
            let says = match plan.extras.len() {
                1 => "Works well with".to_string(),
                count => format!("Works well with these {count}")
            };
            parts.push(asks(says).into_any_element());
        }
        for (at, offer) in plan.extras.iter().enumerate() {
            let (check, about) = extra(format!("extra-{at}"), offer);
            parts.push(
                column()
                    .items_start()
                    .py(px(4.))
                    .px(px(3.))
                    .child(check.on_change(cx.listener(
                        move |this, _: &bool, _, cx| {
                            this.change_plan(|plan| plan.toggle_extra(at), cx);
                        }
                    )))
                    .children(about)
                    .into_any_element()
            );
        }
        parts
    }

    /// That the plan is being made, or why there is none.
    fn render_no_plan(plan: &Load<Option<Planned>>) -> Option<AnyElement> {
        match plan {
            Load::Loading => Some(
                row()
                    .id("planning")
                    .role(Role::Status)
                    .aria_label("Working out what this changes")
                    .gap(px(11.))
                    .px(px(3.))
                    .py(px(5.))
                    .child(Spinner::new().size(px(16.)))
                    .child(text(
                        "Working out what this changes\u{2026}",
                        14.,
                        theme::muted_foreground()
                    ))
                    .test_support()
                    .into_any_element()
            ),
            Load::Failed(reason) => Some(
                column()
                    .child(warning(
                        "Zoi could not work out what this changes:".to_string()
                    ))
                    .child(boxed(
                        "no-plan",
                        vec![text(
                            reason.clone(),
                            13.5,
                            theme::muted_foreground()
                        )]
                    ))
                    .into_any_element()
            ),
            Load::Ready(_) => None
        }
    }

    /// The icon and name of `software` over the question whether to install
    /// it, with a line `about` it.
    pub(super) fn render_head(
        &self,
        software: &Software,
        about: String,
        cx: &mut Context<Self>
    ) -> Div {
        row()
            .gap(px(14.))
            .mb(px(18.))
            .child(self.icon_of(software, 46., cx))
            .child(
                column()
                    .flex_1()
                    .min_w_0()
                    .child(
                        heading(format!("Install {}", software.title), 19.)
                            .truncate()
                    )
                    .child(text(about, 14., theme::muted_foreground()))
            )
    }

    /// The command that does the same in a terminal, to be copied.
    pub(super) fn render_command(
        command: String,
        cx: &mut Context<Self>
    ) -> Div {
        let copied = command.clone();
        row()
            .mt(px(11.))
            .mb(px(19.))
            .px(px(13.))
            .py(px(10.))
            .gap(px(9.))
            .rounded(theme::radius())
            .bg(theme::code())
            .border_1()
            .border_color(theme::hairline())
            .child(
                text("$", 13.5, theme::muted_foreground())
                    .font_family(theme::mono())
            )
            .child(
                text(command, 13.5, theme::foreground())
                    .font_family(theme::mono())
                    .flex_1()
                    .min_w_0()
                    .truncate()
            )
            .child(link("copy", "Copy").on_click(cx.listener(
                move |_, _, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(
                        copied.clone()
                    ));
                }
            )))
    }

    /// Installing `software` in `scope`.
    pub(super) fn render_install(
        &self,
        software: &Software,
        scope: Scope,
        review: &Reviewed,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let plan = review.plan.ready().and_then(Option::as_ref);
        let choices = plan.map(Planned::decided).unwrap_or_default();
        let command = review.action.command_line_with(&choices);
        let ways = self.render_source_choice(software, cx);
        let tall = match (&review.refused, &ways) {
            (Some(_), _) => 170.,
            (None, Some(_)) => 250.,
            (None, None) => 300.
        };
        let offered = software.offered_scopes();
        let (yes, look) = if plan.is_some_and(|plan| plan.asked.is_some()) {
            ("Install anyway", Look::Danger)
        } else {
            ("Install", Look::Primary)
        };
        sheet(510.)
            .id("install-sheet")
            .role(Role::Dialog)
            .aria_label(SharedString::from(format!(
                "Install {}",
                software.title
            )))
            .child(self.render_head(
                software,
                format!(
                    "{} from {}",
                    software.version,
                    self.source_name(&software.registry)
                ),
                cx
            ))
            .children(ways)
            .when(!offered.is_empty(), |sheet| {
                sheet.child(self.scope_choices(offered, scope, cx))
            })
            .child(
                column()
                    .flex_shrink_0()
                    .max_h(px(tall))
                    .overflow_y_scrollbar()
                    .id("review")
                    .children(plan.into_iter().flat_map(Self::render_warnings))
                    .child(line(
                        IconName::ShieldCheck,
                        true,
                        "Its signature is checked before anything is unpacked"
                            .to_string()
                    ))
                    .children(Self::render_no_plan(&review.plan))
                    .children(plan.into_iter().flat_map(|plan| {
                        Self::render_plan(plan, review.listed, cx)
                    }))
            )
            .children(review.refused.clone().map(Self::render_refused))
            .child(Self::render_command(command, cx))
            .child(Self::render_go_on(yes, look, review.is_open(), cx))
            .test_support()
            .into_any_element()
    }

    /// Installing several packages, asked as `title`.
    pub(super) fn render_install_several(
        title: String,
        about: String,
        review: &Reviewed,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let plan = review.plan.ready().and_then(Option::as_ref);
        let (yes, look) = if plan.is_some_and(|plan| plan.asked.is_some()) {
            ("Install anyway", Look::Danger)
        } else {
            ("Install", Look::Primary)
        };
        sheet(510.)
            .id("question")
            .role(Role::Dialog)
            .aria_label(SharedString::from(title.clone()))
            .child(heading(title, 19.))
            .child(
                text(about, 14.5, theme::muted_foreground())
                    .mt(px(8.))
                    .mb(px(10.))
            )
            .child(
                column()
                    .flex_shrink_0()
                    .max_h(px(300.))
                    .overflow_y_scrollbar()
                    .id("review")
                    .children(plan.into_iter().flat_map(Self::render_warnings))
                    .children(Self::render_no_plan(&review.plan))
                    .children(plan.into_iter().flat_map(|plan| {
                        Self::render_plan(plan, review.listed, cx)
                    }))
            )
            .children(review.refused.clone().map(Self::render_refused))
            .child(
                Self::render_go_on(yes, look, review.is_open(), cx).mt(px(14.))
            )
            .test_support()
            .into_any_element()
    }

    /// Removing something, asked as `title`.
    pub(super) fn render_remove(
        title: String,
        about: String,
        yes: String,
        review: &Reviewed,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let plan = review.plan.ready().and_then(Option::as_ref);
        let needed = plan.is_some_and(|plan| !plan.kept_by.is_empty());
        let mut parts: Vec<AnyElement> = Vec::new();
        parts.extend(Self::render_no_plan(&review.plan));
        if let Some(plan) = plan {
            if needed {
                parts.push(
                    warning(format!(
                        "It stays for now: {} {} it.",
                        listed(&plan.kept_by),
                        if plan.kept_by.len() == 1 {
                            "needs"
                        } else {
                            "need"
                        }
                    ))
                    .into_any_element()
                );
            } else {
                parts.push(
                    line(
                        IconName::HardDrive,
                        false,
                        format!("Frees {}", size(plan.disk))
                    )
                    .into_any_element()
                );
                parts.extend(Self::render_others(
                    &plan.others,
                    true,
                    review.listed,
                    cx
                ));
            }
        }
        sheet(450.)
            .id("question")
            .role(Role::AlertDialog)
            .aria_label(SharedString::from(title.clone()))
            .child(heading(title, 19.))
            .child(
                text(about, 14.5, theme::muted_foreground())
                    .mt(px(8.))
                    .mb(px(10.))
            )
            .children(parts)
            .child(
                Self::render_go_on(
                    yes,
                    Look::Danger,
                    review.is_open() || needed,
                    cx
                )
                .mt(px(14.))
            )
            .test_support()
            .into_any_element()
    }

    /// The buttons: not to do it, and to do it, unless it has to `wait`.
    pub(super) fn render_go_on(
        yes: impl Into<SharedString>,
        look: Look,
        wait: bool,
        cx: &mut Context<Self>
    ) -> Div {
        buttons()
            .child(
                button("cancel", "Cancel", Look::Plain).on_click(
                    cx.listener(|this, _, _, cx| this.close_dialog(cx))
                )
            )
            .child(button("confirm", yes, look).disabled(wait).on_click(
                cx.listener(|this, _, _, cx| this.start_reviewed(cx))
            ))
    }
}

#[cfg(test)]
mod tests {
    use super::{counted, listed};

    #[test]
    fn names_make_a_sentence() {
        let names = |count: usize| -> Vec<String> {
            ["a", "b", "c", "d", "e", "f"]
                .into_iter()
                .take(count)
                .map(str::to_string)
                .collect()
        };
        assert_eq!(listed(&names(1)), "a");
        assert_eq!(listed(&names(3)), "a, b and c");
        assert_eq!(listed(&names(5)), "a, b, c, d and e");
        assert_eq!(listed(&names(6)), "a, b, c, d and 2 more");
        assert_eq!(counted(1, "package"), "1 other package");
        assert_eq!(counted(3, "package"), "3 other packages");
    }
}
