//! What the window knows and shows of snaps: those that are installed, what
//! the Snap Store finds for a search, what a snap may do on this computer,
//! and what to do where there is no snapd.

mod care;
mod change;
mod file;
mod saved;
mod versions;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, Hsla, InteractiveElement, IntoElement, ParentElement,
    Styled, TestSupportExt as _, div, px
};
use napled::prelude::{Button, Checkbox, Spinner};

pub use self::file::Sought;
use super::flatpak::{Missing, install_command};
use super::setup::setting;
use super::{empty, loading};
use crate::app::{Load, PAGE, SoftwareCenter, View};
use crate::catalogue::{Catalogue, Filter};
use crate::model::{Origin, Software};
use crate::snap::{
    self, Care, Channel, Found, Known, Newer, OLDEST, Place, Snap, Standing,
    System, Trouble
};
use crate::theme;
use crate::widgets::{
    Look, button, column, heading, link, list, notice, row, size,
    terminal_note, text
};

/// How long nothing is typed before the store is asked: it is on the network,
/// and need not know every letter.
pub const PAUSE: Duration = Duration::from_millis(600);

/// How many of the snaps that were found are remembered for their pages.
const REMEMBERED: usize = 500;

/// What the store was asked for.
#[derive(Debug, Clone)]
pub struct Search {
    /// The words it was sent, or is about to be.
    pub words: String,
    /// What it found.
    pub found: Load<Vec<Snap>>,
    /// Those that were found, as rows.
    hits: Vec<Hit>
}

/// A snap that the store found, for a row.
#[derive(Debug, Clone)]
pub struct Hit {
    /// The snap itself, whatever else here is the same.
    pub entry: Software,
    /// The source of the entry whose page it leads to: that of others, when
    /// they have it too.
    pub leads_to: String
}

impl Search {
    /// One for `words` that has no answer yet.
    #[must_use]
    pub fn new(words: String) -> Self {
        Self {
            words,
            found: Load::Loading,
            hits: Vec::new()
        }
    }
}

/// What the window knows of snaps.
#[derive(Debug, Default)]
pub struct Snaps {
    /// Where snapd is asked; nowhere in tests, and where there are no snaps.
    pub place: Option<Arc<Place>>,
    /// What is known without the store, once snapd was looked for.
    pub known: Option<Arc<Known>>,
    /// Whether it is being looked for.
    looking: bool,
    /// How often it was looked for: only the last counts.
    round: usize,
    /// What the store was asked for last.
    pub search: Option<Search>,
    /// How often something was searched for: only the last counts.
    asked: usize,
    /// The entries of snaps that were found, by source.
    seen: HashMap<String, Software>,
    /// The snaps found that are the same as an entry of others, by its
    /// source.
    same: HashMap<String, Snap>,
    /// The snap whose page was opened last, and why it could not be asked
    /// about.
    page: Option<(String, Option<Trouble>)>,
    /// What the store says now of the snap that the dialog is about to
    /// install.
    pub offer: Option<Load<Snap>>,
    /// How often that was asked: only the last counts.
    offered: usize,
    /// The newer versions there are of installed snaps.
    pub newer: Vec<Newer>,
    /// Whether the store is being asked for those.
    pub asking: bool,
    /// Why it could not be.
    pub unasked: Option<String>,
    /// The snap whose own page was opened last, and what there is to look
    /// after of it.
    pub care: Option<(String, Care)>,
    /// How often that was asked: only the last counts.
    cared: usize,
    /// What the store has of that snap in each of its channels.
    pub offers: Option<(String, Load<Vec<Channel>>)>,
    /// What is to be shown once it is known what there is.
    sought: Option<Sought>
}

impl Snaps {
    /// Nothing yet. With `live`, snapd is asked where there can be one.
    #[must_use]
    pub fn new(live: bool) -> Self {
        Self {
            place: (live && snap::SUPPORTED).then(Arc::default),
            ..Self::default()
        }
    }

    /// snapd, when it can be used.
    #[must_use]
    pub fn system(&self) -> Option<&System> {
        self.known.as_ref()?.found.ready()
    }

    /// The snaps that are installed.
    #[must_use]
    pub fn installed(&self) -> &[Snap] {
        self.known.as_ref().map_or(&[], |known| &known.snaps)
    }

    /// The entry of the snap with this source, if it was found and is nothing
    /// else.
    #[must_use]
    pub fn seen(&self, source: &str) -> Option<&Software> {
        self.seen.get(source)
    }

    /// Where to look whether snaps came or went, and how it was. Not while
    /// that is being read.
    pub(crate) fn watched(&self) -> Option<(Arc<Place>, snap::Mark)> {
        let known = self.known.as_ref().filter(|_| !self.looking)?;
        Some((Arc::clone(self.place.as_ref()?), known.mark))
    }
}

/// The command that installs snapd on a distribution of `family`.
fn snap_command(family: &str) -> Option<String> {
    // The others do not have it in their own repositories.
    matches!(family, "debian" | "fedora")
        .then(|| install_command(family, "snapd"))
        .flatten()
}

/// Who publishes `snap`, for the middle of a line.
fn publisher(snap: &Snap) -> Option<String> {
    let one = snap.publisher.as_ref()?;
    Some(match one.standing {
        Standing::Verified => format!("{}, checked by Canonical", one.name),
        Standing::Starred => format!("{}, known to Canonical", one.name),
        Standing::Unproven => format!("{}, not checked", one.name)
    })
}

/// Where `software`, which is only a snap, is from: an icon, its colour and
/// the words.
pub(super) fn snap_origin(software: &Software) -> (IconName, Hsla, String) {
    let publisher = software.snap.as_ref().and_then(|s| s.publisher.as_ref());
    let Some(publisher) = publisher else {
        return (
            IconName::Unlink,
            theme::muted_foreground(),
            "A snap from a file".to_string()
        );
    };
    match publisher.standing {
        Standing::Verified => (
            IconName::ShieldCheck,
            theme::success(),
            "From the Snap Store, publisher checked".to_string()
        ),
        Standing::Starred => (
            IconName::ShieldCheck,
            theme::muted_foreground(),
            "From the Snap Store, known publisher".to_string()
        ),
        Standing::Unproven => (
            IconName::TriangleAlert,
            theme::warning_text(),
            "From the Snap Store, publisher not checked".to_string()
        )
    }
}

/// The facts about `software` that only snaps have, each with its name.
pub(super) fn snap_facts(software: &Software) -> Vec<(&'static str, String)> {
    let Some(snap) = software.snap.as_ref().filter(|_| software.is_snap())
    else {
        return Vec::new();
    };
    let channel = snap.here.as_ref().and_then(|here| here.channel.clone());
    std::iter::once(("Kind", snap.confinement.title().to_string()))
        .chain(channel.map(|channel| ("Channel", channel)))
        .collect()
}

/// A quiet line.
fn quiet(line: &str) -> gpui_kit::Div {
    text(line.to_string(), 14.5, theme::muted_foreground())
}

impl SoftwareCenter {
    // MARK: asking

    /// Looks for snapd and what it has installed, in the background.
    pub fn look_at_snaps(&mut self, cx: &mut Context<Self>) {
        let Some(place) = self.snaps.place.clone() else {
            return;
        };
        self.snaps.looking = true;
        self.snaps.round += 1;
        let round = self.snaps.round;
        cx.spawn(async move |this, cx| {
            let known = cx.background_spawn(async move { place.read() }).await;
            let _ = this.update(cx, |this, cx| {
                if this.snaps.round != round {
                    return;
                }
                this.learn_snaps(known);
                this.look_for_newer_snaps(cx);
                this.look_in_store(cx);
                this.look_after_snap(cx);
                this.go_on_to_snap(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Takes in what is known without the store.
    pub fn learn_snaps(&mut self, known: Known) {
        self.snaps.looking = false;
        let is_new = self.snaps.installed() != known.snaps.as_slice();
        // What was updated or removed meanwhile has no newer version.
        self.snaps.newer.retain(|newer| {
            known.snaps.iter().any(|snap| {
                snap.name == newer.name && snap.version == newer.from
            })
        });
        if known.found.ready().is_none() {
            (self.snaps.asking, self.snaps.unasked) = (false, None);
        }
        self.snaps.known = Some(Arc::new(known));
        // What Zoi has is not known yet otherwise.
        if is_new && self.catalogue.ready().is_some() {
            self.list_all();
        }
    }

    /// Whether what is searched for is sent to the store.
    fn asks_store(&self) -> bool {
        self.settings.snaps && self.snaps.system().is_some()
    }

    /// Asks the store for what is searched for, once nothing more is typed.
    /// An answer to what was searched for before is dropped.
    pub(crate) fn look_in_store(&mut self, cx: &mut Context<Self>) {
        if self.view != View::Search {
            return;
        }
        let is_wanted = self.asks_store()
            && matches!(self.filter.from, None | Some(Origin::Snap));
        let words = is_wanted.then(|| snap::query(&self.query)).flatten();
        if let (Some(words), Some(search)) = (&words, &self.snaps.search)
            && search.words == *words
            && !matches!(search.found, Load::Failed(_))
        {
            return;
        }
        self.snaps.asked += 1;
        self.snaps.search = None;
        let (Some(words), Some(place)) = (words, self.snaps.place.clone())
        else {
            return;
        };
        let asked = self.snaps.asked;
        self.snaps.search = Some(Search::new(words.clone()));
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(PAUSE).await;
            let is_wanted = this.update(cx, |this, _| {
                if this.snaps.asked != asked {
                    return false;
                }
                // Whoever left meanwhile did not finish the word. It is asked
                // for when they come back.
                if this.view != View::Search {
                    this.snaps.search = None;
                }
                this.view == View::Search
            });
            if !is_wanted.unwrap_or_default() {
                return;
            }
            let found = cx
                .background_spawn(async move { place.search(&words) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.snaps.asked == asked {
                    this.learn_store(found);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Takes in what the store found.
    pub fn learn_store(&mut self, found: Result<Vec<Snap>, Trouble>) {
        if self.snaps.seen.len() > REMEMBERED {
            self.snaps.seen.clear();
        }
        if let Some(search) = &mut self.snaps.search {
            search.found = match found {
                Ok(found) => Load::Ready(found),
                Err(why) => Load::Failed(why.to_string())
            };
        }
        self.join_store();
    }

    /// Finds out which of what the store found are entries already. Each gets
    /// one of its own too, apart from the catalogue: that is not made again
    /// for every search.
    pub(crate) fn join_store(&mut self) {
        let Snaps {
            search: Some(search),
            seen,
            same,
            ..
        } = &mut self.snaps
        else {
            return;
        };
        let Load::Ready(found) = &search.found else {
            return;
        };
        let all = self.catalogue.ready();
        let software = all.map_or(&[][..], Catalogue::all);
        let matches = snap::matches(software, found);
        same.clear();
        search.hits = found
            .iter()
            .enumerate()
            .map(|(index, snap)| {
                let source = snap::source_of(&snap.name);
                // It is installed.
                if let Some(one) = all.and_then(|all| all.get(&source)) {
                    let here = one.snap_here().unwrap_or(snap);
                    return Hit {
                        entry: snap::entry(here.clone()),
                        leads_to: one.source.clone()
                    };
                }
                let entry = snap::entry(snap.clone());
                seen.insert(source.clone(), entry.clone());
                let other =
                    matches.get(&index).and_then(|at| software.get(*at));
                let leads_to = other.map_or(source, |one| {
                    same.insert(one.source.clone(), snap.clone());
                    one.source.clone()
                });
                Hit { entry, leads_to }
            })
            .collect();
    }

    /// Asks the store for all it has about the snap whose page is open. What
    /// is installed tells that itself.
    pub(crate) fn look_at_snap(&mut self, cx: &mut Context<Self>) {
        let View::Details(source) = &self.view else {
            return;
        };
        let is_known = self
            .catalogue
            .ready()
            .is_some_and(|c| c.get(source).is_some());
        let name = snap::name_in(source).filter(|_| !is_known);
        let (Some(name), Some(place)) = (name, self.snaps.place.clone()) else {
            return;
        };
        let name = name.to_string();
        self.snaps.page = Some((name.clone(), None));
        cx.spawn(async move |this, cx| {
            let wanted = name.clone();
            let found =
                cx.background_spawn(async move { place.one(&wanted) }).await;
            let _ = this.update(cx, |this, cx| {
                match found {
                    Ok(snap) => {
                        let source = snap::source_of(&name);
                        this.snaps.seen.insert(source, snap::entry(snap));
                    }
                    Err(why) => {
                        if let Some((of, trouble)) = &mut this.snaps.page
                            && *of == name
                        {
                            *trouble = Some(why);
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// The snap of `software`: the installed one, else the one that the
    /// search which was the last found.
    pub fn snap_of<'a>(&'a self, software: &'a Software) -> Option<&'a Snap> {
        software
            .snap
            .as_deref()
            .or_else(|| self.snaps.same.get(&software.source))
    }

    // MARK: a search

    /// Whether lists can be limited to snaps where the window is.
    pub(super) fn offers_snaps(&self) -> bool {
        self.catalogue.ready().is_some_and(Catalogue::has_snaps)
            || (self.view == View::Search && self.asks_store())
    }

    /// Whether only snaps are looked for, which are in a part of their own.
    pub(super) fn is_only_store(&self) -> bool {
        self.filter.from == Some(Origin::Snap) && self.snaps.search.is_some()
    }

    /// What the store found for the search that is not among `listed`.
    pub fn found_in_store(&self, listed: &[&Software]) -> Vec<&Hit> {
        // They are all snaps.
        let filter = Filter {
            from: None,
            ..self.filter
        };
        self.snaps
            .search
            .iter()
            .flat_map(|search| &search.hits)
            .filter(|hit| filter.allows(&hit.entry))
            .filter(|hit| listed.iter().all(|l| l.source != hit.leads_to))
            .collect()
    }

    /// The part of the search page for the store, with the rows `found`.
    /// It is below everything else, as it comes later: nothing that is there
    /// already moves away from under the pointer.
    pub(super) fn render_store(
        &self,
        found: &[&Hit],
        cx: &mut Context<Self>
    ) -> Option<AnyElement> {
        let search = self
            .snaps
            .search
            .as_ref()
            .filter(|_| self.view == View::Search)?;
        let content = match &search.found {
            Load::Loading => row()
                .gap(px(10.))
                .child(Spinner::new())
                .child(quiet("Looking in the Snap Store…")),
            Load::Failed(why) => row().child(quiet(why)),
            Load::Ready(_) if found.is_empty() => {
                row().child(quiet("The Snap Store has nothing else for this."))
            }
            Load::Ready(_) => {
                let rows = found
                    .iter()
                    .take(self.shown)
                    .map(|hit| self.row_to(&hit.entry, &hit.leads_to, cx))
                    .collect();
                column().gap(px(12.)).child(list(rows).w_full()).when(
                    found.len() > self.shown,
                    |c| {
                        c.child(link("more-snaps", "Show more").on_click(
                            cx.listener(|this, _, _, cx| {
                                this.shown += PAGE;
                                cx.notify();
                            })
                        ))
                    }
                )
            }
        };
        Some(
            column()
                .id("snap-store")
                .gap(px(12.))
                .mt(px(28.))
                .child(heading("From the Snap Store", 18.))
                .child(content)
                .test_support()
                .into_any_element()
        )
    }

    // MARK: a page

    /// The page of the snap `name`, of which nothing is known yet.
    pub(super) fn render_unknown_snap(&self, name: &str) -> AnyElement {
        let trouble = self
            .snaps
            .page
            .as_ref()
            .filter(|(of, _)| of == name)
            .and_then(|(_, trouble)| trouble.as_ref());
        match trouble {
            Some(why) => empty(
                IconName::Package,
                "Nothing is known about this snap",
                &why.to_string(),
                None
            ),
            None => loading("Asking the Snap Store…")
        }
    }

    /// The buttons beside the name of `software`, which is only a snap.
    pub(super) fn snap_actions(
        &self,
        software: &Software,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let Some(snap) = software.snap_here() else {
            return self.render_get(software, cx);
        };
        let is_on = snap.here.as_ref().is_some_and(|here| here.on);
        let update = self.newer_snap(software).map(|newer| {
            self.update_snap_button("update", newer, Look::Primary, cx)
        });
        let look = if update.is_some() {
            Look::Plain
        } else {
            Look::Primary
        };
        let open = snap.launch().cloned().map(|launch| {
            button("open", "Open", look).on_click(cx.listener(
                move |this, _, window, cx| {
                    this.launch(&launch, window, cx);
                }
            ))
        });
        let remove = Self::remove_snap_button(
            "remove",
            &software.source,
            snap,
            Look::Danger,
            cx
        );
        column()
            .items_end()
            .gap(px(7.))
            .child(
                row()
                    .gap(px(9.))
                    .children(update)
                    .children(open)
                    .child(remove)
            )
            .child(text(
                if is_on {
                    "Installed for everyone"
                } else {
                    "Installed, but turned off"
                },
                13.,
                theme::muted_foreground()
            ))
            .into_any_element()
    }

    /// What there is to say of the snap of `software`, below what it says of
    /// itself: what it may do on this computer first.
    pub(super) fn render_snap(
        &self,
        software: &Software,
        cx: &mut Context<Self>
    ) -> Option<AnyElement> {
        let snap = self.snap_of(software)?;
        let sandbox =
            self.snaps.system().map(|s| s.sandbox).unwrap_or_default();
        let words = sandbox.words(snap.confinement);
        let is_other = !software.is_snap();
        let mark = if words.warns {
            IconName::TriangleAlert
        } else {
            IconName::ShieldCheck
        };
        let channels: Vec<_> = snap
            .channels
            .iter()
            .map(|channel| {
                setting(
                    &channel.name,
                    &format!(
                        "Version {}, {}",
                        channel.version,
                        channel.confinement.title().to_lowercase()
                    ),
                    div().into_any_element()
                )
            })
            .collect();
        Some(
            column()
                .id("snap")
                .gap(px(12.))
                .mt(px(28.))
                .child(heading(
                    if is_other { "As a snap" } else { "Sandbox" },
                    18.
                ))
                .when(is_other, |c| {
                    c.child(list(vec![self.snap_row(software, snap, cx)]))
                })
                .child(notice(
                    "snap-sandbox",
                    mark,
                    words.title,
                    words.line,
                    words.warns
                ))
                .when(snap.is_here(), |c| {
                    c.child(list(vec![Self::care_row(snap, cx)]))
                })
                .when(channels.len() > 1, |c| {
                    c.child(heading("Versions in the store", 18.).mt(px(12.)))
                        .child(list(channels))
                })
                .test_support()
                .into_any_element()
        )
    }

    /// The row of `snap` on the page of `software`, which is the same.
    fn snap_row(
        &self,
        software: &Software,
        snap: &Snap,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let mut says = vec![format!("Version {}", snap.version)];
        if let Some(bytes) = snap.download {
            says.push(format!("{} to download", size(bytes)));
        }
        let mut line = format!("{}.", says.join(", "));
        if let Some(publisher) = publisher(snap) {
            line = format!("{line} Published by {publisher}.");
        }
        let open = snap.launch().cloned().map(|launch| {
            button("snap-open", "Open", Look::Open)
                .aria_label("Open the snap")
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.launch(&launch, window, cx);
                }))
        });
        let busy = self.is_busy(&snap::source_of(&snap.name));
        let update = self.newer_snap(software).map(|newer| {
            self.update_snap_button("snap-update", newer, Look::Update, cx)
        });
        let remove = snap.is_here().then(|| {
            let source = &software.source;
            Self::remove_snap_button(
                "snap-remove",
                source,
                snap,
                Look::Open,
                cx
            )
            .aria_label("Remove the snap")
            .disabled(busy)
        });
        let install = self.snap_way(software).map(|way| {
            button("snap-install", "Install", Look::Get)
                .aria_label("Install the snap")
                .disabled(busy)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.open_dialog(way.dialog.clone(), window, cx);
                }))
        });
        setting(
            &snap.name,
            &line,
            row()
                .gap(px(8.))
                .flex_shrink_0()
                .when(snap.is_here(), |r| {
                    r.child(text(
                        "Installed for everyone",
                        13.,
                        theme::muted_foreground()
                    ))
                })
                .children(update)
                .children(open)
                .children(remove)
                .children(install)
                .into_any_element()
        )
    }

    /// Who besides Zoi has software installed, for the middle of a line.
    pub(super) fn others_with_software(&self) -> Option<&'static str> {
        let has_flatpaks = !self.flatpak.state.installed.is_empty();
        match (has_flatpaks, !self.snaps.installed().is_empty()) {
            (true, true) => Some("Flatpak and Snap"),
            (true, false) => Some("Flatpak"),
            (false, true) => Some("Snap"),
            (false, false) => None
        }
    }

    // MARK: sources

    /// The button that looks for snapd again.
    fn snap_check(cx: &mut Context<Self>) -> Button {
        button("snap-check", "Check again", Look::Primary).on_click(
            cx.listener(|this, _, _, cx| {
                this.snaps.known = None;
                this.look_at_snaps(cx);
                cx.notify();
            })
        )
    }

    /// The tab of Sources about snaps: what they are worth here, or why
    /// there are none.
    pub(super) fn render_snaps(&self, cx: &mut Context<Self>) -> AnyElement {
        /// What it is good for, and what it takes.
        const WHY: &str = "With Snap you can also install applications from \
                           Canonical's Snap Store. What you search for here \
                           is then sent to that store too.";
        let Some(known) = self.snaps.known.clone() else {
            return loading("Looking for Snap…");
        };
        match &known.found {
            Found::Absent => {
                let missing = Missing {
                    title: "Snap",
                    why: WHY,
                    package: "snap",
                    command: snap_command
                };
                self.render_missing(&missing, cx)
            }
            Found::Off => self.render_snap_off(cx),
            Found::Failing(why) => empty(
                IconName::TriangleAlert,
                "Snap did not answer",
                &format!("It is installed, but cannot be used now. {why}"),
                Some(Self::snap_check(cx))
            ),
            Found::TooOld(version) => empty(
                IconName::Blocks,
                "Snap is too old",
                &format!(
                    "It is version {version}. The Software Center needs {}.{} \
                     or newer.",
                    OLDEST.0, OLDEST.1
                ),
                None
            ),
            Found::Starting => empty(
                IconName::Blocks,
                "Snap is being set up",
                "This can take some minutes after it was installed. Check \
                 again then.",
                Some(Self::snap_check(cx))
            ),
            Found::Ready(system) => self.render_snap_ready(&known, system, cx)
        }
    }

    /// What there is to do where the service is turned off.
    fn render_snap_off(&self, cx: &mut Context<Self>) -> AnyElement {
        let command = if self.personal.managed {
            "sudo zoi service enable snapd.socket"
        } else {
            "sudo systemctl enable --now snapd.socket"
        };
        column()
            .items_center()
            .gap(px(18.))
            .child(empty(
                IconName::Blocks,
                "Snap is turned off",
                "It is installed, but its service is not running. Turn it on, \
                 then check again.",
                Some(Self::snap_check(cx))
            ))
            .child(
                terminal_note("snap-on", "Turn it on in a terminal:", command)
                    .items_center()
            )
            .into_any_element()
    }

    /// What there is to say of snapd, and the choice whether the store is
    /// searched.
    fn render_snap_ready(
        &self,
        known: &Known,
        system: &System,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let words = system.sandbox.summary();
        let mark = if words.warns {
            IconName::TriangleAlert
        } else {
            IconName::ShieldCheck
        };
        let count = match (&known.unread, known.snaps.len()) {
            (Some(why), _) => {
                format!("The installed snaps could not be read. {why}")
            }
            (None, 0) => "No snap is installed.".to_string(),
            (None, 1) => "1 snap is installed. Snap updates it by itself, \
                          several times a day."
                .to_string(),
            (None, n) => format!(
                "{n} snaps are installed. Snap updates them by itself, \
                 several times a day."
            )
        };
        let searches = Checkbox::new("snap-search")
            .aria_label("Search the Snap Store too")
            .checked(self.settings.snaps)
            .on_change(cx.listener(|this, on: &bool, window, cx| {
                let on = *on;
                this.change_settings(
                    |settings| settings.snaps = on,
                    window,
                    cx
                );
                this.snaps.search = None;
                cx.notify();
            }));
        column()
            .gap(px(16.))
            .child(notice(
                "snap-summary",
                mark,
                words.title,
                words.line,
                words.warns
            ))
            .child(list(vec![
                setting(
                    "Search the Snap Store too",
                    "What you search for is then also sent to Canonical, \
                     which runs the store. There is no list to search on this \
                     computer.",
                    searches.into_any_element()
                ),
                setting(
                    &format!("Snap {}", system.version),
                    &count,
                    div().into_any_element()
                ),
                Self::snap_file_row(cx),
            ]))
            .children(
                self.render_saved(None, cx)
                    .map(|saved| div().mt(px(12.)).child(saved))
            )
            .into_any_element()
    }
}
