//! What was changed, and undoing it.

use gpui_kit::assets::IconName;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, InteractiveElement, IntoElement, ParentElement,
    SharedString, Styled, TestSupportExt as _, Window, px
};
use jiff::civil::Date;
use jiff::tz::TimeZone;
use jiff::{Timestamp, ZonedDateTime};
use zoi_core::types::Scope;

use crate::app::{Dialog, Load, SoftwareCenter};
use crate::asks::problems_brought_back;
use crate::model::{Action, Change, Moved, Purpose, Task, Unfinished};
use crate::pages::browse::scope_tag;
use crate::pages::setup::setting;
use crate::pages::{empty, loading, page_title};
use crate::theme;
use crate::widgets::{
    Look, button, column, heading, list, row, terminal_note, text
};

/// `time` as people say it on `today`: "Today 14:20", "Yesterday", "19
/// Dec", "3 Jan 2025".
fn when(time: &str, zone: &TimeZone, today: Date) -> String {
    let Ok(time) = time.parse::<Timestamp>() else {
        return String::new();
    };
    let time = time.to_zoned_datetime(zone.clone());
    let date = time.date();
    if date == today {
        time.strftime("Today %H:%M").to_string()
    } else if today.yesterday().is_ok_and(|y| y == date) {
        "Yesterday".to_string()
    } else if date.year() == today.year() {
        time.strftime("%-d %b").to_string()
    } else {
        time.strftime("%-d %b %Y").to_string()
    }
}

/// `time` as people say it now.
#[must_use]
pub fn said(time: Timestamp) -> String {
    let now = ZonedDateTime::now();
    when(&time.to_string(), now.time_zone(), now.date())
}

/// `lines`, not more than a few.
fn some(lines: impl ExactSizeIterator<Item = String>) -> String {
    /// How many are shown.
    const SHOWN: usize = 8;
    let more = lines.len().saturating_sub(SHOWN);
    let mut shown: Vec<String> =
        lines.take(SHOWN).map(|line| format!("• {line}")).collect();
    if more > 0 {
        shown.push(format!("• and {more} more"));
    }
    shown.join("\n")
}

/// The question whether to undo `change`, with what that does and the known
/// security `problems` it brings back.
#[must_use]
pub fn undoing(change: &Change, problems: Vec<String>) -> Dialog {
    // The last one is undone first.
    let steps = some(change.moved.iter().rev().map(Moved::undone));
    let title = "Undo this change?".to_string();
    let text = if steps.is_empty() {
        format!("{}. What was begun is taken back.", change.title)
    } else {
        format!("{}. Undoing it does this:\n{steps}", change.title)
    };
    let action = Action::Undo {
        id: change.id.clone(),
        scope: change.scope
    };
    if problems.is_empty() {
        Dialog::Confirm {
            title,
            text,
            yes: "Undo".to_string(),
            action
        }
    } else {
        Dialog::Undo {
            title,
            text,
            problems,
            action
        }
    }
}

/// Everything there is to know about `change`.
fn details(change: &Change) -> Dialog {
    let mut log: Vec<String> = change.moved.iter().map(Moved::done).collect();
    if !change.failed_steps.is_empty() {
        log.push(String::new());
        log.push("These steps after it failed:".to_string());
        log.extend(change.failed_steps.iter().cloned());
        log.push(
            "The computer may not start with it. Maintenance, Startup makes \
             the files again it starts with."
                .to_string()
        );
    }
    log.push(String::new());
    if !change.undoable {
        log.push(format!(
            "It was made from a terminal, which can undo it: zoi transaction \
             undo {}",
            change.id
        ));
    }
    log.push(format!(
        "To list its files in a terminal: zoi transaction files {}",
        change.id
    ));
    Dialog::Output {
        title: change.title.clone(),
        log
    }
}

impl SoftwareCenter {
    /// Asks whether to undo `change`, once it is known which security
    /// problems that brings back.
    fn ask_to_undo(
        &mut self,
        change: &Change,
        window: &mut Window,
        cx: &mut Context<Self>
    ) {
        if change.returns.is_empty() {
            self.open_dialog(undoing(change, Vec::new()), window, cx);
            return;
        }
        let change = change.clone();
        cx.spawn_in(window, async move |this, cx| {
            let returns = change.returns.clone();
            let problems = cx
                .background_executor()
                .spawn(async move { problems_brought_back(&returns) })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                // Something else was opened meanwhile.
                if this.dialog.is_none() {
                    this.open_dialog(undoing(&change, problems), window, cx);
                }
            });
        })
        .detach();
    }

    /// The changes that were interrupted, and what can be done about them.
    fn render_unfinished(
        &self,
        changes: &[Change],
        cx: &mut Context<Self>
    ) -> Option<AnyElement> {
        // One that is being made or sorted out now is not one of them.
        let busy = !self.jobs.is_empty();
        let rows: Vec<_> = changes
            .iter()
            .filter_map(|change| Some((change, change.unfinished?)))
            .map(|(change, how)| {
                let halfway = how == Unfinished::Halfway;
                if !change.undoable {
                    let word = if halfway { "undo" } else { "commit" };
                    return column()
                        .px(px(18.))
                        .py(px(13.))
                        .child(terminal_note(
                            SharedString::from(format!("sort-{}", change.id)),
                            format!(
                                "{} was stopped before it was done. It was \
                                 made from a terminal, which sorts it out:",
                                change.title
                            ),
                            format!("zoi transaction {word} {}", change.id)
                        ))
                        .into_any_element();
                }
                let finish = Task::new(
                    format!("Finishing: {}", change.title),
                    &["transaction", "commit", &change.id],
                    change.scope,
                    Purpose::Change
                );
                let ask = change.clone();
                let buttons = row()
                    .gap(px(7.))
                    .flex_shrink_0()
                    .child(
                        button(
                            SharedString::from(format!("finish-{}", change.id)),
                            if halfway {
                                "Keep it as it is"
                            } else {
                                "Finish"
                            },
                            Look::Open
                        )
                        .disabled(busy)
                        .on_click(cx.listener(
                            move |this, _, _, cx| {
                                this.start(Action::Run(finish.clone()), cx);
                            }
                        ))
                    )
                    .when(halfway, |r| {
                        r.child(
                            button(
                                SharedString::from(format!(
                                    "take-back-{}",
                                    change.id
                                )),
                                "Undo",
                                Look::Open
                            )
                            .disabled(busy)
                            .on_click(cx.listener(
                                move |this, _, window, cx| {
                                    this.ask_to_undo(&ask, window, cx);
                                }
                            ))
                        )
                    });
                setting(
                    &change.title,
                    if halfway {
                        "It was stopped in the middle. The next change undoes \
                         it by itself."
                    } else {
                        "Its packages are in place, but it was stopped before \
                         the last steps. The next change finishes it by itself."
                    },
                    buttons.into_any_element()
                )
            })
            .collect();
        (!rows.is_empty()).then(|| {
            column()
                .id("unfinished")
                .gap(px(10.))
                .mb(px(22.))
                .child(heading("Not finished", 18.))
                .child(list(rows))
                .test_support()
                .into_any_element()
        })
    }

    /// A row: when, what, where, and undoing it.
    fn change_row(
        change: &Change,
        latest: bool,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let now = ZonedDateTime::now();
        let (name, label) = if change.scope == Scope::System {
            (IconName::Users, "System")
        } else {
            (IconName::User, "User")
        };
        let undo = change.clone();
        let about = details(change);
        let failed = !change.failed_steps.is_empty();
        let snapshot = change.snapshot.map(|number| Dialog::Confirm {
            title: "Go back to before this change?".to_string(),
            text: "The whole system goes back to that snapshot when you \
                   restart. Your home folder stays as it is, and the system \
                   as it is now is kept as a new snapshot."
                .to_string(),
            yes: "Go back".to_string(),
            action: Action::GoBack { number }
        });
        row()
            .id(SharedString::from(format!("change-{}", change.id)))
            .gap(px(16.))
            .px(px(18.))
            .py(px(13.))
            .child(
                gpui_kit::div()
                    .size(px(10.))
                    .flex_shrink_0()
                    .rounded_full()
                    .bg(if latest {
                        theme::primary()
                    } else {
                        theme::palette().control_border
                    })
            )
            .child(
                text(
                    when(&change.time, now.time_zone(), now.date()),
                    14.,
                    theme::muted_foreground()
                )
                .w(px(96.))
                .flex_shrink_0()
            )
            .child(
                column()
                    .flex_1()
                    .min_w_0()
                    .child(
                        text(change.title.clone(), 15.5, theme::strong())
                            .font_weight(theme::medium())
                            .truncate()
                    )
                    .child(
                        text(
                            change.detail.clone(),
                            13.5,
                            theme::muted_foreground()
                        )
                        .truncate()
                    )
                    .when(failed, |c| {
                        c.child(text(
                            "The files the computer starts with could not be \
                             made",
                            13.5,
                            theme::error_text()
                        ))
                    })
            )
            .child(scope_tag(name, label))
            .child(
                button(
                    SharedString::from(format!("details-{}", change.id)),
                    "Details",
                    Look::Open
                )
                .aria_label(format!("Details of: {}", change.title))
                .on_click(cx.listener(
                    move |this, _, window, cx| {
                        this.open_dialog(about.clone(), window, cx);
                    }
                ))
            )
            .when_some(snapshot, |r, dialog| {
                r.child(
                    button(
                        SharedString::from(format!("back-{}", change.id)),
                        "Go back",
                        Look::Open
                    )
                    .aria_label(format!("Go back to before: {}", change.title))
                    .on_click(cx.listener(
                        move |this, _, window, cx| {
                            this.open_dialog(dialog.clone(), window, cx);
                        }
                    ))
                )
            })
            .when(change.undoable, |r| {
                r.child(
                    button(
                        SharedString::from(format!("undo-{}", change.id)),
                        "Undo",
                        Look::Open
                    )
                    .aria_label(format!("Undo: {}", change.title))
                    .on_click(cx.listener(
                        move |this, _, window, cx| {
                            this.ask_to_undo(&undo, window, cx);
                        }
                    ))
                )
            })
            .test_support()
            .into_any_element()
    }

    /// The history.
    pub fn render_history(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let changes = match &self.history {
            Load::Loading => return loading("Reading the history…"),
            Load::Failed(error) => {
                let error = error.clone();
                return empty(
                    IconName::RotateCcwClock,
                    "The history could not be read",
                    &error,
                    None
                );
            }
            Load::Ready(changes) => changes.clone()
        };
        if changes.is_empty() {
            return empty(
                IconName::RotateCcwClock,
                "Nothing changed yet",
                "Everything Zoi installs, updates or removes is listed here, \
                 and can be undone.",
                None
            );
        }
        let rows = changes
            .iter()
            .filter(|change| change.unfinished.is_none())
            .enumerate()
            .map(|(index, change)| Self::change_row(change, index == 0, cx))
            .collect();
        let unfinished = self.render_unfinished(&changes, cx);
        column()
            .child(
                page_title(
                    "History",
                    if self.options.snapshots {
                        "Everything Zoi changed on this computer. Undo a step, \
                         or go back to a snapshot."
                    } else {
                        "Everything Zoi changed on this computer. Any step can \
                         be undone."
                    }
                )
                .when(self.reads.audited, |title| {
                    title.child(
                        button("export", "Save the audit log", Look::Plain)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.export_history(cx);
                            }))
                    )
                })
            )
            .children(unfinished)
            .child(list(rows))
            // Its own history is only for administrators to read.
            .when(!self.flatpak.state.installed.is_empty(), |c| {
                c.child(
                    text(
                        "What was done with Flatpak is not listed, and cannot \
                         be undone here.",
                        13.5,
                        theme::muted_foreground()
                    )
                    .mt(px(14.))
                )
            })
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn undoing_says_what_comes_and_goes() {
        let moved = |old: Option<&str>, new: Option<&str>| Moved {
            title: "Kate".to_string(),
            old: old.map(str::to_string),
            new: new.map(str::to_string)
        };
        assert_eq!(moved(None, Some("2")).undone(), "Kate is removed");
        assert_eq!(moved(Some("1"), None).undone(), "Kate 1 comes back");
        let updated = moved(Some("1"), Some("2"));
        assert_eq!(updated.undone(), "Kate goes back from 2 to 1");
        assert_eq!(updated.done(), "Updated Kate from 1 to 2");
        let lines = some((0..10).map(|n| n.to_string()));
        assert_eq!(lines.lines().count(), 9);
        assert!(lines.ends_with("and 2 more"));
    }

    #[test]
    fn a_time_is_said_as_people_do() {
        let today = Date::constant(2026, 12, 22);
        let said = |time: &str| when(time, &TimeZone::UTC, today);
        assert_eq!(said("2026-12-22T14:20:09.5Z"), "Today 14:20");
        assert_eq!(said("2026-12-21T09:00:00Z"), "Yesterday");
        assert_eq!(said("2026-12-09T09:00:00Z"), "9 Dec");
        assert_eq!(said("2025-01-03T09:00:00Z"), "3 Jan 2025");
        assert_eq!(said("nonsense"), "");
    }
}
