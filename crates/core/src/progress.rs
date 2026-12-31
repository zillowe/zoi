//! What Zoi is doing, for programs: `--progress-fd`.
//!
//! One JSON object per line ([`Line`]) goes to a file descriptor the caller
//! opened: the phase and whether it can still be cancelled, the packages,
//! the bytes downloaded, and at the end the outcome with an error [`Code`].
//! Software centers and `zoid` read it instead of guessing from messages
//! written for people.
//!
//! Without the option every function here does nothing. A reader that leaves
//! changes nothing either: Zoi goes on, and only stops writing.
//!
//! Whoever changes the format keeps it readable for older readers, which
//! ignore events, fields and values they do not know. [`FORMAT`] goes up only
//! when that is not enough.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{ErrorKind, Write};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::process;

/// The version of the format, in [`Event::Start`].
pub const FORMAT: u32 = 1;

/// The least time between two [`Event::Bytes`].
const BYTES_INTERVAL: Duration = Duration::from_millis(100);

/// The share of the percentage that downloading takes, when anything is
/// downloaded.
const DOWNLOAD_SHARE: u64 = 60;

/// Where the percentage is once every package is in place; the rest is for
/// the hooks and boot files after it.
const CHANGED_SHARE: u64 = 95;

/// What Zoi is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Phase {
    /// Getting the registries' lists of packages.
    Sync,
    /// Working out what to do, and checking it.
    Resolve,
    /// Downloading or building packages.
    Download,
    /// Checking everything downloaded together.
    Verify,
    /// Installing or removing packages.
    Change,
    /// Putting back what was changed.
    Undo,
    /// Hooks, boot files and cleaning up after the change.
    Finish,
    /// One this version does not know.
    #[serde(other)]
    Other
}

/// What one `SIGINT` or `SIGTERM` does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Cancel {
    /// It ends Zoi at once; no package was changed.
    Now,
    /// It stops the change, which is then undone.
    Undo,
    /// Nothing: Zoi finishes.
    No,
    /// Something this version does not know.
    #[serde(other)]
    Other
}

impl From<Phase> for Cancel {
    fn from(phase: Phase) -> Self {
        match phase {
            Phase::Sync | Phase::Resolve | Phase::Download | Phase::Verify => {
                Self::Now
            }
            Phase::Change => Self::Undo,
            Phase::Undo | Phase::Finish | Phase::Other => Self::No
        }
    }
}

/// What happens to a package or registry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum State {
    /// It is fetched, or built.
    Download,
    /// It is here and verified.
    Ready,
    /// It is installed.
    Install,
    /// It is removed.
    Remove,
    /// It is in place, or gone.
    Done,
    /// It failed.
    Failed,
    /// Something this version does not know.
    #[serde(other)]
    Other
}

/// Whether packages changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Changed {
    /// None did.
    No,
    /// They did, and were put back.
    Undone,
    /// They did.
    Yes,
    /// Something this version does not know.
    #[serde(other)]
    Other
}

/// Why a command failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Code {
    /// It was asked to stop.
    Cancelled,
    /// It needs a connection, and Zoi is offline.
    Offline,
    /// A download failed.
    Download,
    /// The registry has the recipe, but not yet its archive.
    NotPublished,
    /// A checksum or signature is missing or wrong.
    Verification,
    /// There is no such package or version.
    NotFound,
    /// The package is not installed.
    NotInstalled,
    /// The dependencies cannot be satisfied.
    Dependencies,
    /// Packages conflict with each other.
    Conflict,
    /// Files of another package, or of none, are in the way.
    FileConflict,
    /// The disk is full, or would be.
    NoSpace,
    /// The user may not do it.
    Permission,
    /// Another Zoi is at work.
    Busy,
    /// Packages have known security problems nobody accepted.
    Vulnerable,
    /// The system cannot do without the package.
    Protected,
    /// Anything else.
    #[serde(other)]
    Failed
}

/// A file in the way of a package.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockedFile {
    /// Its path.
    pub path: String,
    /// The packages it belongs to, or the two that both install it. None when
    /// it belongs to no package.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub owners: Vec<String>
}

/// A known security problem of a package.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KnownProblem {
    /// The advisory's ID.
    pub id: String,
    /// The package, as a source without a version.
    pub package: String,
    /// The full version that has it.
    pub version: String,
    /// `low`, `medium`, `high` or `critical`.
    pub severity: String,
    /// What it is.
    pub summary: String,
    /// The first version without it, when there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fixed_in: Option<String>
}

/// What there is to know about an error besides its message.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Details {
    /// The files in the way, for [`Code::FileConflict`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<BlockedFile>,
    /// The security problems nobody accepted, for [`Code::Vulnerable`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub advisories: Vec<KnownProblem>
}

impl Details {
    /// Those of `error` or of what caused it.
    #[must_use]
    pub fn of(error: &anyhow::Error) -> Self {
        error
            .chain()
            .find_map(|cause| cause.downcast_ref::<Coded>())
            .map(|coded| coded.details.clone())
            .unwrap_or_default()
    }
}

/// An error with its [`Code`]. It reads like the error alone.
#[derive(Debug)]
struct Coded {
    /// The code.
    code: Code,
    /// What else there is to know.
    details: Details,
    /// The error.
    error: anyhow::Error
}

impl std::fmt::Display for Coded {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(&self.error, f)
    }
}

impl std::error::Error for Coded {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.error.source()
    }
}

impl Code {
    /// `error` with this code, unless its cause has one that says more. The
    /// message stays the same.
    #[must_use]
    pub fn mark(self, error: anyhow::Error) -> anyhow::Error {
        self.mark_with(error, Details::default())
    }

    /// [`Self::mark`], with what else there is to know.
    #[must_use]
    pub fn mark_with(
        self,
        error: anyhow::Error,
        details: Details
    ) -> anyhow::Error {
        if Self::of(&error).is_some() {
            return error;
        }
        anyhow::Error::new(Coded {
            code: self,
            details,
            error
        })
    }

    /// The code of `error` or of what caused it.
    #[must_use]
    pub fn of(error: &anyhow::Error) -> Option<Self> {
        let known = error.chain().find_map(|cause| {
            if let Some(coded) = cause.downcast_ref::<Coded>() {
                return Some(coded.code);
            }
            match cause.downcast_ref::<std::io::Error>()?.kind() {
                ErrorKind::StorageFull | ErrorKind::QuotaExceeded => {
                    Some(Self::NoSpace)
                }
                ErrorKind::PermissionDenied | ErrorKind::ReadOnlyFilesystem => {
                    Some(Self::Permission)
                }
                _ => None
            }
        });
        known.or_else(|| {
            crate::space::says_full(&error.root_cause().to_string())
                .then_some(Self::NoSpace)
        })
    }

    /// `new`, which tells of `error` in its message only, with the code and
    /// the details of `error`.
    #[must_use]
    pub fn keep(error: &anyhow::Error, new: anyhow::Error) -> anyhow::Error {
        match Self::of(error) {
            Some(code) => code.mark_with(new, Details::of(error)),
            None => new
        }
    }
}

/// What a line tells.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "kebab-case")]
pub enum Event {
    /// The first line of a process.
    Start {
        /// The version of the format, [`FORMAT`].
        format: u32,
        /// The version of Zoi.
        zoi: String
    },
    /// Zoi begins another phase.
    Phase {
        /// The phase.
        phase: Phase,
        /// What a signal does from now on.
        cancel: Cancel
    },
    /// What is about to happen is known.
    Plan {
        /// How many packages change.
        packages: u64,
        /// The size of their archives.
        bytes: u64
    },
    /// Something happens to a package.
    Package {
        /// The package, as a source without a version.
        package: String,
        /// Its full version.
        version: String,
        /// What happens.
        state: State,
        /// Why it failed.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        code: Option<Code>,
        /// The same, for people.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>
    },
    /// Something happens to a registry.
    Registry {
        /// Its handle.
        registry: String,
        /// What happens.
        state: State,
        /// Why it failed.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        code: Option<Code>,
        /// The same, for people.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>
    },
    /// How far a download is.
    Bytes {
        /// The bytes that are here.
        done: u64,
        /// The bytes there are, when that is known.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        total: Option<u64>,
        /// The package it is for.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        package: Option<String>,
        /// The registry it is for.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        registry: Option<String>
    },
    /// A package has something to tell the user, who has to see it.
    Message {
        /// The package, as a source without a version.
        package: String,
        /// What it says, of one or more lines.
        text: String
    },
    /// The last line.
    End {
        /// Whether the command succeeded.
        ok: bool,
        /// Whether packages changed.
        changed: Changed,
        /// Why it failed.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        code: Option<Code>,
        /// The same, for people.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
        /// The files in the way, when that is why.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        files: Vec<BlockedFile>,
        /// The known security problems, when those are why.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        advisories: Vec<KnownProblem>
    },
    /// One this version does not know.
    #[serde(other)]
    Unknown
}

/// One line of the output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Line {
    /// What it tells.
    #[serde(flatten)]
    pub event: Event,
    /// How far the whole command is, when that is known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub percent: Option<u8>
}

impl Line {
    /// Reads a line; `None` when it is not one of this output.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        serde_json::from_str(text.trim()).ok()
    }
}

/// What a thread is working on: whose bytes it downloads.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Subject {
    /// A package.
    Package(String),
    /// A registry.
    Registry(String)
}

thread_local! {
    /// What this thread is working on.
    static SUBJECT: RefCell<Option<Subject>> = const { RefCell::new(None) };
}

/// Where the lines go, while they go anywhere.
static CURRENT: Mutex<Option<Reporter>> = Mutex::new(None);

/// Writes the lines and keeps what they need.
struct Reporter {
    /// Where they go; `None` once nobody reads them.
    file: Option<File>,
    /// The current phase.
    phase: Option<Phase>,
    /// Whether packages changed.
    changed: Changed,
    /// Whether an earlier change of this command is there to stay.
    kept: bool,
    /// The size of each package's archive, for all that change.
    sizes: HashMap<String, u64>,
    /// How much of each is here.
    fetched: HashMap<String, u64>,
    /// The packages that are in place, or gone.
    done: HashSet<String>,
    /// The last percentage told.
    percent: Option<u8>,
    /// When bytes were last told.
    told_bytes: Option<Instant>,
    /// Why the first package that failed did.
    failure: Option<(Code, Details)>
}

impl Reporter {
    /// One that writes to `file`.
    fn new(file: File) -> Self {
        Self {
            file: Some(file),
            phase: None,
            changed: Changed::No,
            kept: false,
            sizes: HashMap::new(),
            fetched: HashMap::new(),
            done: HashSet::new(),
            percent: None,
            told_bytes: None,
            failure: None
        }
    }

    /// Writes `event`. When that fails nobody reads it any more, and nothing
    /// is written from then on.
    fn write(&mut self, event: Event) {
        self.percent = self.percentage().or(self.percent);
        let line = Line {
            event,
            percent: self.percent
        };
        let Some(file) = &mut self.file else {
            return;
        };
        let Ok(mut text) = serde_json::to_vec(&line) else {
            return;
        };
        text.push(b'\n');
        if write_all(file, &text, READER_PATIENCE).is_err() {
            self.file = None;
        }
    }

    /// How far the command is, never less than told before.
    fn percentage(&self) -> Option<u8> {
        let packages = self.sizes.len() as u64;
        if packages == 0 {
            return None;
        }
        let total: u64 = self.sizes.values().sum();
        let (share, fetched) = if total == 0 {
            (0, 0)
        } else {
            let here: u64 = self
                .sizes
                .iter()
                .map(|(package, size)| {
                    self.fetched.get(package).map_or(0, |f| *f.min(size))
                })
                .sum();
            // A division first would lose small downloads, and the sizes are
            // the registry's: they can be anything.
            let part = u128::from(here) * u128::from(DOWNLOAD_SHARE)
                / u128::from(total);
            (DOWNLOAD_SHARE, u64::try_from(part).unwrap_or_default())
        };
        // Building a package can install others, which are not planned.
        let done = self
            .done
            .iter()
            .filter(|package| self.sizes.contains_key(*package))
            .count() as u64;
        let mut percent = fetched + (CHANGED_SHARE - share) * done / packages;
        if self.phase == Some(Phase::Finish) {
            percent = percent.max(CHANGED_SHARE);
        }
        let percent = u8::try_from(percent).unwrap_or(100);
        Some(percent.max(self.percent.unwrap_or_default()))
    }

    /// Begins `phase`, in which a signal does `cancel`.
    fn phase(&mut self, phase: Phase, cancel: Cancel) {
        // Something still downloads or is checked while packages install
        // already.
        let within = self.phase == Some(Phase::Change)
            && matches!(phase, Phase::Download | Phase::Verify);
        if within || self.phase == Some(phase) {
            return;
        }
        match phase {
            // Another transaction of the command.
            Phase::Resolve => self.plan(HashMap::new()),
            Phase::Change => self.changed = Changed::Yes,
            _ => {}
        }
        // An earlier transaction of the command changed packages, and what
        // follows them is not done yet: a signal does not end Zoi then.
        let cancel = if cancel == Cancel::Now && process::install_started() {
            Cancel::Undo
        } else {
            cancel
        };
        self.phase = Some(phase);
        self.write(Event::Phase { phase, cancel });
    }

    /// Sets the packages that change, with the sizes of their archives.
    fn plan(&mut self, sizes: HashMap<String, u64>) {
        self.sizes = sizes;
        self.fetched.clear();
        self.done.clear();
        self.percent = None;
    }

    /// Tells that `package` is in `state` now.
    fn package(
        &mut self,
        package: &str,
        version: &str,
        state: State,
        error: Option<&anyhow::Error>
    ) {
        match state {
            State::Ready => {
                // From the cache, or patched, less was downloaded.
                if let Some(size) = self.sizes.get(package) {
                    self.fetched.insert(package.to_string(), *size);
                }
            }
            State::Done => {
                self.done.insert(package.to_string());
            }
            _ => {}
        }
        if let Some(error) = error {
            self.failed(error);
        }
        self.write(Event::Package {
            package: package.to_string(),
            version: version.to_string(),
            state,
            code: error.map(|e| Code::of(e).unwrap_or(Code::Failed)),
            message: error.map(|e| format!("{e:#}"))
        });
    }

    /// Notes why something failed, for the end of the command: its own error
    /// may only name what failed.
    fn failed(&mut self, error: &anyhow::Error) {
        if self.failure.is_none() {
            self.failure =
                Code::of(error).map(|code| (code, Details::of(error)));
        }
    }

    /// Tells that `done` of `total` bytes for `subject` are here.
    fn bytes(&mut self, done: u64, total: Option<u64>, subject: Subject) {
        let (package, registry) = match subject {
            Subject::Package(package) => {
                self.fetched.insert(package.clone(), done);
                (Some(package), None)
            }
            Subject::Registry(registry) => (None, Some(registry))
        };
        let now = Instant::now();
        if total != Some(done)
            && self
                .told_bytes
                .is_some_and(|told| now.duration_since(told) < BYTES_INTERVAL)
        {
            return;
        }
        self.told_bytes = Some(now);
        self.write(Event::Bytes {
            done,
            total,
            package,
            registry
        });
    }

    /// Tells the outcome of the command.
    fn end(&mut self, error: Option<&anyhow::Error>) {
        if error.is_none() {
            // Something was planned, and nothing had to be done about it.
            self.percent = Some(100);
        }
        let (code, details) = match error {
            None => (None, Details::default()),
            Some(error) => {
                let (code, details) = Code::of(error)
                    .map(|code| (code, Details::of(error)))
                    .or_else(|| self.failure.clone())
                    .unwrap_or((Code::Failed, Details::default()));
                (Some(code), details)
            }
        };
        self.write(Event::End {
            ok: error.is_none(),
            changed: self.changed,
            code,
            message: error.map(|e| format!("{e:#}")),
            files: details.files,
            advisories: details.advisories
        });
    }
}

/// How long a reader may take nothing before Zoi goes on without telling it
/// anything more.
const READER_PATIENCE: Duration = Duration::from_secs(30);

/// Writes `text` to `file`, also when its other end made it one that does not
/// wait.
///
/// # Errors
///
/// Returns an error when nobody reads it, or its reader takes nothing for
/// `patience`: a reader that hangs must not stop a change halfway.
fn write_all(
    file: &mut File,
    mut text: &[u8],
    patience: Duration
) -> std::io::Result<()> {
    /// A pipe that is ready takes this much without waiting (`PIPE_BUF`, at
    /// its smallest).
    const PIECE: usize = 512;

    let mut last = Instant::now();
    while !text.is_empty() {
        if last.elapsed() > patience {
            return Err(ErrorKind::TimedOut.into());
        }
        if !takes_more(file)? {
            continue;
        }
        match file.write(text.get(..PIECE).unwrap_or(text)) {
            Ok(0) => return Err(ErrorKind::WriteZero.into()),
            Ok(count) => {
                text = text.get(count..).unwrap_or_default();
                last = Instant::now();
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) if e.kind() == ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => return Err(e)
        }
    }
    Ok(())
}

/// Waits a moment for `file` to take more, and returns whether it does. When
/// its reader has left, it does: writing then gives the error.
#[cfg(unix)]
fn takes_more(file: &File) -> std::io::Result<bool> {
    use std::os::fd::AsFd as _;

    use nix::errno::Errno;
    use nix::poll::{PollFd, PollFlags, poll};

    let mut files = [PollFd::new(file.as_fd(), PollFlags::POLLOUT)];
    match poll(&mut files, 100_u16) {
        Ok(count) => Ok(count > 0),
        Err(Errno::EINTR) => Ok(false),
        Err(e) => Err(e.into())
    }
}

/// Files are always ready here.
#[cfg(not(unix))]
#[allow(clippy::unnecessary_wraps)]
fn takes_more(_file: &File) -> std::io::Result<bool> {
    Ok(true)
}

/// Does `tell` with the reporter, when there is one.
fn with(tell: impl FnOnce(&mut Reporter)) {
    let mut current = CURRENT.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(reporter) = current.as_mut() {
        tell(reporter);
    }
}

/// Writes the progress to `file` from now on, until [`end`].
pub fn start_to(file: File) {
    let mut reporter = Reporter::new(file);
    reporter.write(Event::Start {
        format: FORMAT,
        zoi: env!("CARGO_PKG_VERSION").to_string()
    });
    *CURRENT.lock().unwrap_or_else(PoisonError::into_inner) = Some(reporter);
}

#[cfg(unix)]
pub use unix::{keep_for_next, start};

/// The file descriptor of `--progress-fd`.
#[cfg(unix)]
mod unix {
    use std::fs::File;
    use std::io::Write as _;
    use std::os::fd::{AsFd as _, BorrowedFd};
    use std::sync::OnceLock;

    use anyhow::{Context as _, Result, anyhow};
    use nix::fcntl::{FcntlArg, FdFlag, OFlag, fcntl};

    /// The number given, and a handle to what was open there.
    static GIVEN: OnceLock<(i32, File)> = OnceLock::new();

    /// Writes the progress to the open file descriptor `fd`. Standard output
    /// is then for the progress alone: what Zoi prints goes to standard
    /// error.
    ///
    /// # Errors
    ///
    /// Returns an error if nothing can be written to `fd`.
    pub fn start(fd: i32) -> Result<()> {
        if fd < 1 || fd == 2 {
            return Err(anyhow!(
                "--progress-fd {fd}: use 1, or a file descriptor above 2"
            ));
        }
        // SAFETY: It is only used here. When it is not open, or was closed
        // and is something else by now, the calls below fail or say so.
        let given = unsafe { BorrowedFd::borrow_raw(fd) };
        let flags = fcntl(given, FcntlArg::F_GETFL).map_err(|_| {
            anyhow!("--progress-fd {fd}: no such file descriptor is open")
        })?;
        let access = OFlag::from_bits_truncate(flags) & OFlag::O_ACCMODE;
        if access == OFlag::O_RDONLY {
            return Err(anyhow!(
                "--progress-fd {fd}: the file descriptor is open for reading \
                 only"
            ));
        }
        // Programs Zoi starts do not get the copy.
        let own = given
            .try_clone_to_owned()
            .with_context(|| format!("--progress-fd {fd}"))?;
        let own = File::from(own);
        let output = own.try_clone()?;
        if fd == 1 {
            let _ = std::io::stdout().flush();
            nix::unistd::dup2_stdout(std::io::stderr().as_fd())
                .context("--progress-fd 1")?;
        } else {
            fcntl(given, FcntlArg::F_SETFD(FdFlag::FD_CLOEXEC))
                .with_context(|| format!("--progress-fd {fd}"))?;
        }
        let _ = GIVEN.set((fd, own));
        super::start_to(output);
        Ok(())
    }

    /// Opens the file descriptor given again for the Zoi this process is
    /// about to become, which gets the same arguments.
    pub fn keep_for_next() {
        let Some((fd, own)) = GIVEN.get() else {
            return;
        };
        if *fd == 1 {
            let _ = std::io::stdout().flush();
            let _ = nix::unistd::dup2_stdout(own.as_fd());
        } else {
            // SAFETY: It was open when it was given, and nothing closed it.
            let given = unsafe { BorrowedFd::borrow_raw(*fd) };
            let _ = fcntl(given, FcntlArg::F_SETFD(FdFlag::empty()));
        }
    }
}

/// Begins `phase`. Nothing happens when it is the current one, or a part of
/// it.
pub fn phase(phase: Phase) {
    with(|reporter| reporter.phase(phase, phase.into()));
}

/// Begins changing packages in a way that is finished once it began.
pub fn change_for_good() {
    with(|reporter| reporter.phase(Phase::Change, Cancel::No));
}

/// Tells which packages change, with the sizes of the archives they are
/// installed from.
pub fn plan(packages: impl IntoIterator<Item = (String, u64)>) {
    with(|reporter| {
        let mut sizes = HashMap::new();
        for (package, size) in packages {
            sizes.insert(package, size);
        }
        reporter.plan(sizes);
        let event = Event::Plan {
            packages: reporter.sizes.len() as u64,
            bytes: reporter.sizes.values().sum()
        };
        reporter.write(event);
    });
}

/// Tells that `package` (a source without a version, see
/// [`package_name`]) at `version` is in `state` now.
pub fn package(package: &str, version: &str, state: State) {
    with(|reporter| reporter.package(package, version, state, None));
}

/// Tells that `package` at `version` failed because of `error`.
pub fn package_failed(package: &str, version: &str, error: &anyhow::Error) {
    with(|reporter| {
        reporter.package(package, version, State::Failed, Some(error));
    });
}

/// How packages are named: a source without a version.
#[must_use]
pub fn package_name(
    registry: &str,
    repo: &str,
    name: &str,
    sub_package: Option<&str>
) -> String {
    let sub = sub_package.map_or_else(String::new, |sub| format!(":{sub}"));
    format!("#{registry}@{repo}/{name}{sub}")
}

/// Tells that the registry `handle` is in `state` now, `Failed` because of
/// `error`.
pub fn registry(handle: &str, state: State, error: Option<&anyhow::Error>) {
    with(|reporter| {
        if let Some(error) = error {
            reporter.failed(error);
        }
        reporter.write(Event::Registry {
            registry: handle.to_string(),
            state,
            code: error.map(|e| Code::of(e).unwrap_or(Code::Failed)),
            message: error.map(|e| format!("{e:#}"))
        });
    });
}

/// Notes why something failed whose error the command does not end with.
pub fn note_failure(error: &anyhow::Error) {
    with(|reporter| reporter.failed(error));
}

/// Tells that what was changed so far is there to stay.
pub fn keep_changes() {
    with(|reporter| reporter.kept |= reporter.changed == Changed::Yes);
}

/// Tells that an undo is complete: of what this command changed, or of an
/// earlier command's transaction.
pub fn undone() {
    with(|reporter| {
        reporter.changed = if reporter.changed == Changed::Yes && !reporter.kept
        {
            Changed::Undone
        } else {
            Changed::Yes
        };
    });
}

/// Tells that `done` of `total` bytes are here, for what the thread is
/// working on, if anything. Of a package only its archive counts, which is
/// `planned`, not the small files next to it.
pub fn bytes(done: u64, total: Option<u64>, planned: bool) {
    with(|reporter| {
        let subject = SUBJECT.with_borrow(Clone::clone);
        if let Some(subject) = subject
            && (planned || matches!(subject, Subject::Registry(_)))
        {
            reporter.bytes(done, total.filter(|t| *t > 0), subject);
        }
    });
}

/// Tells the user's program what `package` has to say.
pub fn message(package: &str, text: &str) {
    with(|reporter| {
        reporter.write(Event::Message {
            package: package.to_string(),
            text: text.to_string()
        });
    });
}

/// Tells the outcome of the command, and nothing after it.
pub fn end(error: Option<&anyhow::Error>) {
    with(|reporter| reporter.end(error));
    *CURRENT.lock().unwrap_or_else(PoisonError::into_inner) = None;
}

/// While it lives, what the thread downloads is for one package or registry.
#[must_use = "dropping it ends it"]
pub struct Working {
    /// What the thread worked on before: building a package can install
    /// others.
    before: Option<Subject>
}

impl Working {
    /// Works on `subject`.
    fn on(subject: Subject) -> Self {
        Self {
            before: SUBJECT.replace(Some(subject))
        }
    }

    /// What the thread downloads is for `package` (see [`package_name`]).
    pub fn on_package(package: &str) -> Self {
        Self::on(Subject::Package(package.to_string()))
    }

    /// What the thread downloads is for the registry `handle`.
    pub fn on_registry(handle: &str) -> Self {
        Self::on(Subject::Registry(handle.to_string()))
    }
}

impl Drop for Working {
    fn drop(&mut self) {
        SUBJECT.set(self.before.take());
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read as _, Seek as _, SeekFrom};

    use anyhow::{Context as _, anyhow};

    use super::*;

    /// A reporter, and the file it writes to.
    fn reporter() -> (Reporter, File) {
        let file = tempfile::tempfile().expect("a file");
        let output = file.try_clone().expect("a handle");
        (Reporter::new(output), file)
    }

    /// What was written to `file`.
    fn lines(file: &mut File) -> Vec<Line> {
        let mut text = String::new();
        file.seek(SeekFrom::Start(0)).expect("the start");
        file.read_to_string(&mut text).expect("the lines");
        text.lines()
            .map(|line| Line::parse(line).expect("a line"))
            .collect()
    }

    /// Begins `phase` as [`phase`] does.
    fn begin(reporter: &mut Reporter, phase: Phase) {
        reporter.phase(phase, phase.into());
    }

    #[test]
    fn lines_look_as_documented() {
        let line = |event, percent| {
            serde_json::to_string(&Line { event, percent }).expect("a line")
        };
        assert_eq!(
            line(
                Event::Phase {
                    phase: Phase::Change,
                    cancel: Cancel::Undo
                },
                Some(60)
            ),
            r#"{"event":"phase","phase":"change","cancel":"undo","percent":60}"#
        );
        assert_eq!(
            line(
                Event::End {
                    ok: false,
                    changed: Changed::Undone,
                    code: Some(Code::NoSpace),
                    message: Some("full".to_string()),
                    files: Vec::new(),
                    advisories: Vec::new()
                },
                None
            ),
            concat!(
                r#"{"event":"end","ok":false,"changed":"undone","#,
                r#""code":"no-space","message":"full"}"#
            )
        );
        let blocked = |path: &str, owners: &[&str]| BlockedFile {
            path: path.to_string(),
            owners: owners.iter().map(ToString::to_string).collect()
        };
        assert_eq!(
            line(
                Event::End {
                    ok: false,
                    changed: Changed::No,
                    code: Some(Code::FileConflict),
                    message: None,
                    files: vec![blocked("/a", &["b", "c"]), blocked("/d", &[])],
                    advisories: Vec::new()
                },
                None
            ),
            concat!(
                r#"{"event":"end","ok":false,"changed":"no","#,
                r#""code":"file-conflict","files":["#,
                r#"{"path":"/a","owners":["b","c"]},{"path":"/d"}]}"#
            )
        );
    }

    #[test]
    fn what_a_reader_does_not_know_is_no_error() {
        let parse = |text: &str| Line::parse(text).expect("a line");
        assert_eq!(
            parse(r#"{"event":"moon","phase":1,"percent":7}"#),
            Line {
                event: Event::Unknown,
                percent: Some(7)
            }
        );
        assert_eq!(
            parse(r#"{"event":"phase","phase":"x","cancel":"y","z":{}}"#).event,
            Event::Phase {
                phase: Phase::Other,
                cancel: Cancel::Other
            }
        );
        let end = concat!(
            r#"{"event":"end","ok":false,"changed":"no","code":"new"}"#,
            "\n"
        );
        assert!(matches!(
            parse(end).event,
            Event::End {
                code: Some(Code::Failed),
                message: None,
                ..
            }
        ));
        assert_eq!(Line::parse(":: Resolving dependencies..."), None);
    }

    #[test]
    fn the_percentage_only_goes_up() {
        let (mut reporter, mut file) = reporter();
        begin(&mut reporter, Phase::Resolve);
        reporter.plan(HashMap::from([
            ("a".to_string(), 900),
            ("b".to_string(), 100)
        ]));
        begin(&mut reporter, Phase::Download);
        reporter.bytes(450, Some(900), Subject::Package("a".to_string()));
        // It starts over, and is here in the end without all its bytes.
        reporter.bytes(0, Some(900), Subject::Package("a".to_string()));
        reporter.package("a", "1-1", State::Ready, None);
        reporter.package("b", "1-1", State::Ready, None);
        begin(&mut reporter, Phase::Change);
        reporter.package("a", "1-1", State::Done, None);
        // A dependency of a build is not planned.
        reporter.package("c", "1-1", State::Done, None);
        reporter.package("b", "1-1", State::Done, None);
        begin(&mut reporter, Phase::Finish);
        reporter.end(None);

        let percent: Vec<Option<u8>> =
            lines(&mut file).iter().map(|line| line.percent).collect();
        assert_eq!(percent.first(), Some(&None), "nothing is known yet");
        assert!(percent.is_sorted(), "{percent:?}");
        assert!(percent.contains(&Some(27)), "{percent:?}");
        assert!(percent.contains(&Some(60)), "{percent:?}");
        assert_eq!(percent.last(), Some(&Some(100)));
    }

    #[test]
    fn a_change_that_is_put_back_is_undone() {
        let (mut reporter, mut file) = reporter();
        begin(&mut reporter, Phase::Download);
        begin(&mut reporter, Phase::Change);
        // Others download meanwhile.
        begin(&mut reporter, Phase::Download);
        begin(&mut reporter, Phase::Undo);
        reporter.changed = Changed::Undone;
        let bad = Code::Verification.mark(anyhow!("bad"));
        reporter.package("a", "1-1", State::Failed, Some(&bad));
        reporter.end(Some(&anyhow!("Installation failed for: a")));

        let lines = lines(&mut file);
        let phases: Vec<(Phase, Cancel)> = lines
            .iter()
            .filter_map(|line| match line.event {
                Event::Phase { phase, cancel } => Some((phase, cancel)),
                _ => None
            })
            .collect();
        assert_eq!(
            phases,
            [
                (Phase::Download, Cancel::Now),
                (Phase::Change, Cancel::Undo),
                (Phase::Undo, Cancel::No)
            ]
        );
        assert_eq!(
            lines.last().map(|line| line.event.clone()),
            Some(Event::End {
                ok: false,
                changed: Changed::Undone,
                code: Some(Code::Verification),
                message: Some("Installation failed for: a".to_string()),
                files: Vec::new(),
                advisories: Vec::new()
            })
        );
    }

    #[test]
    fn the_details_of_an_error_are_told_at_the_end() {
        let details = Details {
            files: vec![BlockedFile {
                path: "/usr/bin/a".to_string(),
                owners: Vec::new()
            }],
            advisories: Vec::new()
        };
        let error =
            Code::FileConflict.mark_with(anyhow!("a file"), details.clone());
        assert_eq!(Details::of(&error), details);
        let retold = Code::keep(&error, anyhow!("Update failed"));
        assert_eq!(Details::of(&retold.context("again")), details);

        // Also when the command ends with an error that only names what
        // failed.
        let (mut reporter, mut file) = reporter();
        reporter.package("a", "1-1", State::Failed, Some(&error));
        reporter.end(Some(&anyhow!("Installation failed for: a")));
        let lines = lines(&mut file);
        assert!(matches!(
            lines.last().map(|line| &line.event),
            Some(Event::End { code: Some(Code::FileConflict), files, .. })
                if *files == details.files
        ));
    }

    #[test]
    fn a_marked_error_reads_the_same() {
        let error = || anyhow!("no space").context("cannot unpack");
        let marked = Code::NoSpace.mark(error()).context("install failed");
        assert_eq!(
            format!("{marked:#}"),
            "install failed: cannot unpack: no space"
        );
        assert_eq!(Code::of(&marked), Some(Code::NoSpace));
        // What is known first is closest to the cause.
        let again = Code::Verification.mark(marked);
        assert_eq!(Code::of(&again), Some(Code::NoSpace));
        let retold = Code::keep(&again, anyhow!("Update failed: {again:#}"));
        assert_eq!(Code::of(&retold), Some(Code::NoSpace));
        assert_eq!(Code::of(&error()), None);
    }

    #[test]
    fn a_full_disk_and_missing_rights_have_codes() {
        let failed = |kind: ErrorKind| {
            Err::<(), _>(std::io::Error::from(kind))
                .context("cannot write")
                .expect_err("it failed")
        };
        assert_eq!(
            Code::of(&failed(ErrorKind::StorageFull)),
            Some(Code::NoSpace)
        );
        assert_eq!(
            Code::of(&failed(ErrorKind::PermissionDenied)),
            Some(Code::Permission)
        );
        assert_eq!(Code::of(&failed(ErrorKind::NotFound)), None);
    }

    #[cfg(unix)]
    #[test]
    fn descriptors_nothing_can_be_written_to_are_refused() {
        use std::os::fd::AsRawFd as _;

        let dir = tempfile::tempdir().expect("a directory");
        let path = dir.path().join("file");
        std::fs::write(&path, "").expect("a file");
        let reading = File::open(&path).expect("it opens");
        for (fd, why) in [
            (-1, "above 2"),
            (0, "above 2"),
            (2, "above 2"),
            (i32::MAX, "no such file descriptor"),
            (reading.as_raw_fd(), "reading only")
        ] {
            let error = start(fd).expect_err("it is refused").to_string();
            assert!(error.contains(why), "{fd}: {error}");
        }
    }

    /// Set for the test binary when it runs as [`the_command`]: where the
    /// progress goes, `1` or a file.
    #[cfg(unix)]
    const COMMAND: &str = "ZOI_TEST_PROGRESS";

    /// Not a test: the command the test below runs.
    #[cfg(unix)]
    #[test]
    fn the_command() {
        use std::os::fd::AsRawFd as _;

        let Some(output) = std::env::var_os(COMMAND) else {
            return;
        };
        let file =
            (output != "1").then(|| File::create(&output).expect("it opens"));
        start(file.as_ref().map_or(1, File::as_raw_fd)).expect("it starts");
        println!("for people");
        // A program that is started must not write between the lines.
        let fd = file.as_ref().map_or(1, File::as_raw_fd);
        let script = format!("echo from a program >&{fd}");
        let _ = std::process::Command::new("sh")
            .args(["-c", &script])
            .status();
        phase(Phase::Resolve);
        end(None);
    }

    #[cfg(unix)]
    #[test]
    fn the_descriptor_has_only_the_progress() {
        let dir = tempfile::tempdir().expect("a directory");
        let file = dir.path().join("progress");
        let run = |output: &std::ffi::OsStr| {
            let output = std::process::Command::new(
                std::env::current_exe().expect("the test binary")
            )
            .args(["--exact", "--nocapture"])
            .arg("progress::tests::the_command")
            .env(COMMAND, output)
            .output()
            .expect("it runs");
            assert!(output.status.success(), "{output:?}");
            (
                String::from_utf8_lossy(&output.stdout).into_owned(),
                String::from_utf8_lossy(&output.stderr).into_owned()
            )
        };
        let whole = |text: &str| {
            let events: Vec<Event> = text
                .lines()
                .map(|line| Line::parse(line).expect(line).event)
                .collect();
            assert!(
                matches!(
                    events.as_slice(),
                    [
                        Event::Start { format: FORMAT, .. },
                        Event::Phase { .. },
                        Event::End { ok: true, .. }
                    ]
                ),
                "{events:?}"
            );
        };

        let (stdout, stderr) = run("1".as_ref());
        // What the test binary says before the command runs comes first.
        let start = stdout.find('{').expect("the progress");
        whole(stdout.get(start..).unwrap_or_default());
        assert!(stderr.contains("for people"), "{stderr}");
        assert!(stderr.contains("from a program"), "{stderr}");

        let (stdout, _) = run(file.as_os_str());
        assert!(stdout.contains("for people"), "{stdout}");
        whole(&std::fs::read_to_string(&file).expect("the progress"));
    }

    /// A reader that does not read, on a pipe that would wait for it.
    #[cfg(unix)]
    #[test]
    fn a_reader_that_hangs_is_given_up() {
        let (reader, writer) = std::io::pipe().expect("a pipe");
        let mut writer = File::from(std::os::fd::OwnedFd::from(writer));
        let error = write_all(
            &mut writer,
            &vec![b'x'; 4 << 20],
            Duration::from_millis(200)
        )
        .expect_err("nobody reads");
        assert_eq!(error.kind(), ErrorKind::TimedOut);
        drop(reader);
    }

    /// Rust programs ignore `SIGPIPE`, so a reader that left is an error.
    #[cfg(unix)]
    #[test]
    fn a_reader_may_leave() {
        use std::os::fd::AsFd as _;

        use nix::poll::{PollFd, PollFlags, poll};

        let (reader, writer) = std::io::pipe().expect("a pipe");
        let writer = File::from(std::os::fd::OwnedFd::from(writer));
        drop(reader);
        // A program another test starts at this moment has the reader too,
        // until it runs.
        let gone = PollFlags::POLLERR | PollFlags::POLLHUP;
        let start = Instant::now();
        loop {
            let mut files = [PollFd::new(writer.as_fd(), PollFlags::POLLOUT)];
            poll(&mut files, 100_u16).expect("the pipe's state");
            let [file] = files;
            if file.revents().is_some_and(|state| state.intersects(gone)) {
                break;
            }
            assert!(start.elapsed() < Duration::from_secs(30), "it stays");
            std::thread::sleep(Duration::from_millis(1));
        }
        let mut reporter = Reporter::new(writer);
        begin(&mut reporter, Phase::Change);
        assert!(reporter.file.is_none());
        begin(&mut reporter, Phase::Finish);
        reporter.end(None);
        assert_eq!(reporter.changed, Changed::Yes);
    }
}
