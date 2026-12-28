//! Going to another build of something and holding it there.
//!
//! Flatpak changes nothing that is held, so it is let go for the change and
//! held again. What is to be held is noted before that: a power cut or a
//! crash in between would leave it unheld, and the next update would lead
//! away from the version the user chose.

use std::fs::{self, File};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail, ensure};
use serde::{Deserialize, Serialize};

use super::change::Mark;
use super::protocol::Message;
use super::terms::{Changed, is_agreed};
use super::updates::{is_held_by, is_same_build};
use super::versions::{for_root, hold_of, is_commit, is_pattern, is_wide};
use super::{
    Change, Flatpak, Found, Installation, Known, Order, Ref, State, Terms,
    is_name
};
use crate::process::{Cancelled, Said, Stopper, Way, run_command};

/// Changes the build for everyone, as root.
const SCRIPT: &str = include_str!("../../data/flatpak-version.sh");

/// Something that is to be held once its build was changed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Note {
    /// What, in full.
    reference: String,
    /// The option that names where.
    place: String,
    /// The build it goes to.
    commit: String,
    /// The patterns that hold it. They are its own.
    patterns: Vec<String>,
    /// Whether it was held before. Otherwise it is only held at that build.
    was_held: bool
}

impl Note {
    /// Whether it is one that is made here. The file can have been changed,
    /// and what is in it is given to Flatpak, also as root.
    fn is_valid(&self) -> bool {
        let Some(reference) = Ref::parse(&self.reference) else {
            return false;
        };
        let is_place = match self.place.strip_prefix("--installation=") {
            Some(name) => is_name(name),
            None => matches!(self.place.as_str(), "--user" | "--system")
        };
        reference.to_string() == self.reference
            && is_place
            && is_commit(&self.commit)
            && !self.patterns.is_empty()
            && self.patterns.iter().all(|one| {
                is_pattern(one) && !is_wide(one) && is_held_by(one, &reference)
            })
    }

    /// Whether it is of `reference` in `place`.
    fn is_of(&self, reference: &str, place: &str) -> bool {
        self.reference == reference && self.place == place
    }
}

/// Where the notes are.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notes(PathBuf);

impl Notes {
    /// The user's.
    ///
    /// # Errors
    ///
    /// Returns an error without a home folder.
    pub fn of_user() -> Result<Self> {
        let dir = zoi_core::utils::get_user_state_dir()?;
        Ok(Self(dir.join("software-center-holds.json")))
    }

    /// Those in the file `path`.
    #[must_use]
    pub fn at(path: &Path) -> Self {
        Self(path.to_path_buf())
    }

    /// Has nobody else use them until the result is dropped; `None` when
    /// another one does.
    fn lock(&self) -> Result<Option<File>> {
        let dir = self.0.parent().context("no directory")?;
        fs::create_dir_all(dir)?;
        let lock = File::create(self.0.with_extension("lock"))?;
        Ok(lock.try_lock().is_ok().then_some(lock))
    }

    /// What is noted, without what is no note of this program.
    fn read(&self) -> Result<Vec<Note>> {
        let text = match fs::read_to_string(&self.0) {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            read => read
        };
        let mut all: Vec<Note> = text
            .map_err(anyhow::Error::from)
            .and_then(|text| Ok(serde_json::from_str(&text)?))
            .with_context(|| {
                format!(
                    "What is to be held again is not known, as {} could not \
                     be read",
                    self.0.display()
                )
            })?;
        all.retain(Note::is_valid);
        Ok(all)
    }

    /// Notes `all`, for good: the power may go at once.
    fn write(&self, all: &[Note]) -> Result<()> {
        use std::io::Write as _;
        let dir = self.0.parent().context("no directory")?;
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        file.write_all(serde_json::to_string(all)?.as_bytes())?;
        file.as_file().sync_all()?;
        file.persist(&self.0)?;
        // The name of a file is only kept with its folder.
        #[cfg(unix)]
        File::open(dir)?.sync_all()?;
        Ok(())
    }

    /// Notes `note`, in place of what was noted of the same.
    fn add(&self, note: Note) -> Result<()> {
        let mut all = self.read()?;
        all.retain(|one| !one.is_of(&note.reference, &note.place));
        all.push(note);
        self.write(&all)
    }

    /// Forgets what was noted of `reference` in `place`.
    fn forget(&self, reference: &str, place: &str) -> Result<()> {
        let mut all = self.read()?;
        let count = all.len();
        all.retain(|one| !one.is_of(reference, place));
        if all.len() == count {
            return Ok(());
        }
        self.write(&all)
    }
}

/// What was let go for a change that did not end, and is not held again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Loose {
    /// What.
    pub reference: Ref,
    /// Where.
    pub at: Installation,
    /// The patterns that are to hold it.
    pub patterns: Vec<String>,
    /// Whether it may be being changed right now, or cannot be told. It is
    /// only left out of the updates then.
    pub unclear: bool
}

impl Loose {
    /// Holding it again.
    #[must_use]
    pub fn hold(&self) -> Change {
        Change::Mark {
            mark: Mark::Held,
            reference: Some(self.reference.clone()),
            patterns: self.patterns.clone(),
            at: self.at.clone(),
            on: true
        }
    }
}

/// A change of the build that was checked, as it is carried out.
struct Going<'a> {
    /// The change.
    change: &'a Change,
    /// What it is about.
    reference: &'a Ref,
    /// Where.
    at: &'a Installation,
    /// What was agreed to, with the build.
    agreed: &'a Terms,
    /// The patterns that are to hold it.
    patterns: Vec<String>,
    /// Whether they do now.
    is_held: bool,
    /// Whether it is to be held also when nothing comes of it.
    was_held: bool
}

impl Going<'_> {
    /// The arguments of `flatpak mask` that hold it, or let it go.
    fn mask<'a>(&'a self, place: &'a str, on: bool) -> Vec<&'a str> {
        let mut args = vec!["mask", place];
        if !on {
            args.push("--remove");
        }
        args.extend(self.patterns.iter().map(String::as_str));
        args
    }

    /// The command that does it as root, with `programs`: what asks for the
    /// password, and Flatpak. Everything in it was checked before, and none of
    /// it becomes a part of the script.
    fn as_root(&self, programs: [String; 2]) -> Vec<String> {
        let [pkexec, flatpak] = programs;
        let yes = |is: bool| if is { "yes" } else { "no" }.to_string();
        let mut argv = vec![pkexec];
        argv.extend(
            ["/bin/sh", "-c", SCRIPT, "zoi-software-center"]
                .map(ToString::to_string)
        );
        argv.extend([
            flatpak,
            self.at.option(),
            self.reference.to_string(),
            self.agreed.commit.clone(),
            yes(self.is_held),
            yes(self.was_held)
        ]);
        argv.extend(self.patterns.iter().cloned());
        argv
    }
}

/// The part of `order` that a change of the build needs, before anything of
/// Flatpak is looked at.
fn going(order: &Order) -> Result<Going<'_>> {
    let Change::Go {
        reference,
        at,
        commit
    } = &order.change
    else {
        bail!("This is not a change of the version.");
    };
    ensure!(
        order.change.is_valid(),
        "This is not something Flatpak can be asked for."
    );
    let agreed = order
        .terms
        .iter()
        .find(|(one, terms)| one == reference && terms.commit == *commit)
        .map(|(_, terms)| terms)
        .context("Nobody was asked whether to install this.")?;
    Ok(Going {
        change: &order.change,
        reference,
        at,
        agreed,
        patterns: vec![hold_of(reference)],
        is_held: false,
        was_held: false
    })
}

impl Flatpak {
    /// Goes to another build as in `order`, a [`Change::Go`], and holds it
    /// there. That is noted in `notes` meanwhile. When nothing comes of it, it
    /// is held as it was before.
    ///
    /// # Errors
    ///
    /// Returns what [`Self::carry_out`] does, and an error when it is not
    /// held after that as it is to be.
    pub fn go_to(
        &self,
        order: &Order,
        notes: &Notes,
        stopper: &Stopper,
        say: &(dyn Fn(Said) + Sync)
    ) -> Result<Vec<String>> {
        let mut going = going(order)?;
        let own = going.reference.to_string();
        let place = going.at.option();
        // Before looking at what is held: another one can have let it go.
        let _lock = notes
            .lock()?
            .context("Another window is changing a version. Wait for that.")?;
        let holds = |all: &[String]| {
            let state = State {
                masked: all
                    .iter()
                    .map(|mask| (going.at.clone(), mask.clone()))
                    .collect(),
                ..State::default()
            };
            state.holds(going.reference, going.at)
        };
        let held = holds(&self.masks(going.at)?);
        if let Some(wide) = held.iter().find(|one| is_wide(one)) {
            bail!(
                "It is held by {wide}, which can hold others too. Let that go \
                 in a terminal first, with flatpak mask --remove."
            );
        }
        let is_held = !held.is_empty();
        // It can still be loose from the last time.
        let before = notes
            .read()?
            .into_iter()
            .find(|note| note.is_of(&own, &place) && note.was_held);
        let was_held = is_held || before.is_some();
        let patterns = match before {
            _ if is_held => held,
            Some(note) => note.patterns,
            None => going.patterns.clone()
        };
        notes
            .add(Note {
                reference: own.clone(),
                place: place.clone(),
                commit: going.agreed.commit.clone(),
                patterns: patterns.clone(),
                was_held
            })
            .context("It could not be noted what is to be held")?;
        going = Going {
            patterns,
            is_held,
            was_held,
            ..going
        };
        let done = if *going.at == Installation::User {
            self.go_as_user(&going, stopper, say)
        } else {
            self.go_as_root(&going, stopper, say)
        };
        let is_held = self.masks(going.at).is_ok_and(|all| {
            going.patterns.iter().any(|one| all.contains(one))
        });
        if (done.is_ok() || was_held) && !is_held {
            // The note stays, so it is held or told of at the next look.
            let why =
                done.err().map_or_else(String::new, |e| format!(" ({e:#})"));
            bail!(
                "It is not held any more, and another program that updates \
                 Flatpaks would change its version{why}. Updates here leaves \
                 it out until it is held again."
            );
        }
        notes.forget(&own, &place)?;
        done
    }

    /// Changes what is the user's own, with the helper.
    fn go_as_user(
        &self,
        going: &Going<'_>,
        stopper: &Stopper,
        say: &(dyn Fn(Said) + Sync)
    ) -> Result<Vec<String>> {
        let place = going.at.option();
        let freed = if going.is_held {
            self.ask(&going.mask(&place, false)).map(|_| ())
        } else {
            Ok(())
        };
        let done = freed.and_then(|()| self.go_unheld(going, stopper, say));
        if done.is_ok() || going.was_held {
            // Whether it worked is looked at after that.
            let _ = self.ask(&going.mask(&place, true));
        }
        done
    }

    /// The part of [`Self::go_as_user`] while it is not held.
    fn go_unheld(
        &self,
        going: &Going<'_>,
        stopper: &Stopper,
        say: &(dyn Fn(Said) + Sync)
    ) -> Result<Vec<String>> {
        let mut changed = false;
        let ran = self.run(going.change, stopper, say, &mut |asked| {
            let Message::Ready(steps) = asked else {
                // Also a new name was not agreed to.
                return false;
            };
            changed = !is_agreed(steps, going.reference, going.agreed);
            !changed
        });
        if changed && !ran.as_ref().is_err_and(anyhow::Error::is::<Cancelled>) {
            return Err(Changed.into());
        }
        let outcome = ran?;
        ensure!(
            outcome.has_changed(going.reference),
            "Flatpak ended without changing the version."
        );
        Ok(outcome.printed)
    }

    /// Changes what is for everyone. Flatpak only lets root do that.
    fn go_as_root(
        &self,
        going: &Going<'_>,
        stopper: &Stopper,
        say: &(dyn Fn(Said) + Sync)
    ) -> Result<Vec<String>> {
        ensure!(
            *going.at != Installation::System || self.can_change_everyones(),
            "Flatpak is not where the system has it here."
        );
        say(Said::Line("Changing the version for everyone".to_string()));
        let argv = going.as_root(for_root()?);
        let printed = run_command(&argv, None, Way::Printing, stopper, say)?;
        let is_there = self
            .installed(going.at)?
            .iter()
            .filter(|one| one.reference == *going.reference)
            .any(|one| is_same_build(&one.commit, &going.agreed.commit));
        ensure!(is_there, "Flatpak ended without changing the version.");
        Ok(printed)
    }

    /// Holds again what `notes` say was let go: at once what is the user's
    /// own, which `state` has as held then. The rest needs a password, so it
    /// is returned.
    ///
    /// # Errors
    ///
    /// Returns an error if `notes` cannot be read.
    pub fn hold_again(
        &self,
        state: &mut State,
        notes: &Notes
    ) -> Result<Vec<Loose>> {
        if notes.read()?.is_empty() {
            return Ok(Vec::new());
        }
        let lock = notes.lock()?;
        // Another one may be at it still, or not all may be known.
        let unclear = lock.is_none() || !state.unread.is_empty();
        let mut loose = Vec::new();
        for note in notes.read()? {
            let copy = state.installed.iter().find(|one| {
                note.is_of(
                    &one.reference.to_string(),
                    &one.installation.option()
                )
            });
            let left = copy.filter(|copy| {
                let is_there = is_same_build(&copy.commit, &note.commit);
                (unclear || note.was_held || is_there)
                    && state
                        .holds(&copy.reference, &copy.installation)
                        .is_empty()
            });
            let Some(copy) = left else {
                // It is held, gone, or was not changed.
                if !unclear {
                    notes.forget(&note.reference, &note.place)?;
                }
                continue;
            };
            let one = Loose {
                reference: copy.reference.clone(),
                at: copy.installation.clone(),
                patterns: note.patterns,
                unclear
            };
            let mut args = vec!["mask", note.place.as_str()];
            args.extend(one.patterns.iter().map(String::as_str));
            if !unclear
                && one.at == Installation::User
                && one.hold().is_valid()
                && self.ask(&args).is_ok()
            {
                let held = one.patterns.iter().cloned();
                state.masked.extend(held.map(|mask| (one.at.clone(), mask)));
                notes.forget(&note.reference, &note.place)?;
            } else {
                loose.push(one);
            }
        }
        Ok(loose)
    }
}

impl Known {
    /// It, with what `notes` say was let go held again, or known as loose.
    #[must_use]
    pub fn held_again(mut self, notes: &Notes) -> Self {
        let Found::Ready(flatpak) = &self.found else {
            return self;
        };
        match flatpak.hold_again(&mut self.state, notes) {
            Ok(loose) => self.loose = loose,
            Err(e) => self.unread.push(format!("{e:#}"))
        }
        self
    }

    /// Whether `reference` in `at` was let go for a change, and is not held
    /// again.
    #[must_use]
    pub fn is_loose(&self, reference: &Ref, at: &Installation) -> bool {
        self.loose
            .iter()
            .any(|one| one.reference == *reference && one.at == *at)
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    /// Paint.
    fn paint() -> Ref {
        Ref::parse("app/org.example.Paint/x86_64/stable").expect("a ref")
    }

    /// The metadata of the build that is gone to.
    const METADATA: &str =
        "[Application]\nruntime=org.gnome.Platform/x86_64/51\n";

    /// The build that is gone to.
    fn commit() -> String {
        "a1".repeat(32)
    }

    /// Going to the build `commit` of `reference` in `at`, as agreed.
    fn go(reference: &Ref, at: Installation, commit: &str) -> Order {
        let terms = super::super::terms::terms_of(&paint(), METADATA, commit);
        Order {
            change: Change::Go {
                reference: reference.clone(),
                at,
                commit: commit.to_string()
            },
            terms: vec![(reference.clone(), terms.expect("terms"))]
        }
    }

    #[test]
    fn nothing_becomes_a_part_of_what_root_runs() {
        let programs = || ["/usr/bin/pkexec", "/usr/bin/flatpak"];
        let order = go(&paint(), Installation::System, &commit());
        let going = Going {
            is_held: true,
            was_held: true,
            patterns: vec!["org.example.Paint".to_string()],
            ..super::going(&order).expect("it is right")
        };
        let argv = going.as_root(programs().map(ToString::to_string));
        assert_eq!(argv.first().map(String::as_str), Some("/usr/bin/pkexec"));
        assert_eq!(argv.get(3).map(String::as_str), Some(SCRIPT));
        assert_eq!(
            argv.get(5..).unwrap_or_default().join(" "),
            format!(
                "/usr/bin/flatpak --system {} {} yes yes org.example.Paint",
                paint(),
                commit()
            )
        );
        for wrong in ["", "a1", "--reboot", &"g1".repeat(32)] {
            let order = go(&paint(), Installation::System, wrong);
            assert!(super::going(&order).is_err(), "{wrong}");
        }
        let odd = Ref {
            branch: "stable;reboot".to_string(),
            ..paint()
        };
        let order = go(&odd, Installation::System, &commit());
        assert!(super::going(&order).is_err());
        // Nor what nobody agreed to.
        let mut order = go(&paint(), Installation::System, &commit());
        order.terms.clear();
        assert!(super::going(&order).is_err());
    }

    #[test]
    fn a_note_that_is_not_ours_is_dropped() {
        let dir = tempfile::tempdir().expect("a directory");
        let notes = Notes::at(&dir.path().join("holds.json"));
        let good = Note {
            reference: paint().to_string(),
            place: "--system".to_string(),
            commit: commit(),
            patterns: vec![
                "org.example.Paint".to_string(),
                paint().to_string(),
            ],
            was_held: true
        };
        let named = Note {
            place: "--installation=games".to_string(),
            ..good.clone()
        };
        let holds = |patterns: &[&str]| Note {
            patterns: patterns.iter().map(ToString::to_string).collect(),
            ..good.clone()
        };
        let at = |place: &str| Note {
            place: place.to_string(),
            ..good.clone()
        };
        let of = |reference: &str| Note {
            reference: reference.to_string(),
            ..good.clone()
        };
        let mut all = vec![
            // It is a part of the command, and no option is one.
            holds(&["--remove"]),
            holds(&["org.example.Paint", "$(reboot)"]),
            holds(&[]),
            // These hold others, or not this one.
            holds(&["org.example.*"]),
            holds(&["org.example.Other"]),
            at(""),
            at("--reboot"),
            at("--installation=--user"),
            of("org.example.Paint"),
            of("app/org.example.Paint/x86_64/--force"),
            Note {
                commit: "a1".to_string(),
                ..good.clone()
            },
        ];
        notes.write(&all).expect("written");
        assert_eq!(notes.read().expect("notes"), []);
        all.insert(4, good.clone());
        all.push(named.clone());
        notes.write(&all).expect("written");
        assert_eq!(notes.read().expect("notes"), [good, named]);
    }

    /// Runs the script with a program that notes what it is asked, says `plan`
    /// of an update, and ends one with `status`. Returns what it noted.
    fn script(
        [plan, status]: [&str; 2],
        [is_held, stays]: [&str; 2]
    ) -> (Vec<String>, Option<i32>) {
        /// It is linked to: one just written may not be run yet.
        const PROGRAM: &str =
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/flatpak-root");
        let dir = tempfile::tempdir().expect("a directory");
        let program = dir.path().join("flatpak");
        std::os::unix::fs::symlink(PROGRAM, &program).expect("a link");
        for (name, text) in [("says", plan), ("status", status)] {
            fs::write(dir.path().join(name), format!("{text}\n"))
                .expect("a file");
        }
        let done = std::process::Command::new("/bin/sh")
            .args(["-c", SCRIPT, "test"])
            .arg(&program)
            .args(["--system", "app/a.b.C/x/y", "c0", is_held, stays])
            .args(["a.b.C", "app/a.b.C/x/y"])
            .status()
            .expect("sh");
        let asked = fs::read_to_string(dir.path().join("asked"))
            .expect("what it was asked");
        let asked = asked.lines().map(ToString::to_string).collect();
        (asked, done.code())
    }

    #[test]
    fn the_hold_comes_back_also_after_a_failure() {
        let free = "mask --system --remove a.b.C app/a.b.C/x/y";
        let plan = "update --system --commit=c0 app/a.b.C/x/y";
        let update = "update -y --system --commit=c0 app/a.b.C/x/y";
        let hold = "mask --system a.b.C app/a.b.C/x/y";
        for (status, now, was, asked) in [
            ("0", "yes", "yes", vec![free, plan, update, hold]),
            ("0", "no", "no", vec![plan, update, hold]),
            ("1", "yes", "yes", vec![free, plan, update, hold]),
            ("1", "no", "yes", vec![plan, update, hold]),
            ("1", "no", "no", vec![plan, update])
        ] {
            let (did, code) = script(["1 update", status], [now, was]);
            assert_eq!(did, asked, "{status} {now} {was}");
            assert_eq!(code, status.parse().ok());
        }
        // Nothing takes the place of it.
        let ended = "Info: app a.b.C is end-of-life, in favor of a.b.D";
        let (did, code) = script([ended, "0"], ["yes", "yes"]);
        assert_eq!(did, [free, plan, hold]);
        assert_eq!(code, Some(72));
    }

    mod with_a_made_up_flatpak {
        use super::*;
        use crate::flatpak::Installed;
        use crate::flatpak::protocol::{Doing, Step};
        use crate::testing::fake::Fake;

        /// What is installed: Paint in `at`, at the build `commit`, held by
        /// `masked`.
        fn state(at: &Installation, commit: &str, masked: &[&str]) -> State {
            State {
                installed: vec![Installed {
                    reference: paint(),
                    installation: at.clone(),
                    origin: "tests".to_string(),
                    commit: commit.to_string(),
                    size: 0,
                    runtime: None,
                    end_of_life: None,
                    latest: None
                }],
                masked: masked
                    .iter()
                    .map(|mask| (at.clone(), (*mask).to_string()))
                    .collect(),
                ..State::default()
            }
        }

        /// The notes of `fake`.
        fn notes_of(fake: &Fake) -> Notes {
            Notes::at(&fake.path().join("state/holds.json"))
        }

        /// Notes that Paint in `at` was to be held.
        fn noted(fake: &Fake, at: &Installation, was_held: bool) -> Notes {
            let notes = notes_of(fake);
            drop(notes.lock().expect("a folder"));
            notes
                .add(Note {
                    reference: paint().to_string(),
                    place: at.option(),
                    commit: commit(),
                    patterns: vec![paint().to_string()],
                    was_held
                })
                .expect("noted");
            notes
        }

        /// What is loose of `state` after a new look.
        fn look(fake: &Fake, mut state: State, notes: &Notes) -> Vec<Loose> {
            fake.flatpak()
                .hold_again(&mut state, notes)
                .expect("it is read")
        }

        #[test]
        fn what_was_let_go_is_held_at_the_next_start() {
            let fake = Fake::new();
            let me = Installation::User;
            let notes = noted(&fake, &me, true);
            let mut now = state(&me, "b2", &[]);
            let loose = fake.flatpak().hold_again(&mut now, &notes);
            assert_eq!(loose.expect("it is read"), []);
            assert_eq!(now.holds(&paint(), &me), [paint().to_string()]);
            let hold = format!("mask --user {}", paint());
            let count = || fake.asked().iter().filter(|a| **a == hold).count();
            assert_eq!(count(), 1);
            // Once is enough.
            assert_eq!(look(&fake, state(&me, "b2", &[]), &notes), []);
            assert_eq!(count(), 1);
        }

        #[test]
        fn what_needs_a_password_is_told_of_until_it_is_held() {
            let fake = Fake::new();
            let all = Installation::System;
            let notes = noted(&fake, &all, true);
            for _ in 0..2 {
                let loose = look(&fake, state(&all, "b2", &[]), &notes);
                let [one] = loose.as_slice() else {
                    panic!("{loose:?}");
                };
                assert!(!one.unclear);
                assert_eq!(
                    one.hold().command_line(),
                    format!("flatpak mask --system {}", paint())
                );
            }
            let own = paint().to_string();
            assert_eq!(look(&fake, state(&all, "b2", &[&own]), &notes), []);
            assert_eq!(notes.read().expect("notes"), []);
        }

        #[test]
        fn what_was_not_changed_yet_is_not_held_unasked() {
            let fake = Fake::new();
            let all = Installation::System;
            let notes = noted(&fake, &all, false);
            assert_eq!(
                look(&fake, state(&all, &commit(), &[]), &notes).len(),
                1
            );
            assert_eq!(look(&fake, state(&all, "b2", &[]), &notes), []);
            assert_eq!(notes.read().expect("notes"), []);
        }

        #[test]
        fn while_another_one_is_at_it_nothing_is_done() {
            let fake = Fake::new();
            let me = Installation::User;
            let notes = noted(&fake, &me, true);
            let lock = notes.lock().expect("a lock");
            assert!(lock.is_some());
            let loose = look(&fake, state(&me, "b2", &[]), &notes);
            assert!(loose.iter().all(|one| one.unclear) && loose.len() == 1);
            drop(lock);
            // Nor when it cannot be told what is there.
            let mut half = state(&me, "b2", &[]);
            half.installed.clear();
            half.unread.push("No answer".to_string());
            assert_eq!(look(&fake, half, &notes), []);
            assert_eq!(notes.read().expect("notes").len(), 1);
        }

        #[test]
        fn notes_that_cannot_be_read_are_told_of() {
            let fake = Fake::new();
            let notes = noted(&fake, &Installation::User, true);
            fs::write(&notes.0, "{").expect("a file");
            let known = fake
                .flatpak()
                .known(&fake.path().join("cache"))
                .held_again(&notes);
            assert!(
                known.unread.iter().any(|one| one.contains("held again")),
                "{:?}",
                known.unread
            );
        }

        /// Has `fake` go to the build of Paint that was agreed to, as the
        /// build `there`.
        fn goes(fake: &Fake, there: &str) -> Result<Vec<String>> {
            fake.plans(
                r#"{"update""#,
                &[],
                &[Step {
                    doing: Doing::Update,
                    reference: paint().to_string(),
                    commit: there.to_string(),
                    metadata: Some(METADATA.to_string()),
                    before: None
                }]
            );
            fake.flatpak().go_to(
                &go(&paint(), Installation::User, &commit()),
                &notes_of(fake),
                &Stopper::default(),
                &|_| {}
            )
        }

        /// The changes of what is held that `fake` was asked for.
        fn masks(fake: &Fake) -> Vec<String> {
            fake.asked()
                .into_iter()
                .filter(|one| one.starts_with("mask --user "))
                .collect()
        }

        #[test]
        fn only_the_build_that_was_agreed_to_is_gone_to() {
            let fake = Fake::new();
            fake.answer("mask --user", "  org.example.Paint\n", 0);
            goes(&fake, &commit()).expect("it works");
            assert!(fake.has_done());
            // By what it was held before.
            let both = [
                "mask --user --remove org.example.Paint",
                "mask --user org.example.Paint"
            ];
            assert_eq!(masks(&fake), both);
            let asks = format!(r#""commit":"{}""#, commit());
            assert!(fake.asked().iter().any(|one| one.contains(&asks)));

            let fake = Fake::new();
            fake.answer("mask --user", "  org.example.Paint\n", 0);
            let error = goes(&fake, &"b2".repeat(32)).expect_err("it stops");
            assert!(error.is::<Changed>(), "{error:#}");
            assert!(!fake.has_done());
            assert_eq!(masks(&fake), both);
            assert_eq!(notes_of(&fake).read().expect("notes"), []);
        }

        #[test]
        fn what_holds_others_too_is_not_let_go() {
            let fake = Fake::new();
            fake.answer("mask --user", "  org.example.*\n", 0);
            let error = goes(&fake, &commit()).expect_err("it is refused");
            assert!(error.to_string().contains("org.example.*"), "{error:#}");
            assert_eq!(masks(&fake), [] as [String; 0]);
            assert!(!fake.has_done());
        }

        #[test]
        fn one_that_is_left_unheld_is_told_of() {
            // The made-up one never lists a hold.
            let fake = Fake::new();
            let error = goes(&fake, &commit()).expect_err("it is not held");
            assert!(format!("{error:#}").contains("not held"), "{error:#}");
            assert_eq!(notes_of(&fake).read().expect("notes").len(), 1);
        }
    }
}
