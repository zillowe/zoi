//! What was changed, and undoing it.

use gpui_kit::assets::IconName;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, InteractiveElement, IntoElement, ParentElement,
    SharedString, Styled, TestSupportExt as _, px
};
use jiff::civil::Date;
use jiff::tz::TimeZone;
use jiff::{Timestamp, ZonedDateTime};
use zoi_core::types::Scope;

use crate::app::{Dialog, Load, SoftwareCenter};
use crate::model::{Action, Change};
use crate::pages::browse::scope_tag;
use crate::pages::{empty, loading, page_title};
use crate::theme;
use crate::widgets::{Look, button, column, list, row, text};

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

impl SoftwareCenter {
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
        let undo = Dialog::Confirm {
            title: "Undo this change?".to_string(),
            text: format!(
                "{}. What it installed is removed, and what it removed or \
                 replaced comes back.",
                change.title
            ),
            yes: "Undo".to_string(),
            action: Action::Undo {
                id: change.id.clone(),
                scope: change.scope
            }
        };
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
            )
            .child(scope_tag(name, label))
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
                            this.open_dialog(undo.clone(), window, cx);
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
            .enumerate()
            .map(|(index, change)| Self::change_row(change, index == 0, cx))
            .collect();
        column()
            .child(page_title(
                "History",
                if self.options.snapshots {
                    "Everything Zoi changed on this computer. Undo a step, or \
                     go back to a snapshot."
                } else {
                    "Everything Zoi changed on this computer. Any step can be \
                     undone."
                }
            ))
            .child(list(rows))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
