//! What can be changed with Flatpak, and doing it.

use std::io::Write as _;

use anyhow::Result;
use zoi_core::types::Scope;
use zoi_core::utils::shell_quote;

use super::repo::Repo;
use super::{Flatpak, Installation, Ref, is_id, is_name};
use crate::process::{Said, Stopper, Way, run_command};

/// Something the user asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    /// Install an application or an add-on, with the runtime it needs.
    Install {
        /// What.
        reference: Ref,
        /// The remote it comes from.
        remote: String,
        /// Where to.
        to: Installation
    },
    /// Remove something.
    Remove {
        /// What.
        reference: Ref,
        /// Where from.
        from: Installation,
        /// Whether what the user did with it goes too.
        data: bool
    },
    /// Update what is named.
    Update {
        /// What.
        references: Vec<Ref>,
        /// Where.
        at: Installation
    },
    /// Use another remote.
    AddRemote {
        /// Its name from now on.
        name: String,
        /// What its file says.
        repo: Box<Repo>,
        /// Where to.
        to: Installation
    },
    /// Stop using a remote that nothing is installed from.
    RemoveRemote {
        /// Its name.
        name: String,
        /// Where from.
        from: Installation
    },
    /// Use a remote again, or not for now.
    TurnRemote {
        /// Its name.
        name: String,
        /// Where.
        at: Installation,
        /// Whether it is used from then on.
        on: bool
    },
    /// Remove runtimes nothing needs.
    RemoveUnused {
        /// Which.
        references: Vec<Ref>,
        /// Where from.
        from: Installation
    },
    /// Delete what an application that is gone kept.
    DeleteData {
        /// Its ID.
        id: String
    },
    /// Forget what the user allowed an application when it asked.
    ResetPermissions {
        /// Its ID.
        id: String
    }
}

impl Change {
    /// Where it changes something.
    #[must_use]
    pub fn installation(&self) -> &Installation {
        match self {
            Self::Install { to, .. } | Self::AddRemote { to, .. } => to,
            Self::Remove { from, .. }
            | Self::RemoveRemote { from, .. }
            | Self::RemoveUnused { from, .. } => from,
            // Both are the user's own.
            Self::DeleteData { .. } | Self::ResetPermissions { .. } => {
                &Installation::User
            }
            Self::Update { at, .. } | Self::TurnRemote { at, .. } => at
        }
    }

    /// Whom it changes something for.
    #[must_use]
    pub fn scope(&self) -> Scope {
        self.installation().scope()
    }

    /// What it is about.
    #[must_use]
    pub fn references(&self) -> &[Ref] {
        match self {
            Self::Install { reference, .. }
            | Self::Remove { reference, .. } => std::slice::from_ref(reference),
            Self::Update { references, .. }
            | Self::RemoveUnused { references, .. } => references,
            Self::AddRemote { .. }
            | Self::RemoveRemote { .. }
            | Self::TurnRemote { .. }
            | Self::DeleteData { .. }
            | Self::ResetPermissions { .. } => &[]
        }
    }

    /// The remote it changes, when it is about one.
    #[must_use]
    pub fn remote(&self) -> Option<&str> {
        match self {
            Self::AddRemote { name, .. }
            | Self::RemoveRemote { name, .. }
            | Self::TurnRemote { name, .. } => Some(name),
            _ => None
        }
    }

    /// The ID it is about, when no version of it is.
    #[must_use]
    pub fn id(&self) -> Option<&str> {
        match self {
            Self::DeleteData { id } | Self::ResetPermissions { id } => Some(id),
            _ => None
        }
    }

    /// The arguments `flatpak` does it with. `yes` adds the option that
    /// answers its questions, which the window has asked already.
    ///
    /// That is `-y`, not `--noninteractive`: with the latter nobody is asked
    /// for a password either, and what needs one fails.
    ///
    /// Those for remotes ask nothing: one that something is installed from is
    /// not removed. Of deleting data, Flatpak's part is to forget what the
    /// application was allowed.
    #[must_use]
    pub fn arguments(&self, yes: bool) -> Vec<String> {
        let place = self.installation().option();
        match self {
            Self::AddRemote { name, repo, .. } => {
                return ["remote-add", &place, "--from", name, &repo.source]
                    .map(ToString::to_string)
                    .to_vec();
            }
            Self::RemoveRemote { name, .. } => {
                return ["remote-delete", &place, name]
                    .map(ToString::to_string)
                    .to_vec();
            }
            Self::TurnRemote { name, on, .. } => {
                let how = if *on { "--enable" } else { "--disable" };
                return ["remote-modify", &place, how, name]
                    .map(ToString::to_string)
                    .to_vec();
            }
            Self::DeleteData { id } | Self::ResetPermissions { id } => {
                return vec!["permission-reset".to_string(), id.clone()];
            }
            _ => {}
        }
        let command = match self {
            Self::Install { .. } => "install",
            Self::Remove { .. } | Self::RemoveUnused { .. } => "uninstall",
            _ => "update"
        };
        let mut args = vec![command.to_string()];
        if yes {
            args.push("-y".to_string());
        }
        args.push(place);
        match self {
            Self::Install { remote, .. } => args.push(remote.clone()),
            Self::Remove { data: true, .. } => {
                args.push("--delete-data".to_string());
            }
            // Only what was shown goes.
            Self::RemoveUnused { .. } => {
                args.push("--no-related".to_string());
            }
            _ => {}
        }
        args.extend(self.references().iter().map(ToString::to_string));
        args
    }

    /// The command that does the same in a terminal.
    #[must_use]
    pub fn command_line(&self) -> String {
        let words: Vec<String> = self
            .arguments(false)
            .iter()
            .map(|word| shell_quote(word))
            .collect();
        format!("flatpak {}", words.join(" "))
    }

    /// Whether every name in it is one Flatpak takes for a name.
    fn is_valid(&self) -> bool {
        let remote = match self {
            Self::Install { remote, .. } => is_name(remote),
            _ => self.remote().is_none_or(is_name)
        };
        let id = self.id().is_none_or(is_id);
        let place = match self.installation() {
            Installation::Named(name) => is_name(name),
            Installation::User | Installation::System => true
        };
        // Without a name an update is one of everything.
        remote
            && place
            && id
            && (self.remote().is_some()
                || self.id().is_some()
                || !self.references().is_empty())
            && self
                .references()
                .iter()
                .all(|r| Ref::parse(&r.to_string()).as_ref() == Some(r))
    }
}

impl Flatpak {
    /// Carries out `change`, giving what Flatpak says to `say`, until
    /// `stopper` cancels it. What was finished by then stays: Flatpak changes
    /// one thing after the other. Returns the lines it printed.
    ///
    /// # Errors
    ///
    /// Returns [`crate::process::Cancelled`] when it was cancelled, and
    /// otherwise an error saying what went wrong, in Flatpak's words.
    pub fn run(
        &self,
        change: &Change,
        stopper: &Stopper,
        say: &(dyn Fn(Said) + Sync)
    ) -> Result<Vec<String>> {
        anyhow::ensure!(
            change.is_valid(),
            "This is not something Flatpak can be asked for."
        );
        let mut argv = vec![self.program().to_string_lossy().into_owned()];
        argv.extend(change.arguments(true));
        // The file that was shown, whatever is at its address by now.
        let _file = if let Change::AddRemote { repo, .. } = change {
            let mut file =
                tempfile::Builder::new().suffix(".flatpakrepo").tempfile()?;
            file.write_all(repo.text().as_bytes())?;
            file.flush()?;
            if let Some(last) = argv.last_mut() {
                *last = file.path().to_string_lossy().into_owned();
            }
            Some(file)
        } else {
            None
        };
        run_command(&argv, None, Way::Percent, stopper, say)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Installing `GIMP` from Flathub.
    fn install(to: Installation) -> Change {
        Change::Install {
            reference: Ref::parse("app/org.gimp.GIMP/x86_64/stable")
                .expect("a ref"),
            remote: "flathub".to_string(),
            to
        }
    }

    /// Builder and the runtime of others.
    fn two() -> Vec<Ref> {
        [
            "app/org.gnome.Builder/x86_64/stable",
            "runtime/org.gnome.Platform/x86_64/51"
        ]
        .into_iter()
        .filter_map(Ref::parse)
        .collect()
    }

    #[test]
    fn a_change_names_exactly_what_it_changes() {
        let install = install(Installation::System);
        assert_eq!(
            install.arguments(true).join(" "),
            "install -y --system flathub app/org.gimp.GIMP/x86_64/stable"
        );
        assert_eq!(
            install.command_line(),
            "flatpak install --system flathub app/org.gimp.GIMP/x86_64/stable"
        );
        let update = Change::Update {
            references: two(),
            at: Installation::User
        };
        assert_eq!(
            update.arguments(true).join(" "),
            "update -y --user app/org.gnome.Builder/x86_64/stable \
             runtime/org.gnome.Platform/x86_64/51"
        );
        let remove = |data| Change::Remove {
            reference: two().remove(0),
            from: Installation::Named("games".to_string()),
            data
        };
        assert_eq!(
            remove(false).arguments(true).join(" "),
            "uninstall -y --installation=games \
             app/org.gnome.Builder/x86_64/stable"
        );
        assert!(
            remove(true)
                .arguments(true)
                .contains(&"--delete-data".to_string())
        );
        assert_eq!(remove(true).scope(), Scope::System);
    }

    #[test]
    fn a_remote_is_named_in_its_place() {
        let name = "flathub".to_string();
        let add = Change::AddRemote {
            name: name.clone(),
            repo: Box::new(Repo::flathub().expect("flathub")),
            to: Installation::User
        };
        assert_eq!(
            add.command_line(),
            "flatpak remote-add --user --from flathub \
             https://dl.flathub.org/repo/flathub.flatpakrepo"
        );
        let off = Change::TurnRemote {
            name: name.clone(),
            at: Installation::System,
            on: false
        };
        assert_eq!(
            off.arguments(true).join(" "),
            "remote-modify --system --disable flathub"
        );
        let remove = Change::RemoveRemote {
            name,
            from: Installation::System
        };
        assert_eq!(
            remove.arguments(true).join(" "),
            "remote-delete --system flathub"
        );
        for change in [add, off, remove] {
            assert!(change.is_valid());
        }
        let wrong = Change::RemoveRemote {
            name: "--force".to_string(),
            from: Installation::User
        };
        assert!(!wrong.is_valid());
    }

    #[test]
    fn a_password_can_always_be_asked_for() {
        let args = install(Installation::System).arguments(true);
        assert!(!args.contains(&"--noninteractive".to_string()));
    }

    #[test]
    fn a_name_that_is_an_option_is_refused() {
        assert!(install(Installation::User).is_valid());
        let wrong = Change::Install {
            reference: two().remove(0),
            remote: "--from".to_string(),
            to: Installation::User
        };
        assert!(!wrong.is_valid());
        let place = Installation::Named("a b".to_string());
        assert!(!install(place).is_valid());
        let mut odd = two();
        if let Some(first) = odd.first_mut() {
            first.branch = "--force".to_string();
        }
        for references in [odd, Vec::new()] {
            let update = Change::Update {
                references,
                at: Installation::User
            };
            assert!(!update.is_valid(), "{update:?}");
        }
    }

    #[cfg(unix)]
    mod running {
        use std::sync::Mutex;

        use zoi_core::progress::{Cancel, Event, Phase};

        use super::*;
        use crate::process::Cancelled;
        use crate::testing::fake::Fake;

        #[test]
        fn flatpak_gets_the_file_that_was_shown() {
            let fake = Fake::new();
            fake.answer("remote-add", "", 0);
            let add = Change::AddRemote {
                name: "flathub".to_string(),
                repo: Box::new(Repo::flathub().expect("flathub")),
                to: Installation::User
            };
            fake.flatpak()
                .run(&add, &Stopper::default(), &|_| {})
                .expect("it works");
            let asked = fake.asked().pop().unwrap_or_default();
            let start = "remote-add --user --from flathub /";
            assert!(asked.starts_with(start), "{asked}");
            assert!(asked.ends_with(".flatpakrepo"), "{asked}");
        }

        #[test]
        fn the_progress_is_told() {
            let fake = Fake::new();
            let said = Mutex::new(Vec::new());
            fake.flatpak()
                .run(
                    &install(Installation::User),
                    &Stopper::default(),
                    &|line| said.lock().expect("lock").push(line)
                )
                .expect("it works");
            let told: Vec<(Option<u8>, Phase, Cancel)> = said
                .into_inner()
                .expect("lock")
                .into_iter()
                .filter_map(|said| match said {
                    Said::Progress(line) => match line.event {
                        Event::Phase { phase, cancel } => {
                            Some((line.percent, phase, cancel))
                        }
                        _ => None
                    },
                    Said::Line(_) => None
                })
                .collect();
            assert_eq!(
                told,
                [
                    (Some(0), Phase::Download, Cancel::Now),
                    (Some(22), Phase::Download, Cancel::Now),
                    (Some(49), Phase::Change, Cancel::No),
                    (Some(50), Phase::Change, Cancel::No),
                    (Some(50), Phase::Download, Cancel::Now),
                    (Some(100), Phase::Change, Cancel::No)
                ]
            );
            assert_eq!(
                fake.asked().last().map(String::as_str),
                Some(
                    "install -y --user flathub app/org.gimp.GIMP/x86_64/stable"
                )
            );
        }

        #[test]
        fn a_failure_is_told_in_flatpak_s_words() {
            let fake = Fake::new();
            fake.answer(
                "install -y --user",
                "Warning: something else\nerror: No space left",
                1
            );
            let error = fake
                .flatpak()
                .run(&install(Installation::User), &Stopper::default(), &|_| {})
                .expect_err("it fails");
            assert_eq!(error.to_string(), "No space left");
        }

        #[test]
        fn a_download_is_cancelled() {
            let fake = Fake::new();
            fake.slow();
            let stopper = Stopper::default();
            let error = fake
                .flatpak()
                .run(&install(Installation::User), &stopper, &|said| {
                    if matches!(said, Said::Progress(_)) {
                        stopper.stop();
                    }
                })
                .expect_err("it stops");
            assert!(error.is::<Cancelled>(), "{error:#}");
        }

        #[test]
        fn nothing_is_run_for_a_name_that_is_not_one() {
            let fake = Fake::new();
            let wrong = Change::Update {
                references: Vec::new(),
                at: Installation::User
            };
            let flatpak = fake.flatpak();
            let before = fake.asked().len();
            assert!(flatpak.run(&wrong, &Stopper::default(), &|_| {}).is_err());
            assert_eq!(fake.asked().len(), before);
        }
    }
}
