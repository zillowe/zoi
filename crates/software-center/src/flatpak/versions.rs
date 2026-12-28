//! Older builds of what is installed, what holds something at one, and which
//! of several branches starts.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, ensure};

use super::terms::terms_of;
use super::updates::{is_held_by, is_same_build};
use super::{
    Coming, Flatpak, Installation, Installed, Ref, State, THERE, is_id, is_name
};
use crate::process::{Stopper, Way, plain, run_command};

/// The most builds that are listed.
const MOST: usize = 100;

/// Where a distribution puts Flatpak. Only these are run as root, whatever
/// `PATH` says.
const PROGRAMS: [&str; 3] = [
    "/usr/bin/flatpak",
    "/usr/local/bin/flatpak",
    "/run/current-system/sw/bin/flatpak"
];

/// Where the program is that asks for the password.
const PKEXEC: [&str; 2] = ["/usr/bin/pkexec", "/run/wrappers/bin/pkexec"];

/// A build that a remote has of something.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Build {
    /// Its checksum, whole but for the newest, which can be cut off.
    pub commit: String,
    /// What was said of it when it was made.
    pub subject: String,
    /// When that was (`2026-12-01 10:20:30 +0000`).
    pub date: String
}

impl Build {
    /// Whether it is the build `commit`.
    #[must_use]
    pub fn is(&self, commit: &str) -> bool {
        let own = self.commit.trim_end_matches('…');
        !own.is_empty() && !commit.is_empty() && is_same_build(own, commit)
    }
}

/// Whether `text` is a whole checksum.
#[must_use]
pub fn is_commit(text: &str) -> bool {
    text.len() == 64 && text.chars().all(|c| c.is_ascii_hexdigit())
}

/// The builds in what `flatpak remote-info --log` prints, the newest first.
fn read_log(printed: &str) -> Vec<Build> {
    let mut builds: Vec<Build> = Vec::new();
    for line in printed.lines() {
        let Some((label, value)) = line.split_once(':') else {
            continue;
        };
        let value = plain(value.trim());
        match (label.trim(), builds.last_mut()) {
            ("Commit", _) => builds.push(Build {
                commit: value,
                subject: String::new(),
                date: String::new()
            }),
            ("Subject", Some(build)) if build.subject.is_empty() => {
                build.subject = value;
            }
            ("Date", Some(build)) if build.date.is_empty() => {
                build.date = value;
            }
            _ => {}
        }
    }
    // Only one that is whole can be asked for. Nobody goes back to the
    // newest, which can be cut off.
    let mut is_first = true;
    builds.retain(|build| {
        std::mem::take(&mut is_first) || is_commit(&build.commit)
    });
    builds.truncate(MOST);
    builds
}

/// The bytes in what Flatpak prints as `about`, such as `Download: 12.3 MB`
/// or `Download Size: 12.3 MB`.
fn read_size(printed: &str, about: &str) -> Option<u64> {
    let line = printed
        .lines()
        .map(str::trim)
        .find(|line| line.starts_with(about))?;
    let (_, value) = line.split_once(':')?;
    // There is a space that does not break between them.
    let (number, unit) = value.trim().split_once(char::is_whitespace)?;
    let factor: u64 = match unit.trim() {
        "byte" | "bytes" => 1,
        "kB" => 1_000,
        "MB" => 1_000_000,
        "GB" => 1_000_000_000,
        _ => return None
    };
    let (whole, part) = number.split_once('.').unwrap_or((number, "0"));
    let whole: u64 = whole.parse().ok()?;
    // It has one digit after the point.
    let tenths: u64 = part.get(..1)?.parse().ok()?;
    whole
        .checked_mul(factor)?
        .checked_add(tenths * factor / 10)
        .filter(|bytes| *bytes > 0)
}

/// The metadata that Flatpak printed, which has each backslash twice.
fn unescaped(printed: &str) -> String {
    printed.replace("\\\\", "\\")
}

/// The pattern that holds `reference` and nothing else.
#[must_use]
pub fn hold_of(reference: &Ref) -> String {
    reference.to_string()
}

/// Whether `text` can be given to `flatpak mask` and `flatpak pin`.
#[must_use]
pub(super) fn is_pattern(text: &str) -> bool {
    !text.is_empty()
        && !text.starts_with('-')
        && text.chars().all(|c| {
            c.is_ascii_alphanumeric()
                || matches!(c, '-' | '.' | '_' | '/' | '*')
        })
}

/// Whether the pattern `mask` can hold other applications too.
#[must_use]
pub fn is_wide(mask: &str) -> bool {
    mask.contains('*') || !mask.split('/').any(is_id)
}

/// The first of `programs` that is there.
fn first(programs: &[&str]) -> Option<String> {
    programs
        .iter()
        .find(|path| Path::new(path).is_file())
        .map(|path| (*path).to_string())
}

/// Where the program is that asks for the password.
pub(super) fn pkexec() -> Result<String> {
    first(&PKEXEC).context("pkexec is missing, which asks for the password")
}

/// Where Flatpak and the program that asks for the password are, for what
/// only root may do.
pub(super) fn for_root() -> Result<[String; 2]> {
    let pkexec = pkexec()?;
    let flatpak = first(&PROGRAMS)
        .context("Flatpak is not where the system has its programs")?;
    Ok([pkexec, flatpak])
}

impl State {
    /// The patterns that hold `reference` in `at`.
    #[must_use]
    pub fn holds(&self, reference: &Ref, at: &Installation) -> Vec<String> {
        self.masked
            .iter()
            .filter(|(one, mask)| one == at && is_held_by(mask, reference))
            .map(|(_, mask)| mask.clone())
            .collect()
    }

    /// What of `reference` in `at` is installed.
    #[must_use]
    pub fn copy(
        &self,
        reference: &Ref,
        at: &Installation
    ) -> Option<&Installed> {
        self.installed
            .iter()
            .find(|one| one.reference == *reference && one.installation == *at)
    }

    /// Whether the runtime of `copy` is in the same place as it. Flatpak also
    /// takes that of everyone for what is the user's.
    #[must_use]
    pub fn has_its_runtime(&self, copy: &Installed) -> bool {
        copy.runtime.as_ref().is_none_or(|runtime| {
            self.copy(runtime, &copy.installation).is_some()
        })
    }
}

impl Flatpak {
    /// The builds that the remote of `copy` still has, the newest first. It
    /// needs the network, once for each of them.
    ///
    /// # Errors
    ///
    /// Returns why the remote could not be asked.
    pub fn builds(&self, copy: &Installed) -> Result<Vec<Build>> {
        ensure!(
            is_name(&copy.origin),
            "It is from no source that could have others."
        );
        let option = copy.installation.option();
        let name = copy.reference.to_string();
        let args = ["remote-info", "--log", &option, &copy.origin, &name];
        let printed = self.ask_within(&args, THERE)?;
        Ok(read_log(&printed))
    }

    /// What the build `commit` of `copy` comes to, which its remote has. It
    /// needs the network.
    ///
    /// # Errors
    ///
    /// Returns why the remote could not be asked, or that it does not say
    /// what that build may do.
    pub fn coming_at(&self, copy: &Installed, commit: &str) -> Result<Coming> {
        ensure!(
            is_name(&copy.origin) && is_commit(commit),
            "This is not a version its source could have."
        );
        let option = copy.installation.option();
        let name = copy.reference.to_string();
        let build = format!("--commit={commit}");
        let ask = |more: Option<&str>| {
            let mut args = vec!["remote-info", option.as_str(), &build];
            args.extend(more);
            args.extend([copy.origin.as_str(), &name]);
            self.ask_within(&args, THERE)
        };
        let metadata = unescaped(&ask(Some("--show-metadata"))?);
        let terms = terms_of(&copy.reference, &metadata, commit)?;
        // It can be told of without a size.
        let printed = ask(None).unwrap_or_default();
        Ok(Coming {
            terms,
            download: read_size(&printed, "Download"),
            size: read_size(&printed, "Installed"),
            renamed: false
        })
    }

    /// Has the application `reference` in `at` be the one that starts, of its
    /// branches there. For everyone that asks for the password.
    pub(super) fn start_with(
        &self,
        reference: &Ref,
        at: &Installation
    ) -> Result<()> {
        let args = ["make-current", &at.option(), &reference.to_string()];
        if *at == Installation::User {
            return self.ask(&args).map(|_| ());
        }
        ensure!(
            *at != Installation::System || self.can_change_everyones(),
            "Flatpak is not where the system has it here."
        );
        // Flatpak has nothing that asks for the password here.
        let mut command = for_root()?.to_vec();
        command.extend(args.map(ToString::to_string));
        let stopper = Stopper::default();
        run_command(&command, None, Way::Printing, &stopper, &|_| {})?;
        Ok(())
    }

    /// Whether `reference` in `at` is the branch that starts, of those of the
    /// same application there.
    pub(super) fn is_current(
        &self,
        reference: &Ref,
        at: &Installation
    ) -> bool {
        let own: PathBuf =
            [&reference.arch, &reference.branch].into_iter().collect();
        self.dir(at)
            .map(|dir| dir.join("app").join(&reference.id).join("current"))
            .and_then(|link| fs::read_link(link).ok())
            .is_some_and(|current| current == own)
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::testing::fake::Fake;

    /// Paint.
    fn paint() -> Ref {
        Ref::parse("app/org.example.Paint/x86_64/stable").expect("a ref")
    }

    #[test]
    fn the_builds_are_read() {
        let (one, two) = ("a1".repeat(32), "b2".repeat(32));
        let printed = format!(
            concat!(
                "\nPaint - Draw: with a brush\n\n",
                "        ID: org.example.Paint\n",
                "       Ref: app/org.example.Paint/x86_64/stable\n\n",
                "    Commit: 0123456789…\n",
                "    Parent: {}\n",
                "   Subject: Version 3: faster\n",
                "      Date: 2026-12-03 10:00:00 +0000\n",
                "   History: \n\n",
                "    Commit: {}\n",
                "   Subject: Version 2\n",
                "      Date: 2026-12-02 10:00:00 +0000\n\n",
                "    Commit: --commit=x\n",
                "   Subject: Odd\n\n",
                "    Commit: {}\n",
                "   Subject: Version 1\n",
                "      Date: 2026-12-01 10:00:00 +0000\n"
            ),
            one, one, two
        );
        let builds = read_log(&printed);
        let subjects: Vec<&str> =
            builds.iter().map(|b| b.subject.as_str()).collect();
        assert_eq!(subjects, ["Version 3: faster", "Version 2", "Version 1"]);
        let first = builds.first().expect("a build");
        assert!(first.is(&format!("0123456789{}", "a".repeat(54))));
        assert!(!first.is(&one) && !first.is(""));
        let last = builds.last().expect("a build");
        assert!(last.is(&two));
        assert_eq!(last.date, "2026-12-01 10:00:00 +0000");
    }

    #[test]
    fn a_size_is_read_as_old_and_new_ones_print_it() {
        let old = "   Download: 12.3\u{a0}MB\n  Installed: 1.1\u{a0}GB\n";
        let new = " Download Size: 512 bytes\nInstalled Size: 40.0 kB\n";
        assert_eq!(read_size(old, "Download"), Some(12_300_000));
        assert_eq!(read_size(old, "Installed"), Some(1_100_000_000));
        assert_eq!(read_size(new, "Download"), Some(512));
        assert_eq!(read_size(new, "Installed"), Some(40_000));
        assert_eq!(read_size("Download: much\n", "Download"), None);
        assert_eq!(read_size("", "Download"), None);
    }

    #[test]
    fn what_holds_it_is_found() {
        let state = State {
            masked: [
                (Installation::User, "org.example.*"),
                (Installation::User, "org.other.App"),
                (Installation::System, "org.example.Paint"),
                (Installation::User, "app/org.example.Paint/x86_64/stable")
            ]
            .map(|(at, mask)| (at, mask.to_string()))
            .to_vec(),
            ..State::default()
        };
        assert_eq!(
            state.holds(&paint(), &Installation::User),
            ["org.example.*".to_string(), hold_of(&paint())]
        );
        assert!(is_pattern("org.example.*") && !is_pattern("--remove"));
        for wide in ["org.example.*", "app/", "app//x86_64", "*"] {
            assert!(is_wide(wide), "{wide}");
        }
        for own in ["org.example.Paint", "org.example.Paint//beta"] {
            assert!(!is_wide(own), "{own}");
        }
        assert!(!is_wide(&hold_of(&paint())));
    }

    #[test]
    fn an_older_build_says_what_it_comes_to() {
        let fake = Fake::new();
        let commit = "a1".repeat(32);
        let asks = format!("remote-info --user --commit={commit}");
        fake.answer(&asks, "Download: 2.0 MB\nInstalled: 5.0 MB\n", 0);
        fake.answer(
            &format!("{asks} --show-metadata tests"),
            concat!(
                "[Application]\nruntime=org.gnome.Platform/x86_64/49\n",
                "[Context]\nfilesystems=home;\n"
            ),
            0
        );
        let copy = Installed {
            reference: paint(),
            installation: Installation::User,
            origin: "tests".to_string(),
            commit: "b2".repeat(32),
            size: 0,
            runtime: None,
            end_of_life: None,
            latest: None
        };
        let coming = fake
            .flatpak()
            .coming_at(&copy, &commit)
            .expect("what it comes to");
        assert_eq!(coming.terms.commit, commit);
        let runtime = coming.terms.runtime.expect("a runtime");
        assert_eq!(runtime.branch, "49");
        assert_eq!(coming.terms.permissions.in_words().len(), 1);
        assert_eq!(
            (coming.download, coming.size),
            (Some(2_000_000), Some(5_000_000))
        );
        let asked = fake.asked().len();
        for wrong in ["", "a1", "--log", &"g1".repeat(32)] {
            assert!(fake.flatpak().coming_at(&copy, wrong).is_err());
        }
        assert!(
            fake.asked()
                .iter()
                .skip(asked)
                .all(|one| !one.starts_with("remote-info"))
        );
    }

    #[test]
    fn the_branch_that_starts_is_known() {
        let fake = Fake::new();
        let app = fake.own().join("app/org.example.Paint");
        fs::create_dir_all(&app).expect("a directory");
        std::os::unix::fs::symlink("x86_64/stable", app.join("current"))
            .expect("a link");
        let beta = Ref {
            branch: "beta".to_string(),
            ..paint()
        };
        let is_current =
            |one: &Ref, at: &Installation| fake.flatpak().is_current(one, at);
        assert!(is_current(&paint(), &Installation::User));
        assert!(!is_current(&beta, &Installation::User));
        assert!(!is_current(&paint(), &Installation::System));
    }
}
