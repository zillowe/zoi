//! Copies of the system to go back to.

use gpui_kit::assets::IconName;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, IntoElement, ParentElement, SharedString, Styled, px
};
use napled::prelude::{Accordion, AccordionItem, Spinner, Switch};
use zoi_core::types::Scope;
use zoi_system::snapshot::{SnapshotInfo, SnapshotKind};

use crate::app::{Dialog, SoftwareCenter};
use crate::model::{Action, Purpose, Task};
use crate::pages::chores::{Chore, Does, Press};
use crate::pages::history::said;
use crate::pages::setup::setting;
use crate::questions::Question;
use crate::theme;
use crate::widgets::{column, list, notice, row, text};

/// What can be done without one.
#[rustfmt::skip]
const CHORES: &[Chore] = &[
    Chore { title: "Snapshots of the system", about: "One is taken before each change. Your own files are not in them.",
        buttons: &[("snapshot", "Take one", Does::Ask(Question::Snapshot))] },
];

/// All there is, where only the administrator can see them.
#[rustfmt::skip]
const HIDDEN: &[Chore] = &[
    Chore { title: "Those there are", about: "Only an administrator can see them.",
        buttons: &[("snapshots-list", "Show", Does::ShowSystem(&["system", "snapshot", "list"]))] },
];

/// Text in the colour of what is not important.
fn quiet(content: impl Into<SharedString>) -> gpui_kit::Div {
    text(content, 14., theme::muted_foreground())
}

/// What `snapshot` is, on one line.
fn title_of(snapshot: &SnapshotInfo) -> String {
    let time = said(snapshot.created_at);
    let about = snapshot.description.trim();
    match (snapshot.kind, about.is_empty()) {
        (SnapshotKind::Pre, false) => format!("{time}: before {about}"),
        (SnapshotKind::PreRollback, _) => {
            format!("{time}: before going back to a snapshot")
        }
        (_, true) => format!("{time}: number {}", snapshot.number),
        (SnapshotKind::Manual, false) => format!("{time}: {about}")
    }
}

/// More about `snapshot`.
fn about(snapshot: &SnapshotInfo) -> String {
    let mut line = format!("Number {}. ", snapshot.number);
    line.push_str(match snapshot.kind {
        SnapshotKind::Pre => "Zoi took it before that change.",
        SnapshotKind::Manual => "It was asked for.",
        SnapshotKind::PreRollback => {
            "It is the system that going back replaced."
        }
    });
    if let Some(kernel) = &snapshot.kernel {
        line.push_str(" It starts with the kernel ");
        line.push_str(kernel);
        line.push('.');
    }
    line
}

/// Going back to snapshot `number`, once the person says so.
fn go_back(number: u32) -> Press {
    Press::Ask(Box::new(Dialog::Confirm {
        title: "Go back to this snapshot?".to_string(),
        text: "The whole system goes back to it when you restart. Your home \
               folder stays as it is, and the system as it is now is kept as \
               a new snapshot."
            .to_string(),
        yes: "Go back".to_string(),
        action: Action::GoBack { number }
    }))
}

impl SoftwareCenter {
    /// What can be done with `snapshot`; `running` when the computer was
    /// started from it.
    fn snapshot(
        &self,
        snapshot: &SnapshotInfo,
        running: bool,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let number = snapshot.number;
        let digits = number.to_string();
        let what = format!("Snapshot {number}");
        let task = |doing: &str, how: &str, purpose| {
            Task::new(
                format!("{doing} snapshot {number}"),
                &["system", "snapshot", how, &digits],
                Scope::System,
                purpose
            )
        };
        let ask = |question| Press::Ask(Box::new(Dialog::Ask(question)));
        let mut buttons = vec![
            ("back-to", "Go back", go_back(number)),
            (
                "changed",
                "What changed since",
                Press::Run(task("What changed since", "status", Purpose::Show))
            ),
            (
                "changed-files",
                "Changes in files",
                ask(Question::Changed(number))
            ),
        ];
        // The system cannot be written to while it runs from a snapshot.
        if !running {
            buttons.push((
                "files",
                "Bring files back",
                ask(Question::Files(number))
            ));
            buttons.push((
                "delete",
                "Delete",
                Press::ask(
                    "Delete this snapshot?".to_string(),
                    "The system cannot go back to it then. Nothing else \
                     changes."
                        .to_string(),
                    "Delete",
                    task("Deleting", "delete", Purpose::Change)
                )
            ));
        }
        let keep = task(
            "Changing",
            if snapshot.pinned { "unpin" } else { "pin" },
            Purpose::Change
        );
        let waits = self.jobs.iter().any(
            |job| matches!(&job.action, Action::Run(other) if *other == keep)
        );
        let switch =
            Switch::new(SharedString::from(format!("keep-snapshot-{number}")))
                .aria_label(format!("Keep snapshot {number}"))
                .checked(snapshot.pinned)
                .disabled(waits)
                .on_change(cx.listener(move |this, _: &bool, _, cx| {
                    this.start(Action::Run(keep.clone()), cx);
                }));
        let buttons: Vec<_> = buttons
            .into_iter()
            .map(|(id, label, press)| {
                self.press_button(
                    format!("{id}-{number}"),
                    label,
                    &what,
                    press,
                    cx
                )
            })
            .collect();
        column()
            .gap(px(12.))
            .child(quiet(about(snapshot)))
            .child(list(vec![setting(
                "Keep it",
                "Otherwise it is deleted when there are many newer ones.",
                switch.into_any_element()
            )]))
            .child(row().flex_wrap().gap(px(7.)).children(buttons))
            .into_any_element()
    }

    /// The tab.
    pub(super) fn render_snapshots(
        &self,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let page = column()
            .gap(px(18.))
            .child(Self::render_chores(None, CHORES, cx));
        let Some(snapshots) = &self.upkeep.snapshots else {
            return page
                .child(
                    row()
                        .gap(px(10.))
                        .child(Spinner::new())
                        .child(quiet("Looking at the snapshots…"))
                )
                .into_any_element();
        };
        if snapshots.hidden {
            return page
                .child(Self::render_chores(None, HIDDEN, cx))
                .into_any_element();
        }
        if snapshots.all.is_empty() {
            return page.child(quiet("There is none yet.")).into_any_element();
        }
        let mut parts = Accordion::new("snapshots").multiple();
        for one in &snapshots.all {
            let running = snapshots.running == Some(one.number);
            let mut title = title_of(one);
            if running {
                title.push_str(" (running now)");
            } else if one.pinned {
                title.push_str(" (kept)");
            }
            parts = parts.item(
                AccordionItem::new(title)
                    .child(self.snapshot(one, running, cx))
            );
        }
        page.when_some(snapshots.running, |page, number| {
            page.child(notice(
                "in-snapshot",
                IconName::RotateCcwClock,
                format!("This computer runs from snapshot {number}"),
                "Nothing can be installed until it is restarted. Go back to \
                 it below to stay with it, or restart to leave it.",
                true
            ))
        })
        .child(parts)
        .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_snapshot_says_what_it_is_from() {
        let snapshot = |kind: &str, description: &str| -> SnapshotInfo {
            serde_json::from_value(serde_json::json!({
                "number": 7, "created_at": "2020-01-03T09:00:00Z",
                "kind": kind, "description": description
            }))
            .expect("a record")
        };
        let ends = |kind, description, end: &str| {
            let title = title_of(&snapshot(kind, description));
            assert!(title.ends_with(end), "{title}");
        };
        ends("pre", "zoi update", ": before zoi update");
        ends("manual", "Clean", ": Clean");
        ends("manual", " ", ": number 7");
        ends("pre-rollback", "x", ": before going back to a snapshot");
    }
}
