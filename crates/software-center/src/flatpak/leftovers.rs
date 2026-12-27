//! What Flatpak keeps that nothing needs: runtimes that came with something
//! that is gone, and what removed applications left in the home folder.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context as _, Result, bail, ensure};

use super::index::ARCH;
use super::{Flatpak, HERE, Installation, Installed, Ref, is_id};
use crate::process::{flatpak_error, in_english, output_within};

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

/// The runtime in a line of the table `flatpak uninstall` prints. The
/// processor is left out where it is the usual one.
fn listed(line: &str) -> Option<Ref> {
    let cells: Vec<&str> = line.split('\t').map(str::trim).collect();
    let (id, arch, branch) = match cells.as_slice() {
        [_, _, id, branch, "r"] => (*id, ARCH, *branch),
        [_, _, id, arch, branch, "r"] => (*id, *arch, *branch),
        _ => return None
    };
    Ref::parse(&format!("runtime/{id}/{arch}/{branch}"))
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
        // Without `-y` and a terminal it lists them, asks, and takes the
        // missing answer for a no.
        let option = place.option();
        let output = output_within(
            in_english(&mut Command::new(self.program())).args([
                "uninstall",
                "--unused",
                &option
            ]),
            HERE
        )
        .context("Flatpak could not be asked")?;
        let printed = String::from_utf8_lossy(&output.stdout);
        // That no can count as a failure.
        let has_asked = printed.contains("Proceed with these changes");
        if !output.status.success() && !has_asked {
            let said = String::from_utf8_lossy(&output.stderr);
            bail!("{}", flatpak_error(&said));
        }
        Ok(printed.lines().filter_map(listed).collect())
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
        fs::remove_dir_all(&path).with_context(|| {
            format!("Not all of {} could be deleted", path.display())
        })?;
        // Not every desktop keeps any.
        let _ = self.ask(&["permission-reset", id]);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_is_read() {
        let read = |line| listed(line).map(|r| r.to_string());
        assert_eq!(
            read(" 1.\t   \torg.gnome.Sdk\t49\tr"),
            Some(format!("runtime/org.gnome.Sdk/{ARCH}/49"))
        );
        assert_eq!(
            read(" 2.\t   \torg.a.Gl\ti386\t1.4\tr").as_deref(),
            Some("runtime/org.a.Gl/i386/1.4")
        );
        for other in [
            "",
            "  runtime/org.a.Pinned/x86_64/1",
            " 1.\t   \torg.gimp.GIMP\tstable\tu\tflathub\t< 1 MB",
            "Proceed with these changes to the user installation? [Y/n]: n"
        ] {
            assert_eq!(read(other), None, "{other}");
        }
    }

    /// What needs the made-up `flatpak`.
    #[cfg(unix)]
    mod asking {
        use super::*;
        use crate::flatpak::{Change, Order};
        use crate::process::Stopper;
        use crate::testing::fake::Fake;

        /// What Flatpak prints when there is something.
        const UNUSED: &str =
            include_str!("../../tests/data/flatpak-unused.txt");

        /// What is installed for everyone, on a computer with an `x86_64`.
        const RUNTIMES: &str =
            include_str!("../../tests/data/flatpak-runtimes.tsv");

        /// A processor that is not the one of this computer.
        fn other() -> &'static str {
            if ARCH == "aarch64" {
                "x86_64"
            } else {
                "aarch64"
            }
        }

        /// The runtime in [`UNUSED`], for the processor `arch`.
        fn sdk_for(arch: &str) -> Ref {
            Ref::parse(&format!("runtime/org.gnome.Sdk/{arch}/49"))
                .expect("a ref")
        }

        /// The same for this computer.
        fn sdk() -> Ref {
            sdk_for(ARCH)
        }

        /// One where nothing needs the runtime. Flatpak names no processor in
        /// that list when it is the usual one, so what is installed has to be
        /// for this computer.
        fn fake() -> Fake {
            let fake = Fake::new();
            let runtimes = RUNTIMES.replace("x86_64", ARCH);
            fake.answer("list --system --runtime", &runtimes, 0);
            fake.answer("uninstall --unused --system", UNUSED, 0);
            fake
        }

        /// Whether anything was removed.
        fn has_removed(fake: &Fake) -> bool {
            fake.asked().iter().any(|args| {
                args.starts_with("uninstall")
                    && !args.starts_with("uninstall --unused")
            })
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
            fake.answer("uninstall --unused --user", "error: Broken", 1);
            let left = fake.flatpak().leftovers(None);
            assert_eq!(left.unread, ["Broken"]);
        }

        #[test]
        fn only_what_was_shown_is_removed() {
            let fake = fake();
            remove(&fake).expect("it works");
            assert_eq!(
                fake.asked().last(),
                Some(&format!("uninstall --system --no-related {}", sdk()))
            );
        }

        #[test]
        fn one_for_another_processor_is_told_from_the_usual_one() {
            let fake = fake();
            let both = [ARCH, other()].map(|a| RUNTIMES.replace("x86_64", a));
            fake.answer("list --system --runtime", &both.concat(), 0);
            let line = format!("org.gnome.Sdk\t{}\t49", other());
            let unused = UNUSED.replace("org.gnome.Sdk\t49", &line);
            assert_ne!(unused, UNUSED);
            fake.answer("uninstall --unused --system", &unused, 0);
            let left = fake.flatpak().leftovers(None);
            let refs: Vec<&Ref> = left
                .runtimes
                .iter()
                .flat_map(|(_, runtimes)| runtimes)
                .map(|one| &one.reference)
                .collect();
            assert_eq!(refs, [&sdk_for(other())]);
            // The usual one is still needed.
            remove(&fake).expect_err("it stops");
            assert!(!has_removed(&fake));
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
            std::os::unix::fs::symlink(dir.join("other"), &linked)
                .expect("a link");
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
            fake.answer("list --user --app", "error: Broken", 1);
            assert_eq!(flatpak.leftovers(Some(&dir)).data, []);
            flatpak
                .delete_data("org.a.Larger", &dir)
                .expect_err("it stays");
            assert!(dir.join("org.a.Larger/x").exists());
        }
    }
}
