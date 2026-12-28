//! Looking after Flatpak: what runs, whether its files are whole, the
//! languages it downloads, and what it did.

use std::collections::BTreeMap;
use std::time::Duration;

use anyhow::{Result, ensure};
use zoi_core::progress::{self, Cancel, Event, Phase};

use super::versions::for_root;
use super::{Flatpak, Installation, Ref, is_id};
use crate::process::{Said, Stopper, Way, plain, run_command};

/// How far back it is told what Flatpak did.
const SINCE: &str = "--since=30days";

/// How long Flatpak may take to read that: the journal can be large.
const READING: Duration = Duration::from_secs(30);

/// How much of it is told at most.
const MOST: usize = 60;

/// What the check says when there is nothing to mend.
pub const WHOLE: &str = "Nothing is damaged.";

/// The languages Flatpak downloads parts of applications for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Languages {
    /// Those this computer is set to.
    Ours,
    /// All there are.
    All,
    /// These besides those of this computer.
    More(Vec<String>)
}

impl Languages {
    /// What `flatpak config` is asked for to have it so.
    pub(super) fn arguments(&self) -> Vec<String> {
        match self {
            Self::Ours => ["--unset", "languages"].map(String::from).to_vec(),
            Self::All => ["--set", "languages", "*"].map(String::from).to_vec(),
            Self::More(all) if all.is_empty() => {
                ["--unset", "extra-languages"].map(String::from).to_vec()
            }
            Self::More(all) => {
                let all = all.join(";");
                vec!["--set".to_string(), "extra-languages".to_string(), all]
            }
        }
    }

    /// Whether Flatpak takes them for languages.
    pub(super) fn is_valid(&self) -> bool {
        match self {
            Self::Ours | Self::All => true,
            Self::More(all) => all.iter().all(|one| is_language(one))
        }
    }
}

/// Whether `text` is a language, such as `de` or `pt_BR`.
#[must_use]
pub fn is_language(text: &str) -> bool {
    let (language, country) = match text.split_once('_') {
        Some((language, country)) => (language, Some(country)),
        None => (text, None)
    };
    (2..=3).contains(&language.len())
        && language.chars().all(|c| c.is_ascii_lowercase())
        && country.is_none_or(|country| {
            country.len() == 2
                && country.chars().all(|c| c.is_ascii_uppercase())
        })
}

/// The languages of one installation.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Tongues {
    /// What takes the place of those of this computer; `*` is all.
    pub instead: Option<String>,
    /// Those besides.
    pub more: Vec<String>
}

/// Something that Flatpak did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Past {
    /// When, as Flatpak says it.
    pub time: String,
    /// What it did.
    pub did: &'static str,
    /// What it did that to.
    pub what: String,
    /// Whether that was for the user only.
    pub is_mine: bool
}

/// What there is to look after.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Care {
    /// The applications that run, and how many times each does.
    pub running: Result<BTreeMap<String, usize>, String>,
    /// The languages, by where they hold.
    pub languages: Vec<(Installation, Result<Tongues, String>)>,
    /// What Flatpak did lately, the last first.
    pub past: Result<Vec<Past>, String>
}

/// What `flatpak ps` printed of the applications that run.
fn read_running(printed: &str) -> BTreeMap<String, usize> {
    let mut running = BTreeMap::new();
    for id in printed.lines().map(str::trim).filter(|id| is_id(id)) {
        *running.entry(id.to_string()).or_default() += 1;
    }
    running
}

/// What `flatpak history` printed of what was done.
fn read_past(printed: &str) -> Vec<Past> {
    printed
        .lines()
        .filter_map(|line| {
            let mut cells = line.split('\t').map(str::trim);
            let mut cell = || cells.next().unwrap_or_default();
            let (time, change, reference) = (cell(), cell(), cell());
            let (place, remote) = (cell(), cell());
            let did = match change {
                "deploy install" => "Installed",
                "deploy update" => "Updated",
                "uninstall" => "Removed",
                "add remote" => "Added the source",
                "modify remote" => "Changed the source",
                "remove remote" => "Removed the source",
                // The parts of those.
                _ => return None
            };
            let what = Ref::parse(reference).map_or_else(
                || plain(remote),
                |one| format!("{} {}", one.id, one.branch)
            );
            Some(Past {
                time: plain(time),
                did,
                what,
                is_mine: place == "user"
            })
        })
        .take(MOST)
        .collect()
}

/// How far a check is by its `line` (`[3/12] Verifying …`), from 0 to 100.
fn far(line: &str) -> Option<u8> {
    let (count, _) = line.strip_prefix('[')?.split_once(']')?;
    let (at, all) = count.split_once('/')?;
    let (at, all): (u64, u64) = (at.parse().ok()?, all.parse().ok()?);
    u8::try_from((at.saturating_sub(1) * 100).checked_div(all)?)
        .ok()
        .filter(|percent| *percent <= 100)
}

/// `refspec` (`flathub:app/org.a.B/x86_64/stable`) for people.
fn named(refspec: &str) -> String {
    let reference = refspec.rsplit(':').next().unwrap_or(refspec);
    Ref::parse(reference).map_or_else(
        || reference.to_string(),
        |one| format!("{} {}", one.id, one.branch)
    )
}

/// What of `printed` tells of something that is not right, for people.
fn problems(printed: &[String]) -> Vec<String> {
    printed
        .iter()
        .filter_map(|line| {
            if let Some((_, rest)) = line.split_once("Deleting ref ") {
                let (what, why) = rest.split_once(" due to ")?;
                let why = match why {
                    "missing objects" => "some of its files are missing",
                    "invalid objects" => "some of its files are damaged",
                    _ => "it cannot be read"
                };
                return Some(format!("{}: {why}.", named(what)));
            }
            let rest = line.strip_prefix("Remote ")?;
            let (remote, rest) = rest.split_once(" for ref ")?;
            let (what, how) = rest.rsplit_once(" is ")?;
            let how = match how {
                "missing" => "is gone",
                "disabled" => "is turned off",
                _ => return None
            };
            Some(format!(
                "{}: its source {remote} {how}, so it gets no updates.",
                named(what)
            ))
        })
        .collect()
}

impl Flatpak {
    /// What there is to look after.
    #[must_use]
    pub fn care(&self) -> Care {
        let said = |error: anyhow::Error| format!("{error:#}");
        let columns = "--columns=time,change,ref,installation,remote";
        Care {
            running: self
                .ask(&["ps", "--columns=application"])
                .map(|printed| read_running(&printed))
                .map_err(said),
            languages: self
                .installations()
                .map(|at| (at.clone(), self.tongues(at).map_err(said)))
                .collect(),
            past: self
                .ask_within(&["history", SINCE, "--reverse", columns], READING)
                .map(|printed| read_past(&printed))
                .map_err(said)
        }
    }

    /// The languages that are set for `at`.
    fn tongues(&self, at: &Installation) -> Result<Tongues> {
        let option = at.option();
        let get = |key: &str| {
            let printed = self.ask(&["config", &option, "--get", key])?;
            let value = plain(printed.trim());
            Ok::<_, anyhow::Error>(
                Some(value).filter(|v| !v.is_empty() && v != "*unset*")
            )
        };
        Ok(Tongues {
            // How Flatpak prints them all.
            instead: get("languages")?.map(|set| match set.as_str() {
                "*all*" => "*".to_string(),
                _ => set
            }),
            more: get("extra-languages")?
                .map(|all| all.split(';').map(ToString::to_string).collect())
                .unwrap_or_default()
        })
    }

    /// Checks the files of everything in `at`, or with `mends` also downloads
    /// again what is damaged. Returns what there is to tell of it.
    ///
    /// # Errors
    ///
    /// Returns [`crate::process::Cancelled`] when `stopper` cancelled the
    /// check, and otherwise what went wrong.
    pub(super) fn repair(
        &self,
        at: &Installation,
        mends: bool,
        stopper: &Stopper,
        say: &(dyn Fn(Said) + Sync)
    ) -> Result<Vec<String>> {
        let place = at.option();
        let mut argv = if mends && *at != Installation::User {
            ensure!(
                *at != Installation::System || self.can_change_everyones(),
                "Flatpak is not where the system has it here."
            );
            for_root()?.to_vec()
        } else {
            vec![self.program.to_string_lossy().into_owned()]
        };
        argv.extend(["repair".to_string(), place]);
        let (phase, cancel, way) = if mends {
            (Phase::Change, Cancel::No, Way::Printing)
        } else {
            argv.push("--dry-run".to_string());
            (Phase::Other, Cancel::Now, Way::Signal)
        };
        let far_is = |percent| {
            say(Said::Progress(progress::Line {
                event: Event::Phase { phase, cancel },
                percent
            }));
        };
        far_is(None);
        let hear = |said: Said| {
            if let Said::Line(line) = &said
                && let Some(percent) = far(line)
            {
                far_is(Some(percent));
            }
            say(said);
        };
        let lines = std::sync::Mutex::new(Vec::new());
        run_command(&argv, None, way, stopper, &|said| {
            // Also what is told as an error.
            if let Said::Line(line) = &said {
                lines
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(line.clone());
            }
            hear(said);
        })?;
        let lines = lines
            .into_inner()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut found = problems(&lines);
        if found.is_empty() {
            found.push(WHOLE.to_string());
        }
        Ok(found)
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::flatpak::{Change, Order};
    use crate::testing::fake::Fake;

    /// What a check printed that found something.
    const DAMAGED: &str = "\
Working on the user installation at /home/me/.local/share/flatpak
[1/2] Verifying flathub:app/org.a.B/x86_64/stable…
Dry run: Deleting ref flathub:app/org.a.B/x86_64/stable due to missing objects
[2/2] Verifying old:runtime/org.a.C/x86_64/1…
Checking remotes...
Remote old for ref runtime/org.a.C/x86_64/1 is missing
";

    #[test]
    fn languages_are_told_from_options() {
        for good in ["de", "pt_BR", "ast"] {
            assert!(is_language(good), "{good}");
        }
        for bad in ["", "d", "*", "DE", "de_", "de_de", "--set", "de;fr"] {
            assert!(!is_language(bad), "{bad}");
        }
        let more = |all: &[&str]| {
            Languages::More(all.iter().map(ToString::to_string).collect())
        };
        let args = |languages: &Languages| languages.arguments().join(" ");
        assert_eq!(args(&more(&["de", "fr"])), "--set extra-languages de;fr");
        assert_eq!(args(&more(&[])), "--unset extra-languages");
        assert_eq!(args(&Languages::All), "--set languages *");
        assert!(!more(&["de", "--system"]).is_valid());
    }

    #[test]
    fn what_flatpak_did_is_read() {
        let past = read_past(concat!(
            "Dec 28 05:12:01\tdeploy update\tapp/org.a.B/x86_64/stable\tuser",
            "\tflathub\n",
            "Dec 28 05:12:00\tpull\tapp/org.a.B/x86_64/stable\tuser\tflathub\n",
            "Dec 27 10:00:00\tadd remote\t\tsystem\tflathub\n"
        ));
        let told: Vec<String> = past
            .iter()
            .map(|one| format!("{} {} {}", one.did, one.what, one.is_mine))
            .collect();
        assert_eq!(
            told,
            [
                "Updated org.a.B stable true",
                "Added the source flathub false"
            ]
        );
    }

    #[test]
    fn everything_to_look_after_is_read() {
        let fake = Fake::new();
        fake.answer("ps", "org.a.B\norg.a.B\n\norg.a.C\n", 0);
        fake.answer("config", "*unset*\n", 0);
        fake.answer("config --user --get extra-languages", "de;pt_BR\n", 0);
        fake.answer("config --system --get languages", "*all*\n", 0);
        fake.answer("history", "error: no journal", 1);
        let care = fake.flatpak().care();
        let running = care.running.expect("what runs");
        assert_eq!(running.get("org.a.B"), Some(&2));
        assert_eq!(running.len(), 2);
        let tongues: Vec<Tongues> = care
            .languages
            .into_iter()
            .filter_map(|(_, one)| one.ok())
            .collect();
        let [mine, everyones, ..] = tongues.as_slice() else {
            panic!("{tongues:?}");
        };
        assert_eq!(mine.instead, None);
        assert_eq!(mine.more, ["de", "pt_BR"]);
        assert_eq!(everyones.instead.as_deref(), Some("*"));
        assert!(care.past.is_err());
    }

    /// Has `fake` check what is the user's.
    fn check(fake: &Fake) -> Vec<String> {
        let order = Order::from(Change::Repair {
            at: Installation::User,
            mends: false
        });
        fake.flatpak()
            .carry_out(&order, &Stopper::default(), &|_| {})
            .expect("it is checked")
    }

    #[test]
    fn a_check_tells_what_is_damaged() {
        assert_eq!(far("[2/4] Verifying x"), Some(25));
        assert_eq!(far("[2/0] x"), None);
        let fake = Fake::new();
        fake.answer("repair --user --dry-run", DAMAGED, 0);
        assert_eq!(
            check(&fake),
            [
                "org.a.B stable: some of its files are missing.",
                "org.a.C 1: its source old is gone, so it gets no updates."
            ]
        );
        let fake = Fake::new();
        fake.answer("repair --user --dry-run", "Pruning objects\n", 0);
        assert_eq!(check(&fake), [WHOLE]);
    }
}
