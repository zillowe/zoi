//! What can be changed with Flatpak, and doing it.

use anyhow::Result;
use zoi_core::types::Scope;
use zoi_core::utils::shell_quote;

use super::{Flatpak, Installation, Ref, is_name};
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
    }
}

impl Change {
    /// Where it changes something.
    #[must_use]
    pub fn installation(&self) -> &Installation {
        match self {
            Self::Install { to, .. } => to,
            Self::Remove { from, .. } => from,
            Self::Update { at, .. } => at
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
            Self::Update { references, .. } => references
        }
    }

    /// The arguments `flatpak` does it with. `yes` adds the option that
    /// answers its questions, which the window has asked already.
    ///
    /// That is `-y`, not `--noninteractive`: with the latter nobody is asked
    /// for a password either, and what needs one fails.
    #[must_use]
    pub fn arguments(&self, yes: bool) -> Vec<String> {
        let command = match self {
            Self::Install { .. } => "install",
            Self::Remove { .. } => "uninstall",
            Self::Update { .. } => "update"
        };
        let mut args = vec![command.to_string()];
        if yes {
            args.push("-y".to_string());
        }
        args.push(self.installation().option());
        match self {
            Self::Install { remote, .. } => args.push(remote.clone()),
            Self::Remove { data: true, .. } => {
                args.push("--delete-data".to_string());
            }
            Self::Remove { .. } | Self::Update { .. } => {}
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
            Self::Remove { .. } | Self::Update { .. } => true
        };
        let place = match self.installation() {
            Installation::Named(name) => is_name(name),
            Installation::User | Installation::System => true
        };
        // Without a name an update is one of everything.
        remote
            && place
            && !self.references().is_empty()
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
