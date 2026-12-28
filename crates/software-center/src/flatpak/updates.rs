//! What is newer than what Flatpak has installed, and what of that wants to
//! do more than before.
//!
//! Which updates there are is worked out here from what is installed and what
//! the remotes have: `flatpak remote-ls --updates` also lists those the user
//! holds with `flatpak mask`, and leaves out what goes by another name now.

use std::fs;

use anyhow::{Context as _, Result, bail};
use zoi_core::types::Scope;

use super::change::Outcome;
use super::index::Details;
use super::permissions::{Allowed, Permissions};
use super::protocol::{Doing, Message, Part, Step};
use super::terms::{Changed, Need};
use super::{
    Change, Flatpak, Installation, Installed, Known, Order, Ref, Terms, same
};
use crate::model::{Update, scope_name};
use crate::process::{Cancelled, Said, Stopper};

/// The [`Newer::row`] of all runtimes and add-ons in `scope`.
#[must_use]
pub fn runtimes(scope: Scope) -> String {
    format!("{}runtimes-{}", same::PREFIX, scope_name(scope))
}

/// How much of a checksum tells one build from another when the user is told
/// of updates. More would tell them again of those that were told of before
/// Zoi 1.42.0, which kept as much.
const SHORT: usize = 12;

/// The start of `commit`.
fn short(commit: &str) -> &str {
    commit.get(..SHORT).unwrap_or(commit)
}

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
    /// The new build's checksum.
    pub commit: String,
    /// About how many bytes of it are downloaded, at most.
    pub download: Option<u64>,
    /// The runtime that it brings, with about how many bytes that is.
    pub brings: Option<(Ref, u64)>,
    /// Whether it was downloaded already.
    pub is_here: bool,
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
        self.own_bytes().saturating_add(brought)
    }

    /// The same without the runtime.
    fn own_bytes(&self) -> u64 {
        self.download.filter(|_| !self.is_here).unwrap_or_default()
    }

    /// How much there is to do for it. What comes along for the first time
    /// has to be looked for, which needs the network.
    #[must_use]
    pub fn part(&self) -> Part {
        if self.is_here && self.brings.is_none() && self.becomes.is_none() {
            Part::Install
        } else {
            Part::Whole
        }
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
        let own = self.all().map(Newer::own_bytes);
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
    /// those for everyone first. What was downloaded before is one of its
    /// own, which needs no network.
    pub fn changes(&self, wanted: impl Fn(&Newer) -> bool) -> Vec<Change> {
        self.split(|one| wanted(one).then(|| one.part()))
    }

    /// Downloading what is not here yet, to be installed later.
    #[must_use]
    pub fn downloads(&self) -> Vec<Change> {
        // One that goes by another name is asked about when it is installed.
        self.split(|one| {
            (!one.is_here && one.becomes.is_none()).then_some(Part::Download)
        })
    }

    /// A change for each installation and part that `part` puts something in,
    /// those for everyone first.
    fn split(&self, part: impl Fn(&Newer) -> Option<Part>) -> Vec<Change> {
        let mut changes: Vec<(&Installation, Part, Vec<Ref>)> = Vec::new();
        for one in self.all() {
            let Some(part) = part(one) else {
                continue;
            };
            let reference = one.reference.clone();
            let same = changes.iter_mut().find(|(at, other, _)| {
                **at == one.installation && *other == part
            });
            match same {
                Some((_, _, references)) => references.push(reference),
                None => {
                    changes.push((&one.installation, part, vec![reference]));
                }
            }
        }
        changes.sort_by_key(|(at, ..)| **at == Installation::User);
        changes
            .into_iter()
            .map(|(at, part, references)| Change::Update {
                references,
                at: at.clone(),
                part
            })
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
                let to = short(&one.commit).to_string();
                of(one.key(), one.title.clone(), to, one.scope())
            })
            .collect();
        if !self.runtimes.is_empty() {
            let mut commits: Vec<&str> =
                self.runtimes.iter().map(|one| short(&one.commit)).collect();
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
pub(super) fn is_held_by(mask: &str, reference: &Ref) -> bool {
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

/// Whether the user holds `one` with one of `masks`. Add-ons of what is held
/// stay with it.
fn is_held(one: &Ref, masks: &[&str]) -> bool {
    let parent = one.id.rsplit_once('.').map(|(id, _)| Ref {
        id: id.to_string(),
        ..one.clone()
    });
    masks.iter().any(|mask| {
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

impl Known {
    /// Whether the user holds what `installed` is.
    fn is_held(&self, installed: &Installed) -> bool {
        let masks: Vec<&str> = self
            .state
            .masked
            .iter()
            .filter(|(at, _)| *at == installed.installation)
            .map(|(_, mask)| mask.as_str())
            .collect();
        is_held(&installed.reference, &masks)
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
                || self.is_loose(&one.reference, &one.installation)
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
            is_here: one
                .latest
                .as_ref()
                .is_some_and(|latest| is_same_build(latest, &new.commit)),
            becomes
        }
    }
}

/// Looks at what the updates of `references` are about to do, and keeps what
/// of that nobody agreed to.
struct Judge<'a> {
    /// What is to be updated.
    references: &'a [Ref],
    /// What was agreed to.
    agreed: &'a [(Ref, Terms)],
    /// What takes the place of what, as agreed.
    replaced: Vec<(Ref, Ref)>,
    /// What would take the place of what, which has to be agreed to.
    renamed: Vec<(Ref, Ref)>,
    /// What wants more.
    wants: Vec<Want>,
    /// Whether something else would be done that is no part of an update.
    odd: bool
}

impl Judge<'_> {
    /// Whether `successor` may take the place of `reference`.
    fn may_replace(&mut self, reference: &str, successor: &str) -> bool {
        let names = Ref::parse(reference).zip(Ref::parse(successor));
        let Some((old, new)) = names else {
            return false;
        };
        if !self.references.contains(&old) {
            // What belongs to one that is replaced goes the same way.
            return !old.app
                && self.replaced.iter().any(|(one, _)| {
                    old.id
                        .strip_prefix(&one.id)
                        .is_some_and(|rest| rest.starts_with('.'))
                });
        }
        // Nobody chose a runtime by itself, and it may do nothing.
        let is_agreed = !old.app && !new.app
            || self.agreed.iter().any(|(one, terms)| {
                *one == old && terms.becomes.as_ref() == Some(&new)
            });
        let pairs = if is_agreed {
            &mut self.replaced
        } else {
            &mut self.renamed
        };
        pairs.push((old, new));
        is_agreed
    }

    /// Whether all of `steps` was agreed to.
    fn may_do(&mut self, steps: &[Step]) -> bool {
        for step in steps {
            // Runtimes and add-ons may do nothing by themselves.
            if let Some(app) = Ref::parse(&step.reference).filter(|r| r.app) {
                self.look_at(app, step);
            }
        }
        self.wants.is_empty() && self.renamed.is_empty() && !self.odd
    }

    /// Looks at `step`, which is about an `app`.
    fn look_at(&mut self, app: Ref, step: &Step) {
        if step.doing == Doing::Remove {
            // The one that ended, for the one that takes its place.
            self.odd |= !self.replaced.iter().any(|(old, _)| *old == app);
            return;
        }
        let Some(metadata) = &step.metadata else {
            self.odd = true;
            return;
        };
        let permissions = Permissions::read(metadata);
        let terms = |becomes| Terms {
            permissions: permissions.clone(),
            runtime: None,
            becomes,
            commit: step.commit.clone()
        };
        let is_agreed = |of: &Ref, terms: &Terms| {
            self.agreed
                .iter()
                .any(|(one, agreed)| one == of && agreed == terms)
        };
        let pair = self.replaced.iter().find(|(_, new)| *new == app);
        if let Some((old, new)) = pair {
            if !is_agreed(old, &terms(Some(new.clone()))) {
                // It is another one than was shown.
                self.renamed.push((old.clone(), new.clone()));
            }
            return;
        }
        if !self.references.contains(&app) {
            self.odd = true;
            return;
        }
        let now = Permissions::read(step.before.as_deref().unwrap_or(""));
        let more = permissions.beyond(&now).in_words();
        let terms = terms(None);
        if !more.is_empty() && !is_agreed(&app, &terms) {
            self.wants.push(Want {
                reference: app,
                more,
                terms
            });
        }
    }
}

impl Flatpak {
    /// The part of [`Self::carry_out`] that updates `references` in `at`.
    pub(super) fn update(
        &self,
        order: &Order,
        references: &[Ref],
        at: &Installation,
        stopper: &Stopper,
        say: &(dyn Fn(Said) + Sync)
    ) -> Result<Vec<String>> {
        if matches!(&order.change, Change::Update { part, .. }
            if *part == Part::Download)
        {
            // Nothing may do more until it is installed, which asks.
            return self
                .run(&order.change, stopper, say, &mut |asked| {
                    matches!(asked, Message::Ready(_))
                })
                .map(|outcome| outcome.printed);
        }
        say(Said::Line("Looking at what the updates may do".to_string()));
        let mut judge = Judge {
            references,
            agreed: &order.terms,
            replaced: Vec::new(),
            renamed: Vec::new(),
            wants: Vec::new(),
            odd: false
        };
        let ran =
            self.run(&order.change, stopper, say, &mut |asked| match asked {
                Message::Renamed {
                    reference,
                    successor
                } => judge.may_replace(reference, successor),
                Message::Ready(steps) => judge.may_do(steps),
                _ => false
            });
        if let Err(e) = &ran
            && e.is::<Cancelled>()
        {
            return ran.map(|outcome| outcome.printed);
        }
        if judge.odd {
            return Err(Changed.into());
        }
        let mut wants = judge.wants;
        for (old, new) in &judge.renamed {
            wants.push(self.want_instead(old, new, at)?);
        }
        if !wants.is_empty() {
            return Err(Wanted(wants).into());
        }
        let outcome = ran?;
        self.ensure_updated(references, at, &judge.replaced, &outcome)?;
        Ok(outcome.printed)
    }

    /// What there is to agree to before `new` takes the place of `old`.
    fn want_instead(
        &self,
        old: &Ref,
        new: &Ref,
        at: &Installation
    ) -> Result<Want> {
        let installed = self.installed(at)?;
        let one = installed
            .iter()
            .find(|one| one.reference == *old)
            .context("It is not installed any more.")?;
        let coming = self.coming(new, &one.origin, at)?;
        let now = self
            .files(old, at)
            .and_then(|dir| fs::read_to_string(dir.join("metadata")).ok());
        let now = Permissions::read(now.as_deref().unwrap_or_default());
        Ok(Want {
            reference: old.clone(),
            more: coming.terms.permissions.beyond(&now).in_words(),
            terms: Terms {
                runtime: None,
                becomes: Some(new.clone()),
                ..coming.terms
            }
        })
    }

    /// Makes sure that an update is only told of where there was one.
    /// Flatpak passes over what the user holds without a word, and holding
    /// something can have begun after it was listed here.
    fn ensure_updated(
        &self,
        references: &[Ref],
        at: &Installation,
        replaced: &[(Ref, Ref)],
        outcome: &Outcome
    ) -> Result<()> {
        let left: Vec<&Ref> = references
            .iter()
            .filter(|one| {
                let successor = replaced
                    .iter()
                    .find(|(old, _)| old == *one)
                    .map(|(_, new)| new);
                !outcome.has_changed(successor.unwrap_or(one))
            })
            .collect();
        if left.is_empty() {
            return Ok(());
        }
        let masks = self.masks(at).context("Not everything was updated")?;
        let masks: Vec<&str> = masks.iter().map(String::as_str).collect();
        let held: Vec<&str> = left
            .iter()
            .filter(|one| is_held(one, &masks))
            .map(|one| one.id.as_str())
            .collect();
        // The others were the newest already.
        if !held.is_empty() {
            bail!(
                "Not updated, as you hold it: {}. In a terminal, flatpak mask \
                 lists what you hold, and flatpak mask --remove lets it go.",
                held.join(", ")
            );
        }
        Ok(())
    }
}

#[cfg(all(test, target_os = "linux"))]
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

    mod asking {
        use anyhow::Error;

        use super::*;
        use crate::testing::fake::Fake;

        /// What the remotes have when everything has a newer build.
        const NEWER: &str = include_str!("../../tests/data/flatpak-newer.tsv");

        /// The metadata of an application.
        const METADATA: &str =
            include_str!("../../tests/data/flatpak-metadata.txt");

        /// A made-up Flatpak with updates.
        fn fake() -> Fake {
            let fake = Fake::new();
            fake.offered(NEWER);
            fake.plans(r#"{"update""#, &[], &[step(METADATA)]);
            fake
        }

        /// GIMP.
        fn gimp() -> Ref {
            Ref::parse("app/org.gimp.GIMP/x86_64/stable").expect("a ref")
        }

        /// Its update to a build with `metadata`.
        fn step(metadata: &str) -> Step {
            Step {
                doing: Doing::Update,
                reference: gimp().to_string(),
                commit: "22fb0db6b875".to_string(),
                metadata: Some(metadata.to_string()),
                before: Some(METADATA.to_string())
            }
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
            Order {
                change: Change::Update {
                    references: vec![gimp()],
                    at: Installation::System,
                    part: Part::Whole
                },
                terms
            }
        }

        /// Carries out `order`.
        fn carry_out(fake: &Fake, order: &Order) -> Result<Vec<String>> {
            fake.flatpak()
                .carry_out(order, &Stopper::default(), &|_| {})
        }

        /// Whether anything was updated.
        fn has_updated(fake: &Fake) -> bool {
            fake.has_done()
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
        fn what_was_downloaded_is_installed_without_the_network() {
            let mut outdated = outdated(&fake());
            let parts = |changes: Vec<Change>| -> Vec<(String, Part)> {
                let part = |change: &Change| match change {
                    Change::Update { part, .. } => *part,
                    _ => panic!("{change:?}")
                };
                changes
                    .iter()
                    .map(|one| (one.arguments().join(" "), part(one)))
                    .collect()
            };
            let downloads = parts(outdated.downloads());
            let [(command, Part::Download)] = downloads.as_slice() else {
                panic!("{downloads:?}");
            };
            assert!(command.contains(" --no-deploy "), "{command}");

            // The runtime is here, and what GIMP needs is not.
            for one in outdated.apps.iter_mut().chain(&mut outdated.runtimes) {
                one.is_here = true;
            }
            assert_eq!(outdated.downloads(), []);
            assert_eq!(outdated.bytes(), 380_000_000);
            let mut changes = parts(outdated.changes(|_| true));
            changes.sort_by_key(|(_, part)| *part == Part::Install);
            let [(whole, Part::Whole), (here, Part::Install)] =
                changes.as_slice()
            else {
                panic!("{changes:?}");
            };
            assert!(whole.contains("org.gimp.GIMP"), "{whole}");
            assert!(here.contains(" --no-pull "), "{here}");

            // Another name is asked about when it is installed.
            for one in &mut outdated.apps {
                one.is_here = false;
                one.becomes = Some(gimp());
            }
            assert_eq!(outdated.downloads(), []);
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
            fake.fail(
                r#"{"offered":{"at":"system","remote":"flathub","cached":false"#,
                "Could not resolve hostname"
            );
            let cache = fake.path().join("cache");
            let known = fake.flatpak().known(&cache).newest();
            assert_eq!(known.unasked, ["Flathub: Could not resolve hostname"]);
            // What it said before is still known.
            assert!(!known.outdated().is_empty());
        }

        #[test]
        fn a_remote_that_was_just_added_is_asked() {
            let fake = Fake::new();
            for at in ["user", "system"] {
                for remote in ["fedora", "flathub"] {
                    let asked = format!(
                        r#"{{"offered":{{"at":"{at}","remote":"{remote}","cached":true"#
                    );
                    fake.fail(&asked, "No cached summary");
                }
            }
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
            fake.plans(r#"{"update""#, &[], &[step(&more)]);
            let error =
                carry_out(&fake, &order(Vec::new())).expect_err("it stops");
            let wants = wanted(&error);
            let asked: Vec<&str> = wants
                .iter()
                .flat_map(|want| &want.more)
                .map(|one| one.text.as_str())
                .collect();
            assert_eq!(
                asked,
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

            // But not when it wants even more by then, or is another one.
            let most = METADATA.replace("xdg-pictures", "host");
            let other = Step {
                commit: "ff".to_string(),
                ..step(&more)
            };
            for other in [step(&most), other] {
                let fake = Fake::new();
                fake.plans(r#"{"update""#, &[], &[other]);
                let error = carry_out(&fake, &agreed).expect_err("it stops");
                assert_eq!(wanted(&error).len(), 1);
                assert!(!has_updated(&fake));
            }
        }

        #[test]
        fn another_name_is_asked_about() {
            let fake = fake();
            let new = "app/org.gimp.New/x86_64/stable";
            let name = gimp().to_string();
            let renamed = [(name.as_str(), new)];
            let new = Ref::parse(new).expect("a ref");
            fake.offers(&new, METADATA, "77aa");
            fake.plans(r#"{"update""#, &renamed, &[]);
            let error =
                carry_out(&fake, &order(Vec::new())).expect_err("it stops");
            let wants = wanted(&error);
            let becomes: Vec<Option<&Ref>> =
                wants.iter().map(|w| w.terms.becomes.as_ref()).collect();
            assert_eq!(becomes, [Some(&new)]);
            assert!(!has_updated(&fake));

            // Agreed to, it takes its place.
            let terms: Vec<(Ref, Terms)> = wants
                .into_iter()
                .map(|want| (want.reference, want.terms))
                .collect();
            let install = Step {
                doing: Doing::Install,
                reference: new.to_string(),
                commit: "77aa".to_string(),
                before: None,
                ..step(METADATA)
            };
            let remove = Step {
                doing: Doing::Remove,
                metadata: None,
                ..step(METADATA)
            };
            let steps = [install, remove];
            fake.plans(r#"{"update""#, &renamed, &steps);
            carry_out(&fake, &order(terms.clone())).expect("it works");
            assert!(has_updated(&fake));

            // But not another build of it than was shown.
            let [install, remove] = steps;
            let other = Step {
                commit: "ff".to_string(),
                ..install
            };
            let fake = Fake::new();
            fake.offers(&new, METADATA, "ff");
            fake.plans(r#"{"update""#, &renamed, &[other, remove]);
            let error = carry_out(&fake, &order(terms)).expect_err("it stops");
            assert_eq!(wanted(&error).len(), 1);
            assert!(!has_updated(&fake));
        }

        #[test]
        fn no_other_application_comes_with_an_update() {
            for doing in [Doing::Install, Doing::Remove] {
                let fake = fake();
                let other = Step {
                    doing,
                    reference: "app/org.a.Other/x86_64/stable".to_string(),
                    ..step(METADATA)
                };
                let steps = [step(METADATA), other];
                fake.plans(r#"{"update""#, &[], &steps);
                let error =
                    carry_out(&fake, &order(Vec::new())).expect_err("it stops");
                assert!(error.is::<Changed>(), "{error:#}");
                assert!(!has_updated(&fake));
            }
        }

        #[test]
        fn what_is_held_is_not_said_to_be_updated() {
            let fake = fake();
            // What Flatpak does then: nothing, and it says that it is done.
            fake.answer(r#"{"update""#, "\"done\"\n", 0);
            fake.answer("mask --system", "  org.gimp.GIMP\n", 0);
            let error =
                carry_out(&fake, &order(Vec::new())).expect_err("it is held");
            let error = error.to_string();
            assert!(error.contains("org.gimp.GIMP"), "{error}");
            assert!(error.contains("hold"), "{error}");
            // One that somebody updated meanwhile is no failure.
            fake.answer("mask --system", "", 0);
            carry_out(&fake, &order(Vec::new())).expect("it is the newest");
        }

        #[test]
        fn what_cannot_be_compared_is_not_updated() {
            let fake = fake();
            fake.fail(r#"{"update""#, "Offline");
            carry_out(&fake, &order(Vec::new())).expect_err("it stops");
            let silent = Step {
                metadata: None,
                ..step(METADATA)
            };
            fake.plans(r#"{"update""#, &[], &[silent]);
            carry_out(&fake, &order(Vec::new())).expect_err("it stops");
            assert!(!has_updated(&fake));
        }
    }
}
