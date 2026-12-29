//! The settings and files of an installed Flatpak, on its page: how much
//! they are, deleting them, and keeping and bringing back a copy.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, IntoElement, PathPromptOptions, Styled, px
};
use jiff::Timestamp;
use jiff::tz::TimeZone;

use crate::app::{Dialog, Load, SoftwareCenter, View};
use crate::failure::Failure;
use crate::flatpak::data::{Label, kept, read_label};
use crate::flatpak::leftovers::data_dir;
use crate::flatpak::{Change, OnDisk};
use crate::model::Action;
use crate::pages::chores::Press;
use crate::pages::setup::setting;
use crate::widgets::{Look, button, row, size};

/// The time `made` here, as `format` has it.
fn time(made: i64, format: &str) -> String {
    Timestamp::from_second(made).map_or_else(
        |_| "an unknown day".to_string(),
        |made| {
            made.to_zoned_datetime(TimeZone::system())
                .strftime(format)
                .to_string()
        }
    )
}

/// The question whether to delete the data of `title`, the application `id`.
fn clear(title: &str, id: &str, several: bool) -> Dialog {
    let all = if several {
        " Every copy of it that is installed uses them."
    } else {
        ""
    };
    Dialog::Confirm {
        title: format!("Delete the data of {title}?"),
        text: format!(
            "Your settings and everything else it kept in ~/.var/app/{id} are \
             deleted for good, and it starts like new.{all} That can be files \
             of yours, such as saved games or mail. Nothing brings them back, \
             unless you keep a copy first."
        ),
        yes: "Delete".to_string(),
        action: Action::Flatpak(
            Change::ClearData { id: id.to_string() }.into()
        )
    }
}

/// The question whether to bring back what is in the file `from`, which says
/// `label` of itself, for `title`, which is installed in version `now`.
fn bring_back(
    title: &str,
    now: Option<&str>,
    label: Label,
    from: PathBuf
) -> Dialog {
    let name = from
        .file_name()
        .map(|name| crate::process::plain(&name.to_string_lossy()))
        .unwrap_or_default();
    let made = time(label.made, "%Y-%m-%d %H:%M");
    let version = match (label.version.as_deref(), now) {
        (Some(then), Some(now)) if then != now => format!(
            " It is from version {then}, and you have {now}, which may not \
             understand all of it."
        ),
        _ => String::new()
    };
    Dialog::Confirm {
        title: format!("Bring back the data of {title}?"),
        text: format!(
            "{name} has {} from {made}.{version} It takes the place of all \
             that {title} has now, which is deleted for good. Keep a copy of \
             that first if you may need it.",
            size(label.bytes)
        ),
        yes: "Bring it back".to_string(),
        action: Action::Flatpak(
            Change::BringData {
                label: Box::new(label),
                from
            }
            .into()
        )
    }
}

impl SoftwareCenter {
    /// The name for people of the installed Flatpak `id`.
    pub(crate) fn title_of_id(&self, id: &str) -> String {
        self.flatpak
            .on_disk
            .iter()
            .find(|copy| copy.installed.reference.id == id)
            .map_or_else(|| id.to_string(), |copy| copy.about.title.clone())
    }

    /// Looks how much the application keeps whose page is open.
    pub(crate) fn look_at_data(&mut self, cx: &mut Context<Self>) {
        let View::Details(source) = &self.view else {
            return;
        };
        let ids: BTreeSet<String> =
            self.software(source)
                .map_or_else(BTreeSet::new, |software| {
                    software
                        .copies
                        .iter()
                        .map(|copy| copy.installed.reference.id.clone())
                        .collect()
                });
        if ids.is_empty() {
            return;
        }
        self.data.retain(|id, _| ids.contains(id));
        for id in ids {
            self.data.entry(id.clone()).or_insert(Load::Loading);
            if self.options.live {
                Self::weigh_data(id, cx);
            }
        }
    }

    /// Looks how much the application `id` keeps.
    fn weigh_data(id: String, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let of = id.clone();
            let found = cx
                .background_spawn(async move {
                    data_dir().map_or(Ok(None), |dir| kept(&of, &dir))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                // Another page can be open by now.
                if let Some(data) = this.data.get_mut(&id) {
                    *data = match found {
                        Ok(bytes) => Load::Ready(bytes),
                        Err(e) => Load::Failed(format!("{e:#}"))
                    };
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// The rows about the data of `title`, whose `copies` of one ID share it.
    pub(super) fn data_rows(
        &self,
        title: &str,
        copies: &[OnDisk],
        cx: &mut Context<Self>
    ) -> Vec<AnyElement> {
        let Some(copy) = copies.first() else {
            return Vec::new();
        };
        let id = &copy.installed.reference.id;
        let data = self.data.get(id).unwrap_or(&Load::Loading);
        let (says, has_some) = match data {
            Load::Loading => ("Looking how much it is\u{2026}".into(), false),
            Load::Failed(reason) => (reason.clone(), false),
            Load::Ready(None) => ("It has kept nothing yet.".into(), false),
            Load::Ready(Some(bytes)) => (
                format!(
                    "{}. Only yours: others on this PC have their own.",
                    size(*bytes)
                ),
                true
            )
        };
        let folder = data_dir().map(|dir| dir.join(id));
        let open = folder.filter(|_| has_some).map(|folder| {
            button("flatpak-data-open", "Open the folder", Look::Open)
                .on_click(move |_, _, cx| cx.open_with_system(&folder))
        });
        let delete = has_some.then(|| {
            let several = copies.len() > 1;
            self.press_button(
                "flatpak-data-delete".to_string(),
                "Delete",
                "Its settings and files",
                Press::Ask(Box::new(clear(title, id, several))),
                cx
            )
        });
        let keep = has_some.then(|| {
            let (id, version) = (id.clone(), copy.version.clone());
            button("flatpak-data-keep", "Keep a copy", Look::Open).on_click(
                cx.listener(move |_, _, _, cx| {
                    Self::choose_copy(&id, version.clone(), cx);
                })
            )
        });
        let of = id.clone();
        let bring = button("flatpak-data-bring", "Bring back", Look::Open)
            .on_click(cx.listener(move |_, _, _, cx| {
                Self::choose_kept(of.clone(), cx);
            }));
        // One that cannot be told is not written over.
        let bring = matches!(data, Load::Ready(_)).then_some(bring);
        vec![
            setting(
                "Its settings and files",
                &says,
                row()
                    .gap(px(8.))
                    .children(open)
                    .children(delete)
                    .into_any_element()
            ),
            setting(
                "A copy of them",
                "In a file, to be safe or for another PC. All but its cache \
                 is in it, and anybody who has the file can read it.",
                row()
                    .gap(px(8.))
                    .children(keep)
                    .children(bring)
                    .into_any_element()
            ),
        ]
    }

    /// Lets a place be chosen, and keeps a copy there of what the application
    /// `id` has, with its `version`.
    fn choose_copy(id: &str, version: Option<String>, cx: &mut Context<Self>) {
        let label = Label::new(id, version, Timestamp::now().as_second());
        let name = format!("{id}-{}.tar.zst", time(label.made, "%Y-%m-%d"));
        let home = dirs::home_dir().unwrap_or_default();
        let chosen = cx.prompt_for_new_path(&home, Some(&name));
        cx.spawn(async move |this, cx| {
            let chosen = match chosen.await {
                Ok(Ok(Some(to))) => Ok(to),
                Ok(Err(error)) => Err(error),
                Ok(Ok(None)) | Err(_) => return
            };
            let _ = this.update(cx, |this, cx| match chosen {
                Ok(to) => {
                    let label = Box::new(label);
                    let keep = Change::KeepData { label, to };
                    this.start(Action::Flatpak(keep.into()), cx);
                }
                Err(error) => this.show_over(
                    Dialog::Failure(Failure::new(
                        "No place could be chosen",
                        format!("{error:#}")
                    )),
                    cx
                )
            });
        })
        .detach();
    }

    /// Lets a copy be chosen, and asks whether to bring it back for the
    /// application `id`.
    fn choose_kept(id: String, cx: &mut Context<Self>) {
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Look at it".into())
        });
        cx.spawn(async move |this, cx| {
            let read = match chosen.await {
                Ok(Ok(Some(mut paths))) => {
                    let Some(path) = paths.pop() else {
                        return;
                    };
                    cx.background_spawn(async move {
                        read_label(&path).map(|label| (label, path))
                    })
                    .await
                }
                Ok(Err(error)) => Err(error),
                Ok(Ok(None)) | Err(_) => return
            };
            let _ = this.update(cx, |this, cx| {
                let read = read.map_err(|e| format!("{e:#}"));
                this.ask_to_bring_back(&id, read, cx);
            });
        })
        .detach();
    }

    /// Asks whether to bring back the copy that was `read`, what it says of
    /// itself and where it is, for the application `id`.
    pub fn ask_to_bring_back(
        &mut self,
        id: &str,
        read: Result<(Label, PathBuf), String>,
        cx: &mut Context<Self>
    ) {
        let title = self.title_of_id(id);
        let failed = |reason: String| {
            Dialog::Failure(Failure::new("The file could not be used", reason))
        };
        let dialog = match read {
            Err(reason) => failed(reason),
            Ok((label, _)) if label.id != id => failed(format!(
                "It has the data of {}, not of {title}.",
                label.id
            )),
            Ok((label, from)) => {
                let copies = &self.flatpak.on_disk;
                let now = copies
                    .iter()
                    .find(|copy| copy.installed.reference.id == id)
                    .and_then(|copy| copy.version.as_deref());
                bring_back(&title, now, label, from)
            }
        };
        self.show_over(dialog, cx);
    }

    /// Says where the copy is that was made.
    pub(crate) fn tell_of_copy(id: &str, to: &Path) -> Dialog {
        Dialog::Output {
            title: "The copy is made".to_string(),
            log: vec![
                to.display().to_string(),
                format!(
                    "Bring back on the page of {id} uses it, also on another \
                     PC."
                ),
            ]
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    /// What the question says about a copy of version `then` when `now` is
    /// installed.
    fn asked(then: &str, now: &str) -> String {
        let label =
            Label::new("org.a.B", Some(then.to_string()), 1_700_000_000);
        let from = PathBuf::from("/tmp/B.tar.zst");
        match bring_back("B", Some(now), label, from) {
            Dialog::Confirm { text, .. } => text,
            other => panic!("{other:?}")
        }
    }

    #[test]
    fn another_version_is_told_of() {
        let same = asked("2", "2");
        assert!(
            same.starts_with("B.tar.zst has 0 B from 2023-11-1"),
            "{same}"
        );
        assert!(!same.contains("version"), "{same}");
        let other = asked("2", "3");
        assert!(other.contains("version 2, and you have 3"), "{other}");
        assert_eq!(time(i64::MAX, "%Y"), "an unknown day");
    }
}
