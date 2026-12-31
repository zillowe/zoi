//! What is outdated, the system's and the user's apart.

use gpui_kit::assets::IconName;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, Hsla, InteractiveElement, IntoElement, ParentElement,
    SharedString, Styled, TestSupportExt as _, div, px
};
use napled::prelude::Checkbox;
use zoi_core::pin::LockKind;
use zoi_core::types::Scope;

use crate::app::{Load, SoftwareCenter};
use crate::flatpak::protocol::Part;
use crate::flatpak::{Change, Newer, updates};
use crate::model::{Action, Purpose, Task, Update, scope_name};
use crate::pages::chores::Press;
use crate::pages::setup::setting;
use crate::pages::{empty, loading, page_title};
use crate::snap::{self, Confinement};
use crate::theme;
use crate::widgets::{
    Look, button, column, heading, icon, link, list, notice, row, size, text,
    well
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

/// What a row of the list shows.
struct Line {
    /// What tells it from the others in its scope.
    key: String,
    /// Whom it is for.
    scope: Scope,
    /// The name people see.
    title: String,
    /// Its icon.
    mark: AnyElement,
    /// A word beside the name, in its colour.
    tag: Option<(&'static str, Hsla)>,
    /// A line below the name.
    note: Option<String>,
    /// The installed version and the new one, where that tells anything.
    versions: (Option<String>, Option<String>),
    /// How many bytes are downloaded, if that is known.
    bytes: Option<u64>,
    /// Whether it is being updated.
    busy: bool,
    /// What its button does.
    does: Vec<Action>
}

/// What there is to say of `newer` besides its version.
fn note_of(newer: &Newer) -> Option<String> {
    if let Some(other) = &newer.becomes {
        return Some(format!("Goes by another name now: {}", other.id));
    }
    let (runtime, _) = newer.brings.as_ref()?;
    Some(format!(
        "Brings a runtime: {} {}",
        runtime.id, runtime.branch
    ))
}

impl SoftwareCenter {
    /// A row: what it is, from which version to which, and how large.
    fn update_line(&self, line: Line, cx: &mut Context<Self>) -> AnyElement {
        let Line {
            key,
            scope,
            title,
            mark,
            tag,
            note,
            versions,
            bytes,
            busy,
            does
        } = line;
        let versions = match versions {
            (Some(from), Some(to)) => row()
                .gap(px(7.))
                .child(text(from, 14., theme::muted_foreground()))
                .child(icon(
                    IconName::ChevronRight,
                    13.,
                    theme::muted_foreground()
                ))
                .child(text(to, 14., theme::foreground()).min_w_0().truncate()),
            (_, Some(to)) => {
                row().child(text(to, 14., theme::foreground()).truncate())
            }
            // The same version, built again.
            _ => row().child(text("New build", 14., theme::muted_foreground()))
        };
        row()
            .id(SharedString::from(format!("update-{key}")))
            .gap(px(14.))
            .px(px(16.))
            .py(px(9.))
            .when(self.picked.is_some(), |r| {
                let key = key.clone();
                r.child(
                    Checkbox::new(SharedString::from(format!("pick-{key}")))
                        .aria_label(format!("Update {title}"))
                        .checked(self.is_picked(&key, scope))
                        .on_change(cx.listener(
                            move |this, on: &bool, _, cx| {
                                this.pick(&key, scope, *on, cx);
                            }
                        ))
                )
            })
            .child(mark)
            .child(
                column()
                    .flex_1()
                    .min_w_0()
                    .child(
                        row()
                            .gap(px(10.))
                            .child(
                                text(title.clone(), 15., theme::strong())
                                    .font_weight(theme::medium())
                                    .min_w_0()
                                    .truncate()
                            )
                            .children(tag.map(|(name, color)| {
                                text(name, 12.5, color)
                                    .flex_shrink_0()
                                    .px(px(8.))
                                    .rounded_full()
                                    .bg(color.opacity(0.12))
                            }))
                    )
                    .children(note.map(|note| {
                        text(note, 13., theme::muted_foreground())
                    }))
            )
            .child(versions.w(px(190.)).flex_shrink_0())
            .child(
                text(
                    bytes.map(size).unwrap_or_default(),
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
                        SharedString::from(format!("only-{key}")),
                        if busy { "Working…" } else { "Update" },
                        Look::Open
                    )
                    .aria_label(format!("Update only {title}"))
                    .disabled(busy)
                    .on_click(cx.listener(
                        move |this, _, _, cx| {
                            for action in &does {
                                match action {
                                    // Some are asked about first.
                                    Action::Snap(order) => {
                                        this.update_snap(order.name(), cx);
                                    }
                                    action => this.start(action.clone(), cx)
                                }
                            }
                        }
                    ))
                )
            })
            .test_support()
            .into_any_element()
    }

    /// The row of an update of Zoi's.
    fn update_row(
        &self,
        update: &Update,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let exact = self.software(&update.source);
        let mark = match exact
            .or_else(|| self.software(whole_package(&update.source)))
        {
            Some(software) => self.icon_of(software, 32., cx),
            None => well(IconName::Package, 32., theme::primary())
                .into_any_element()
        };
        let line = Line {
            key: update.source.clone(),
            scope: update.scope,
            // The catalogue may have come after the updates were looked for.
            title: exact.map_or(&update.title, |s| &s.title).clone(),
            mark,
            tag: update
                .security
                .then(|| ("Security fix", theme::warning_text())),
            note: None,
            versions: (Some(update.from.clone()), Some(update.to.clone())),
            bytes: Some(update.download_size),
            busy: self.is_busy(&update.source),
            does: vec![Action::update(update.source.clone(), update.scope)]
        };
        self.update_line(line, cx)
    }

    /// The row of an application of Flatpak's.
    fn flatpak_row(&self, newer: &Newer, cx: &mut Context<Self>) -> AnyElement {
        let software = self.of_ref(&newer.reference);
        let mark = match software {
            Some(software) => self.icon_of(software, 32., cx),
            None => well(IconName::Package, 32., theme::primary())
                .into_any_element()
        };
        let line = Line {
            key: newer.row(),
            scope: newer.scope(),
            title: newer.title.clone(),
            mark,
            tag: Some(("Flatpak", theme::muted_foreground())),
            note: note_of(newer)
                .or_else(|| newer.is_here.then(|| "Downloaded".to_string())),
            versions: (newer.from.clone(), newer.to.clone()),
            bytes: Some(newer.bytes()).filter(|bytes| *bytes > 0),
            busy: self.is_updating(newer),
            does: vec![Action::Flatpak(
                Change::Update {
                    references: vec![newer.reference.clone()],
                    at: newer.installation.clone(),
                    part: newer.part()
                }
                .into()
            )]
        };
        self.update_line(line, cx)
    }

    /// The row of a snap.
    fn newer_snap_row(
        &self,
        newer: &snap::Newer,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let mark = match self.software(&newer.row()) {
            Some(software) => self.icon_of(software, 32., cx),
            None => well(IconName::Package, 32., theme::primary())
                .into_any_element()
        };
        let line = Line {
            key: newer.row(),
            scope: Scope::System,
            title: newer.title.clone(),
            mark,
            tag: Some(("Snap", theme::muted_foreground())),
            note: newer.asks.map(|asks| {
                match asks {
                    Confinement::Devmode => "The new version is for testing",
                    _ => "The new version has no sandbox"
                }
                .to_string()
            }),
            // The same version, built again, is told by the row itself.
            versions: if newer.from == newer.to {
                (None, None)
            } else {
                (Some(newer.from.clone()), Some(newer.to.clone()))
            },
            bytes: newer.download,
            busy: self.is_busy(&newer.row()),
            does: vec![Action::Snap(newer.order())]
        };
        self.update_line(line, cx)
    }

    /// The row of all of Flatpak's runtimes in `scope`, and below it one for
    /// each when it is open.
    fn runtime_rows(
        &self,
        scope: Scope,
        cx: &mut Context<Self>
    ) -> Vec<AnyElement> {
        let runtimes: Vec<&Newer> = self.outdated.runtimes_in(scope).collect();
        if runtimes.is_empty() {
            return Vec::new();
        }
        let open = self.runtimes_open.contains(&scope);
        let bytes: u64 = runtimes.iter().map(|one| one.bytes()).sum();
        let does = self
            .outdated
            .changes(|one| !one.reference.app && one.scope() == scope)
            .into_iter()
            .map(|change| Action::Flatpak(change.into()))
            .collect();
        let line = Line {
            key: updates::runtimes(scope),
            scope,
            title: "Flatpak runtimes".to_string(),
            mark: well(IconName::Blocks, 32., theme::primary())
                .into_any_element(),
            tag: None,
            note: Some("What applications from Flatpak run on".to_string()),
            versions: (
                None,
                Some(match runtimes.len() {
                    1 => "1 new build".to_string(),
                    n => format!("{n} new builds")
                })
            ),
            bytes: Some(bytes).filter(|bytes| *bytes > 0),
            busy: runtimes.iter().any(|one| self.is_updating(one)),
            does
        };
        let label = if open {
            "Hide what is in there"
        } else {
            "Show what is in there"
        };
        let toggle = row().px(px(62.)).py(px(7.)).child(
            link(
                SharedString::from(format!("runtimes-{}", scope_name(scope))),
                label
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                if this.runtimes_open.contains(&scope) {
                    this.runtimes_open.retain(|one| *one != scope);
                } else {
                    this.runtimes_open.push(scope);
                }
                cx.notify();
            }))
        );
        let mut rows =
            vec![self.update_line(line, cx), toggle.into_any_element()];
        if open {
            rows.extend(runtimes.into_iter().map(|one| {
                row()
                    .gap(px(14.))
                    .pl(px(62.))
                    .pr(px(16.))
                    .py(px(7.))
                    .child(
                        text(one.title.clone(), 14., theme::foreground())
                            .flex_1()
                            .min_w_0()
                            .truncate()
                    )
                    .children(one.download.map(|bytes| {
                        text(size(bytes), 14., theme::muted_foreground())
                    }))
                    .into_any_element()
            }));
        }
        rows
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
        let snaps = Some(&self.snaps.newer)
            .filter(|snaps| scope == Scope::System && !snaps.is_empty());
        let has_own = !updates.is_empty() || snaps.is_some();
        let mut rows: Vec<_> = updates
            .into_iter()
            .map(|u| self.update_row(u, cx))
            .collect();
        for newer in self.outdated.apps.iter().filter(|o| o.scope() == scope) {
            rows.push(self.flatpak_row(newer, cx));
        }
        rows.extend(self.runtime_rows(scope, cx));
        for newer in snaps.into_iter().flatten() {
            rows.push(self.newer_snap_row(newer, cx));
        }
        if rows.is_empty() {
            return None;
        }
        let (name, title, note) = match scope {
            Scope::System if has_own => {
                (IconName::Users, "System", "Asks for your password")
            }
            // Flatpak lets whoever sits at the computer update these.
            Scope::System => {
                (IconName::Users, "System", "Usually needs no password")
            }
            _ => (IconName::User, "Yours", "No password needed")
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
        // Zoi's own first, when it could not look at all.
        let failed = match &self.updates {
            Load::Failed(error) => Some(format!("Zoi's updates: {error}")),
            Load::Loading | Load::Ready(_) => None
        };
        let unasked = &self.flatpak.unasked;
        let snaps = self.snaps.unasked.as_ref();
        let snaps = snaps.map(|why| format!("Snap's updates: {why}"));
        let unchecked: Vec<&String> = failed
            .iter()
            .chain(&self.unchecked)
            .chain(unasked)
            .chain(&snaps)
            .chain(&self.firmware.found.unchecked)
            .collect();
        if unchecked.is_empty() {
            return None;
        }
        let named = unchecked
            .iter()
            .take(NAMED)
            .map(|line| line.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        let line = match unchecked.len().saturating_sub(NAMED) {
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
        let downloading = self.jobs.iter().any(|job| match &job.action {
            Action::Update { download, .. } => *download,
            Action::Flatpak(order) => matches!(
                order.change,
                Change::Update {
                    part: Part::Download,
                    ..
                }
            ),
            _ => false
        });
        let done = self.is_downloaded();
        rows.push(setting(
            "Download now, install later",
            if !self.snaps.newer.is_empty() {
                "Nothing is changed until you install them. This is not for \
                 snaps: Snap downloads those when it installs them."
            } else if done
                && self.outdated.all().any(|one| one.brings.is_some())
            {
                "They are downloaded. Those from Flatpak that bring a runtime \
                 still need a connection."
            } else if done {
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
        let flatpaks = self.held_flatpaks(cx);
        let snaps = self.held_snaps(cx);
        if held.is_empty() && flatpaks.is_empty() && snaps.is_empty() {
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
            .collect::<Vec<_>>();
        let rows = rows.into_iter().chain(flatpaks).chain(snaps).collect();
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
                    this.update_picked(cx);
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

    /// `page`, which has no updates of software, below those of firmware:
    /// neither waits for the other.
    fn beside_firmware(
        &self,
        page: AnyElement,
        cx: &mut Context<Self>
    ) -> AnyElement {
        column()
            .gap(px(26.))
            .children(self.render_firmware_finish())
            .children(self.render_firmware_offers(cx))
            .child(page)
            .into_any_element()
    }

    /// The updates.
    pub fn render_updates(&mut self, cx: &mut Context<Self>) -> AnyElement {
        /// What a snapshot is good for.
        const SNAPSHOT: &str =
            "If something breaks, go back from History or from the boot menu.";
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
        let count = self.count_software();
        let updates = match &self.updates {
            // Flatpak's do not wait for Zoi's, nor go with them.
            Load::Loading | Load::Failed(_) if count > 0 => Vec::new(),
            Load::Loading => {
                return self
                    .beside_firmware(loading("Looking for new versions…"), cx);
            }
            Load::Failed(error) => {
                let page = empty(
                    IconName::RefreshCw,
                    "Could not look for new versions",
                    error,
                    Some(again().on_click(
                        cx.listener(|this, _, _, cx| this.check_again(cx))
                    ))
                );
                return self.beside_firmware(page, cx);
            }
            Load::Ready(updates) => updates.clone()
        };
        // Not that there are none before that is known.
        if count == 0 && checking {
            return self
                .beside_firmware(loading("Looking for new versions…"), cx);
        }
        let unchecked = self.render_unchecked();
        if count == 0 {
            let again = again()
                .on_click(cx.listener(|this, _, _, cx| this.check_again(cx)));
            let page = if unchecked.is_some() {
                empty(
                    IconName::RefreshCw,
                    "No updates found",
                    "There may be some for what could not be checked.",
                    Some(again)
                )
            } else if self.snaps.asking && !self.asking {
                empty(
                    IconName::RefreshCw,
                    "Asking the Snap Store",
                    "Nothing else has updates. What Snap has shows up here.",
                    Some(again)
                )
            } else if self.asking {
                empty(
                    IconName::RefreshCw,
                    "Asking Flatpak's sources",
                    "Zoi has no updates. What Flatpak has shows up here.",
                    Some(again)
                )
            } else {
                empty(
                    IconName::Check,
                    if self.firmware.found.offers.is_empty() {
                        "Everything is up to date"
                    } else {
                        "Your software is up to date"
                    },
                    "New versions show up here.",
                    Some(again)
                )
            };
            return column()
                .gap(px(26.))
                .children(self.render_firmware_finish())
                .children(unchecked)
                .children(self.render_firmware_offers(cx))
                .children(self.render_loose(cx))
                .children(self.render_new_zoi(cx))
                .child(page)
                .children(self.render_held_back())
                .children(self.render_held(cx))
                .into_any_element();
        }
        let own: u64 = updates.iter().map(|u| u.download_size).sum();
        let snaps: u64 =
            self.snaps.newer.iter().filter_map(|one| one.download).sum();
        let bytes = size(
            own.saturating_add(self.outdated.bytes())
                .saturating_add(snaps)
        );
        let title = match count {
            1 => "1 update".to_string(),
            n => format!("{n} updates")
        };
        let line = if self.updates == Load::Loading {
            "Still looking for Zoi's new versions.".to_string()
        } else if checking {
            "Looking for new versions. This list is from before.".to_string()
        } else if self.asking {
            "Still asking Flatpak's sources for new versions.".to_string()
        } else if self.snaps.asking {
            "Still asking the Snap Store for new versions.".to_string()
        } else if self.outdated.is_empty() && self.snaps.newer.is_empty() {
            format!("{bytes} to download")
        } else {
            // Flatpak and Snap often get by with less.
            format!("About {bytes} to download")
        };
        let system = updates.iter().any(|u| u.scope == Scope::System);
        let updating = self.jobs.iter().any(|job| {
            job.updates_all()
                && !matches!(job.action, Action::Update { download: true, .. })
        });
        let others =
            match (self.outdated.is_empty(), self.snaps.newer.is_empty()) {
                (true, true) => None,
                (false, true) => Some("Flatpak updates"),
                (true, false) => Some("Snap updates"),
                (false, false) => Some("Flatpak and Snap update")
            };
        let snapshot = others.map_or_else(
            || SNAPSHOT.to_string(),
            |do_it| {
                format!("{SNAPSHOT} That does not bring back what {do_it}.")
            }
        );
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
            .children(self.render_firmware_finish())
            .children(self.render_new_zoi(cx))
            .children(unchecked)
            .children(self.render_loose(cx))
            .when(system && self.options.snapshots, |page| {
                page.child(notice(
                    "snapshot-first",
                    IconName::Camera,
                    "A snapshot is taken first",
                    snapshot,
                    false
                ))
            })
            .children(self.update_group(&updates, Scope::System, cx))
            .children(self.update_group(&updates, Scope::User, cx))
            .children(self.render_firmware_offers(cx))
            .when(updates.iter().any(needs_restart), |page| {
                page.child(notice(
                    "next-restart",
                    IconName::Power,
                    "Some of these start with the next restart",
                    "You can keep working until then.",
                    true
                ))
            })
            .when(!updates.is_empty() || !self.outdated.is_empty(), |page| {
                page.child(self.render_ways(&updates, cx))
            })
            .children(self.render_held_back())
            .children(self.render_held(cx))
            .child(div())
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(target_os = "linux")]
    use crate::flatpak::{Installation, Ref};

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

    #[cfg(target_os = "linux")]
    #[test]
    fn what_an_update_brings_is_said() {
        let of = |text: &str| Ref::parse(text).expect("a ref");
        let mut newer = Newer {
            reference: of("app/org.a.B/x86_64/stable"),
            installation: Installation::User,
            title: "B".to_string(),
            from: None,
            to: None,
            commit: String::new(),
            download: None,
            brings: None,
            is_here: false,
            becomes: None
        };
        assert_eq!(note_of(&newer), None);
        newer.brings = Some((of("runtime/org.a.Platform/x86_64/5"), 0));
        assert_eq!(
            note_of(&newer).as_deref(),
            Some("Brings a runtime: org.a.Platform 5")
        );
        newer.becomes = Some(of("app/org.a.C/x86_64/stable"));
        assert_eq!(
            note_of(&newer).as_deref(),
            Some("Goes by another name now: org.a.C")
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
