//! The page of one of Flatpak's sources: what of it is used, and what it is.

use std::path::PathBuf;

use gpui_kit::assets::IconName;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, IntoElement, ParentElement, PathPromptOptions, Styled,
    px
};
use napled::prelude::{RadioGroup, RadioItem, Switch};

use super::leftovers::group;
use super::remotes::grouped;
use crate::app::{Dialog, Load, SoftwareCenter, View};
use crate::failure::Failure;
use crate::flatpak::source::{HIGHEST, Part, Setting, check_list};
use crate::flatpak::{Change, Installation, Remote};
use crate::model::Action;
use crate::pages::setup::setting;
use crate::pages::{empty, page_title};
use crate::theme;
use crate::widgets::{Look, button, column, row, text};

/// The choice of `part`.
fn part_item(part: Part) -> RadioItem {
    let (title, about) = match part {
        Part::All => ("Everything", "Whatever is on it."),
        Part::Verified => (
            "Only verified ones",
            "Those that Flathub knows to come from who makes them."
        ),
        Part::Free => {
            ("Only free software", "Those whose source code is open.")
        }
        Part::VerifiedAndFree => {
            ("Only verified free software", "Those that are both.")
        }
    };
    RadioItem::new(title).description(about)
}

/// The change of `remote` to `to`.
fn change(remote: &Remote, to: Setting) -> Change {
    Change::SetRemote {
        name: remote.name.clone(),
        at: remote.installation.clone(),
        to
    }
}

/// A row that only tells something.
fn fact(title: &str, says: &str) -> AnyElement {
    setting(title, says, row().into_any_element())
}

impl SoftwareCenter {
    /// Asks for what else there is to know of the source whose page is open,
    /// if one is.
    pub(crate) fn look_at_source(&mut self, cx: &mut Context<Self>) {
        let View::Source { name, at } = self.view.clone() else {
            return;
        };
        if !self.options.live {
            return;
        }
        let Some(flatpak) = self.flatpak.found.ready().cloned() else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let of = View::Source {
                name: name.clone(),
                at: at.clone()
            };
            let facts = cx
                .background_spawn(async move { flatpak.facts(&name, &at) })
                .await;
            let _ = this.update(cx, |this, cx| {
                // Another page can be open by now.
                if this.view == of {
                    this.facts = match facts {
                        Ok(facts) => Load::Ready(facts),
                        Err(e) => Load::Failed(format!("{e:#}"))
                    };
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Lets a file be chosen that says what of `remote` is on offer.
    fn choose_list(remote: &Remote, cx: &mut Context<Self>) {
        let (name, at) = (remote.name.clone(), remote.installation.clone());
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Use it".into())
        });
        cx.spawn(async move |this, cx| {
            let read = match chosen.await {
                Ok(Ok(Some(mut paths))) => {
                    let Some(path) = paths.pop() else {
                        return;
                    };
                    cx.background_spawn(async move {
                        check_list(&path).map(|()| path)
                    })
                    .await
                }
                Ok(Err(error)) => Err(error),
                Ok(Ok(None)) | Err(_) => return
            };
            let _ = this.update(cx, |this, cx| {
                let read = read.map_err(|e| format!("{e:#}"));
                this.use_list(name, at, read, cx);
            });
        })
        .detach();
    }

    /// Has the source `name` in `at` offer what the file that was `read`
    /// says, or tells why that cannot be.
    pub fn use_list(
        &mut self,
        name: String,
        at: Installation,
        read: Result<PathBuf, String>,
        cx: &mut Context<Self>
    ) {
        match read {
            Ok(file) => {
                let to = Setting::Allow(Some(file));
                let change = Change::SetRemote { name, at, to };
                self.start(Action::Flatpak(change.into()), cx);
            }
            Err(reason) => self.show_over(
                Dialog::Failure(Failure::new(
                    "The list could not be used",
                    reason
                )),
                cx
            )
        }
    }

    /// The row about the place of `remote` in the order.
    fn order_row(&self, remote: &Remote, cx: &mut Context<Self>) -> AnyElement {
        let order = remote.more.order;
        let mut step = |id: &str, label, to: i32| {
            (0..=HIGHEST).contains(&to).then(|| {
                let change = change(remote, Setting::Order(to));
                self.does_button(
                    format!("source-{id}"),
                    label,
                    &remote.title,
                    change,
                    cx
                )
            })
        };
        let lower = step("lower", "Lower", order.saturating_sub(1));
        let higher = step("higher", "Higher", order.saturating_add(1));
        setting(
            &format!("Order: {order}"),
            "Where several sources have the same application, the one with \
             the highest number comes first. It is 1 for each at first.",
            row()
                .gap(px(8.))
                .flex_shrink_0()
                .children(lower)
                .children(higher)
                .into_any_element()
        )
    }

    /// The row about the file that says what of `remote` is on offer.
    fn list_row(&self, remote: &Remote, cx: &mut Context<Self>) -> AnyElement {
        let of = remote.clone();
        let choose = button("source-list", "Choose a file", Look::Open)
            .on_click(cx.listener(move |_, _, _, cx| {
                Self::choose_list(&of, cx);
            }));
        let (says, none) = match &remote.more.allow {
            Some(file) => (
                format!(
                    "Only what {file} allows is on offer. Flatpak reads it \
                     again when it changes."
                ),
                Some(self.does_button(
                    "source-no-list".to_string(),
                    "Stop using it",
                    &remote.title,
                    change(remote, Setting::Allow(None)),
                    cx
                ))
            ),
            None => (
                "A file can say what is on offer, with a line such as \
                 \u{201c}deny *\u{201d} or \u{201c}allow \
                 org.gimp.GIMP\u{201d} for each rule."
                    .to_string(),
                None
            )
        };
        setting(
            "List of what is allowed",
            &says,
            row()
                .gap(px(8.))
                .flex_shrink_0()
                .child(choose)
                .children(none)
                .into_any_element()
        )
    }

    /// The row about runtimes from `remote`.
    fn runtimes_row(remote: &Remote, cx: &mut Context<Self>) -> AnyElement {
        let of = remote.clone();
        let switch = Switch::new("source-runtimes")
            .aria_label("Runtimes from it")
            .checked(!remote.more.no_runtimes)
            .on_change(cx.listener(move |this, on: &bool, _, cx| {
                let change = change(&of, Setting::Runtimes(*on));
                this.start(Action::Flatpak(change.into()), cx);
            }));
        setting(
            "Runtimes from it",
            "Applications from other sources can get the runtime they need \
             from here.",
            switch.into_any_element()
        )
    }

    /// The choice of the part of `remote` that is used. Only Flathub is
    /// known to have such parts.
    fn render_part(
        &self,
        remote: &Remote,
        cx: &mut Context<Self>
    ) -> Option<AnyElement> {
        let facts = self.facts.ready()?;
        if !remote.is_flathub() && facts.part.is_empty() {
            return None;
        }
        let parts: Vec<Part> = Part::EVERY
            .into_iter()
            .filter(|part| *part == Part::All || remote.is_flathub())
            .collect();
        let now = parts.iter().position(|part| part.name() == facts.part);
        let says = if now.is_none() {
            format!("Only the part {} of it is used now.", facts.part)
        } else {
            "What is installed and not in the part that is used stays, but \
             gets no more updates."
                .to_string()
        };
        let of = remote.clone();
        let radios = parts
            .iter()
            .map(|part| part_item(*part))
            .fold(RadioGroup::new("source-part"), RadioGroup::item)
            .aria_label("Which applications to use")
            .cards()
            .selected(now)
            .on_change(cx.listener(move |this, at: &usize, _, cx| {
                if let Some(part) = parts.get(*at) {
                    let change = change(&of, Setting::Only(*part));
                    this.start(Action::Flatpak(change.into()), cx);
                }
            }));
        Some(
            column()
                .gap(px(10.))
                .child(group("Which applications", &says, Vec::new()))
                .child(radios)
                .into_any_element()
        )
    }

    /// The rows about what `remote` is.
    fn source_facts(
        &self,
        remote: &Remote,
        cx: &mut Context<Self>
    ) -> Vec<AnyElement> {
        let more = &remote.more;
        let mut rows = vec![fact("Address", &remote.url)];
        if !remote.signed {
            rows.push(fact(
                "Not signed",
                "Nobody can tell whether somebody else changed what it offers."
            ));
        }
        let keys = self.facts.ready().map(|facts| facts.keys.as_slice());
        let keys: Vec<String> = keys
            .unwrap_or_default()
            .iter()
            .map(|k| grouped(k))
            .collect();
        if remote.signed && !keys.is_empty() {
            rows.push(fact("Signed with", &keys.join("\n")));
        }
        if let Some(url) = more.website.clone() {
            let open = button("source-website", "Open", Look::Open)
                .aria_label("Open the website")
                .on_click(move |_, _, cx| cx.open_url(&url));
            rows.push(setting(
                "Website",
                more.website.as_deref().unwrap_or_default(),
                open.into_any_element()
            ));
        }
        rows.push(fact("Name in a terminal", &remote.name));
        for (title, value) in [
            ("Usual branch", &more.branch),
            ("Name on a drive (collection ID)", &more.collection)
        ] {
            rows.extend(value.as_deref().map(|value| fact(title, value)));
        }
        if remote.is_flathub() && more.collection.is_none() {
            let set_up = self.does_button(
                "source-drives".to_string(),
                "Set it up",
                &remote.title,
                change(remote, Setting::Drives),
                cx
            );
            rows.push(setting(
                "Copies on a drive",
                "Applications can be copied to a drive, for a computer \
                 without a network, once this is set up here and there.",
                set_up.into_any_element()
            ));
        }
        rows
    }

    /// The page of the source `name` in `at`.
    pub(in crate::pages) fn render_source(
        &self,
        name: &str,
        at: &Installation,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let found = self
            .flatpak
            .state
            .remotes
            .iter()
            .find(|one| one.name == name && one.installation == *at);
        let Some(remote) = found else {
            return empty(
                IconName::Blocks,
                "This source is not used any more",
                "",
                None
            );
        };
        let whose = match at {
            Installation::User => "A source of Flatpak, only for you.",
            Installation::System | Installation::Named(_) => {
                "A source of Flatpak, for everyone on this PC. Changing it can \
                 ask for your password."
            }
        };
        let rows = vec![
            self.order_row(remote, cx),
            self.list_row(remote, cx),
            Self::runtimes_row(remote, cx),
        ];
        let failed = match &self.facts {
            Load::Failed(why) => Some(text(
                format!("Not everything could be read: {why}"),
                13.5,
                theme::muted_foreground()
            )),
            Load::Loading | Load::Ready(_) => None
        };
        let about = remote.more.about.clone().unwrap_or_default();
        let facts = group("About it", &about, self.source_facts(remote, cx));
        column()
            .gap(px(26.))
            .child(page_title(&remote.title, whose).mb(px(0.)))
            .children(failed)
            .children(self.render_part(remote, cx))
            .child(group("How it is used", "", rows))
            .child(facts)
            .into_any_element()
    }
}
