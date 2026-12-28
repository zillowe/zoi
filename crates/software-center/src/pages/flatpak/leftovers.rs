//! What Flatpak left that nothing needs any more, in Maintenance.

use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, Context, IntoElement, ParentElement, Styled, px};

use crate::app::{Dialog, SoftwareCenter};
use crate::flatpak::change::Mark;
use crate::flatpak::leftovers::Data;
use crate::flatpak::versions::hold_of;
use crate::flatpak::{Change, Installation, Installed, Ref};
use crate::model::Action;
use crate::pages::chores::Press;
use crate::pages::setup::setting;
use crate::theme;
use crate::widgets::{column, heading, list, size, text};

/// The question whether to remove the runtimes `unused` from `place`.
fn remove(place: &Installation, unused: &[Installed]) -> Dialog {
    let count = match unused.len() {
        1 => "1 runtime".to_string(),
        count => format!("{count} runtimes")
    };
    // Flatpak cannot look into the home folders of others.
    let (whose, others) = if *place == Installation::User {
        ("of yours", "")
    } else {
        (
            "from this PC",
            " What other people here installed only for themselves may still \
             need them: Flatpak cannot see that."
        )
    };
    Dialog::Confirm {
        title: format!("Remove {count} {whose}?"),
        text: format!(
            "Nothing you can use needs them any more: {}.{others} They are \
             downloaded again when something does. History cannot bring them \
             back.",
            names(unused)
        ),
        yes: "Remove".to_string(),
        action: Action::Flatpak(
            Change::RemoveUnused {
                references: unused
                    .iter()
                    .map(|one| one.reference.clone())
                    .collect(),
                from: place.clone()
            }
            .into()
        )
    }
}

/// `runtime` by name, with its version.
fn name(runtime: &Ref) -> String {
    format!("{} {}", runtime.id, runtime.branch)
}

/// `unused` by name, with their versions.
fn names(unused: &[Installed]) -> String {
    let names: Vec<String> =
        unused.iter().map(|one| name(&one.reference)).collect();
    names.join(", ")
}

/// Whose the things in `place` are.
pub(in crate::pages) fn whose(place: &Installation) -> String {
    match place {
        Installation::User => "Yours".to_string(),
        Installation::System => "For everyone".to_string(),
        Installation::Named(name) => format!("For everyone, in {name}")
    }
}

/// Keeping the runtimes that fit `pattern` in `at` though nothing needs them,
/// or not any more.
fn keep(pattern: String, at: &Installation, on: bool) -> Change {
    Change::Mark {
        mark: Mark::Kept,
        reference: None,
        patterns: vec![pattern],
        at: at.clone(),
        on
    }
}

/// The question whether to delete `data`.
fn delete(data: &Data) -> Dialog {
    Dialog::Confirm {
        title: format!("Delete the data of {}?", data.id),
        text: format!(
            "Its settings and everything else it kept in ~/.var/app/{} are \
             deleted for good. That can be files of yours, such as saved \
             games or mail.",
            data.id
        ),
        yes: "Delete".to_string(),
        action: Action::Flatpak(
            Change::DeleteData {
                id: data.id.clone()
            }
            .into()
        )
    }
}

/// The question whether to reset what `title`, the application `id`, was
/// allowed.
fn reset(title: &str, id: &str) -> Dialog {
    Dialog::Confirm {
        title: format!("Forget what you allowed {title}?"),
        text: "It asks again before it uses the camera, runs in the \
               background or opens files you chose earlier. What it may do \
               without asking stays as it is."
            .to_string(),
        yes: "Forget it".to_string(),
        action: Action::Flatpak(
            Change::ResetPermissions { id: id.to_string() }.into()
        )
    }
}

/// `rows` under a heading and a line.
pub(in crate::pages) fn group(
    title: &str,
    about: &str,
    rows: Vec<AnyElement>
) -> AnyElement {
    column()
        .gap(px(10.))
        .child(column().child(heading(title.to_string(), 18.)).when(
            !about.is_empty(),
            |c| {
                c.child(text(
                    about.to_string(),
                    13.5,
                    theme::muted_foreground()
                ))
            }
        ))
        .when(!rows.is_empty(), |c| c.child(list(rows)))
        .into_any_element()
}

impl SoftwareCenter {
    /// What Flatpak left; nothing without Flatpak.
    pub(in crate::pages) fn render_leftovers(
        &self,
        cx: &mut Context<Self>
    ) -> Vec<AnyElement> {
        let Some(left) = &self.upkeep.leftovers else {
            return self.render_kept(cx).into_iter().collect();
        };
        let mut groups = Vec::new();
        if !left.runtimes.is_empty() {
            let mut rows = Vec::new();
            for (place, unused) in &left.runtimes {
                let title = whose(place);
                let bytes: u64 = unused.iter().map(|one| one.size).sum();
                let what = format!("Flatpak runtimes, {title}");
                let button = self.press_button(
                    format!("flatpak-unused{}", place.option()),
                    "Remove",
                    &what,
                    Press::Ask(Box::new(remove(place, unused))),
                    cx
                );
                rows.push(setting(
                    &title,
                    &format!("About {} in all", size(bytes)),
                    button.into_any_element()
                ));
                for (at, one) in unused.iter().enumerate() {
                    let title = name(&one.reference);
                    let button = self.does_button(
                        format!("flatpak-keep{}-{at}", place.option()),
                        "Keep",
                        &title,
                        keep(hold_of(&one.reference), place, true),
                        cx
                    );
                    rows.push(setting(
                        &title,
                        &format!("About {}", size(one.size)),
                        button.into_any_element()
                    ));
                }
            }
            groups.push(group(
                "Flatpak runtimes nothing needs",
                "They came with applications that are gone or use a newer \
                 one. What you keep is not listed here again.",
                rows
            ));
        }
        groups.extend(self.render_kept(cx));
        if !left.data.is_empty() {
            let rows = left
                .data
                .iter()
                .map(|data| {
                    let button = self.press_button(
                        format!("flatpak-data-{}", data.id),
                        "Delete",
                        &format!("Data of {}", data.id),
                        Press::Ask(Box::new(delete(data))),
                        cx
                    );
                    setting(
                        &data.id,
                        &size(data.bytes),
                        button.into_any_element()
                    )
                })
                .collect();
            groups.push(group(
                "Data of Flatpak applications that are gone",
                "Settings and files that were kept when they were removed. \
                 They are used again if you install them again.",
                rows
            ));
        }
        if !left.unread.is_empty() {
            groups.push(group(
                "Left over from Flatpak",
                &format!("Flatpak cannot tell now. {}", left.unread.join(" ")),
                Vec::new()
            ));
        }
        groups
    }

    /// The runtimes that stay though nothing needs them.
    fn render_kept(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let pinned = &self.flatpak.state.pinned;
        let rows: Vec<AnyElement> = pinned
            .iter()
            .enumerate()
            .map(|(at, (place, pattern))| {
                let title = Ref::parse(pattern)
                    .map_or_else(|| pattern.clone(), |one| name(&one));
                let button = self.does_button(
                    format!("flatpak-kept-{at}"),
                    "Let go",
                    &title,
                    keep(pattern.clone(), place, false),
                    cx
                );
                setting(&title, &whose(place), button.into_any_element())
            })
            .collect();
        (!rows.is_empty()).then(|| {
            group(
                "Flatpak runtimes you keep",
                "They stay though nothing may need them. Flatpak also keeps \
                 those that were installed by themselves.",
                rows
            )
        })
    }

    /// The row that resets what `title`, the application `id`, was allowed.
    pub(super) fn render_reset(
        &self,
        title: &str,
        id: &str,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let button = self.press_button(
            "flatpak-reset".to_string(),
            "Forget",
            "What you allowed it",
            Press::Ask(Box::new(reset(title, id))),
            cx
        );
        setting(
            "What you allowed it",
            "Your answers when it asked for something, such as the camera.",
            button.into_any_element()
        )
    }
}
