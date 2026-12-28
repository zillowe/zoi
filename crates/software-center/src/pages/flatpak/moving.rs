//! Having an installed Flatpak for everyone, or only for oneself.

use gpui_kit::assets::IconName;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, InteractiveElement, IntoElement, ParentElement, Role,
    SharedString, Styled, TestSupportExt as _, px
};

use super::review::{grave, told};
use crate::app::{Dialog, SoftwareCenter};
use crate::flatpak::moving::Goal;
use crate::flatpak::terms::Need;
use crate::flatpak::{Change, Installation, OnDisk};
use crate::model::Software;
use crate::pages::dialogs::sheet;
use crate::pages::setup::setting;
use crate::theme;
use crate::widgets::{Look, button, column, heading, row, text};

/// The commands that do `change`, a [`Change::Move`], in a terminal.
fn command(change: &Change) -> String {
    let Change::Move {
        reference, from, ..
    } = change
    else {
        return change.command_line();
    };
    let remove = Change::Remove {
        reference: reference.clone(),
        from: from.clone(),
        data: false
    };
    format!("{} && {}", change.command_line(), remove.command_line())
}

impl SoftwareCenter {
    /// The row that says for whom `copy` of `software` is, and has it for
    /// others; none where that says nothing new.
    pub(super) fn move_row(
        &self,
        software: &Software,
        copy: &OnDisk,
        cx: &mut Context<Self>
    ) -> Option<AnyElement> {
        // What came from a file has no source for others.
        let goal = self
            .flatpak
            .state
            .goal(&copy.installed)
            .filter(|_| copy.from.is_some() && !copy.from_file)?;
        let is_mine = copy.installed.installation == Installation::User;
        let (title, does) = if is_mine {
            ("Only for you", "Have it for everyone")
        } else {
            ("For everyone on this PC", "Have it only for you")
        };
        let (says, change) = match goal {
            Goal::Open(change) => (
                "It can move, and your settings and files stay.".to_string(),
                Some(change)
            ),
            Goal::Held => (
                "It stays there while you hold it at its version.".to_string(),
                None
            ),
            Goal::NoSource => {
                let from = copy.from.as_deref().unwrap_or("Its source");
                let whom = if is_mine { "everyone" } else { "you" };
                (
                    format!(
                        "{from} is not set up for {whom}, so it cannot move. \
                         Add it in Sources."
                    ),
                    None
                )
            }
        };
        let reference = &copy.installed.reference;
        let press = change.map(|change| {
            let dialog = Dialog::Flatpak {
                source: software.source.clone(),
                change
            };
            let id = format!(
                "flatpak-move{}-{}",
                copy.installed.installation.option(),
                reference.branch
            );
            button(SharedString::from(id), does, Look::Open)
                .disabled(self.is_at_work_on(reference))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.open_dialog(dialog.clone(), window, cx);
                }))
        });
        Some(setting(
            title,
            &says,
            row().children(press).into_any_element()
        ))
    }

    /// What changes with a move of `copy`, besides what the build comes to.
    fn about_move(
        &self,
        software: &Software,
        copy: &OnDisk
    ) -> Vec<AnyElement> {
        let from = &copy.installed.installation;
        let note =
            |name, says: String| told(name, false, says).into_any_element();
        let mut parts = Vec::new();
        if *from == Installation::User {
            parts.push(note(
                IconName::Users,
                "Everyone on this PC can use it then. That can ask for the \
                 password"
                    .to_string()
            ));
        } else {
            parts.push(
                grave(
                    "Others on this PC cannot use it any more. Their settings \
                     and files stay"
                        .to_string()
                )
                .into_any_element()
            );
            parts.push(note(
                IconName::Info,
                "What was changed for everyone about what it may do does not \
                 count for you any more"
                    .to_string()
            ));
        }
        parts.push(note(
            IconName::Check,
            "Your settings and files stay as they are".to_string()
        ));
        let add_ons: Vec<bool> = self
            .flatpak
            .state
            .installed
            .iter()
            .filter(|one| one.installation == *from)
            .filter_map(|one| copy.leaves_with_it(&one.reference))
            .collect();
        // Flatpak looks for them in every place.
        if add_ons.contains(&false) {
            let says = if *from == Installation::User {
                "Add-ons stay only for you: they go on working, but others do \
                 not get them"
            } else {
                "Add-ons stay installed for everyone, and go on working"
            };
            parts.push(note(IconName::Blocks, says.to_string()));
        }
        if add_ons.contains(&true) {
            parts.push(note(
                IconName::Blocks,
                "Flatpak removes some add-ons with the old one. Install them \
                 again on its page"
                    .to_string()
            ));
        }
        let new = software
            .flatpaks
            .iter()
            .find(|offer| {
                offer.reference == copy.installed.reference
                    && offer.installation != *from
            })
            .and_then(|offer| offer.version.as_ref());
        if let Some((new, old)) = new.zip(copy.version.as_ref())
            && new != old
        {
            parts.push(note(
                IconName::Info,
                format!("It is version {new} then. You have {old}")
            ));
        }
        parts
    }

    /// The question whether to do `change`, a [`Change::Move`] of `software`.
    pub(super) fn render_move(
        &self,
        software: &Software,
        change: &Change,
        cx: &mut Context<Self>
    ) -> Option<AnyElement> {
        let Change::Move {
            reference,
            remote,
            from,
            to
        } = change
        else {
            return None;
        };
        let copy = software.copies.iter().find(|copy| {
            copy.installed.reference == *reference
                && copy.installed.installation == *from
        })?;
        let coming = self.coming.as_ref()?;
        let ready = coming.ready();
        let is_renamed = ready.is_some_and(|coming| coming.renamed);
        let is_mine = *to == Installation::User;
        let title = if is_mine {
            format!("Have {} only for you?", software.title)
        } else {
            format!("Have {} for everyone?", software.title)
        };
        let source = copy.from.as_deref().unwrap_or(remote);
        let mut parts = self.about_move(software, copy);
        parts.extend(Self::render_not_coming(source, coming, cx));
        if is_renamed {
            parts.push(
                grave(
                    "It goes by another name now. Move to that one first, on \
                     its page"
                        .to_string()
                )
                .into_any_element()
            );
        } else if let Some(coming) = ready {
            let need =
                coming.terms.runtime.as_ref().map_or(Need::Nothing, |one| {
                    self.flatpak.need(one, remote, to)
                });
            parts.extend(Self::render_terms(coming, &need, is_mine));
        }
        let says = format!(
            "It is installed anew from {source}, and then the one there is \
             now is removed."
        );
        Some(
            sheet(510.)
                .id("move-sheet")
                .role(Role::AlertDialog)
                .aria_label(SharedString::from(title.clone()))
                .child(heading(title, 19.))
                .child(
                    text(says, 14.5, theme::muted_foreground())
                        .mt(px(8.))
                        .mb(px(10.))
                )
                .child(
                    column()
                        .flex_shrink_0()
                        .max_h(px(330.))
                        .overflow_y_scrollbar()
                        .id("review")
                        .children(parts)
                )
                .child(Self::render_command(command(change), cx))
                .child(Self::render_go_on(
                    if is_mine {
                        "Have it only for you"
                    } else {
                        "Have it for everyone"
                    },
                    Look::Primary,
                    ready.is_none() || is_renamed,
                    cx
                ))
                .test_support()
                .into_any_element()
        )
    }
}
