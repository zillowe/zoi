//! What is outdated, the system's and the user's apart.

use gpui_kit::assets::IconName;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, InteractiveElement, IntoElement, ParentElement,
    SharedString, Styled, TestSupportExt as _, div, px
};
use napled::prelude::Checkbox;
use zoi_core::pin::LockKind;
use zoi_core::types::Scope;

use crate::app::{Load, SoftwareCenter};
use crate::model::{Action, Purpose, Task, Update, scope_name};
use crate::pages::chores::Press;
use crate::pages::setup::setting;
use crate::pages::{empty, loading, page_title};
use crate::theme;
use crate::widgets::{
    Look, button, column, heading, icon, list, notice, row, size, text, well
};
use crate::zoi::whole_package;

/// Whether `update` only takes effect once the computer starts again.
fn needs_restart(update: &Update) -> bool {
    let mut parts = update.source.rsplit('/');
    let name = parts
        .next()
        .and_then(|name| name.split(':').next())
        .unwrap_or_default();
    let in_linux = parts.next() == Some("linux");
    update.scope == Scope::System
        && (name == "linux"
            || name.starts_with("linux-")
                && !name.starts_with("linux-firmware")
                && !name.starts_with("linux-pam")
            || in_linux && name == "hardened"
            || matches!(name, "systemd" | "glibc" | "dbus"))
}

/// `reason` with packages by their names alone: `@main/kate needs
/// @core/qt@<6.10` becomes `kate needs qt <6.10`.
fn plainly(reason: &str) -> String {
    let words: Vec<String> = reason
        .split(' ')
        .map(|word| {
            if !word.starts_with('@') {
                return word.to_string();
            }
            let name = word.rsplit('/').next().unwrap_or(word);
            name.replacen('@', " ", 1)
        })
        .collect();
    words.join(" ")
}

impl SoftwareCenter {
    /// A row: what it is, from which version to which, and how large.
    fn update_row(
        &self,
        update: &Update,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let busy = self.is_busy(&update.source);
        let action = Action::update(update.source.clone(), update.scope);
        let exact = self.software(&update.source);
        // The catalogue may have come after the updates were looked for.
        let title = exact.map_or(&update.title, |s| &s.title).clone();
        let mark = match exact
            .or_else(|| self.software(whole_package(&update.source)))
        {
            Some(software) => self.icon_of(software, 32., cx),
            None => well(IconName::Package, 32., theme::primary())
                .into_any_element()
        };
        row()
            .id(SharedString::from(format!("update-{}", update.source)))
            .gap(px(14.))
            .px(px(16.))
            .py(px(9.))
            .when(self.picked.is_some(), |r| {
                let source = update.source.clone();
                let scope = update.scope;
                r.child(
                    Checkbox::new(SharedString::from(format!(
                        "pick-{}",
                        update.source
                    )))
                    .aria_label(format!("Update {title}"))
                    .checked(self.is_picked(&source, scope))
                    .on_change(cx.listener(
                        move |this, on: &bool, _, cx| {
                            this.pick(&source, scope, *on, cx);
                        }
                    ))
                )
            })
            .child(mark)
            .child(
                row()
                    .flex_1()
                    .min_w_0()
                    .gap(px(10.))
                    .child(
                        text(title.clone(), 15., theme::strong())
                            .font_weight(theme::medium())
                            .min_w_0()
                            .truncate()
                    )
                    .when(update.security, |r| {
                        r.child(
                            text("Security fix", 12.5, theme::warning_text())
                                .flex_shrink_0()
                                .px(px(8.))
                                .rounded_full()
                                .bg(theme::palette().warning.opacity(0.12))
                        )
                    })
            )
            .child(
                row()
                    .gap(px(7.))
                    .w(px(190.))
                    .flex_shrink_0()
                    .child(text(
                        update.from.clone(),
                        14.,
                        theme::muted_foreground()
                    ))
                    .child(icon(
                        IconName::ChevronRight,
                        13.,
                        theme::muted_foreground()
                    ))
                    .child(
                        text(update.to.clone(), 14., theme::foreground())
                            .min_w_0()
                            .truncate()
                    )
            )
            .child(
                text(
                    size(update.download_size),
                    14.,
                    theme::muted_foreground()
                )
                .w(px(64.))
                .flex_shrink_0()
                .text_right()
            )
            .when(self.picked.is_none(), |r| {
                r.child(
                    button(
                        SharedString::from(format!("only-{}", update.source)),
                        if busy { "Working…" } else { "Update" },
                        Look::Open
                    )
                    .aria_label(format!("Update only {title}"))
                    .disabled(busy)
                    .on_click(cx.listener(
                        move |this, _, _, cx| {
                            this.start(action.clone(), cx);
                        }
                    ))
                )
            })
            .test_support()
            .into_any_element()
    }

    /// The updates of one scope, under a heading.
    fn update_group(
        &self,
        updates: &[Update],
        scope: Scope,
        cx: &mut Context<Self>
    ) -> Option<AnyElement> {
        let mut updates: Vec<_> =
            updates.iter().filter(|u| u.scope == scope).collect();
        // What matters most comes first.
        updates.sort_by_key(|u| !u.security);
        let rows: Vec<_> = updates
            .into_iter()
            .map(|u| self.update_row(u, cx))
            .collect();
        if rows.is_empty() {
            return None;
        }
        let (name, title, note) = if scope == Scope::System {
            (IconName::Users, "System", "Asks for your password")
        } else {
            (IconName::User, "Yours", "No password needed")
        };
        Some(
            column()
                .gap(px(9.))
                .child(
                    row()
                        .gap(px(9.))
                        .px(px(2.))
                        .child(icon(name, 16., theme::strong()))
                        .child(
                            text(title, 15., theme::strong())
                                .font_weight(theme::medium())
                        )
                        .child(text(note, 13.5, theme::muted_foreground()))
                )
                .child(list(rows))
                .into_any_element()
        )
    }

    /// Says what could not be checked, if anything.
    fn render_unchecked(&self) -> Option<AnyElement> {
        /// The most of them named.
        const NAMED: usize = 5;
        if self.unchecked.is_empty() {
            return None;
        }
        let named = self
            .unchecked
            .iter()
            .take(NAMED)
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join("\n");
        let line = match self.unchecked.len().saturating_sub(NAMED) {
            0 => named,
            more => format!("{named}\nand {more} more")
        };
        Some(
            div()
                .id("unchecked")
                .child(notice(
                    "unchecked-notice",
                    IconName::TriangleAlert,
                    "Not everything could be checked",
                    line,
                    true
                ))
                .test_support()
                .into_any_element()
        )
    }

    /// The newer Zoi, where Zoi has to fetch it itself.
    fn render_new_zoi(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let new = self.new_zoi.as_ref()?;
        let task =
            Task::new("Updating Zoi", &["upgrade"], new.scope, Purpose::Change);
        let update = self.press_button(
            "update-zoi".to_string(),
            "Update",
            "Zoi",
            Press::Run(task),
            cx
        );
        Some(
            list(vec![setting(
                &format!("Zoi {}", new.to),
                &format!(
                    "A new version of Zoi itself, which installs and updates \
                     your software. You have {}.",
                    new.from
                ),
                update.into_any_element()
            )])
            .into_any_element()
        )
    }

    /// Other ways to install the `updates`.
    fn render_ways(
        &self,
        updates: &[Update],
        cx: &mut Context<Self>
    ) -> AnyElement {
        let fixes = updates.iter().filter(|u| u.security).count();
        let mut rows = Vec::new();
        if fixes > 0 && fixes < updates.len() {
            let line = if fixes == 1 {
                "1 of them fixes a known security problem.".to_string()
            } else {
                format!("{fixes} of them fix known security problems.")
            };
            rows.push(setting(
                "Only the security fixes",
                &line,
                button("update-fixes", "Update these", Look::Open)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.update_some(|update| update.security, cx);
                    }))
                    .into_any_element()
            ));
        }
        let downloading = self.jobs.iter().any(|job| {
            matches!(job.action, Action::Update { download: true, .. })
        });
        let done = self.is_downloaded();
        rows.push(setting(
            "Download now, install later",
            if done {
                "They are downloaded. Installing them needs no connection."
            } else {
                "Nothing is changed until you install them."
            },
            button(
                "download-updates",
                if downloading {
                    "Downloading…"
                } else if done {
                    "Downloaded"
                } else {
                    "Download"
                },
                Look::Open
            )
            .disabled(downloading || done)
            .on_click(cx.listener(|this, _, _, cx| this.download_all(cx)))
            .into_any_element()
        ));
        list(rows).into_any_element()
    }

    /// The updates that wait for other software, and why.
    fn render_held_back(&self) -> Option<AnyElement> {
        if self.held_back.is_empty() {
            return None;
        }
        let rows = self
            .held_back
            .iter()
            .map(|held| {
                let why = held.reason.as_ref().map_or_else(
                    || {
                        "Other software does not work with the new version yet."
                            .to_string()
                    },
                    |reason| format!("{}.", plainly(reason))
                );
                setting(
                    &held.title,
                    &why,
                    text(
                        format!("{} stays, {} is there", held.from, held.to),
                        14.,
                        theme::muted_foreground()
                    )
                    .flex_shrink_0()
                    .into_any_element()
                )
            })
            .collect();
        Some(
            column()
                .id("held-back")
                .gap(px(10.))
                .child(heading("Waiting for other software", 18.))
                .child(list(rows))
                .test_support()
                .into_any_element()
        )
    }

    /// The versions held, each with a button that lets it go.
    fn render_held(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let held = &self.reads.held;
        if held.is_empty() {
            return None;
        }
        let everyones = held.everyones.iter().map(|pin| (pin, Scope::System));
        let mine = held.mine.iter().map(|pin| (pin, Scope::User));
        let rows = everyones
            .chain(mine)
            .map(|(pin, by)| {
                let title = self
                    .catalogue
                    .ready()
                    .and_then(|all| all.named(&pin.source))
                    .map_or_else(|| pin.source.clone(), |s| s.title.clone());
                let task = Task::new(
                    format!("Letting {title} update again"),
                    &["unpin", &pin.source],
                    by,
                    Purpose::Change
                );
                let whose = if by == Scope::System {
                    ", for everyone"
                } else {
                    ""
                };
                let state = match pin.kind {
                    LockKind::Keep => format!("Stays at {}", pin.version),
                    LockKind::Range => {
                        format!("Only versions {}", pin.version)
                    }
                    LockKind::Forbid => "Is never installed".to_string()
                };
                let go = self.press_button(
                    format!("let-go-{}-{}", scope_name(by), pin.source),
                    "Let go",
                    &title,
                    Press::Run(task),
                    cx
                );
                setting(
                    &title,
                    &format!("{state}{whose}."),
                    go.into_any_element()
                )
            })
            .collect();
        Some(
            column()
                .id("held")
                .gap(px(10.))
                .child(heading("Versions held", 18.))
                .child(list(rows))
                .test_support()
                .into_any_element()
        )
    }

    /// The buttons over the updates: some or all of them.
    fn render_choose(
        &self,
        updating: bool,
        cx: &mut Context<Self>
    ) -> Vec<AnyElement> {
        if let Some(picked) = &self.picked {
            let count = picked.len();
            return vec![
                button("stop-choosing", "Cancel", Look::Plain)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.picked = None;
                        cx.notify();
                    }))
                    .into_any_element(),
                button(
                    "update-picked",
                    format!("Update {count}"),
                    Look::Primary
                )
                .disabled(count == 0)
                .on_click(cx.listener(|this, _, _, cx| {
                    let picked = this.picked.clone().unwrap_or_default();
                    this.update_some(
                        |update| {
                            picked.iter().any(|(source, scope)| {
                                *source == update.source
                                    && *scope == update.scope
                            })
                        },
                        cx
                    );
                }))
                .into_any_element(),
            ];
        }
        vec![
            button("choose", "Choose", Look::Plain)
                .aria_label("Choose which to update")
                .disabled(updating)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.picked = Some(Vec::new());
                    cx.notify();
                }))
                .into_any_element(),
            button(
                "update-all",
                if updating {
                    "Updating…"
                } else {
                    "Update everything"
                },
                Look::Primary
            )
            .disabled(updating)
            .on_click(cx.listener(|this, _, _, cx| this.update_all(cx)))
            .into_any_element(),
        ]
    }

    /// The updates.
    pub fn render_updates(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let checking = self.checking
            || self
                .jobs
                .iter()
                .any(|j| matches!(j.action, Action::Refresh { .. }));
        let again = || {
            let label = if checking {
                "Checking…"
            } else {
                "Check again"
            };
            button("check", label, Look::Plain).disabled(checking)
        };
        let updates = match &self.updates {
            Load::Loading => return loading("Looking for new versions…"),
            Load::Failed(error) => {
                let error = error.clone();
                return empty(
                    IconName::RefreshCw,
                    "Could not look for new versions",
                    &error,
                    Some(again().on_click(
                        cx.listener(|this, _, _, cx| this.check_again(cx))
                    ))
                );
            }
            Load::Ready(updates) => updates.clone()
        };
        // Not that there are none before that is known.
        if updates.is_empty() && checking {
            return loading("Looking for new versions…");
        }
        let unchecked = self.render_unchecked();
        if updates.is_empty() {
            let again = again()
                .on_click(cx.listener(|this, _, _, cx| this.check_again(cx)));
            let page = if unchecked.is_some() {
                empty(
                    IconName::RefreshCw,
                    "No updates found",
                    "There may be some for what could not be checked.",
                    Some(again)
                )
            } else {
                empty(
                    IconName::Check,
                    "Everything is up to date",
                    "New versions show up here.",
                    Some(again)
                )
            };
            return column()
                .gap(px(26.))
                .children(unchecked)
                .children(self.render_new_zoi(cx))
                .child(page)
                .children(self.render_held_back())
                .children(self.render_held(cx))
                .into_any_element();
        }
        let bytes = updates.iter().map(|u| u.download_size).sum();
        let title = match updates.len() {
            1 => "1 update".to_string(),
            n => format!("{n} updates")
        };
        let line = if checking {
            "Looking for new versions. This list is from before.".to_string()
        } else {
            format!("{} to download", size(bytes))
        };
        let system = updates.iter().any(|u| u.scope == Scope::System);
        let updating = self
            .jobs
            .iter()
            .any(|j| matches!(&j.action, Action::Update { sources, download: false, .. } if sources.is_empty()));
        column()
            .gap(px(18.))
            .child(
                page_title(&title, &line)
                    .mb(px(0.))
                    .child(again().on_click(
                        cx.listener(|this, _, _, cx| this.check_again(cx))
                    ))
                    .children(self.render_choose(updating, cx))
            )
            .children(self.render_new_zoi(cx))
            .children(unchecked)
            .when(system && self.options.snapshots, |page| {
                page.child(notice(
                    "snapshot-first",
                    IconName::Camera,
                    "A snapshot is taken first",
                    "If something breaks, go back from History or from the \
                     boot menu.",
                    false
                ))
            })
            .children(self.update_group(&updates, Scope::System, cx))
            .children(self.update_group(&updates, Scope::User, cx))
            .when(updates.iter().any(needs_restart), |page| {
                page.child(notice(
                    "next-restart",
                    IconName::Power,
                    "Some of these start with the next restart",
                    "You can keep working until then.",
                    true
                ))
            })
            .child(self.render_ways(&updates, cx))
            .children(self.render_held_back())
            .children(self.render_held(cx))
            .child(div())
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reason_names_packages_as_people_do() {
        assert_eq!(
            plainly("@main/kate needs @core/qt:base@<6.10"),
            "kate needs qt:base <6.10"
        );
        assert_eq!(
            plainly("@main/a needs the update of @core/b, which is held back"),
            "a needs the update of b, which is held back"
        );
    }

    #[test]
    fn a_kernel_needs_a_restart_and_a_library_does_not() {
        let update = |source: &str, scope| Update {
            source: source.to_string(),
            title: String::new(),
            from: String::new(),
            to: String::new(),
            download_size: 0,
            scope,
            security: false
        };
        for (source, restart) in [
            ("#zoidberg@core/linux", true),
            ("#zoidberg@core/linux-lts", true),
            ("#zoidberg@core/linux/hardened", true),
            ("#zoidberg@core/systemd:libs", true),
            ("#zoidberg@core/linux/firmware", false),
            ("#zoidberg@main/okular", false)
        ] {
            assert_eq!(
                needs_restart(&update(source, Scope::System)),
                restart,
                "{source}"
            );
        }
        assert!(!needs_restart(&update("#z@core/linux", Scope::User)));
    }
}
