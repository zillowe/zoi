//! Having an application for everyone instead of only for oneself, or the
//! other way round. Flatpak has nothing for that: it is installed there, and
//! only then removed here. Its settings and files are in the same place for
//! both.

use anyhow::{Context as _, Result, bail, ensure};

use super::{Change, Flatpak, Installation, Installed, Order, Remote, State};
use crate::process::{Said, Stopper};

/// Where a copy of an application can go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Goal {
    /// There, by this change.
    Open(Change),
    /// Nowhere while it is held.
    Held,
    /// Nowhere, as its source is not in use there.
    NoSource
}

/// The other place that is the user's or everyone's; `None` for one with a
/// name.
fn other(place: &Installation) -> Option<Installation> {
    match place {
        Installation::User => Some(Installation::System),
        Installation::System => Some(Installation::User),
        Installation::Named(_) => None
    }
}

impl State {
    /// Whether `copy` is held where it is, or would be in `to`.
    fn is_held_in_either(&self, copy: &Installed, to: &Installation) -> bool {
        [&copy.installation, to]
            .into_iter()
            .any(|at| !self.holds(&copy.reference, at).is_empty())
    }

    /// The remote in use in `to` that is the one `copy` is from.
    fn same_remote(
        &self,
        copy: &Installed,
        to: &Installation
    ) -> Option<&Remote> {
        let from = self.remotes.iter().find(|remote| {
            remote.name == copy.origin
                && remote.installation == copy.installation
        })?;
        let address =
            |remote: &Remote| remote.url.trim_end_matches('/').to_string();
        self.remotes.iter().find(|remote| {
            remote.enabled
                && remote.installation == *to
                && !remote.url.is_empty()
                && address(remote) == address(from)
        })
    }

    /// Where `copy` can go: to everyone, or to the user. `None` where there
    /// is nothing to say, as it is there already.
    #[must_use]
    pub fn goal(&self, copy: &Installed) -> Option<Goal> {
        let to = other(&copy.installation)?;
        if !copy.reference.app || self.copy(&copy.reference, &to).is_some() {
            return None;
        }
        if self.is_held_in_either(copy, &to) {
            return Some(Goal::Held);
        }
        let Some(remote) = self.same_remote(copy, &to) else {
            return Some(Goal::NoSource);
        };
        Some(Goal::Open(Change::Move {
            reference: copy.reference.clone(),
            remote: remote.name.clone(),
            from: copy.installation.clone(),
            to
        }))
    }
}

impl Flatpak {
    /// Does `order`, a [`Change::Move`]. When nothing comes of the first half
    /// of it, everything is as it was.
    ///
    /// # Errors
    ///
    /// Returns what [`Self::carry_out`] does, and an error when it is in both
    /// places after that.
    pub(super) fn move_over(
        &self,
        order: &Order,
        stopper: &Stopper,
        say: &(dyn Fn(Said) + Sync)
    ) -> Result<Vec<String>> {
        let Change::Move {
            reference,
            remote,
            from,
            to
        } = &order.change
        else {
            bail!("This is not a move.");
        };
        ensure!(
            order.change.is_valid(),
            "This is not something Flatpak can be asked for."
        );
        let state = self.read();
        if let Some(why) = state.unread.first() {
            bail!("Flatpak could not tell what is installed: {why}");
        }
        let copy = state
            .copy(reference, from)
            .context("It is not installed there any more.")?;
        ensure!(
            state.copy(reference, to).is_none(),
            "It is installed in both places already."
        );
        ensure!(
            !state.is_held_in_either(copy, to),
            "You hold it at its version. Let it go first."
        );
        let install = Order {
            change: Change::Install {
                reference: reference.clone(),
                remote: remote.clone(),
                to: to.clone()
            },
            terms: order.terms.clone()
        };
        let mut printed = self.carry_out(&install, stopper, say)?;
        let remove = Order::from(Change::Remove {
            reference: reference.clone(),
            from: from.clone(),
            data: false
        });
        // It is half done, so it is not cancelled any more.
        let removed = self.carry_out(&remove, &Stopper::default(), say);
        printed.extend(removed.with_context(|| {
            let (new, old) = if *to == Installation::User {
                ("for you", "the one for everyone")
            } else {
                ("for everyone", "the one only for you")
            };
            format!(
                "It is installed {new} now, but {old} could not be removed. \
                 You can do that on its page"
            )
        })?);
        Ok(printed)
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::flatpak::Ref;
    use crate::flatpak::protocol::{Doing, Step};
    use crate::flatpak::terms::terms_of;
    use crate::testing::fake::Fake;

    /// What GIMP says it may do.
    const METADATA: &str =
        include_str!("../../tests/data/flatpak-metadata.txt");

    /// GIMP.
    fn gimp() -> Ref {
        Ref::parse("app/org.gimp.GIMP/x86_64/stable").expect("a ref")
    }

    /// Having GIMP only for the user, as agreed.
    fn order() -> Order {
        let terms = terms_of(&gimp(), METADATA, Fake::PAINT);
        Order {
            change: Change::Move {
                reference: gimp(),
                remote: "flathub".to_string(),
                from: Installation::System,
                to: Installation::User
            },
            terms: vec![(gimp(), terms.expect("terms"))]
        }
    }

    /// Has `fake` move GIMP.
    fn go(fake: &Fake) -> Result<Vec<String>> {
        fake.flatpak()
            .carry_out(&order(), &Stopper::default(), &|_| {})
    }

    /// What `fake` was asked to change, in their order.
    fn changes(fake: &Fake) -> Vec<&'static str> {
        fake.asked()
            .iter()
            .filter_map(|asked| {
                if asked.starts_with(r#"{"install":{"at":"user""#) {
                    Some("install")
                } else if asked.starts_with(r#"{"remove":{"at":"system""#) {
                    Some("remove")
                } else {
                    None
                }
            })
            .collect()
    }

    #[test]
    fn it_is_installed_there_before_it_is_removed_here() {
        let fake = Fake::new();
        let removal = Step {
            doing: Doing::Remove,
            reference: gimp().to_string(),
            commit: String::new(),
            metadata: None,
            before: None
        };
        fake.plans(r#"{"remove""#, &[], &[removal]);
        go(&fake).expect("it works");
        assert_eq!(changes(&fake), ["install", "remove"]);

        // It is told of when it is in both places.
        let fake = Fake::new();
        fake.fail(r#"{"remove""#, "Not now");
        let error = format!("{:#}", go(&fake).expect_err("it fails"));
        assert!(error.contains("for you now, but"), "{error}");
        assert!(error.contains("Not now"), "{error}");
    }

    #[test]
    fn nothing_is_removed_when_it_could_not_be_installed() {
        let fake = Fake::new();
        fake.fail(r#"{"install""#, "No space left");
        let error = go(&fake).expect_err("it fails");
        assert_eq!(error.to_string(), "No space left");
        assert_eq!(changes(&fake), ["install"]);

        let fake = Fake::new();
        fake.answer("mask --system", "  org.gimp.GIMP\n", 0);
        go(&fake).expect_err("it is held");
        assert_eq!(changes(&fake), [] as [&str; 0]);
    }

    #[test]
    fn it_goes_where_its_source_is() {
        let known = crate::testing::flatpaks(None);
        let mut state = known.state;
        let copies = state.installed.clone();
        let of = |id: &str| {
            let mut all = copies.iter();
            all.find(|one| one.reference.id == id).expect("a copy")
        };
        let mail = of("org.example.Mail");
        let everyone = |remote: &str| {
            Some(Goal::Open(Change::Move {
                reference: mail.reference.clone(),
                remote: remote.to_string(),
                from: Installation::User,
                to: Installation::System
            }))
        };
        assert_eq!(state.goal(mail), everyone("flathub"));
        // It came from a file.
        assert_eq!(state.goal(of("org.example.Local")), Some(Goal::NoSource));
        // The same one can have another name there.
        for remote in &mut state.remotes {
            if remote.installation == Installation::System {
                remote.name = "hub".to_string();
            }
        }
        assert_eq!(state.goal(mail), everyone("hub"));
        for remote in &mut state.remotes {
            if remote.installation == Installation::System {
                remote.url = "https://example.org/".to_string();
            }
        }
        assert_eq!(state.goal(mail), Some(Goal::NoSource));
        let hold = (Installation::System, "org.example.Mail".to_string());
        state.masked.push(hold);
        assert_eq!(state.goal(mail), Some(Goal::Held));
        state.installed.push(Installed {
            installation: Installation::System,
            ..mail.clone()
        });
        assert_eq!(state.goal(mail), None);
    }
}
