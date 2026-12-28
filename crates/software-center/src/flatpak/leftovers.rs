//! What Flatpak keeps that nothing needs: runtimes that came with something
//! that is gone, and what removed applications left in the home folder.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, ensure};

use super::protocol::{Message, Request};
use super::{Flatpak, Installation, Installed, Ref, is_id};

/// What Flatpak keeps that nothing needs.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Leftovers {
    /// The runtimes and add-ons, by where they are.
    pub runtimes: Vec<(Installation, Vec<Installed>)>,
    /// What applications left that are gone, the largest first.
    pub data: Vec<Data>,
    /// Why some of it cannot be told.
    pub unread: Vec<String>
}

/// The settings and files of an application that is gone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Data {
    /// Its ID.
    pub id: String,
    /// How many bytes they take.
    pub bytes: u64
}

/// Where applications keep their settings and files.
#[must_use]
pub fn data_dir() -> Option<PathBuf> {
    dirs::home_dir().map(|home| home.join(".var/app"))
}

/// The folders in `dir` of applications that are not `installed`.
fn data_left(dir: &Path, installed: &[Installed]) -> Vec<Data> {
    let mut left: Vec<Data> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        // A link is somebody's own doing.
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|id| is_id(id))
        // A runtime that was started has one too.
        .filter(|id| !installed.iter().any(|one| one.reference.id == *id))
        .map(|id| Data {
            bytes: crate::upkeep::size_of(&dir.join(&id)),
            id
        })
        .collect();
    left.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.id.cmp(&b.id)));
    left
}

impl Flatpak {
    /// The runtimes and add-ons at `place` that nothing needs, as Flatpak
    /// tells them. Those the user pinned are not among them.
    ///
    /// # Errors
    ///
    /// Returns why Flatpak could not tell.
    pub fn unused(&self, place: &Installation) -> Result<Vec<Ref>> {
        let request = Request::Unused { at: place.into() };
        let told = self.told(&request, self.limit)?;
        Ok(told
            .into_iter()
            .filter_map(|message| match message {
                Message::Unused(reference) => Ref::parse(&reference),
                _ => None
            })
            .collect())
    }

    /// What nothing needs, with the data of applications in `dir`.
    #[must_use]
    pub fn leftovers(&self, dir: Option<&Path>) -> Leftovers {
        let state = self.read();
        let mut left = Leftovers::default();
        for place in self.installations() {
            match self.unused(place) {
                Ok(unused) => {
                    let runtimes: Vec<Installed> = state
                        .installed
                        .iter()
                        .filter(|one| {
                            one.installation == *place
                                && unused.contains(&one.reference)
                        })
                        .cloned()
                        .collect();
                    if !runtimes.is_empty() {
                        left.runtimes.push((place.clone(), runtimes));
                    }
                }
                Err(e) => left.unread.push(format!("{e:#}"))
            }
        }
        // Something that could not be read may be what the data is of.
        if state.unread.is_empty() {
            left.data = dir
                .map(|dir| data_left(dir, &state.installed))
                .unwrap_or_default();
        } else {
            left.unread.extend(state.unread);
        }
        left
    }

    /// Makes sure that nothing needs the `runtimes` at `place`, directly
    /// before they are removed.
    ///
    /// # Errors
    ///
    /// Returns an error if something needs one, or that cannot be told.
    pub(super) fn ensure_unused(
        &self,
        runtimes: &[Ref],
        place: &Installation
    ) -> Result<()> {
        let unused = self.unused(place)?;
        ensure!(
            runtimes.iter().all(|one| unused.contains(one)),
            "Not all of them are unused any more, so nothing was removed. \
             Look at the list again."
        );
        Ok(())
    }

    /// Deletes what the application `id` left in `dir`, and what the user
    /// allowed it.
    ///
    /// # Errors
    ///
    /// Returns an error if it is installed, or may be, or if something could
    /// not be deleted.
    pub(super) fn delete_data(&self, id: &str, dir: &Path) -> Result<()> {
        ensure!(is_id(id), "This is not the ID of an application.");
        let state = self.read();
        ensure!(
            state.unread.is_empty(),
            "Flatpak could not tell everything that is installed, so nothing \
             was deleted."
        );
        ensure!(
            !state.installed.iter().any(|one| one.reference.id == id),
            "{id} is installed again, so nothing was deleted."
        );
        let path = dir.join(id);
        let is_dir = fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir());
        ensure!(is_dir, "There is nothing left of {id} any more.");
        self.forget(id, dir)
    }

    /// Deletes what the application `id` has in `dir`, if anything, and what
    /// the user allowed it.
    ///
    /// # Errors
    ///
    /// Returns an error if something could not be deleted.
    pub(super) fn forget(&self, id: &str, dir: &Path) -> Result<()> {
        ensure!(is_id(id), "This is not the ID of an application.");
        let path = dir.join(id);
        // A link is somebody's own doing.
        if fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir()) {
            fs::remove_dir_all(&path).with_context(|| {
                format!("Not all of {} could be deleted", path.display())
            })?;
        }
        // Not every desktop keeps any.
        let _ = self.take_all_back(id);
        let _ = self.ask(&["permission-reset", id]);
        Ok(())
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::flatpak::protocol::{Doing, Step};
    use crate::flatpak::{Change, Order};
    use crate::process::Stopper;
    use crate::testing::fake::Fake;

    /// A runtime that is installed for everyone.
    fn sdk() -> Ref {
        Ref::parse("runtime/org.gnome.Sdk/x86_64/49").expect("a ref")
    }

    /// Its removal.
    fn removal(reference: &str) -> Step {
        Step {
            doing: Doing::Remove,
            reference: reference.to_string(),
            commit: String::new(),
            metadata: None,
            before: None
        }
    }

    /// One where nothing needs the runtime.
    fn fake() -> Fake {
        let fake = Fake::new();
        fake.unused("system", &[&sdk()]);
        let steps = [removal(&sdk().to_string())];
        fake.plans(r#"{"remove""#, &[], &steps);
        fake
    }

    /// Whether anything was removed.
    fn has_removed(fake: &Fake) -> bool {
        fake.has_done()
    }

    /// Has `fake` remove the runtime.
    fn remove(fake: &Fake) -> Result<Vec<String>> {
        let order = Order::from(Change::RemoveUnused {
            references: vec![sdk()],
            from: Installation::System
        });
        fake.flatpak()
            .carry_out(&order, &Stopper::default(), &|_| {})
    }

    #[test]
    fn what_nothing_needs_is_found() {
        let fake = fake();
        let left = fake.flatpak().leftovers(None);
        assert_eq!(left.unread, [] as [String; 0]);
        assert_eq!(left.data, []);
        let [(place, runtimes)] = left.runtimes.as_slice() else {
            panic!("{left:?}");
        };
        assert_eq!(*place, Installation::System);
        let refs: Vec<&Ref> =
            runtimes.iter().map(|one| &one.reference).collect();
        assert_eq!(refs, [&sdk()]);
        assert!(!has_removed(&fake));
    }

    #[test]
    fn a_failure_is_not_taken_for_nothing() {
        let fake = Fake::new();
        fake.fail(r#"{"unused":{"at":"user""#, "Broken");
        let left = fake.flatpak().leftovers(None);
        assert_eq!(left.unread, ["Broken"]);
    }

    #[test]
    fn only_what_was_shown_is_removed() {
        let fake = fake();
        remove(&fake).expect("it works");
        assert!(has_removed(&fake));
        let asked = fake.asked().pop().unwrap_or_default();
        assert!(asked.contains(r#""related":false"#), "{asked}");
        // Nothing goes with it that was not shown.
        for (doing, other) in [
            (Doing::Remove, "runtime/org.gnome.Platform/x86_64/51"),
            (Doing::Install, "runtime/org.gnome.Sdk/x86_64/49")
        ] {
            let fake = self::fake();
            let other = Step {
                doing,
                ..removal(other)
            };
            let steps = [removal(&sdk().to_string()), other];
            fake.plans(r#"{"remove""#, &[], &steps);
            remove(&fake).expect_err("it stops");
            assert!(!has_removed(&fake));
        }
    }

    #[test]
    fn what_is_needed_again_stays() {
        let fake = Fake::new();
        let error = remove(&fake).expect_err("it stops");
        assert!(error.to_string().contains("nothing was removed"));
        assert!(!has_removed(&fake));
    }

    #[test]
    fn only_data_of_what_is_gone_is_deleted() {
        let fake = Fake::new();
        fake.answer("permission-reset", "", 0);
        let dir = fake.path().join("data");
        let flatpak = fake.flatpak();
        let state = flatpak.read();
        let here = &state.installed.first().expect("one").reference.id;
        for id in [here.as_str(), "org.a.Gone", "org.a.Larger", "other"] {
            fs::create_dir_all(dir.join(id)).expect("a directory");
            fs::write(dir.join(id).join("x"), id).expect("a file");
        }
        let linked = dir.join("org.a.Linked");
        std::os::unix::fs::symlink(dir.join("other"), &linked).expect("a link");
        let left = flatpak.leftovers(Some(&dir));
        let ids: Vec<&str> =
            left.data.iter().map(|one| one.id.as_str()).collect();
        assert_eq!(ids, ["org.a.Larger", "org.a.Gone"]);

        flatpak.delete_data("org.a.Gone", &dir).expect("it works");
        assert!(!dir.join("org.a.Gone").exists());
        let last = fake.asked().pop();
        assert_eq!(last.as_deref(), Some("permission-reset org.a.Gone"));
        for id in [here.as_str(), "org.a.Linked", "other", "org.a.None"] {
            flatpak.delete_data(id, &dir).expect_err("it stays");
        }
        assert!(dir.join(here).join("x").exists());
        assert!(dir.join("other/x").exists());

        // Nobody knows then what is installed.
        fake.fail(r#"{"installed":{"at":"user""#, "Broken");
        assert_eq!(flatpak.leftovers(Some(&dir)).data, []);
        flatpak
            .delete_data("org.a.Larger", &dir)
            .expect_err("it stays");
        assert!(dir.join("org.a.Larger/x").exists());
    }
}
