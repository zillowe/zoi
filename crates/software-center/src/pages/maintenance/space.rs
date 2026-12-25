//! What takes up the disk and is not needed.

use gpui_kit::{AnyElement, Context, IntoElement, ParentElement, Styled, px};
use napled::prelude::Spinner;
use zoi_core::types::Scope;

use crate::app::{Dialog, SoftwareCenter};
use crate::model::{Action, Purpose, Task, scope_name};
use crate::pages::setup::setting;
use crate::theme;
use crate::upkeep::{Kept, Space, Unused};
use crate::widgets::{Look, button, column, heading, list, row, size, text};

/// Something that can be deleted.
struct Row {
    /// What it is.
    title: &'static str,
    /// How much of it there is.
    about: String,
    /// Its buttons: an id, a text, and what each does.
    buttons: Vec<(&'static str, &'static str, Press)>
}

/// What a button does.
#[derive(Clone)]
enum Press {
    /// Shows what a command prints.
    Show(Task),
    /// Asks first.
    Ask(Box<Dialog>)
}

/// Asks whether to run `args` in `scope`.
fn ask(
    title: &str,
    text: String,
    yes: &str,
    doing: &str,
    args: &[&str],
    scope: Scope
) -> Press {
    Press::Ask(Box::new(Dialog::Confirm {
        title: title.to_string(),
        text,
        yes: yes.to_string(),
        action: Action::Run(Task::new(doing, args, scope, Purpose::Change))
    }))
}

/// The packages of `scope` that nothing needs.
fn unused_row(all: &[Unused], scope: Scope) -> Option<Row> {
    let names: Vec<&str> = all
        .iter()
        .filter(|unused| unused.scope == scope)
        .map(|unused| unused.package.name.as_str())
        .collect();
    if names.is_empty() {
        return None;
    }
    let count = match names.len() {
        1 => "1 package".to_string(),
        count => format!("{count} packages")
    };
    let names = names.join(", ");
    let (title, id, whose) = if scope == Scope::System {
        ("For everyone", "autoremove-system", "from this PC")
    } else {
        ("Yours", "autoremove", "of yours")
    };
    Some(Row {
        title,
        about: format!("{count}: {names}"),
        buttons: vec![(
            id,
            "Remove",
            ask(
                &format!("Remove {count} {whose}?"),
                format!(
                    "They came with something that is gone, and nothing needs \
                     them any more: {names}. History can bring them back."
                ),
                "Remove",
                "Removing packages nothing needs",
                &["autoremove", "--scope", scope_name(scope)],
                scope
            )
        )]
    })
}

/// What Zoi keeps, in a line.
fn kept_line(kept: Kept) -> String {
    let downloads = match kept.packages {
        0 => String::new(),
        1 => format!("1 downloaded package, {}", size(kept.bytes)),
        count => format!("{count} downloaded packages, {}", size(kept.bytes))
    };
    match (downloads.is_empty(), kept.other + kept.bytes) {
        (true, 0) => "Nothing is kept.".to_string(),
        (true, all) => format!("No packages, and {} besides", size(all)),
        (false, _) if kept.other == 0 => downloads,
        (false, _) => format!("{downloads}, and {} besides", size(kept.other))
    }
}

/// What Zoi keeps in `scope`.
fn kept_row(kept: Kept, scope: Scope) -> Row {
    let any = kept.bytes + kept.other > 0;
    let mut buttons = Vec::new();
    if scope == Scope::System {
        if any {
            buttons.push((
                "cache-clear-system",
                "Delete",
                ask(
                    "Delete the system's downloads?",
                    "They are fetched again when they are needed. Going back \
                     to an older version of a package needs its download."
                        .to_string(),
                    "Delete",
                    "Deleting the system's downloads",
                    &["cache", "clear"],
                    scope
                )
            ));
        }
        return Row {
            title: "For everyone",
            about: kept_line(kept),
            buttons
        };
    }
    if kept.packages > 0 {
        buttons.push((
            "cache",
            "Show",
            Press::Show(Task::new(
                "Your downloads",
                &["cache", "list"],
                scope,
                Purpose::Show
            ))
        ));
    }
    if any {
        buttons.push((
            "cache-clear",
            "Delete",
            ask(
                "Delete your downloads?",
                "They are fetched again when they are needed. Going back to \
                 an older version of a package needs its download. Tools you \
                 tried without installing them go too."
                    .to_string(),
                "Delete",
                "Deleting your downloads",
                &["cache", "clear"],
                scope
            )
        ));
    }
    Row {
        title: "Yours",
        about: kept_line(kept),
        buttons
    }
}

/// What stopped installs left.
fn left_rows(space: &Space) -> Vec<Row> {
    let about = "They belong to no package. What is installed and the older \
                 versions kept beside it stay as they are.";
    let mut rows = Vec::new();
    match &space.left {
        Ok(None) => {}
        Ok(Some(left)) => rows.push(Row {
            title: "Yours",
            about: match left.count {
                1 => format!("1 folder, {}", left.size),
                count => format!("{count} folders, {}", left.size)
            },
            buttons: vec![(
                "store-clear",
                "Delete",
                ask(
                    "Delete what was left over?",
                    about.to_string(),
                    "Delete",
                    "Deleting what was left over",
                    &["cache", "clear", "--store"],
                    Scope::User
                )
            )]
        }),
        Err(why) => rows.push(Row {
            title: "Yours",
            about: format!("Zoi cannot tell now. {why}"),
            buttons: Vec::new()
        })
    }
    rows.push(Row {
        title: "For everyone",
        about: "Only an administrator can look there.".to_string(),
        buttons: vec![
            (
                "store-system",
                "Look",
                Press::Show(Task::new(
                    "Left over on this PC",
                    &["cache", "clear", "--store", "--dry-run"],
                    Scope::System,
                    Purpose::Show
                ))
            ),
            (
                "store-clear-system",
                "Delete",
                ask(
                    "Delete what was left over for everyone?",
                    about.to_string(),
                    "Delete",
                    "Deleting what was left over",
                    &["cache", "clear", "--store"],
                    Scope::System
                )
            ),
        ]
    });
    rows
}

impl SoftwareCenter {
    /// A heading, a line, and what can be deleted.
    fn space_group(
        title: &str,
        about: String,
        rows: Vec<Row>,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let rows: Vec<AnyElement> = rows
            .into_iter()
            .map(|line| {
                let buttons =
                    line.buttons.into_iter().map(|(id, label, press)| {
                        button(id, label, Look::Open)
                            .aria_label(format!(
                                "{title}, {}: {label}",
                                line.title
                            ))
                            .on_click(cx.listener(
                                move |this, _, window, cx| match press.clone() {
                                    Press::Show(task) => {
                                        this.start(Action::Run(task), cx);
                                    }
                                    Press::Ask(dialog) => {
                                        this.open_dialog(*dialog, window, cx);
                                    }
                                }
                            ))
                    });
                let buttons: Vec<_> = buttons.collect();
                setting(
                    line.title,
                    &line.about,
                    row()
                        .gap(px(7.))
                        .flex_shrink_0()
                        .children(buttons)
                        .into_any_element()
                )
            })
            .collect();
        let group = column().gap(px(10.)).child(
            column().child(heading(title.to_string(), 18.)).child(text(
                about,
                13.5,
                theme::muted_foreground()
            ))
        );
        if rows.is_empty() {
            group.into_any_element()
        } else {
            group.child(list(rows)).into_any_element()
        }
    }

    /// The tab.
    pub(super) fn render_space(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(space) = &self.upkeep.space else {
            return row()
                .gap(px(10.))
                .py(px(14.))
                .child(Spinner::new())
                .child(text(
                    "Looking at what is on the disk…",
                    14.,
                    theme::muted_foreground()
                ))
                .into_any_element();
        };
        let (about, rows) = match &space.unused {
            Ok(all) => {
                let rows: Vec<Row> = [Scope::User, Scope::System]
                    .into_iter()
                    .filter_map(|scope| unused_row(all, scope))
                    .collect();
                let about = if rows.is_empty() {
                    "There are none.".to_string()
                } else {
                    "They came with something that is gone.".to_string()
                };
                (about, rows)
            }
            Err(why) => (format!("Zoi cannot tell now. {why}"), Vec::new())
        };
        column()
            .gap(px(26.))
            .child(Self::space_group("Packages nothing needs", about, rows, cx))
            .child(Self::space_group(
                "Kept to be quicker",
                "Downloads, to install a package again without the network, \
                 and lists and manuals."
                    .to_string(),
                vec![
                    kept_row(space.mine, Scope::User),
                    kept_row(space.everyones, Scope::System),
                ],
                cx
            ))
            .child(Self::space_group(
                "Left over from stopped installs",
                "Folders of packages that were never finished.".to_string(),
                left_rows(space),
                cx
            ))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_kept_is_told_in_a_line() {
        let line = |packages, bytes, other| {
            kept_line(Kept {
                packages,
                bytes,
                other
            })
        };
        assert_eq!(line(0, 0, 0), "Nothing is kept.");
        assert_eq!(line(0, 0, 5_000), "No packages, and 5 KB besides");
        assert_eq!(line(1, 5_000, 0), "1 downloaded package, 5 KB");
        assert_eq!(
            line(2, 5_000, 7_000),
            "2 downloaded packages, 5 KB, and 7 KB besides"
        );
    }
}
