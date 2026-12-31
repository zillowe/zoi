//! What can be changed with Flatpak, and doing it.

use std::path::PathBuf;
use std::time::Duration;

use anyhow::Result;
use zoi_core::progress::{self, Cancel, Event, Phase};
use zoi_core::types::Scope;
use zoi_core::utils::shell_quote;

use super::answers::is_key;
use super::asking::can_stop;
use super::bundle::Bundle;
use super::care::Languages;
use super::data::Label;
use super::drive::is_drive;
use super::protocol::{Message, Part, Reply, Request};
use super::repo::Repo;
use super::source::Setting;
use super::versions::{is_commit, is_pattern};
use super::{Flatpak, Installation, Ref, is_id, is_name};
use crate::process::{Said, Stopper, plain};

/// How long Flatpak may take to find out all that is to be done: it asks the
/// remotes for that.
const PREPARING: Duration = Duration::from_mins(5);

/// How long Flatpak may take where it can ask for a password.
const ASKING: Duration = Duration::from_mins(5);

/// What Flatpak keeps lists of patterns for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    /// What stays at its version.
    Held,
    /// The runtimes that stay though nothing needs them.
    Kept
}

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
    /// Install what a file has in it.
    InstallBundle {
        /// The file.
        bundle: Box<Bundle>,
        /// Where to.
        to: Installation,
        /// The name of the source of its updates, as it was shown.
        source: String,
        /// Whether its runtime is here. Flatpak then does not look for that,
        /// which needs the network.
        alone: bool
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
    /// Have an application in another place instead of where it is.
    Move {
        /// What.
        reference: Ref,
        /// The remote it comes from there.
        remote: String,
        /// Where it is.
        from: Installation,
        /// Where it is then.
        to: Installation
    },
    /// Copy an application to a drive, for a computer without a network.
    Copy {
        /// What.
        reference: Ref,
        /// Where it is.
        at: Installation,
        /// Where the drive is.
        to: PathBuf
    },
    /// Update what is named.
    Update {
        /// What.
        references: Vec<Ref>,
        /// Where.
        at: Installation,
        /// How much of that is done.
        part: Part
    },
    /// Go to another build of something, and hold it there.
    Go {
        /// What.
        reference: Ref,
        /// Where.
        at: Installation,
        /// The build, by its whole checksum.
        commit: String
    },
    /// Hold something or let it go, or keep a runtime or not.
    Mark {
        /// Which of them.
        mark: Mark,
        /// What it is about, if that is one thing.
        reference: Option<Ref>,
        /// The patterns that say so.
        patterns: Vec<String>,
        /// Where.
        at: Installation,
        /// Whether they hold from then on.
        on: bool
    },
    /// Have one of the installed branches of an application be the one that
    /// starts.
    StartWith {
        /// The application, with that branch.
        reference: Ref,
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
    /// Set up something else of a remote.
    SetRemote {
        /// Its name.
        name: String,
        /// Where.
        at: Installation,
        /// What, and how it is from then on.
        to: Setting
    },
    /// End an application that runs.
    Stop {
        /// Its ID.
        id: String
    },
    /// Check the files of everything somewhere.
    Repair {
        /// Where.
        at: Installation,
        /// Whether what is damaged is downloaded again. It is only told
        /// otherwise.
        mends: bool
    },
    /// Choose the languages whose translations are downloaded.
    SetLanguages {
        /// Where.
        at: Installation,
        /// Which, or which besides.
        to: Languages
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
    /// Delete what an installed application kept.
    ClearData {
        /// Its ID.
        id: String
    },
    /// Make a copy of what an application kept.
    KeepData {
        /// What the copy says of itself.
        label: Box<Label>,
        /// The file it is in then.
        to: PathBuf
    },
    /// Bring back a copy of what an application kept.
    BringData {
        /// What it says of itself.
        label: Box<Label>,
        /// The file.
        from: PathBuf
    },
    /// Have the desktop keep an answer to an application, or ask again.
    Answer {
        /// The ID of the application.
        id: String,
        /// The table it is in.
        table: String,
        /// What it is about.
        object: String,
        /// The answer; none has it ask again.
        says: Option<String>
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
            Self::Install { to, .. }
            | Self::InstallBundle { to, .. }
            | Self::Move { to, .. }
            | Self::AddRemote { to, .. } => to,
            Self::Remove { from, .. }
            | Self::RemoveRemote { from, .. }
            | Self::RemoveUnused { from, .. } => from,
            // These are the user's own.
            Self::DeleteData { .. }
            | Self::ClearData { .. }
            | Self::KeepData { .. }
            | Self::BringData { .. }
            | Self::ResetPermissions { .. }
            | Self::Stop { .. }
            | Self::Answer { .. } => &Installation::User,
            Self::Update { at, .. }
            | Self::Copy { at, .. }
            | Self::Go { at, .. }
            | Self::Mark { at, .. }
            | Self::StartWith { at, .. }
            | Self::TurnRemote { at, .. }
            | Self::SetRemote { at, .. }
            | Self::Repair { at, .. }
            | Self::SetLanguages { at, .. } => at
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
            | Self::Remove { reference, .. }
            | Self::Move { reference, .. }
            | Self::Copy { reference, .. }
            | Self::Go { reference, .. }
            | Self::StartWith { reference, .. } => {
                std::slice::from_ref(reference)
            }
            Self::Mark { reference, .. } => reference.as_slice(),
            Self::InstallBundle { bundle, .. } => {
                std::slice::from_ref(&bundle.reference)
            }
            Self::Update { references, .. }
            | Self::RemoveUnused { references, .. } => references,
            Self::AddRemote { .. }
            | Self::RemoveRemote { .. }
            | Self::TurnRemote { .. }
            | Self::SetRemote { .. }
            | Self::Stop { .. }
            | Self::Repair { .. }
            | Self::SetLanguages { .. }
            | Self::DeleteData { .. }
            | Self::ClearData { .. }
            | Self::KeepData { .. }
            | Self::BringData { .. }
            | Self::Answer { .. }
            | Self::ResetPermissions { .. } => &[]
        }
    }

    /// The remote it changes, when it is about one.
    #[must_use]
    pub fn remote(&self) -> Option<&str> {
        match self {
            Self::AddRemote { name, .. }
            | Self::RemoveRemote { name, .. }
            | Self::TurnRemote { name, .. }
            | Self::SetRemote { name, .. } => Some(name),
            _ => None
        }
    }

    /// The ID it is about, when no version of it is.
    #[must_use]
    pub fn id(&self) -> Option<&str> {
        match self {
            Self::DeleteData { id }
            | Self::ClearData { id }
            | Self::ResetPermissions { id }
            | Self::Stop { id }
            | Self::Answer { id, .. } => Some(id),
            Self::KeepData { label, .. } | Self::BringData { label, .. } => {
                Some(&label.id)
            }
            _ => None
        }
    }

    /// The arguments `flatpak` does the same with, for people who want to do
    /// it in a terminal; none where it has nothing for it, and only the first
    /// half of a move. Only what an application was allowed is forgotten with
    /// them here too: the library has nothing for that.
    #[must_use]
    pub fn arguments(&self) -> Vec<String> {
        let place = self.installation().option();
        match self {
            Self::InstallBundle { bundle, alone, .. } => {
                let mut args = vec!["install".to_string(), place];
                if *alone {
                    args.push("--no-deps".to_string());
                }
                args.push("--bundle".to_string());
                args.push(bundle.path.to_string_lossy().into_owned());
                return args;
            }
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
            Self::Copy { reference, to, .. } => {
                let to = to.to_string_lossy();
                let name = reference.to_string();
                return ["create-usb", "--allow-partial", &place, &to, &name]
                    .map(ToString::to_string)
                    .to_vec();
            }
            Self::Stop { id } => {
                return vec!["kill".to_string(), id.clone()];
            }
            Self::Repair { mends, .. } => {
                let only = (!mends).then(|| "--dry-run".to_string());
                return ["repair".to_string(), place]
                    .into_iter()
                    .chain(only)
                    .collect();
            }
            Self::SetLanguages { to, .. } => {
                return ["config".to_string(), place]
                    .into_iter()
                    .chain(to.arguments())
                    .collect();
            }
            Self::SetRemote { name, to, .. } => {
                return ["remote-modify", &place, &to.option(), name]
                    .map(ToString::to_string)
                    .to_vec();
            }
            Self::Mark {
                mark, patterns, on, ..
            } => {
                let command = match mark {
                    Mark::Held => "mask",
                    Mark::Kept => "pin"
                };
                let off = (!on).then(|| "--remove".to_string());
                return [command.to_string(), place]
                    .into_iter()
                    .chain(off)
                    .chain(patterns.iter().cloned())
                    .collect();
            }
            Self::StartWith { reference, .. } => {
                return ["make-current", &place, &reference.to_string()]
                    .map(ToString::to_string)
                    .to_vec();
            }
            Self::Answer {
                id,
                table,
                object,
                says
            } => {
                let does = if says.is_some() {
                    "permission-set"
                } else {
                    "permission-remove"
                };
                return [does, table, object, id]
                    .into_iter()
                    .map(ToString::to_string)
                    .chain(says.clone())
                    .collect();
            }
            Self::DeleteData { id } | Self::ResetPermissions { id } => {
                return vec!["permission-reset".to_string(), id.clone()];
            }
            Self::ClearData { .. }
            | Self::KeepData { .. }
            | Self::BringData { .. } => return Vec::new(),
            _ => {}
        }
        let command = match self {
            Self::Install { .. } | Self::Move { .. } => "install",
            Self::Remove { .. } | Self::RemoveUnused { .. } => "uninstall",
            _ => "update"
        };
        let mut args = vec![command.to_string()];
        args.push(place);
        match self {
            Self::Install { remote, .. } | Self::Move { remote, .. } => {
                args.push(remote.clone());
            }
            Self::Remove { data: true, .. } => {
                args.push("--delete-data".to_string());
            }
            // Only what was shown goes.
            Self::RemoveUnused { .. } => {
                args.push("--no-related".to_string());
            }
            Self::Go { commit, .. } => {
                args.push(format!("--commit={commit}"));
            }
            Self::Update { part, .. } => {
                let how = match part {
                    Part::Whole => None,
                    Part::Download => Some("--no-deploy".to_string()),
                    Part::Install => Some("--no-pull".to_string())
                };
                args.extend(how);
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
            .arguments()
            .iter()
            .map(|word| shell_quote(word))
            .collect();
        format!("flatpak {}", words.join(" "))
    }

    /// What the helper is asked for to do it; `None` when it cannot.
    fn request(&self) -> Option<Request> {
        let at = self.installation().into();
        let references: Vec<String> =
            self.references().iter().map(ToString::to_string).collect();
        Some(match self {
            Self::Install {
                reference, remote, ..
            } => Request::Install {
                at,
                remote: remote.clone(),
                reference: reference.to_string()
            },
            Self::InstallBundle {
                bundle,
                source,
                alone,
                ..
            } => Request::InstallBundle {
                at,
                remote: source.clone(),
                path: bundle.path.to_str()?.to_string(),
                address: bundle.origin.clone(),
                signed: bundle.signed,
                alone: *alone
            },
            Self::Update { part, .. } => Request::Update {
                at,
                references,
                commit: None,
                part: *part
            },
            Self::Go { commit, .. } => Request::Update {
                at,
                references,
                commit: Some(commit.clone()),
                part: Part::Whole
            },
            Self::Remove { .. } => Request::Remove {
                at,
                references,
                related: true
            },
            // Only what was shown goes.
            Self::RemoveUnused { .. } => Request::Remove {
                at,
                references,
                related: false
            },
            Self::AddRemote { name, repo, .. } => Request::AddRemote {
                at,
                remote: name.clone(),
                // What was shown, whatever is at its address by now.
                file: repo.text().to_string()
            },
            Self::RemoveRemote { name, .. } => Request::RemoveRemote {
                at,
                remote: name.clone()
            },
            Self::TurnRemote { name, on, .. } => Request::TurnRemote {
                at,
                remote: name.clone(),
                on: *on
            },
            Self::DeleteData { .. }
            | Self::ClearData { .. }
            | Self::KeepData { .. }
            | Self::BringData { .. }
            | Self::Move { .. }
            | Self::SetRemote { .. }
            | Self::Copy { .. }
            | Self::Stop { .. }
            | Self::Repair { .. }
            | Self::SetLanguages { .. }
            | Self::ResetPermissions { .. }
            | Self::Mark { .. }
            | Self::StartWith { .. }
            | Self::Answer { .. } => {
                return None;
            }
        })
    }

    /// Whether every name in it is one Flatpak takes for a name.
    pub(super) fn is_valid(&self) -> bool {
        let remote = match self {
            Self::Install { remote, .. }
            | Self::Move { remote, .. }
            | Self::InstallBundle { source: remote, .. } => is_name(remote),
            _ => self.remote().is_none_or(is_name)
        };
        let id = self.id().is_none_or(is_id);
        let place = match self.installation() {
            Installation::Named(name) => is_name(name),
            Installation::User | Installation::System => true
        };
        let answer = match self {
            Self::Answer {
                table,
                object,
                says,
                ..
            } => [Some(table), Some(object), says.as_ref()]
                .into_iter()
                .flatten()
                .all(|one| is_key(one)),
            _ => true
        };
        let version = match self {
            Self::Go { commit, .. } => is_commit(commit),
            Self::StartWith { reference, .. } => reference.app,
            Self::SetRemote { to, .. } => to.is_valid(),
            Self::SetLanguages { to, .. } => to.is_valid(),
            Self::Copy { to, .. } => is_drive(to),
            _ => true
        };
        // Holding and keeping need no more than their patterns.
        let patterns = match self {
            Self::Mark { patterns, .. } => Some(patterns),
            _ => None
        };
        let are_patterns = patterns.is_none_or(|all| {
            !all.is_empty() && all.iter().all(|one| is_pattern(one))
        });
        let is_of_all =
            matches!(self, Self::Repair { .. } | Self::SetLanguages { .. });
        // Without a name an update is one of everything.
        remote
            && version
            && answer
            && place
            && id
            && are_patterns
            && (patterns.is_some()
                || is_of_all
                || self.remote().is_some()
                || self.id().is_some()
                || !self.references().is_empty())
            && self
                .references()
                .iter()
                .all(|r| Ref::parse(&r.to_string()).as_ref() == Some(r))
    }
}

/// What was done.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(super) struct Outcome {
    /// The things that Flatpak finished, and whether each is another one
    /// now.
    pub finished: Vec<(Ref, bool)>,
    /// What it said.
    pub printed: Vec<String>
}

impl Outcome {
    /// Whether something was done to `reference`.
    pub(super) fn has_changed(&self, reference: &Ref) -> bool {
        self.finished
            .iter()
            .any(|(one, changed)| one == reference && *changed)
    }
}

/// How far the whole is when `percent` of its part `step` of `steps` are
/// done.
fn progress(
    [step, steps]: [u32; 2],
    percent: u8,
    removes: bool
) -> progress::Line {
    let done = u64::from(step.saturating_sub(1)) * 100 + u64::from(percent);
    let whole = done / u64::from(steps.max(1));
    let (phase, cancel) = if can_stop(percent, removes) {
        (Phase::Download, Cancel::Now)
    } else {
        (Phase::Change, Cancel::No)
    };
    progress::Line {
        event: Event::Phase { phase, cancel },
        percent: Some(u8::try_from(whole).unwrap_or(100).min(100))
    }
}

impl Flatpak {
    /// Carries out `change`, giving what Flatpak says to `say`, until
    /// `stopper` cancels it. What was finished by then stays: Flatpak changes
    /// one thing after the other.
    ///
    /// What the helper asks, `agrees` answers: whether something may take the
    /// place of another, and whether all that is to be done may be done.
    /// Nothing is changed before.
    ///
    /// # Errors
    ///
    /// Returns [`crate::process::Cancelled`] when it was cancelled, and
    /// otherwise an error saying what went wrong, in Flatpak's words.
    pub(super) fn run(
        &self,
        change: &Change,
        stopper: &Stopper,
        say: &(dyn Fn(Said) + Sync),
        agrees: &mut dyn FnMut(&Message) -> bool
    ) -> Result<Outcome> {
        anyhow::ensure!(
            change.is_valid(),
            "This is not something Flatpak can be asked for."
        );
        let mut outcome = Outcome::default();
        if let Change::ResetPermissions { id } = change {
            self.take_all_back(id)?;
        }
        if let Change::StartWith { reference, at } = change {
            self.start_with(reference, at)?;
            return Ok(outcome);
        }
        let Some(request) = change.request() else {
            let args = change.arguments();
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            self.ask_within(&args, ASKING)?;
            return Ok(outcome);
        };
        // The others can ask for a password first, which takes as long as it
        // takes.
        let limit = (!change.references().is_empty()).then_some(PREPARING);
        self.talk(&request, limit, stopper, &mut |message| {
            match message {
                Message::Renamed { .. } | Message::Ready(_) => {
                    let goes = agrees(&message) && !stopper.is_asked();
                    return Some(if goes { Reply::Go } else { Reply::Stop });
                }
                Message::Progress {
                    step,
                    steps,
                    percent,
                    removes
                } => say(Said::Progress(progress(
                    [step, steps],
                    percent,
                    removes
                ))),
                Message::Finished { reference, changed } => {
                    outcome.finished.extend(
                        Ref::parse(&reference).map(|one| (one, changed))
                    );
                }
                Message::Line(line) => {
                    let line = plain(&line);
                    outcome.printed.push(line.clone());
                    say(Said::Line(line));
                }
                _ => {}
            }
            None
        })?;
        Ok(outcome)
    }
}

#[cfg(all(test, target_os = "linux"))]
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
            install.arguments().join(" "),
            "install --system flathub app/org.gimp.GIMP/x86_64/stable"
        );
        assert_eq!(
            install.command_line(),
            "flatpak install --system flathub app/org.gimp.GIMP/x86_64/stable"
        );
        let update = Change::Update {
            references: two(),
            at: Installation::User,
            part: Part::Whole
        };
        assert_eq!(
            update.arguments().join(" "),
            "update --user app/org.gnome.Builder/x86_64/stable \
             runtime/org.gnome.Platform/x86_64/51"
        );
        let remove = |data| Change::Remove {
            reference: two().remove(0),
            from: Installation::Named("games".to_string()),
            data
        };
        assert_eq!(
            remove(false).arguments().join(" "),
            "uninstall --installation=games \
             app/org.gnome.Builder/x86_64/stable"
        );
        assert!(
            remove(true)
                .arguments()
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
            off.arguments().join(" "),
            "remote-modify --system --disable flathub"
        );
        let order = |order| Change::SetRemote {
            name: "flathub".to_string(),
            at: Installation::System,
            to: Setting::Order(order)
        };
        assert_eq!(
            order(2).arguments().join(" "),
            "remote-modify --system --prio=2 flathub"
        );
        assert!(order(2).is_valid() && order(2).request().is_none());
        assert!(!order(-1).is_valid());
        let remove = Change::RemoveRemote {
            name,
            from: Installation::System
        };
        assert_eq!(
            remove.arguments().join(" "),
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
    fn an_answer_is_set_or_forgotten() {
        let answer = |object: &str, says: Option<&str>| Change::Answer {
            id: "org.a.App".to_string(),
            table: "devices".to_string(),
            object: object.to_string(),
            says: says.map(ToString::to_string)
        };
        assert_eq!(
            answer("camera", Some("no")).command_line(),
            "flatpak permission-set devices camera org.a.App no"
        );
        assert_eq!(
            answer("camera", None).command_line(),
            "flatpak permission-remove devices camera org.a.App"
        );
        assert!(answer("camera", None).is_valid());
        assert!(!answer("--data=x", Some("no")).is_valid());
    }

    #[test]
    fn something_is_held_and_let_go() {
        let builder = two().first().cloned();
        let hold = |mark, pattern: &str, on| Change::Mark {
            mark,
            reference: builder.clone(),
            patterns: vec![pattern.to_string()],
            at: Installation::System,
            on
        };
        assert_eq!(
            hold(Mark::Held, "org.gnome.Builder", true).command_line(),
            "flatpak mask --system org.gnome.Builder"
        );
        assert_eq!(
            hold(Mark::Kept, "org.gnome.*", false).command_line(),
            "flatpak pin --system --remove 'org.gnome.*'"
        );
        assert!(hold(Mark::Held, "org.gnome.Builder", true).is_valid());
        for wrong in ["", "--remove", "a b"] {
            assert!(!hold(Mark::Held, wrong, true).is_valid(), "{wrong}");
        }
        let start = |reference| Change::StartWith {
            reference,
            at: Installation::User
        };
        let mut both = two();
        let runtime = both.pop().expect("a runtime");
        let builder = both.pop().expect("Builder");
        assert!(!start(runtime).is_valid());
        assert_eq!(
            start(builder.clone()).command_line(),
            "flatpak make-current --user app/org.gnome.Builder/x86_64/stable"
        );
        assert!(start(builder.clone()).is_valid());
        let go = |commit: &str| Change::Go {
            reference: builder.clone(),
            at: Installation::User,
            commit: commit.to_string()
        };
        assert!(!go("a1b2").is_valid());
        assert!(go(&"a1".repeat(32)).is_valid());
        assert_eq!(
            go("a1").arguments().join(" "),
            "update --user --commit=a1 app/org.gnome.Builder/x86_64/stable"
        );
    }

    #[test]
    fn a_file_is_installed_by_its_path() {
        let mut bundle = crate::testing::radio_bundle(None, false);
        bundle.path = "/tmp/my radio.flatpak".into();
        let change = |alone| Change::InstallBundle {
            bundle: Box::new(bundle.clone()),
            to: Installation::User,
            source: "radio-origin".to_string(),
            alone
        };
        assert!(change(true).is_valid());
        assert_eq!(
            change(false).command_line(),
            "flatpak install --user --bundle '/tmp/my radio.flatpak'"
        );
        assert!(change(true).arguments().iter().any(|a| a == "--no-deps"));
    }

    #[test]
    fn how_far_it_is_counts_all_steps() {
        for (steps, percent, removes, told) in [
            ([1, 1], 45, false, (45, Cancel::Now)),
            ([2, 4], 0, false, (25, Cancel::Now)),
            ([2, 4], 97, false, (49, Cancel::No)),
            ([4, 4], 100, false, (100, Cancel::No)),
            ([1, 2], 0, true, (0, Cancel::No)),
            // It is not trusted with these.
            ([1, 0], 50, false, (50, Cancel::Now)),
            ([9, 2], 50, false, (100, Cancel::Now)),
            ([0, 2], 0, false, (0, Cancel::Now))
        ] {
            let line = progress(steps, percent, removes);
            let Event::Phase { cancel, .. } = line.event else {
                panic!("{line:?}");
            };
            let read = (line.percent.unwrap_or_default(), cancel);
            assert_eq!(read, told, "{steps:?} {percent}");
        }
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
                at: Installation::User,
                part: Part::Whole
            };
            assert!(!update.is_valid(), "{update:?}");
        }
    }

    mod running {
        use std::sync::Mutex;

        use super::*;
        use crate::process::Cancelled;
        use crate::testing::fake::Fake;

        /// Has `fake` do `change`, whatever that comes to.
        fn run(
            fake: &Fake,
            change: &Change,
            stopper: &Stopper,
            say: &(dyn Fn(Said) + Sync)
        ) -> Result<Outcome> {
            fake.flatpak().run(change, stopper, say, &mut |_| true)
        }

        #[test]
        fn the_helper_gets_the_file_that_was_shown() {
            let fake = Fake::new();
            fake.answer(r#"{"add-remote""#, "\"done\"\n", 0);
            let repo = Repo::flathub().expect("flathub");
            let add = Change::AddRemote {
                name: "flathub".to_string(),
                repo: Box::new(repo.clone()),
                to: Installation::User
            };
            run(&fake, &add, &Stopper::default(), &|_| {}).expect("it works");
            let asked = fake.asked().pop().unwrap_or_default();
            assert_eq!(
                serde_json::from_str::<Request>(&asked).expect("a request"),
                Request::AddRemote {
                    at: (&Installation::User).into(),
                    remote: "flathub".to_string(),
                    file: repo.text().to_string()
                }
            );
        }

        #[test]
        fn the_progress_is_told() {
            let fake = Fake::new();
            let said = Mutex::new(Vec::new());
            let change = install(Installation::User);
            let outcome = run(&fake, &change, &Stopper::default(), &|line| {
                said.lock().expect("lock").push(line);
            })
            .expect("it works");
            assert!(
                change
                    .references()
                    .iter()
                    .all(|one| outcome.has_changed(one))
            );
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
                    Said::Line(_) | Said::GoesOn | Said::Ask(_) => None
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
        }

        #[test]
        fn a_failure_is_told_in_flatpak_s_words() {
            let fake = Fake::new();
            fake.fail(r#"{"install":{"at":"user""#, "No space left");
            let change = install(Installation::User);
            let error = run(&fake, &change, &Stopper::default(), &|_| {})
                .expect_err("it fails");
            assert_eq!(error.to_string(), "No space left");
        }

        #[test]
        fn a_download_is_cancelled() {
            let fake = Fake::new();
            fake.slow();
            let stopper = Stopper::default();
            let change = install(Installation::User);
            let error = run(&fake, &change, &stopper, &|said| {
                if matches!(said, Said::Progress(_)) {
                    stopper.stop();
                }
            })
            .expect_err("it stops");
            assert!(error.is::<Cancelled>(), "{error:#}");
        }

        #[test]
        fn one_that_was_cancelled_before_changes_nothing() {
            let fake = Fake::new();
            let stopper = Stopper::default();
            stopper.stop();
            let change = install(Installation::User);
            let error =
                run(&fake, &change, &stopper, &|_| {}).expect_err("it stops");
            assert!(error.is::<Cancelled>(), "{error:#}");
            assert!(!fake.has_done());
        }

        #[test]
        fn nothing_is_done_without_a_yes() {
            let fake = Fake::new();
            fake.flatpak()
                .run(
                    &install(Installation::User),
                    &Stopper::default(),
                    &|_| {},
                    &mut |_| false
                )
                .expect_err("it stops");
            assert!(!fake.has_done());
        }

        #[test]
        fn nothing_is_run_for_a_name_that_is_not_one() {
            let fake = Fake::new();
            let wrong = Change::Update {
                references: Vec::new(),
                at: Installation::User,
                part: Part::Whole
            };
            let _ = fake.flatpak();
            let before = fake.asked().len();
            run(&fake, &wrong, &Stopper::default(), &|_| {})
                .expect_err("it is refused");
            // It is only looked for again.
            assert_eq!(fake.asked().len(), before + 2);
        }
    }
}
