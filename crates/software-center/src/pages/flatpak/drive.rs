//! Copying an installed Flatpak to a drive.

use std::path::PathBuf;

use gpui_kit::{
    AnyElement, Context, IntoElement, ParentElement, PathPromptOptions,
    SharedString
};

use crate::app::{Dialog, SoftwareCenter, View};
use crate::failure::Failure;
use crate::flatpak::{Change, Installed, OnDisk};
use crate::model::Action;
use crate::pages::setup::setting;
use crate::widgets::{Look, button, row};

impl SoftwareCenter {
    /// The row that copies `copy` to a drive; none where its source has no
    /// name for that, and none is known.
    pub(super) fn drive_row(
        &self,
        copy: &OnDisk,
        cx: &mut Context<Self>
    ) -> Option<AnyElement> {
        let one = &copy.installed;
        let remote = self.flatpak.state.remotes.iter().find(|remote| {
            remote.name == one.origin && remote.installation == one.installation
        });
        let remote = remote.filter(|_| !copy.from_file)?;
        let place =
            format!("{}-{}", one.installation.option(), one.reference.branch);
        let is_named = remote.more.collection.is_some();
        let (says, press) = if is_named
            && !self.flatpak.state.has_its_runtime(one)
        {
            (
                "It uses the runtime that is there for everyone, and Flatpak \
                 only copies both from one place. Have it for everyone first."
                    .to_string(),
                None
            )
        } else if is_named {
            let of = one.clone();
            let id = SharedString::from(format!("flatpak-drive{place}"));
            let press = button(id, "Choose the drive", Look::Open)
                .disabled(self.is_at_work_on(&one.reference))
                .on_click(cx.listener(move |_, _, _, cx| {
                    Self::choose_drive(of.clone(), cx);
                }));
            (
                "To install it on a computer without a network. The runtime \
                 it needs comes along."
                    .to_string(),
                Some(press)
            )
        } else if remote.is_flathub() {
            let view = View::Source {
                name: remote.name.clone(),
                at: remote.installation.clone()
            };
            let id = SharedString::from(format!("flatpak-drives{place}"));
            let press = button(id, "Go to the source", Look::Open).on_click(
                cx.listener(move |this, _, _, cx| this.go(view.clone(), cx))
            );
            (
                format!(
                    "For that, {} has to be set up for copies on a drive \
                     first.",
                    remote.title
                ),
                Some(press)
            )
        } else {
            return None;
        };
        Some(setting(
            "Copy to a drive",
            &says,
            row().children(press).into_any_element()
        ))
    }

    /// Lets the drive be chosen, and copies `one` to it.
    fn choose_drive(one: Installed, cx: &mut Context<Self>) {
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Copy it here".into())
        });
        cx.spawn(async move |this, cx| {
            let to = match chosen.await {
                Ok(Ok(Some(mut paths))) => {
                    let Some(path) = paths.pop() else {
                        return;
                    };
                    Ok(path)
                }
                Ok(Err(error)) => Err(format!("{error:#}")),
                Ok(Ok(None)) | Err(_) => return
            };
            let _ = this.update(cx, |this, cx| this.copy_to(&one, to, cx));
        })
        .detach();
    }

    /// Copies `one` to the drive that was chosen, or tells why none could be.
    pub fn copy_to(
        &mut self,
        one: &Installed,
        to: Result<PathBuf, String>,
        cx: &mut Context<Self>
    ) {
        match to {
            Ok(to) => {
                let change = Change::Copy {
                    reference: one.reference.clone(),
                    at: one.installation.clone(),
                    to
                };
                self.start(Action::Flatpak(change.into()), cx);
            }
            Err(reason) => self.show_over(
                Dialog::Failure(Failure::new(
                    "No drive could be chosen",
                    reason
                )),
                cx
            )
        }
    }
}
