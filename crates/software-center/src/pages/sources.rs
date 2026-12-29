//! Where software comes from, and what is trusted: a tab for the registries,
//! one for the keys, one for Zoi's extensions, one for Flatpak, and one for
//! snaps.

use std::path::Path;

use gpui_kit::assets::IconName;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, IntoElement, ParentElement, SharedString, Styled, px
};
use napled::prelude::Checkbox;
use serde::Deserialize;
use zoi_core::types::Scope;
use zoi_core::utils::shell_quote;
use zoi_plugins::Trust;

use crate::app::{Dialog, SoftwareCenter, View};
use crate::failure::Failure;
use crate::model::{Action, Purpose, Task};
use crate::pages::chores::Press;
use crate::pages::setup::setting;
use crate::pages::terminal::Topic;
use crate::pages::{empty, page_title, tabs};
use crate::questions::{Question, look_at_extension};
use crate::widgets::{
    Look, button, column, heading, link, list, panel, row, text, well
};
use crate::zoi::Source;
use crate::{flatpak, snap, theme};

/// The tabs of the page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Tab {
    /// The registries, and their repositories in use.
    #[default]
    Registries,
    /// The keys packages are signed with.
    Keys,
    /// Extensions of Zoi.
    Extensions,
    /// Where Flatpak gets applications from.
    Flatpak,
    /// Canonical's Snap Store.
    Snap
}

impl Tab {
    /// Every tab with its name, in the order they are shown.
    pub const ALL: [(Self, &'static str); 5] = [
        (Self::Registries, "Registries"),
        (Self::Keys, "Keys"),
        (Self::Extensions, "Extensions"),
        (Self::Flatpak, "Flatpak"),
        (Self::Snap, "Snap")
    ];
}

/// The question whether to trust the key in the file at `path`.
#[must_use]
pub fn key_in(path: &Path) -> Dialog {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    Dialog::Confirm {
        title: "Trust this key?".to_string(),
        text: format!(
            "Packages signed with the key in {name} are accepted from now on."
        ),
        yes: "Trust it".to_string(),
        action: Action::Run(Task::new(
            "Adding a key",
            &["pgp", "add", "--path", &path.to_string_lossy()],
            Scope::User,
            Purpose::Change
        ))
    }
}

/// What is asked before the extension that `task` looked at is added, of
/// which `printed` tells the changes.
#[must_use]
pub fn asked_about(task: &Task, printed: &[String]) -> Dialog {
    let text = printed.join("\n");
    let found = text
        .find('{')
        .zip(text.rfind('}'))
        .and_then(|(from, to)| text.get(from..=to))
        .and_then(|json| serde_json::from_str::<Looked>(json).ok());
    let source = task.args.get(2);
    let (Some(found), Some(source)) = (found, source) else {
        return Dialog::Failure(Failure {
            log: printed.to_vec(),
            ..Failure::new(
                "The extension could not be looked at",
                "Zoi did not say what it changes."
            )
        });
    };
    // It would write into the directory the Software Center happens to be in.
    if found.changes.iter().any(|change| change.kind == "project") {
        return Dialog::Failure(Failure::new(
            format!("{} is for a project", found.name),
            format!(
                "It writes a zoi.lua into a folder. Add it in a terminal, in \
                 that folder: zoi extension add {}",
                shell_quote(source)
            )
        ));
    }
    let changes = found.changes.iter().map(|change| change.about.as_str());
    Dialog::Confirm {
        title: format!("Add {}?", found.name),
        text: format!(
            "{}\n\nWhat it does:\n{}",
            found.description,
            points(changes)
        ),
        yes: "Add".to_string(),
        action: Action::Run(Task::new(
            format!("Adding {}", found.name),
            &["extension", "add", source],
            Scope::User,
            Purpose::Change
        ))
    }
}

/// What `zoi extension add --dry-run --json` prints.
#[derive(Deserialize)]
struct Looked {
    /// Its name.
    name: String,
    /// A line about it.
    #[serde(default)]
    description: String,
    /// What it changes.
    changes: Vec<LookedChange>
}

/// A change of an extension.
#[derive(Deserialize)]
struct LookedChange {
    /// What sort of change.
    #[serde(rename = "type")]
    kind: String,
    /// What it does.
    about: String
}

/// `lines` as a list.
fn points<'a>(lines: impl Iterator<Item = &'a str>) -> String {
    let lines: Vec<String> = lines.map(|line| format!("• {line}")).collect();
    lines.join("\n")
}

/// `print` in groups of four, to be compared by eye.
fn grouped(print: &str) -> String {
    let letters: Vec<char> = print.chars().collect();
    letters
        .chunks(4)
        .map(|four| four.iter().collect::<String>())
        .collect::<Vec<_>>()
        .join(" ")
}

/// A part of a tab: `rows` under the heading `title`.
fn part(title: &'static str, rows: Vec<AnyElement>) -> AnyElement {
    column()
        .gap(px(10.))
        .child(heading(title, 18.))
        .child(list(rows))
        .into_any_element()
}

/// What a row says at its end, in place of a button.
fn said(line: &'static str) -> AnyElement {
    text(line, 14., theme::muted_foreground())
        .flex_shrink_0()
        .into_any_element()
}

impl SoftwareCenter {
    /// The repositories of `source`, ticked when their software is on offer.
    fn render_repos(
        &self,
        source: &Source,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let used = source.repos.iter().filter(|repo| repo.on).count();
        let boxes: Vec<_> = source
            .repos
            .iter()
            .map(|repo| {
                let name = repo.name.clone();
                let task = |on: bool| {
                    let (does, title) = if on {
                        ("add", format!("Using {name}"))
                    } else {
                        ("remove", format!("No longer using {name}"))
                    };
                    Task::new(
                        title,
                        &["repo", does, &name],
                        Scope::User,
                        Purpose::Change
                    )
                };
                let turn = task(!repo.on);
                let turning = self.jobs.iter().any(|job| {
                    matches!(&job.action, Action::Run(task) if *task == turn)
                });
                // Zoi needs one, and what is set for everyone stays.
                let stays = repo.on && (repo.fixed || used == 1);
                Checkbox::new(SharedString::from(format!(
                    "repo-{}-{name}",
                    source.handle
                )))
                .label(name.clone())
                .aria_label(format!("Use {name} of {}", source.name))
                .checked(repo.on != turning)
                .disabled(stays || turning)
                .on_change(cx.listener(
                    move |this, _: &bool, _, cx| {
                        this.start(Action::Run(turn.clone()), cx);
                    }
                ))
            })
            .collect();
        let fixed = source.repos.iter().any(|repo| repo.fixed);
        column()
            .mt(px(12.))
            .gap(px(8.))
            .child(row().gap(px(18.)).flex_wrap().children(boxes))
            .child(text(
                if fixed {
                    "Those that cannot be turned off are set for everyone."
                } else {
                    "What you installed from one you turn off stays, but gets \
                     no more updates."
                },
                13.,
                theme::muted_foreground()
            ))
            .into_any_element()
    }

    /// What changes where the main registry is.
    fn render_address(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut all = vec![
            link("change-address", "Change address")
                .on_click(cx.listener(|this, _, window, cx| {
                    this.open_dialog(
                        Dialog::Ask(Question::Address),
                        window,
                        cx
                    );
                }))
                .into_any_element(),
        ];
        if self.reads.main.changed {
            all.push(
                link("own-address", "Use Zoi's own")
                    .on_click(cx.listener(|this, _, _, cx| {
                        let task = Task::new(
                            "Changing the main registry",
                            &["sync", "set", "default"],
                            Scope::User,
                            Purpose::Change
                        );
                        this.start(Action::Run(task), cx);
                    }))
                    .into_any_element()
            );
        }
        all
    }

    /// The registries that Zoi knows and does not use.
    fn render_unused(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.reads.unused.is_empty() {
            return None;
        }
        let rows = self
            .reads
            .unused
            .iter()
            .map(|known| {
                let task = Task::new(
                    format!("Adding {}", known.name),
                    &["sync", "add", &known.handle],
                    Scope::User,
                    Purpose::Change
                );
                let ask = Press::ask(
                    format!("Use {}?", known.name),
                    "Its packages can do anything on this computer once they \
                     are installed."
                        .to_string(),
                    "Use it",
                    task
                );
                let add = self.press_button(
                    format!("use-{}", known.handle),
                    "Add",
                    &known.name,
                    ask,
                    cx
                );
                setting(&known.name, &known.description, add.into_any_element())
            })
            .collect();
        Some(part("Others Zoi knows", rows))
    }

    /// The keys that are trusted.
    fn render_keys(&self, cx: &mut Context<Self>) -> AnyElement {
        if self.reads.keys.is_empty() {
            return empty(
                IconName::KeyRound,
                "No keys",
                "Packages signed with a key you add here are accepted.",
                None
            );
        }
        let rows = self
            .reads
            .keys
            .iter()
            .map(|key| {
                let end = if key.builtin {
                    said("Part of Zoi")
                } else {
                    let task = Task::new(
                        format!("Removing the key {}", key.name),
                        &["pgp", "remove", "--", &key.name],
                        Scope::User,
                        Purpose::Change
                    );
                    let ask = Press::ask(
                        format!("Stop trusting {}?", key.name),
                        "Packages signed with it are refused, unless another \
                         key you trust signed them too."
                            .to_string(),
                        "Remove",
                        task
                    );
                    self.press_button(
                        format!("drop-key-{}", key.name),
                        "Remove",
                        &key.name,
                        ask,
                        cx
                    )
                    .into_any_element()
                };
                row()
                    .gap(px(20.))
                    .px(px(18.))
                    .py(px(13.))
                    .child(
                        column()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.))
                            .child(
                                text(key.name.clone(), 15., theme::strong())
                                    .font_weight(theme::medium())
                            )
                            .when(!key.owner.is_empty(), |c| {
                                c.child(text(
                                    key.owner.clone(),
                                    13.5,
                                    theme::muted_foreground()
                                ))
                            })
                            .child(
                                text(
                                    grouped(&key.fingerprint),
                                    12.5,
                                    theme::muted_foreground()
                                )
                                .font_family(theme::mono())
                            )
                            .child(text(
                                key.state.clone(),
                                13.5,
                                if key.good {
                                    theme::success()
                                } else {
                                    theme::error_text()
                                }
                            ))
                    )
                    .child(end)
                    .into_any_element()
            })
            .collect();
        column()
            .gap(px(12.))
            .child(text(
                "Packages signed with one of these are accepted. The \
                 fingerprint is what tells a key from another of the same \
                 name.",
                14.,
                theme::muted_foreground()
            ))
            .child(list(rows))
            .into_any_element()
    }

    /// The extensions, and the plugins they and others brought.
    fn render_extensions(&self, cx: &mut Context<Self>) -> AnyElement {
        let added: Vec<_> = self
            .reads
            .added
            .iter()
            .map(|extension| {
                let task = Task::new(
                    format!("Removing {}", extension.name),
                    &["extension", "remove", &extension.source],
                    Scope::User,
                    Purpose::Change
                );
                let ask = Press::ask(
                    format!("Remove {}?", extension.name),
                    "What it set up is taken back.".to_string(),
                    "Remove",
                    task
                );
                let remove = self.press_button(
                    format!("drop-extension-{}", extension.name),
                    "Remove",
                    &extension.name,
                    ask,
                    cx
                );
                let changes =
                    extension.changes.iter().map(|c| c.about.as_str());
                setting(
                    &extension.name,
                    &format!("{}\n{}", extension.description, points(changes)),
                    remove.into_any_element()
                )
            })
            .collect();
        let plugins: Vec<_> = self
            .reads
            .plugins
            .iter()
            .map(|plugin| {
                let line = match plugin.trust {
                    Trust::Trusted => "You trusted it: Zoi runs it.",
                    Trust::Changed => {
                        "It changed since you trusted it, so Zoi does not run \
                         it."
                    }
                    Trust::New => "Zoi does not run it until you trust it."
                };
                let end = if plugin.trust == Trust::Trusted {
                    said("Trusted")
                } else {
                    let task = Task::new(
                        format!("Trusting {}", plugin.name),
                        &["extension", "trust", "--", &plugin.name],
                        Scope::User,
                        Purpose::Change
                    );
                    let ask = Press::ask(
                        format!("Trust {}?", plugin.name),
                        format!(
                            "It is a program that Zoi runs every time, and it \
                             can do anything you can. Only trust it if you \
                             know where it is from. It is in {}",
                            plugin.path.display()
                        ),
                        "Trust it",
                        task
                    );
                    self.press_button(
                        format!("trust-{}", plugin.name),
                        "Trust",
                        &plugin.name,
                        ask,
                        cx
                    )
                    .into_any_element()
                };
                setting(&plugin.name, line, end)
            })
            .collect();
        let offers: Vec<_> = self
            .extensions
            .iter()
            .filter(|offer| {
                !self.reads.added.iter().any(|a| a.name == offer.name)
            })
            .map(|offer| {
                let look = self.press_button(
                    format!("add-{}", offer.source),
                    "Add",
                    &offer.name,
                    Press::Run(look_at_extension(&offer.source)),
                    cx
                );
                setting(
                    &offer.name,
                    &offer.description,
                    look.into_any_element()
                )
            })
            .collect();
        if added.is_empty() && plugins.is_empty() && offers.is_empty() {
            return empty(
                IconName::Blocks,
                "No extensions",
                "An extension changes how Zoi itself is set up, such as which \
                 registries it uses. Your registries offer none.",
                None
            );
        }
        let parts =
            [("Added", added), ("Plugins", plugins), ("On offer", offers)];
        column()
            .gap(px(26.))
            .children(
                parts
                    .into_iter()
                    .filter(|(_, rows)| !rows.is_empty())
                    .map(|(title, rows)| part(title, rows))
            )
            .into_any_element()
    }

    /// The registries in use.
    fn render_registries(&self, cx: &mut Context<Self>) -> AnyElement {
        let sources: Vec<_> = self
            .sources
            .iter()
            .map(|source| {
                let handle = source.handle.clone();
                let name = source.name.clone();
                let remove = (!source.main).then(|| {
                    link(format!("drop-{handle}"), "Remove").on_click(
                        cx.listener(move |this, _, window, cx| {
                            this.open_dialog(
                                Dialog::Confirm {
                                    title: format!("Stop using {name}?"),
                                    text: "What you installed from it stays, \
                                           but gets no more updates."
                                        .to_string(),
                                    yes: "Remove".to_string(),
                                    action: Action::Run(Task::new(
                                        format!("Removing {name}"),
                                        &["sync", "remove", &handle],
                                        Scope::User,
                                        Purpose::Change
                                    ))
                                },
                                window,
                                cx
                            );
                        })
                    )
                });
                panel()
                    .p(px(18.))
                    .flex()
                    .flex_row()
                    .items_start()
                    .gap(px(16.))
                    .child(well(IconName::Package, 44., theme::primary()))
                    .child(
                        column()
                            .flex_1()
                            .min_w_0()
                            .child(
                                text(source.name.clone(), 17., theme::strong())
                                    .font_weight(theme::semibold())
                            )
                            .when(!source.description.is_empty(), |c| {
                                c.child(text(
                                    source.description.clone(),
                                    14.,
                                    theme::muted_foreground()
                                ))
                            })
                            .child(
                                text(
                                    source.url.clone(),
                                    13.,
                                    theme::muted_foreground()
                                )
                                .font_family(theme::mono())
                                .truncate()
                            )
                            .child(self.render_repos(source, cx))
                    )
                    .child(
                        text(
                            format!("{} packages", source.count),
                            14.,
                            theme::muted_foreground()
                        )
                        .flex_shrink_0()
                    )
                    .children(remove)
                    .when(source.main, |r| {
                        r.child(
                            column()
                                .items_end()
                                .flex_shrink_0()
                                .children(self.render_address(cx))
                        )
                    })
            })
            .collect();
        // Without its list nothing else tells where it is, and a wrong address
        // could not be corrected.
        let unread = !self.sources.iter().any(|source| source.main);
        let unread = (unread && !self.reads.main.url.is_empty()).then(|| {
            list(vec![setting(
                "The main registry could not be read yet",
                &self.reads.main.url,
                row()
                    .gap(px(12.))
                    .flex_shrink_0()
                    .children(self.render_address(cx))
                    .into_any_element()
            )])
        });
        column()
            .gap(px(10.))
            .children(unread)
            .children(sources)
            .child(list(vec![Self::archive_row(cx)]))
            .children(
                self.render_unused(cx)
                    .map(|unused| column().mt(px(14.)).child(unused))
            )
            .child(Topic::Registry.note().mt(px(14.)))
            .into_any_element()
    }

    /// The page's heading, with what can be done with registries on their
    /// tab.
    fn sources_title(&self, tab: Tab, cx: &mut Context<Self>) -> AnyElement {
        let title = page_title(
            "Sources",
            "Where software comes from, and what Zoi trusts."
        );
        let ask = |id, label, question| {
            button(id, label, Look::Plain).on_click(cx.listener(
                move |this, _, window, cx| {
                    this.open_dialog(Dialog::Ask(question), window, cx);
                }
            ))
        };
        match tab {
            Tab::Registries => {}
            Tab::Snap => return title.into_any_element(),
            Tab::Flatpak => {
                return title
                    .children(self.remote_buttons(cx))
                    .into_any_element();
            }
            Tab::Keys => {
                return title
                    .child(
                        button("key-file", "Add from a file", Look::Plain)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.choose_key(cx);
                            }))
                    )
                    .child(ask("key", "Add a key", Question::Key))
                    .into_any_element();
            }
            Tab::Extensions => {
                return title
                    .child(ask(
                        "extension",
                        "Add an extension",
                        Question::AddExtension
                    ))
                    .into_any_element();
            }
        }
        let checking = self
            .jobs
            .iter()
            .any(|j| matches!(j.action, Action::Refresh { .. }));
        title
            .child(ask("add-repo", "Add a repository", Question::Repository))
            .child(ask("add-registry", "Add a registry", Question::Registry))
            .child(
                button("check", "Fetch again", Look::Plain)
                    .disabled(checking)
                    .on_click(
                        cx.listener(|this, _, _, cx| this.check_again(cx))
                    )
            )
            .into_any_element()
    }

    /// The page, at `tab`.
    pub fn render_sources(
        &self,
        tab: Tab,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let mut all = Tab::ALL.to_vec();
        if !flatpak::SUPPORTED {
            all.retain(|(tab, _)| *tab != Tab::Flatpak);
        }
        if !snap::SUPPORTED {
            all.retain(|(tab, _)| *tab != Tab::Snap);
        }
        let content = match tab {
            Tab::Registries => self.render_registries(cx),
            Tab::Keys => self.render_keys(cx),
            Tab::Extensions => self.render_extensions(cx),
            Tab::Flatpak => self.render_remotes(cx),
            Tab::Snap => self.render_snaps(cx)
        };
        column()
            .child(self.sources_title(tab, cx))
            .child(tabs("sources-tabs", all, tab, View::Sources, cx))
            .child(content)
            .into_any_element()
    }
}
