//! Holding what Flatpak has installed at its version, going to an older one,
//! and which of several branches starts.

use gpui_kit::assets::IconName;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, InteractiveElement, IntoElement, ParentElement, Role,
    SharedString, Styled, TestSupportExt as _, px
};
use napled::prelude::Button;

use super::leftovers::group;
use super::review::{grave, told};
use crate::app::{Dialog, Load, SoftwareCenter, View};
use crate::flatpak::change::Mark;
use crate::flatpak::terms::Need;
use crate::flatpak::versions::{Build, hold_of, is_commit, is_wide};
use crate::flatpak::{Change, Installation, Installed, OnDisk, Ref, is_name};
use crate::model::{Action, Software};
use crate::pages::dialogs::sheet;
use crate::pages::setup::setting;
use crate::pages::{empty, loading, page_title};
use crate::theme;
use crate::widgets::{Look, button, column, heading, list, notice, row, text};

/// `name`, with the branch of `reference` when it is not the usual one.
pub(super) fn with_branch(name: &str, reference: &Ref) -> String {
    if reference.branch == "stable" {
        name.to_string()
    } else {
        format!("{name} ({})", reference.branch)
    }
}

/// The start of a checksum, which is enough for people.
fn short(commit: &str) -> &str {
    commit.get(..12).unwrap_or(commit)
}

/// The day and the minute of `date` (`2026-12-01 10:20:30 +0000`).
fn minute(date: &str) -> &str {
    date.get(..16).unwrap_or(date)
}

/// What a build is called.
fn name_of(build: &Build) -> String {
    if build.subject.is_empty() {
        format!("Build {}", short(&build.commit))
    } else {
        build.subject.clone()
    }
}

/// What there is to say of the build number `at` of a list whose first is the
/// newest. `is_here` is whether it is installed.
fn about(build: &Build, at: usize, is_here: bool) -> String {
    let mut says = Vec::new();
    if is_here {
        says.push("Installed".to_string());
    }
    if at == 0 {
        let newest = if is_here { "the newest" } else { "The newest" };
        says.push(newest.to_string());
    }
    if !build.date.is_empty() {
        says.push(minute(&build.date).to_string());
    }
    if !build.subject.is_empty() {
        says.push(short(&build.commit).to_string());
    }
    let mut line = says.join(", ");
    if at == 0 && !is_here {
        line.push_str(". Let it go and update it to get this one.");
    }
    line
}

/// The commands that do `change` in a terminal, a [`Change::Go`] of something
/// that is not held.
fn command(change: &Change, reference: &Ref, at: &Installation) -> String {
    let hold = hold(reference, at).command_line();
    let go = change.command_line();
    if *at == Installation::User {
        format!("{go} && {hold}")
    } else {
        // Flatpak only lets root do that.
        format!("sudo {go} && {hold}")
    }
}

/// Holding `reference` in `at`, and nothing else.
fn hold(reference: &Ref, at: &Installation) -> Change {
    Change::Mark {
        mark: Mark::Held,
        reference: Some(reference.clone()),
        patterns: vec![hold_of(reference)],
        at: at.clone(),
        on: true
    }
}

impl SoftwareCenter {
    /// The name of `reference` for people.
    fn title_of_ref(&self, reference: &Ref) -> String {
        self.of_ref(reference)
            .map_or_else(|| reference.id.clone(), |s| s.title.clone())
    }

    /// The button `label` that does `change` to `title` at once: it is taken
    /// back as easily.
    pub(super) fn does_button(
        &self,
        id: String,
        label: &'static str,
        title: &str,
        change: Change,
        cx: &mut Context<Self>
    ) -> Button {
        let action = Action::Flatpak(change.into());
        let waits = self.jobs.iter().any(|job| job.action == action);
        button(SharedString::from(id), label, Look::Open)
            .aria_label(format!("{title}: {label}"))
            .disabled(waits)
            .on_click(cx.listener(move |this, _, _, cx| {
                this.start(action.clone(), cx);
            }))
    }

    /// The button that holds `copy` or lets it go; none where that would let
    /// others go too. `place` tells it from the others on the page.
    fn hold_button(
        &self,
        place: &str,
        copy: &Installed,
        cx: &mut Context<Self>
    ) -> Option<Button> {
        let (reference, at) = (&copy.reference, &copy.installation);
        let patterns = self.flatpak.state.holds(reference, at);
        let loose = self
            .flatpak
            .loose
            .iter()
            .find(|one| one.reference == *reference && one.at == *at);
        let (label, change) = if let Some(loose) = loose {
            ("Hold again", loose.hold())
        } else if patterns.is_empty() {
            ("Hold", hold(reference, at))
        } else if patterns.iter().any(|one| is_wide(one)) {
            return None;
        } else {
            let let_go = Change::Mark {
                mark: Mark::Held,
                reference: Some(reference.clone()),
                patterns,
                at: at.clone(),
                on: false
            };
            ("Let go", let_go)
        };
        let id = format!(
            "flatpak-hold-{place}{}{}",
            at.option(),
            reference.to_string().replace('/', "-")
        );
        let title = self.title_of_ref(reference);
        Some(
            self.does_button(id, label, &title, change, cx)
                .disabled(self.is_at_work_on(reference))
        )
    }

    /// Whether `copy` is held, in words.
    fn about_hold(&self, copy: &Installed) -> String {
        let (reference, at) = (&copy.reference, &copy.installation);
        if self.flatpak.is_loose(reference, at) {
            return "It was let go to change its version, and is not held \
                    again yet. Updates leaves it out."
                .to_string();
        }
        let holds = self.flatpak.state.holds(reference, at);
        if holds.is_empty() {
            return "It gets new versions with the updates.".to_string();
        }
        match holds.iter().find(|one| is_wide(one)) {
            Some(wide) => format!(
                "It is held by {wide}, which can hold others too. In a \
                 terminal, flatpak mask --remove lets that go."
            ),
            None => "You hold it at this version. It gets no updates, also \
                     none that fix security problems."
                .to_string()
        }
    }

    /// The rows about the versions of the `copies` of an application.
    pub(super) fn version_rows(
        &self,
        copies: &[OnDisk],
        cx: &mut Context<Self>
    ) -> Vec<AnyElement> {
        let mut rows = Vec::new();
        for (at, copy) in copies.iter().enumerate() {
            let one = &copy.installed;
            let mut says = self.about_hold(one);
            if copies.len() > 1 {
                let whose = if one.installation == Installation::User {
                    "The one only for you"
                } else {
                    "The one for everyone"
                };
                says =
                    format!("{}. {says}", with_branch(whose, &one.reference));
            }
            // One without a source has no others.
            let older = copy.from.is_some() && is_name(&one.origin);
            let of = Box::new(one.clone());
            let older = older.then(|| {
                button(
                    SharedString::from(format!("flatpak-versions-{at}")),
                    "Older versions",
                    Look::Open
                )
                .on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.go(View::Versions(of.clone()), cx);
                    }
                ))
            });
            rows.push(setting(
                "Version",
                &says,
                row()
                    .gap(px(8.))
                    .children(older)
                    .children(self.hold_button("page", one, cx))
                    .into_any_element()
            ));
            // The branches of one place share what is in the menu.
            let starts = copies.iter().find(|other| {
                other.current
                    && other.installed.installation == one.installation
                    && other.installed.reference != one.reference
                    && other.installed.reference.id == one.reference.id
            });
            if let Some(starts) = starts.filter(|_| !copy.current) {
                let change = Change::StartWith {
                    reference: one.reference.clone(),
                    at: one.installation.clone()
                };
                let branch = &one.reference.branch;
                let title = format!("Start {branch} from the menu");
                let use_it = self.does_button(
                    format!("flatpak-start-{at}"),
                    "Use it",
                    &title,
                    change,
                    cx
                );
                rows.push(setting(
                    &title,
                    &format!(
                        "The menu starts {} now. Both have the same settings \
                         and files.",
                        starts.installed.reference.branch
                    ),
                    use_it.into_any_element()
                ));
            }
        }
        rows
    }

    /// The rows of the applications of Flatpak that are held.
    pub(in crate::pages) fn held_flatpaks(
        &self,
        cx: &mut Context<Self>
    ) -> Vec<AnyElement> {
        let mut held: Vec<(String, &OnDisk)> = self
            .flatpak
            .on_disk
            .iter()
            .filter(|copy| {
                let one = &copy.installed;
                !self
                    .flatpak
                    .state
                    .holds(&one.reference, &one.installation)
                    .is_empty()
            })
            .map(|copy| {
                let one = &copy.installed.reference;
                (with_branch(&self.title_of_ref(one), one), copy)
            })
            .collect();
        held.sort_by_key(|(title, _)| title.to_lowercase());
        held.into_iter()
            .map(|(title, copy)| {
                let one = &copy.installed;
                let version = copy.version.as_ref().map_or_else(
                    || "Stays at its version".to_string(),
                    |version| format!("Stays at {version}")
                );
                let whose = if one.installation == Installation::User {
                    ""
                } else {
                    ", for everyone"
                };
                let holds =
                    self.flatpak.state.holds(&one.reference, &one.installation);
                let by = holds.iter().find(|one| is_wide(one)).map_or_else(
                    String::new,
                    |wide| {
                        format!(
                            " It is held by {wide}, which flatpak mask \
                             --remove lets go."
                        )
                    }
                );
                setting(
                    &title,
                    &format!("{version}{whose}, from Flatpak.{by}"),
                    row()
                        .children(self.hold_button("held", one, cx))
                        .into_any_element()
                )
            })
            .collect()
    }

    /// What was let go to change its version and is not held again.
    pub(in crate::pages) fn render_loose(
        &self,
        cx: &mut Context<Self>
    ) -> Option<AnyElement> {
        let rows: Vec<AnyElement> = self
            .flatpak
            .loose
            .iter()
            .filter(|one| !one.unclear)
            .filter_map(|one| {
                let copy = self.flatpak.state.copy(&one.reference, &one.at)?;
                Some(setting(
                    &with_branch(
                        &self.title_of_ref(&one.reference),
                        &one.reference
                    ),
                    "For everyone, so holding it can ask for your password.",
                    row()
                        .children(self.hold_button("loose", copy, cx))
                        .into_any_element()
                ))
            })
            .collect();
        (!rows.is_empty()).then(|| {
            column()
                .id("flatpak-loose")
                .gap(px(10.))
                .child(notice(
                    "flatpak-loose-notice",
                    IconName::TriangleAlert,
                    "Not held any more",
                    "Changing the version was interrupted. These are left out \
                     of the updates here, but other programs that update \
                     Flatpaks would change them until they are held again.",
                    true
                ))
                .child(list(rows))
                .test_support()
                .into_any_element()
        })
    }

    /// Asks for the builds of what the open page is about, if that is about
    /// versions.
    pub(crate) fn look_at_builds(&mut self, cx: &mut Context<Self>) {
        let View::Versions(copy) = self.view.clone() else {
            return;
        };
        self.builds = Load::Loading;
        if !self.options.live {
            return;
        }
        let Some(flatpak) = self.flatpak.found.ready().cloned() else {
            self.builds =
                Load::Failed("Flatpak is not here any more.".to_string());
            return;
        };
        cx.spawn(async move |this, cx| {
            let of = copy.clone();
            let builds = cx
                .background_spawn(async move { flatpak.builds(&copy) })
                .await;
            let _ = this.update(cx, |this, cx| {
                // Another page can be open by now.
                if this.view == View::Versions(of) {
                    this.builds = match builds {
                        Ok(builds) => Load::Ready(builds),
                        Err(e) => Load::Failed(format!("{e:#}"))
                    };
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// The page with the versions of what is installed.
    pub(in crate::pages) fn render_versions(
        &self,
        of: &Installed,
        cx: &mut Context<Self>
    ) -> AnyElement {
        // It can be another build by now.
        let Some(copy) =
            self.flatpak.state.copy(&of.reference, &of.installation)
        else {
            return empty(
                IconName::Package,
                "It is not installed any more",
                "",
                None
            );
        };
        let title =
            with_branch(&self.title_of_ref(&copy.reference), &copy.reference);
        let builds = match &self.builds {
            Load::Loading => loading("Asking its source for older versions…"),
            Load::Failed(reason) => empty(
                IconName::TriangleAlert,
                "Its source did not tell its versions",
                reason,
                Some(
                    button("versions-again", "Try again", Look::Primary)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.look_at_builds(cx);
                            cx.notify();
                        }))
                )
            ),
            Load::Ready(builds) => {
                let rows = builds
                    .iter()
                    .enumerate()
                    .map(|(at, build)| self.build_row(copy, build, at, cx))
                    .collect();
                let says = if builds.len() > 1 {
                    "The newest comes first. An older one is held, so it stays \
                     until you let it go."
                } else {
                    "Its source keeps no older ones."
                };
                group("What its source has", says, rows)
            }
        };
        column()
            .gap(px(26.))
            .child(
                page_title(
                    &format!("Versions of {title}"),
                    if copy.installation == Installation::User {
                        "The one that is installed only for you."
                    } else {
                        "The one that is installed for everyone on this PC."
                    }
                )
                .mb(px(0.))
            )
            .child(list(vec![setting(
                &format!("Installed: {}", short(&copy.commit)),
                &self.about_hold(copy),
                row()
                    .children(self.hold_button("versions", copy, cx))
                    .into_any_element()
            )]))
            .child(builds)
            .into_any_element()
    }

    /// The row of `build`, the one number `at` of those of `copy`.
    fn build_row(
        &self,
        copy: &Installed,
        build: &Build,
        at: usize,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let is_here = build.is(&copy.commit);
        let source = self.of_ref(&copy.reference).map(|s| s.source.clone());
        let go = source
            .filter(|_| at > 0 && !is_here && is_commit(&build.commit))
            .map(|source| {
                let change = Change::Go {
                    reference: copy.reference.clone(),
                    at: copy.installation.clone(),
                    commit: build.commit.clone()
                };
                button(
                    SharedString::from(format!("build-{at}")),
                    "Go to it",
                    Look::Open
                )
                .aria_label(format!("Go to {}", name_of(build)))
                .disabled(self.is_at_work_on(&copy.reference))
                .on_click(cx.listener(
                    move |this, _, window, cx| {
                        let dialog = Dialog::Flatpak {
                            source: source.clone(),
                            change: change.clone()
                        };
                        this.open_dialog(dialog, window, cx);
                    }
                ))
            });
        setting(
            &name_of(build),
            &about(build, at, is_here),
            row().children(go).into_any_element()
        )
    }

    /// The question whether to do `change`, a [`Change::Go`] of `software`.
    pub(super) fn render_go(
        &self,
        software: &Software,
        change: &Change,
        cx: &mut Context<Self>
    ) -> Option<AnyElement> {
        let Change::Go {
            reference,
            at,
            commit
        } = change
        else {
            return None;
        };
        let copy = self.flatpak.state.copy(reference, at)?;
        let coming = self.coming.as_ref()?;
        let ready = coming.ready();
        let build = self
            .builds
            .ready()
            .and_then(|all| all.iter().find(|build| build.is(commit)));
        let which = build.map_or_else(
            || format!("Build {}", short(commit)),
            |build| format!("{}, {}", name_of(build), minute(&build.date))
        );
        let is_mine = *at == Installation::User;
        let title = format!("Go to another version of {}?", software.title);
        let from = software
            .copies
            .iter()
            .find(|one| one.installed == *copy)
            .and_then(|one| one.from.clone())
            .unwrap_or_else(|| copy.origin.clone());
        let mut parts = vec![
            grave(
                "Security problems that were fixed since then come back, and \
                 it gets no fixes while it is held"
                    .to_string()
            )
            .into_any_element(),
            told(
                IconName::Info,
                false,
                "It stays at this version until you let it go, on its page or \
                 in Updates"
                    .to_string()
            )
            .into_any_element(),
            told(
                IconName::Info,
                false,
                "Its settings and files stay as they are. An older version \
                 may not understand what a newer one saved"
                    .to_string()
            )
            .into_any_element(),
        ];
        if !is_mine {
            parts.push(
                told(
                    IconName::Users,
                    false,
                    "It changes for everyone on this PC. That asks for the \
                     password, and cannot be cancelled"
                        .to_string()
                )
                .into_any_element()
            );
        }
        parts.extend(Self::render_not_coming(&from, coming, cx));
        if let Some(coming) = ready {
            let need =
                coming.terms.runtime.as_ref().map_or(Need::Nothing, |one| {
                    self.flatpak.need(one, &copy.origin, at)
                });
            parts.extend(Self::render_terms(coming, &need, is_mine));
        }
        Some(
            sheet(510.)
                .id("go-sheet")
                .role(Role::AlertDialog)
                .aria_label(SharedString::from(title.clone()))
                .child(heading(title, 19.))
                .child(
                    text(which, 14.5, theme::muted_foreground())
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
                .child(Self::render_command(command(change, reference, at), cx))
                .child(Self::render_go_on(
                    "Go to it and hold it",
                    Look::Primary,
                    ready.is_none(),
                    cx
                ))
                .test_support()
                .into_any_element()
        )
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn a_build_says_which_it_is() {
        let build = Build {
            commit: "a1".repeat(32),
            subject: "Update to 2.3".to_string(),
            date: "2026-12-01 10:20:30 +0000".to_string()
        };
        assert_eq!(name_of(&build), "Update to 2.3");
        assert_eq!(
            about(&build, 1, true),
            "Installed, 2026-12-01 10:20, a1a1a1a1a1a1"
        );
        assert_eq!(
            about(&build, 0, true),
            "Installed, the newest, 2026-12-01 10:20, a1a1a1a1a1a1"
        );
        assert_eq!(
            about(&build, 0, false),
            "The newest, 2026-12-01 10:20, a1a1a1a1a1a1. Let it go and update \
             it to get this one."
        );
        let bare = Build {
            subject: String::new(),
            date: String::new(),
            ..build
        };
        assert_eq!(name_of(&bare), "Build a1a1a1a1a1a1");
        assert_eq!(about(&bare, 2, false), "");
    }

    #[test]
    fn the_commands_hold_it_too() {
        let beta = Ref::parse("app/org.a.B/x86_64/beta").expect("a ref");
        assert_eq!(with_branch("B", &beta), "B (beta)");
        let go = |at| Change::Go {
            reference: beta.clone(),
            at,
            commit: "c0".to_string()
        };
        let me = Installation::User;
        assert_eq!(
            command(&go(me.clone()), &beta, &me),
            "flatpak update --user --commit=c0 app/org.a.B/x86_64/beta && \
             flatpak mask --user app/org.a.B/x86_64/beta"
        );
        let all = Installation::System;
        assert!(command(&go(all.clone()), &beta, &all).starts_with("sudo "));
    }
}
