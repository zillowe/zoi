//! What is newer than what Flatpak has installed, and what of that wants to
//! do more than before.
//!
//! Which updates there are is worked out here from what is installed and what
//! the remotes have: `flatpak remote-ls --updates` also lists those the user
//! holds with `flatpak mask`, and leaves out what goes by another name now.

use std::collections::HashMap;

use anyhow::{Result, anyhow};
use zoi_core::types::Scope;

use super::index::Details;
use super::permissions::{Allowed, Permissions};
use super::terms::Need;
use super::{
    Change, Flatpak, Installation, Installed, Known, Ref, THERE, Terms, same
};
use crate::model::{Update, scope_name};

/// The [`Newer::row`] of all runtimes and add-ons in `scope`.
#[must_use]
pub fn runtimes(scope: Scope) -> String {
    format!("{}runtimes-{}", same::PREFIX, scope_name(scope))
}

/// How many applications a remote is asked about at once.
const AT_ONCE: usize = 4;

/// Something with a newer build.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Newer {
    /// What it is.
    pub reference: Ref,
    /// Where it is installed.
    pub installation: Installation,
    /// The name people see.
    pub title: String,
    /// The installed version, when it is known and is another one.
    pub from: Option<String>,
    /// The new version, when it is known and is another one.
    pub to: Option<String>,
    /// The start of the new build's checksum.
    pub commit: String,
    /// About how many bytes of it are downloaded, at most.
    pub download: Option<u64>,
    /// The runtime that it brings, with about how many bytes that is.
    pub brings: Option<(Ref, u64)>,
    /// What takes its place, when it goes by another name now.
    pub becomes: Option<Ref>
}

impl Newer {
    /// What tells it from every other one.
    #[must_use]
    pub fn key(&self) -> String {
        format!(
            "{}{}/{}{}",
            same::PREFIX,
            self.reference.id,
            self.reference.branch,
            self.installation.option()
        )
    }

    /// The [`Self::key`] of the row it is in: the runtimes share one.
    #[must_use]
    pub fn row(&self) -> String {
        if self.reference.app {
            self.key()
        } else {
            runtimes(self.scope())
        }
    }

    /// About how many bytes are downloaded for it, with the runtime.
    #[must_use]
    pub fn bytes(&self) -> u64 {
        let brought = self.brings.as_ref().map_or(0, |(_, bytes)| *bytes);
        self.download.unwrap_or_default().saturating_add(brought)
    }

    /// Whom it is installed for.
    #[must_use]
    pub fn scope(&self) -> Scope {
        self.installation.scope()
    }
}

/// Everything with a newer build.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Outdated {
    /// The applications.
    pub apps: Vec<Newer>,
    /// The runtimes and add-ons, which nobody chose by themselves.
    pub runtimes: Vec<Newer>
}

impl Outdated {
    /// Whether there is nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.apps.is_empty() && self.runtimes.is_empty()
    }

    /// How many there are for people: the runtimes of the user, and those
    /// for everyone, are one each.
    #[must_use]
    pub fn count(&self) -> usize {
        let runtimes = [Scope::User, Scope::System]
            .into_iter()
            .filter(|scope| self.runtimes_in(*scope).next().is_some())
            .count();
        self.apps.len() + runtimes
    }

    /// The runtimes and add-ons in `scope`.
    pub fn runtimes_in(&self, scope: Scope) -> impl Iterator<Item = &Newer> {
        self.runtimes.iter().filter(move |one| one.scope() == scope)
    }

    /// All of it.
    pub fn all(&self) -> impl Iterator<Item = &Newer> {
        self.apps.iter().chain(&self.runtimes)
    }

    /// About how many bytes all of it is. A runtime that several bring is
    /// downloaded once.
    #[must_use]
    pub fn bytes(&self) -> u64 {
        let own = self.all().filter_map(|one| one.download);
        let mut brought: Vec<(&Installation, &Ref, u64)> = self
            .apps
            .iter()
            .filter_map(|one| {
                let (runtime, bytes) = one.brings.as_ref()?;
                Some((&one.installation, runtime, *bytes))
            })
            .collect();
        brought.sort();
        brought.dedup();
        own.chain(brought.into_iter().map(|(_, _, bytes)| bytes))
            .fold(0, u64::saturating_add)
    }

    /// The updates that `wanted` picks, one change for each installation,
    /// those for everyone first.
    pub fn changes(&self, wanted: impl Fn(&Newer) -> bool) -> Vec<Change> {
        let mut changes: Vec<(Installation, Vec<Ref>)> = Vec::new();
        for one in self.all().filter(|one| wanted(one)) {
            let reference = one.reference.clone();
            match changes.iter_mut().find(|(at, _)| *at == one.installation) {
                Some((_, references)) => references.push(reference),
                None => {
                    changes.push((one.installation.clone(), vec![reference]));
                }
            }
        }
        changes.sort_by_key(|(at, _)| *at == Installation::User);
        changes
            .into_iter()
            .map(|(at, references)| Change::Update { references, at })
            .collect()
    }

    /// It as updates to tell the user of, with all runtimes as one.
    #[must_use]
    pub fn to_tell(&self) -> Vec<Update> {
        let of = |source: String, title: String, to: String, scope| Update {
            source,
            title,
            from: String::new(),
            to,
            download_size: 0,
            scope,
            security: false
        };
        let mut updates: Vec<Update> = self
            .apps
            .iter()
            .map(|one| {
                let to = one.commit.clone();
                of(one.key(), one.title.clone(), to, one.scope())
            })
            .collect();
        if !self.runtimes.is_empty() {
            let mut commits: Vec<&str> = self
                .runtimes
                .iter()
                .map(|one| one.commit.as_str())
                .collect();
            commits.sort_unstable();
            updates.push(of(
                runtimes(Scope::System),
                "Flatpak runtimes".to_string(),
                commits.join(" "),
                Scope::System
            ));
        }
        updates
    }
}

/// An application whose update has to be agreed to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Want {
    /// The application.
    pub reference: Ref,
    /// What it may do then that it may not do now.
    pub more: Vec<Allowed>,
    /// What is agreed to by going on.
    pub terms: Terms
}

/// The error of an update that wants more than was agreed to. Nothing was
/// changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wanted(pub Vec<Want>);

impl std::fmt::Display for Wanted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Some of these want to do more than before.")
    }
}

impl std::error::Error for Wanted {}

/// Whether two starts of a checksum are of the same one.
pub(super) fn is_same_build(one: &str, other: &str) -> bool {
    one.starts_with(other) || other.starts_with(one)
}

/// Whether `name` is what `pattern` says, in which `*` stands for anything.
fn fits(pattern: &str, name: &str) -> bool {
    let Some((start, rest)) = pattern.split_once('*') else {
        return pattern == name;
    };
    let Some(mut left) = name.strip_prefix(start) else {
        return false;
    };
    let mut parts: Vec<&str> = rest.split('*').collect();
    let last = parts.pop().unwrap_or_default();
    for part in parts {
        let Some(at) = left.find(part) else {
            return false;
        };
        left = left.get(at + part.len()..).unwrap_or_default();
    }
    left.ends_with(last)
}

/// Whether the user holds `reference` with the pattern `mask`, as `flatpak
/// mask` has it: `[KIND/]ID[/ARCH[/BRANCH]]`.
fn is_held_by(mask: &str, reference: &Ref) -> bool {
    let kind = if reference.app { "app/" } else { "runtime/" };
    let mask = match mask.strip_prefix(kind) {
        Some(rest) => rest,
        None if mask.starts_with("app/") || mask.starts_with("runtime/") => {
            return false;
        }
        None => mask
    };
    let mut parts = mask.split('/');
    // What is missing or empty is anything.
    let mut is_it = |name: &str| {
        parts
            .next()
            .is_none_or(|part| part.is_empty() || fits(part, name))
    };
    is_it(&reference.id) && is_it(&reference.arch) && is_it(&reference.branch)
}

impl Known {
    /// Whether the user holds what `installed` is. Add-ons of what is held
    /// stay with it.
    fn is_held(&self, installed: &Installed) -> bool {
        let one = &installed.reference;
        let parent = one.id.rsplit_once('.').map(|(id, _)| Ref {
            id: id.to_string(),
            ..one.clone()
        });
        self.state
            .masked
            .iter()
            .filter(|(at, _)| *at == installed.installation)
            .any(|(_, mask)| {
                is_held_by(mask, one)
                    || !one.app
                        && parent.as_ref().is_some_and(|parent| {
                            is_held_by(mask, parent)
                                || is_held_by(
                                    mask,
                                    &Ref {
                                        app: true,
                                        ..parent.clone()
                                    }
                                )
                        })
            })
    }

    /// Everything with a newer build in the remote it came from.
    #[must_use]
    pub fn outdated(&self) -> Outdated {
        let mut outdated = Outdated::default();
        for one in &self.state.installed {
            let in_use = self.state.remotes.iter().any(|remote| {
                remote.enabled
                    && remote.name == one.origin
                    && remote.installation == one.installation
            });
            let key = (one.installation.clone(), one.origin.clone());
            let new = self
                .details
                .get(&key)
                .and_then(|all| all.get(&one.reference));
            let Some(new) = new.filter(|_| in_use) else {
                continue;
            };
            let becomes =
                new.end_of_life.as_ref().and_then(|e| e.successor.clone());
            if becomes.is_none() && is_same_build(&one.commit, &new.commit)
                || self.is_held(one)
            {
                continue;
            }
            let newer = self.newer(one, new, becomes);
            if one.reference.app {
                outdated.apps.push(newer);
            } else {
                outdated.runtimes.push(newer);
            }
        }
        outdated.apps.sort_by_key(|one| one.title.to_lowercase());
        outdated.runtimes.sort_by(|a, b| a.title.cmp(&b.title));
        outdated
    }

    /// What there is to know of the build `new` of `one`.
    fn newer(
        &self,
        one: &Installed,
        new: &Details,
        becomes: Option<Ref>
    ) -> Newer {
        let reference = &one.reference;
        let copy = self.on_disk.iter().find(|copy| {
            copy.installed.reference == *reference
                && copy.installed.installation == one.installation
        });
        let offered = self
            .offerings
            .iter()
            .filter(|offering| {
                offering.remote == one.origin
                    && offering.installation == one.installation
            })
            .flat_map(|offering| offering.apps.iter())
            .find(|app| {
                // Add-ons have no version here to compare it with.
                reference.app
                    && app.flatpak.as_deref().and_then(Ref::parse).as_ref()
                        == Some(reference)
            });
        let from = copy.and_then(|copy| copy.version.clone());
        let to = offered.and_then(|app| app.version.clone());
        // Another build of the same version has nothing to compare.
        let is_other = from != to;
        let need = new.runtime.as_ref().map(|runtime| {
            (runtime, self.need(runtime, &one.origin, &one.installation))
        });
        let brings = match need {
            Some((runtime, Need::Missing { download, .. })) => {
                Some((runtime.clone(), download.unwrap_or_default()))
            }
            _ => None
        };
        Newer {
            title: copy.map_or_else(
                || format!("{} {}", reference.id, reference.branch),
                |copy| {
                    offered.map_or_else(
                        || copy.about.title.clone(),
                        |app| app.title.clone()
                    )
                }
            ),
            reference: reference.clone(),
            installation: one.installation.clone(),
            from: from.filter(|_| is_other),
            to: to.filter(|_| is_other),
            commit: new.commit.clone(),
            download: new.download,
            brings,
            becomes
        }
    }
}

impl Flatpak {
    /// What the updates of `references` in `at` want that is not among what
    /// was `agreed` to.
    ///
    /// # Errors
    ///
    /// Returns why it could not be found out: nothing is to be updated then.
    pub(super) fn wants(
        &self,
        references: &[Ref],
        at: &Installation,
        agreed: &[(Ref, Terms)]
    ) -> Result<Vec<Want>> {
        let mut apps = self.installed(at, true)?;
        apps.retain(|one| references.contains(&one.reference));
        let mut newest = HashMap::new();
        for remote in self.remotes(at)? {
            if apps.iter().any(|one| one.origin == remote.name) {
                newest.insert(remote.name.clone(), self.newest(&remote)?);
            }
        }
        let asked: Vec<(&Installed, &Details)> = apps
            .iter()
            .filter_map(|one| {
                Some((one, newest.get(&one.origin)?.get(&one.reference)?))
            })
            .collect();
        let mut wants = Vec::new();
        for some in asked.chunks(AT_ONCE) {
            let found: Vec<Result<Option<Want>>> =
                std::thread::scope(|threads| {
                    let running: Vec<_> = some
                        .iter()
                        .map(|(one, new)| {
                            threads.spawn(move || self.want(one, new))
                        })
                        .collect();
                    running
                        .into_iter()
                        .map(|thread| {
                            thread.join().unwrap_or_else(|_| {
                                Err(anyhow!("Flatpak could not be asked."))
                            })
                        })
                        .collect()
                });
            for want in found {
                wants.extend(want?);
            }
        }
        wants.retain(|want| {
            !agreed.iter().any(|(one, terms)| {
                *one == want.reference && *terms == want.terms
            })
        });
        Ok(wants)
    }

    /// What the build `new` of the application `one` wants, if that is more
    /// than now.
    fn want(&self, one: &Installed, new: &Details) -> Result<Option<Want>> {
        let becomes =
            new.end_of_life.as_ref().and_then(|e| e.successor.clone());
        if becomes.is_none() && is_same_build(&one.commit, &new.commit) {
            return Ok(None);
        }
        let option = one.installation.option();
        let old = one.reference.to_string();
        let name = becomes.as_ref().unwrap_or(&one.reference).to_string();
        let asked = ["remote-info", "--show-metadata", &option];
        let args = [asked.as_slice(), &[&one.origin, &name]].concat();
        let then = Permissions::read(&self.ask_within(&args, THERE)?);
        let now = Permissions::read(&self.ask(&[
            "info",
            "--show-metadata",
            &option,
            &old
        ])?);
        let more = then.beyond(&now).in_words();
        if more.is_empty() && becomes.is_none() {
            return Ok(None);
        }
        Ok(Some(Want {
            reference: one.reference.clone(),
            more,
            terms: Terms {
                permissions: then,
                runtime: None,
                becomes
            }
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mask_holds_what_flatpak_means_by_it() {
        let gimp = Ref::parse("app/org.gimp.GIMP/x86_64/stable");
        let gimp = gimp.expect("a ref");
        for (mask, holds) in [
            ("org.gimp.GIMP", true),
            ("app/org.gimp.GIMP", true),
            ("org.gimp.GIMP//stable", true),
            ("org.gimp.GIMP/x86_64/stable", true),
            ("org.gimp.*", true),
            ("*GIMP", true),
            ("*.gimp.*", true),
            ("*", true),
            ("org.gimp", false),
            ("runtime/org.gimp.GIMP", false),
            ("org.gimp.GIMP//beta", false),
            ("org.gimp.GIMP/aarch64", false),
            ("org.kde.*", false),
            ("*.gimp.*.More", false)
        ] {
            assert_eq!(is_held_by(mask, &gimp), holds, "{mask}");
        }
    }

    #[cfg(unix)]
    mod asking {
        use anyhow::Error;

        use super::*;
        use crate::flatpak::Order;
        use crate::process::Stopper;
        use crate::testing::fake::Fake;

        /// What the remotes have when everything has a newer build.
        const NEWER: &str = include_str!("../../tests/data/flatpak-newer.tsv");

        /// The metadata of an application.
        const METADATA: &str =
            include_str!("../../tests/data/flatpak-metadata.txt");

        /// A made-up Flatpak with updates.
        fn fake() -> Fake {
            let fake = Fake::new();
            fake.answer("remote-ls", NEWER, 0);
            fake
        }

        /// What is outdated in `fake`.
        fn outdated(fake: &Fake) -> Outdated {
            let cache = fake.path().join("cache");
            fake.flatpak().known(&cache).newest().outdated()
        }

        /// The IDs of `all`.
        fn ids(all: &[Newer]) -> Vec<&str> {
            all.iter().map(|one| one.reference.id.as_str()).collect()
        }

        /// Updating GIMP, with `terms`.
        fn order(terms: Vec<(Ref, Terms)>) -> Order {
            let gimp = Ref::parse("app/org.gimp.GIMP/x86_64/stable");
            Order {
                change: Change::Update {
                    references: vec![gimp.expect("a ref")],
                    at: Installation::System
                },
                terms
            }
        }

        /// Carries out `order`.
        fn carry_out(fake: &Fake, order: &Order) -> Result<Vec<String>> {
            fake.flatpak()
                .carry_out(order, &Stopper::default(), &|_| {})
        }

        /// Whether it was asked to update anything.
        fn has_updated(fake: &Fake) -> bool {
            fake.asked().iter().any(|args| {
                args.starts_with("update")
                    && !args.starts_with("update --appstream")
            })
        }

        /// What `error` says is wanted.
        fn wanted(error: &Error) -> Vec<Want> {
            error.downcast_ref::<Wanted>().expect("wants").0.clone()
        }

        #[test]
        fn what_has_a_newer_build_is_outdated() {
            let outdated = outdated(&fake());
            // Builder has the same one, and the local one no remote.
            assert_eq!(ids(&outdated.apps), ["org.gimp.GIMP"]);
            assert_eq!(ids(&outdated.runtimes), ["org.gnome.Platform"]);
            assert_eq!(outdated.count(), 2);
            let gimp = outdated.apps.first().expect("gimp");
            assert_eq!(gimp.scope(), Scope::System);
            assert_eq!(gimp.bytes(), 90_000_000 + 380_000_000);
            assert_eq!(
                gimp.brings.as_ref().map(|(r, _)| r.branch.as_str()),
                Some("52")
            );
            assert_eq!(outdated.bytes(), gimp.bytes() + 402_000_000);
            let told = outdated.to_tell();
            let titles: Vec<&str> =
                told.iter().map(|one| one.title.as_str()).collect();
            assert_eq!(titles, ["GIMP", "Flatpak runtimes"]);
        }

        #[test]
        fn a_runtime_that_several_bring_is_counted_once() {
            let mut outdated = outdated(&fake());
            let bytes = outdated.bytes();
            let mut other = outdated.apps.first().expect("gimp").clone();
            other.reference.id = "org.example.Other".to_string();
            outdated.apps.push(other.clone());
            assert_eq!(outdated.bytes(), bytes + 90_000_000);
            // The user's own copy of it is another one.
            other.installation = Installation::User;
            outdated.apps.push(other);
            assert_eq!(outdated.bytes(), bytes + 180_000_000 + 380_000_000);

            let changes = outdated.changes(|_| true);
            let whose: Vec<(&Installation, usize)> = changes
                .iter()
                .map(|c| (c.installation(), c.references().len()))
                .collect();
            assert_eq!(
                whose,
                [(&Installation::System, 3), (&Installation::User, 1)]
            );
            assert_eq!(outdated.changes(|one| !one.reference.app).len(), 1);
            assert_eq!(outdated.changes(|_| false), []);
        }

        #[test]
        fn nothing_is_outdated_when_a_remote_has_the_same() {
            let fake = Fake::new();
            assert_eq!(outdated(&fake), Outdated::default());
        }

        #[test]
        fn what_the_user_holds_is_no_update() {
            let fake = fake();
            fake.answer("mask --system", "  org.gimp.GIMP\n", 0);
            let outdated = outdated(&fake);
            assert_eq!(ids(&outdated.apps), [] as [&str; 0]);
            assert_eq!(ids(&outdated.runtimes), ["org.gnome.Platform"]);
        }

        #[test]
        fn a_remote_that_does_not_answer_is_told_of() {
            let fake = fake();
            let error = "error: Could not resolve hostname";
            fake.answer("remote-ls --system --all", error, 1);
            let cache = fake.path().join("cache");
            let known = fake.flatpak().known(&cache).newest();
            assert_eq!(known.unasked, ["Flathub: Could not resolve hostname"]);
            // What it said before is still known.
            assert!(!known.outdated().is_empty());
        }

        #[test]
        fn a_remote_that_was_just_added_is_asked() {
            let fake = Fake::new();
            let error = "error: No cached summary for remote 'flathub'";
            fake.answer("remote-ls --user --cached", error, 1);
            fake.answer("remote-ls --system --cached", error, 1);
            let cache = fake.path().join("cache");
            let known = fake.flatpak().known(&cache).newest();
            assert_eq!(known.unasked, [] as [String; 0]);
            let key = (Installation::User, "flathub".to_string());
            let details = known.details.get(&key).expect("details");
            assert_eq!(details.len(), 3);
        }

        #[test]
        fn an_update_that_wants_nothing_new_is_done() {
            let fake = fake();
            carry_out(&fake, &order(Vec::new())).expect("it works");
            assert!(has_updated(&fake));
        }

        #[test]
        fn an_update_that_wants_more_is_asked_about() {
            let fake = fake();
            let more = METADATA.replace("xdg-pictures", "home");
            fake.answer("remote-info --show-metadata", &more, 0);
            let error =
                carry_out(&fake, &order(Vec::new())).expect_err("it stops");
            let wants = wanted(&error);
            let more: Vec<&str> = wants
                .iter()
                .flat_map(|want| &want.more)
                .map(|one| one.text.as_str())
                .collect();
            assert_eq!(
                more,
                ["Read and change everything in your home folder"]
            );
            assert!(!has_updated(&fake));

            // Agreed to, it is done.
            let terms: Vec<(Ref, Terms)> = wants
                .into_iter()
                .map(|want| (want.reference, want.terms))
                .collect();
            let agreed = order(terms);
            carry_out(&fake, &agreed).expect("it works");
            assert!(has_updated(&fake));

            // But not when it wants even more by then.
            let most = METADATA.replace("xdg-pictures", "host");
            fake.answer("remote-info --show-metadata", &most, 0);
            let error = carry_out(&fake, &agreed).expect_err("it stops");
            assert_eq!(wanted(&error).len(), 1);
        }

        #[test]
        fn another_name_is_asked_about() {
            let fake = fake();
            let line = NEWER
                .lines()
                .find(|line| line.starts_with("app/org.gimp.GIMP"))
                .expect("gimp")
                .to_string()
                + "\teol-rebase=app/org.gimp.New/x86_64/stable";
            fake.answer("remote-ls", &line, 0);
            let error =
                carry_out(&fake, &order(Vec::new())).expect_err("it stops");
            let becomes: Vec<Option<String>> = wanted(&error)
                .iter()
                .map(|want| {
                    want.terms.becomes.as_ref().map(ToString::to_string)
                })
                .collect();
            let name = "app/org.gimp.New/x86_64/stable".to_string();
            assert_eq!(becomes, [Some(name)]);
            assert!(!has_updated(&fake));
        }

        #[test]
        fn what_cannot_be_compared_is_not_updated() {
            let fake = fake();
            fake.answer("remote-info", "error: Offline", 1);
            carry_out(&fake, &order(Vec::new())).expect_err("it stops");
            assert!(!has_updated(&fake));
        }
    }
}
