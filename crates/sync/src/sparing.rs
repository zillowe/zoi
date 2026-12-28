//! Updating a clone without the versions in between.
//!
//! A plain fetch into a clone from weeks ago brings every version of every
//! file since. Only two things are needed: the commits, which tell whether
//! the state offered comes after the one on disk ([`guard::accept_commit`]),
//! and the files of the newest one. So the commits are fetched alone
//! (`--filter=tree:0`), then what the newest one changes.
//!
//! The commits go into a repository of their own inside the clone's `.git`,
//! which borrows the clone's objects: Git marks a repository it fetched into
//! with a filter as partial, which libgit2 and older Zois do not open. A
//! server without filters sends everything there, and the files are taken
//! from it instead of being fetched again.
//!
//! libgit2 has no filters, so this needs system git. Without it, or when
//! anything else goes wrong, the caller fetches as before.

use std::fs;
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{Result, anyhow};
use git2::{Oid, Repository};
use zoi_core::progress;
use zoi_core::screen::Step;

use crate::guard::{self, Acceptance, RefusedState};

/// The branch of the repository for the commits with what the server offers.
const OFFERED: &str = "refs/heads/offered";

/// Brings the shallow clone at `db_path` to the newest commit of its remote
/// branch, which must pass `check`. Returns `false` when that was not
/// possible in this way, and the clone has to be updated in another one.
///
/// # Errors
///
/// Returns a [`RefusedState`] when the state offered may not replace the one
/// on disk.
pub(crate) fn update(
    db_path: &Path,
    check: Acceptance,
    verbose: bool,
    step: Option<&Step>
) -> Result<bool> {
    let is_shallow =
        Repository::open(db_path).is_ok_and(|repo| repo.is_shallow());
    // A clone with its full history keeps it.
    if !is_shallow || crate::full_history() {
        return Ok(false);
    }
    let before = step.map(Shown::on);
    let updated = try_update(db_path, check, verbose, step);
    // What this showed says nothing about what comes next.
    if let (Some(step), Some(before)) = (step, before) {
        before.restore(step);
    }
    match updated {
        Ok(()) => Ok(true),
        Err(e) if e.is::<RefusedState>() => Err(e),
        Err(e) => {
            if verbose {
                println!("Fetching all versions since the last sync ({e:#}).");
            }
            Ok(false)
        }
    }
}

/// Does the work of [`update`].
fn try_update(
    db_path: &Path,
    check: Acceptance,
    verbose: bool,
    step: Option<&Step>
) -> Result<()> {
    let clone = Repository::open(db_path)?;
    let current = clone.head()?.peel_to_commit()?.id();
    let remote = git(db_path, &["symbolic-ref", "refs/remotes/origin/HEAD"])?;
    let branch = remote
        .strip_prefix("refs/remotes/origin/")
        .ok_or_else(|| anyhow!("the remote has no default branch"))?;
    let url = git(db_path, &["remote", "get-url", "origin"])?;

    let commits = tempfile::Builder::new()
        .prefix("zoi-commits")
        .tempdir_in(clone.path())?;
    let at = commits.path();
    git(at, &["init", "--quiet", "--bare", "."])?;
    let objects = fs::canonicalize(clone.path().join("objects"))?;
    fs::write(
        at.join("objects/info/alternates"),
        format!("{}\n", objects.display())
    )?;
    fs::copy(clone.path().join("shallow"), at.join("shallow"))?;
    // What the server is told that is here already.
    git(
        at,
        &["update-ref", "refs/heads/current", &current.to_string()]
    )?;
    fetch(
        at,
        &[
            "--filter=tree:0",
            // The URL can come from a registry: it is never an option.
            "--",
            &url,
            &format!("+refs/heads/{branch}:{OFFERED}")
        ],
        verbose,
        step
    )?;
    // Without the mark of a partial repository, for libgit2.
    fs::write(
        at.join("config"),
        "[core]\n\trepositoryformatversion = 0\n\tbare = true\n"
    )?;

    let offered = git(at, &["rev-parse", "--verify", OFFERED])?;
    let fetched = Oid::from_str(&offered)?;
    let repo = Repository::open(at)?;
    guard::accept_commit(&repo, current, fetched, check, verbose)?;

    if clone.find_commit(fetched).is_err() {
        let files = format!("{offered}^{{tree}}");
        let has_files = git(at, &["cat-file", "-e", &files]).is_ok();
        let from = if has_files {
            at.to_str().ok_or_else(|| anyhow!("not a UTF-8 path"))?
        } else {
            "origin"
        };
        // By its ID: exactly the commit that was accepted.
        fetch(db_path, &["--depth=1", "--", from, &offered], verbose, step)?;
    }
    git(db_path, &["update-ref", &remote, &offered])?;
    git(
        db_path,
        &[
            "checkout", "--quiet", "--force", "-B", branch, &offered, "--"
        ]
    )?;
    Ok(())
}

/// Git, to run in the repository at `dir`. It asks no question and fetches
/// nothing by itself.
fn command(dir: &Path) -> Command {
    let mut command = zoi_core::git::command();
    command
        .arg("-C")
        .arg(dir)
        .env("LC_ALL", "C")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .stdin(Stdio::null());
    command
}

/// Runs git with `args` in the repository at `dir` and returns what it
/// printed.
///
/// # Errors
///
/// Returns an error if git is not there or fails.
fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let output = command(dir).args(args).output()?;
    if !output.status.success() {
        return Err(anyhow!(
            "git {}: {}",
            args.first().copied().unwrap_or_default(),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// Runs `git fetch` with `args` in the repository at `dir`, showing how far
/// it is.
///
/// # Errors
///
/// Returns an error if git is not there or fails.
fn fetch(
    dir: &Path,
    args: &[&str],
    verbose: bool,
    step: Option<&Step>
) -> Result<()> {
    let mut child = command(dir)
        .args(["-c", "gc.auto=0", "fetch", "--no-tags", "--progress"])
        .args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;
    let said = child
        .stderr
        .take()
        .map_or_else(|| Ok(String::new()), |out| follow(out, verbose, step));
    let said = match said {
        Ok(said) => said,
        Err(e) => {
            // Nobody listens to it any more.
            let _ = child.kill();
            let _ = child.wait();
            return Err(e);
        }
    };
    if !child.wait()?.success() {
        return Err(anyhow!("git fetch: {said}"));
    }
    Ok(())
}

/// Reads what `git fetch` tells on `out` until it ends, showing how far it
/// is. Returns the last error it told of.
///
/// # Errors
///
/// Returns an error if it cannot be read.
fn follow(
    mut out: impl Read,
    verbose: bool,
    step: Option<&Step>
) -> Result<String> {
    let mut said = String::new();
    let mut line = Vec::new();
    let mut buffer = [0_u8; 4096];
    loop {
        let count = out.read(&mut buffer)?;
        for byte in buffer.iter().take(count) {
            // Git writes over the line that tells how far it is.
            if !matches!(byte, b'\r' | b'\n') {
                line.push(*byte);
                continue;
            }
            let text = String::from_utf8_lossy(&line).trim().to_string();
            line.clear();
            if let Some(received) = Received::parse(&text) {
                received.show(step);
            } else if text.starts_with("fatal:") || text.starts_with("error:") {
                said.clone_from(&text);
            }
            if verbose && *byte == b'\n' && !text.is_empty() {
                println!("{text}");
            }
        }
        if count == 0 {
            break;
        }
    }
    Ok(said)
}

/// What a step shows.
struct Shown {
    /// Its message.
    message: String,
    /// Its length, if it has one.
    length: Option<u64>,
    /// How far it is.
    position: u64
}

impl Shown {
    /// What `step` shows now.
    fn on(step: &Step) -> Self {
        Self {
            message: step.message(),
            length: step.length(),
            position: step.position()
        }
    }

    /// Has `step` show it again.
    fn restore(self, step: &Step) {
        match self.length {
            Some(length) => step.set_length(length),
            None => step.unset_length()
        }
        step.set_position(self.position);
        step.set_message(self.message);
    }
}

/// How much of a fetch is here.
#[derive(Debug, PartialEq, Eq)]
struct Received {
    /// The objects that are here.
    objects: u64,
    /// All objects.
    total: u64,
    /// The bytes that are here, once git tells.
    bytes: Option<u64>
}

impl Received {
    /// Reads git's `Receiving objects:  45% (90/200), 3.10 MiB | 1.00 MiB/s`.
    fn parse(line: &str) -> Option<Self> {
        let rest = line.strip_prefix("Receiving objects:")?;
        let (_, rest) = rest.split_once('(')?;
        let (counts, rest) = rest.split_once(')')?;
        let (objects, total) = counts.split_once('/')?;
        let size = rest.trim_start_matches([',', ' ']);
        let size = size.split(['|', ',']).next().unwrap_or_default();
        Some(Self {
            objects: objects.parse().ok()?,
            total: total.parse().ok()?,
            bytes: parse_size(size)
        })
    }

    /// About how many bytes are still to come, by the size of the objects
    /// that are here: git does not tell. `None` while too few are.
    fn left(&self) -> Option<u64> {
        if self.objects.saturating_mul(20) < self.total {
            return None;
        }
        self.bytes?
            .checked_mul(self.total.checked_sub(self.objects)?)?
            .checked_div(self.objects)
    }

    /// Shows it on `step`.
    fn show(&self, step: Option<&Step>) {
        if let Some(bytes) = self.bytes {
            progress::bytes(bytes, None, true);
        }
        let Some(step) = step else {
            return;
        };
        step.set_length(self.total);
        step.set_position(self.objects);
        if let Some(left) = self.left() {
            step.set_message(format!(
                "fetching, about {} left",
                zoi_core::utils::format_bytes(left)
            ));
        }
    }
}

/// Reads a size as git writes it (`512 bytes`, `3.10 MiB`).
fn parse_size(text: &str) -> Option<u64> {
    let (number, unit) = text.trim().split_once(' ')?;
    let factor: u64 = match unit.trim() {
        "bytes" => 1,
        "KiB" => 1 << 10,
        "MiB" => 1 << 20,
        "GiB" => 1 << 30,
        _ => return None
    };
    // Git writes two decimals.
    let (whole, part) = number.split_once('.').unwrap_or((number, "0"));
    let hundredths: u64 = format!("{part:0<2}").get(..2)?.parse().ok()?;
    let whole: u64 = whole.parse().ok()?;
    whole
        .checked_mul(factor)?
        .checked_add(hundredths.checked_mul(factor)? / 100)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    /// Accepts any newer state, signed or not.
    const NEWER: Acceptance<'static> = Acceptance {
        authorities: &[],
        allow_older: false
    };

    /// A registry server with one recipe and a clone of its first commit.
    struct Served {
        /// Where both are.
        dir: tempfile::TempDir
    }

    impl Served {
        /// Makes both. The server knows filters if `filters` says so.
        fn new(filters: bool) -> Self {
            let both = Self {
                dir: tempfile::tempdir().expect("tempdir")
            };
            let server = both.server();
            fs::create_dir(&server).expect("a directory");
            for args in [
                &["init", "--quiet", "-b", "main"][..],
                &["config", "user.name", "t"],
                &["config", "user.email", "t@example.invalid"],
                &["config", "commit.gpgsign", "false"],
                &["config", "uploadpack.allowFilter", &filters.to_string()]
            ] {
                git(&server, args).expect("git");
            }
            both.commit("1", "2026-01-01T00:00:00Z");
            let url = format!("file://{}", server.display());
            git(
                both.dir.path(),
                &["clone", "--quiet", "--depth=1", &url, "clone"]
            )
            .expect("a clone");
            both
        }

        /// The server's repository.
        fn server(&self) -> PathBuf {
            self.dir.path().join("server")
        }

        /// The clone.
        fn clone_dir(&self) -> PathBuf {
            self.dir.path().join("clone")
        }

        /// Commits the recipe with `content` at `date`, and returns the ID.
        fn commit(&self, content: &str, date: &str) -> String {
            let server = self.server();
            fs::write(server.join("a.pkg.lua"), content).expect("a recipe");
            git(&server, &["add", "."]).expect("added");
            let status = command(&server)
                .args(["commit", "--quiet", "-m", content])
                .env("GIT_AUTHOR_DATE", date)
                .env("GIT_COMMITTER_DATE", date)
                .status()
                .expect("git");
            assert!(status.success());
            git(&server, &["rev-parse", "HEAD"]).expect("an ID")
        }

        /// Updates the clone.
        fn update(&self) -> Result<bool> {
            update(&self.clone_dir(), NEWER, false, None)
        }

        /// What the clone's recipe says.
        fn recipe(&self) -> String {
            fs::read_to_string(self.clone_dir().join("a.pkg.lua"))
                .expect("a recipe")
        }
    }

    #[test]
    fn only_the_newest_files_are_fetched() {
        let served = Served::new(true);
        let between = served.commit("2", "2026-01-02T00:00:00Z");
        // Its clock was behind, but it does come after the others.
        let newest = served.commit("3", "2025-01-01T00:00:00Z");

        assert!(served.update().expect("a newer state"));

        assert_eq!(served.recipe(), "3");
        let clone = Repository::open(served.clone_dir()).expect("no mark");
        let head = clone.head().expect("a branch");
        assert_eq!(head.target().map(|id| id.to_string()), Some(newest));
        assert_eq!(head.name().ok(), Some("refs/heads/main"));
        let between = Oid::from_str(&between).expect("an ID");
        assert!(clone.find_commit(between).is_err(), "it was left out");

        // And the next one, from there.
        served.commit("4", "2026-01-04T00:00:00Z");
        assert!(served.update().expect("a newer state"));
        assert_eq!(served.recipe(), "4");
        assert!(served.update().expect("the same state"));
    }

    #[test]
    fn a_server_without_filters_is_enough() {
        let served = Served::new(false);
        served.commit("2", "2026-01-02T00:00:00Z");
        served.commit("3", "2026-01-03T00:00:00Z");
        assert!(served.update().expect("a newer state"));
        assert_eq!(served.recipe(), "3");
        served.commit("4", "2026-01-04T00:00:00Z");
        assert!(served.update().expect("a newer state"));
        assert_eq!(served.recipe(), "4");
    }

    #[test]
    fn an_older_state_is_refused() {
        for filters in [true, false] {
            let served = Served::new(filters);
            let old =
                git(&served.server(), &["rev-parse", "HEAD"]).expect("an ID");
            served.commit("2", "2026-01-02T00:00:00Z");
            assert!(served.update().expect("a newer state"));

            // A mirror that is behind, or somebody replaying an old state.
            let back = |to: &str| {
                git(&served.server(), &["reset", "--quiet", "--hard", to])
                    .expect("reset");
            };
            back(&old);
            let error = served.update().expect_err("an older state");
            assert!(error.is::<RefusedState>(), "{error:#}");
            assert_eq!(served.recipe(), "2");

            // Another history, made before.
            served.commit("other", "2026-01-01T12:00:00Z");
            let error = served.update().expect_err("an older state");
            assert!(error.is::<RefusedState>(), "{error:#}");
            assert_eq!(served.recipe(), "2");

            // A rewritten one that is newer is followed.
            served.commit("rewritten", "2026-01-03T00:00:00Z");
            assert!(served.update().expect("a newer state"));
            assert_eq!(served.recipe(), "rewritten");
        }
    }

    #[test]
    fn an_unsigned_state_is_refused() {
        let served = Served::new(true);
        served.commit("2", "2026-01-02T00:00:00Z");
        let authorities = ["0".repeat(40)];
        let check = Acceptance {
            authorities: &authorities,
            allow_older: false
        };
        let error = update(&served.clone_dir(), check, false, None)
            .expect_err("no signature");
        assert!(error.is::<RefusedState>(), "{error:#}");
        assert_eq!(served.recipe(), "1");
    }

    #[test]
    fn a_url_is_no_option_of_git() {
        let served = Served::new(true);
        served.commit("2", "2026-01-02T00:00:00Z");
        let clone = Repository::open(served.clone_dir()).expect("a clone");
        clone
            .remote_set_url("origin", "--upload-pack=false")
            .expect("a URL");
        let error = try_update(&served.clone_dir(), NEWER, false, None)
            .expect_err("no such repository");
        // Git looked for a repository of that name.
        assert!(error.to_string().contains("--upload-pack=false"), "{error}");
        assert_eq!(served.recipe(), "1");
    }

    #[test]
    fn a_full_clone_is_left_to_a_plain_fetch() {
        let served = Served::new(true);
        let clone = served.clone_dir();
        git(&clone, &["fetch", "--quiet", "--unshallow"]).ok();
        fs::remove_file(clone.join(".git/shallow")).ok();
        served.commit("2", "2026-01-02T00:00:00Z");
        assert!(!served.update().expect("not here"));
        assert_eq!(served.recipe(), "1");
    }

    #[test]
    fn what_was_shown_is_put_back() {
        let served = Served::new(true);
        served.commit("2", "2026-01-02T00:00:00Z");
        let step = Step::hidden();
        step.set_length(7);
        step.set_position(3);
        step.set_message("before");
        let line = "Receiving objects:  50% (100/200), 3.50 MiB | 1.00 MiB/s";
        let before = Shown::on(&step);
        Received::parse(line).expect("progress").show(Some(&step));
        assert_eq!(step.length(), Some(200));
        assert!(step.message().contains("left"), "{}", step.message());
        before.restore(&step);
        update(&served.clone_dir(), NEWER, false, Some(&step))
            .expect("a newer state");
        assert_eq!((step.length(), step.position()), (Some(7), 3));
        assert_eq!(step.message(), "before");
    }

    #[test]
    fn what_is_left_is_estimated() {
        let line = "Receiving objects:  50% (100/200), 3.50 MiB | 1.00 MiB/s";
        let received = Received::parse(line).expect("progress");
        assert_eq!(received.bytes, Some(3_670_016));
        assert_eq!(received.left(), Some(3_670_016));
        let early = Received::parse("Receiving objects:   1% (2/200)");
        assert_eq!(early.and_then(|r| r.left()), None);
        let done =
            "Receiving objects: 100% (200/200), 512 bytes | 9 KiB/s, done.";
        let done = Received::parse(done).expect("progress");
        assert_eq!((done.bytes, done.left()), (Some(512), Some(0)));
        assert_eq!(Received::parse("remote: Total 82 (delta 0)"), None);
    }
}
