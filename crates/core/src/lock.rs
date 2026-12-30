//! The locks that keep two Zoi from changing packages at the same time.
//!
//! There is one lock for the system's packages, in root's state directory,
//! and one for each user's own. Who runs as root takes the system's: `sudo
//! zoi`, `zoid`. A normal user takes their own, and the system's as well as
//! soon as something needs root: a `zoi helper hold-system-lock`, started
//! through `sudo` or `doas`, holds it from the first change of the system to
//! the end of the command. It ends when its input does, so also when the Zoi
//! that started it is killed. The other helpers do their work under that
//! lock (see [`join`]).
//!
//! The lock is an `flock`, which the kernel releases when its holder ends,
//! so a held one always belongs to a live process: it is never stale, and
//! deleting the file would only let two processes write at once. Whoever can
//! open a file can lock it, so only the owner can open that of the system.
//! Who holds it is in another file, which everyone can read.

use std::fs;
use std::io::{
    BufRead as _, BufReader, IsTerminal as _, Read as _, Write as _
};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, anyhow};
use colored::Colorize;
use serde::{Deserialize, Serialize};

use crate::invocation::{self, Invocation};
use crate::progress::Code;

/// The `zoi helper` subcommand that holds the system's lock for a normal
/// user's Zoi (see [`hold_for_caller`]).
pub const HOLD_HELPER: &str = "hold-system-lock";

/// How long a program that nobody watches waits, unless `ZOI_LOCK_TIMEOUT`
/// says otherwise.
const UNWATCHED_TIMEOUT: Duration = Duration::from_secs(120);

/// How long to wait without saying so: another Zoi may be about to end.
const QUIET_WAIT: Duration = Duration::from_millis(600);

/// How often a lock another process holds is tried.
const INTERVAL: Duration = Duration::from_millis(100);

thread_local! {
    /// A per-thread counter to track the number of active lock guards in the
    /// current thread, allowing for re-entrant locking within the same thread.
    static LOCK_COUNT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The helper that holds the system's lock for this process.
static HELD_BY_HELPER: Mutex<Option<HeldByHelper>> = Mutex::new(None);

/// What the record of the system's packages was when this process took its
/// own lock, as it plans with that.
static SEEN: Mutex<Option<String>> = Mutex::new(None);

/// Who holds a lock, or held it last.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Holder {
    /// Names this time of holding it.
    id: String,
    /// The process, which for a normal user is not the helper but the Zoi
    /// that started it.
    pub pid: u32,
    /// When the process started, in the kernel's units: another process can
    /// get its ID later.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    process_start: Option<u64>,
    /// The command it runs, and for whom.
    #[serde(flatten)]
    pub invocation: Invocation,
    /// Since when it holds the lock.
    pub since: jiff::Timestamp
}

impl Holder {
    /// The process `pid`, running `invocation`, from now on.
    fn new(pid: u32, invocation: Invocation) -> Self {
        let since = jiff::Timestamp::now();
        Self {
            id: format!("{pid}-{}", since.as_nanosecond()),
            pid,
            process_start: process_start(pid),
            invocation,
            since
        }
    }

    /// Whether its process still runs, as far as can be told.
    #[cfg_attr(not(unix), allow(clippy::unused_self))]
    fn is_alive(&self) -> bool {
        #[cfg(unix)]
        {
            use nix::errno::Errno;
            let Ok(pid) = i32::try_from(self.pid) else {
                return false;
            };
            // Another user's process cannot be signalled, but is there.
            let exists = matches!(
                nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None),
                Ok(()) | Err(Errno::EPERM)
            );
            exists
                && (self.process_start.is_none()
                    || process_start(self.pid) == self.process_start)
        }
        #[cfg(not(unix))]
        {
            false
        }
    }
}

impl std::fmt::Display for Holder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let zone = jiff::tz::TimeZone::system();
        let since = self.since.to_zoned_datetime(zone.clone());
        let today = jiff::Timestamp::now().to_zoned_datetime(zone).date();
        let format = if since.date() == today {
            "%H:%M"
        } else {
            "%Y-%m-%d %H:%M"
        };
        // Another user's Zoi wrote it.
        write!(
            f,
            "`{}`, started by {} at {}",
            invocation::shorten(&self.invocation.command, 80),
            invocation::shorten(&self.invocation.user, 40),
            since.strftime(format)
        )
    }
}

/// The parent of the process `pid`, and when `pid` started.
#[cfg(target_os = "linux")]
fn process_stat(pid: u32) -> Option<(u32, u64)> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The name before it is in brackets and can hold anything.
    let (_, fields) = stat.rsplit_once(')')?;
    let fields: Vec<&str> = fields.split_whitespace().collect();
    Some((fields.get(1)?.parse().ok()?, fields.get(19)?.parse().ok()?))
}

/// Not known elsewhere.
#[cfg(not(target_os = "linux"))]
fn process_stat(_pid: u32) -> Option<(u32, u64)> {
    None
}

/// When the process `pid` started, where that is known.
fn process_start(pid: u32) -> Option<u64> {
    process_stat(pid).map(|(_, start)| start)
}

/// Whether this process was started by `pid`, directly or not.
fn runs_inside(pid: u32) -> bool {
    let mut child = std::process::id();
    // Enough for any chain of programs, and an end if two IDs were reused.
    for _ in 0..64 {
        match process_stat(child) {
            Some((parent, _)) if parent == pid => return true,
            Some((parent, _)) if parent > 1 => child = parent,
            _ => return false
        }
    }
    false
}

/// The files of one lock.
#[derive(Debug, Clone)]
struct Files {
    /// The lock itself.
    lock: PathBuf,
    /// Locked together by the helpers of the one who holds the lock, which
    /// can outlive it.
    helpers: PathBuf,
    /// Who holds the lock.
    holder: PathBuf
}

impl Files {
    /// Those in the state directory `state`.
    fn in_state(state: &Path) -> Self {
        let dir = state.join("pkgs");
        Self {
            lock: dir.join("changes.lock"),
            helpers: dir.join("helpers.lock"),
            holder: dir.join("changes.json")
        }
    }

    /// Those of the lock this process takes itself: the system's for root.
    fn own() -> Result<Self> {
        Ok(Self::in_state(&crate::utils::get_user_state_dir()?))
    }

    /// Those of the system's lock.
    fn system() -> Self {
        Self::in_state(&crate::utils::get_system_state_dir())
    }

    /// Who holds the lock, or held it last.
    fn holder(&self) -> Option<Holder> {
        serde_json::from_slice(&fs::read(&self.holder).ok()?).ok()
    }

    /// Whether the lock is held, for its owner.
    fn is_locked(&self) -> bool {
        fs::File::open(&self.lock).is_ok_and(|file| {
            matches!(file.try_lock(), Err(fs::TryLockError::WouldBlock))
        })
    }

    /// Takes the lock for `holder`, waiting up to `timeout`.
    ///
    /// # Errors
    ///
    /// Returns an error if the files cannot be opened or written, or the
    /// lock is still held after `timeout`.
    fn take(
        &self,
        holder: &Holder,
        timeout: Option<Duration>
    ) -> Result<fs::File> {
        if let Some(parent) = self.lock.parent() {
            fs::create_dir_all(parent).with_context(|| {
                format!("Failed to create {}", parent.display())
            })?;
        }
        let file = open_private(&self.lock)?;
        self.wait_for(&file, timeout)?;
        // A helper of the one before can still be at work, if that was
        // killed.
        let helpers = open_private(&self.helpers)?;
        self.wait_for(&helpers, timeout)?;
        drop(helpers);
        // Of a holder from before a restart nothing is to be known.
        crate::atomic::replace_until_restart(
            &self.holder,
            serde_json::to_vec(holder)?,
            0o644
        )?;
        Ok(file)
    }

    /// Locks `file` for this process alone, waiting up to `timeout` for
    /// another one that has it.
    fn wait_for(
        &self,
        file: &fs::File,
        timeout: Option<Duration>
    ) -> Result<()> {
        let start = Instant::now();
        let mut told = false;
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(()),
                Err(fs::TryLockError::WouldBlock) => {}
                Err(fs::TryLockError::Error(e)) => {
                    return Err(e).with_context(|| {
                        format!("Failed to lock {}", self.lock.display())
                    });
                }
            }
            // It may not have written its name yet.
            let holder = self
                .holder()
                .filter(|holder| cfg!(not(unix)) || holder.is_alive());
            if let Some(holder) = &holder
                && std::env::var_os(invocation::ON_BEHALF_OF).is_none()
                && runs_inside(holder.pid)
            {
                return Err(Code::Busy.mark(anyhow!(
                    "This was started by {holder}, which changes packages \
                     itself and waits for this to end. Do it after that."
                )));
            }
            let whom = holder.map_or_else(
                || "another Zoi".to_string(),
                |holder| holder.to_string()
            );
            if timeout.is_some_and(|timeout| start.elapsed() >= timeout) {
                return Err(Code::Busy.mark(anyhow!(
                    "Packages are being changed by {whom}. Wait until it is \
                     done, then try again."
                )));
            }
            if !told && start.elapsed() >= QUIET_WAIT {
                told = true;
                eprintln!(
                    "{} Waiting for {whom}... (Ctrl+C to stop waiting)",
                    "::".bold().yellow()
                );
            }
            std::thread::sleep(INTERVAL);
        }
    }
}

/// Opens the lock file `path`, which only its owner can.
fn open_private(path: &Path) -> Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600).custom_flags(nix::libc::O_NOFOLLOW);
    }
    options
        .open(path)
        .with_context(|| format!("Failed to open {}", path.display()))
}

/// Whether the Zoi that started this one holds the lock for it
/// (`ZOI_SKIP_LOCK=1`). Its transaction is not finished then, but not
/// interrupted either.
#[must_use]
pub fn is_skipped() -> bool {
    std::env::var("ZOI_SKIP_LOCK").is_ok_and(|v| v == "1")
}

/// How long to wait for another Zoi: `ZOI_LOCK_TIMEOUT` in seconds (`0`
/// fails at once), else until it is done if someone sees that this waits.
fn lock_timeout() -> Option<Duration> {
    std::env::var("ZOI_LOCK_TIMEOUT")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map(Duration::from_secs)
        .or_else(|| {
            (!std::io::stderr().is_terminal()).then_some(UNWATCHED_TIMEOUT)
        })
}

/// Takes the lock that keeps other Zoi from changing the same packages: for
/// root the system's, else this user's (see [`self`] about the system's).
///
/// A thread that has it already gets it again.
///
/// # Errors
///
/// Returns an error if the lock cannot be taken, or another Zoi still has it
/// after the time to wait.
pub fn acquire_lock() -> Result<LockGuard> {
    if is_skipped() {
        return Ok(LockGuard::noop());
    }
    if LOCK_COUNT.get() > 0 {
        LOCK_COUNT.set(LOCK_COUNT.get() + 1);
        return Ok(LockGuard::recursive());
    }
    let holder = Holder::new(std::process::id(), invocation::current());
    let file = Files::own()?.take(&holder, lock_timeout())?;
    LOCK_COUNT.set(1);
    // Root has the system's now, and nothing changes under it.
    *SEEN.lock().unwrap_or_else(PoisonError::into_inner) =
        (!crate::utils::is_effective_root()).then(system_record);
    Ok(LockGuard {
        file: Some(file),
        is_recursive: false
    })
}

/// Whether another process changes packages now, this user's or the
/// system's: for a command that only looks and must not wait.
#[must_use]
pub fn is_held() -> bool {
    Files::own().is_ok_and(|files| files.is_locked())
        || system_holder().is_some()
}

/// Who changes the system's packages now, as far as a normal user can tell.
#[must_use]
pub fn system_holder() -> Option<Holder> {
    Files::system()
        .holder()
        .filter(|holder| holder.pid != std::process::id() && holder.is_alive())
        .filter(|_| {
            // Root can tell whether that process has finished with it.
            !crate::utils::is_effective_root() || Files::system().is_locked()
        })
}

/// A short form of the record of the system's packages: another after each
/// change of them.
fn system_record() -> String {
    let content =
        crate::recorder::get_lockfile_path(crate::types::Scope::System)
            .ok()
            .and_then(|path| fs::read(path).ok())
            .unwrap_or_default();
    crate::hash::bytes_digest(&content)
}

/// What a normal user's Zoi asks the helper that holds the lock for, in one
/// line on its standard input.
#[derive(Debug, Serialize, Deserialize)]
struct Request {
    /// The Zoi that asks.
    pid: u32,
    /// The command it runs.
    command: String,
    /// How long to wait, in seconds. Without one, until the lock is free.
    timeout: Option<u64>
}

/// What the helper answers, in one line on its standard output.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Answer {
    /// It holds the lock.
    Holds {
        /// What the other helpers join it with.
        id: String,
        /// Who held it before.
        before: Option<Holder>
    },
    /// Another Zoi has the lock.
    Busy(String),
    /// The lock cannot be taken.
    Failed(String)
}

/// The helper that holds the system's lock for this process.
struct HeldByHelper {
    /// Its process, or that of `sudo`.
    process: std::process::Child,
    /// Closing it releases the lock.
    input: Option<std::process::ChildStdin>,
    /// What the other helpers join it with.
    id: String
}

impl HeldByHelper {
    /// Starts it, and waits until it has the lock.
    ///
    /// # Errors
    ///
    /// Returns an error if it cannot be started, or cannot get the lock.
    fn start() -> Result<(Self, Option<Holder>)> {
        let mut command = crate::process::escalated_zoi()?;
        command
            .args(["helper", HOLD_HELPER])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped());
        let mut process =
            command.spawn().context("Failed to start Zoi as root")?;
        let mut input = process.stdin.take();
        if let Some(input) = &mut input {
            let mut request = serde_json::to_vec(&Request {
                pid: std::process::id(),
                command: invocation::current().command,
                timeout: lock_timeout().map(|timeout| timeout.as_secs())
            })?;
            request.push(b'\n');
            // One that ended already tells why below.
            let _ = input.write_all(&request).and_then(|()| input.flush());
        }
        let answer = process.stdout.take().and_then(|output| {
            BufReader::new(output)
                .lines()
                .map_while(std::io::Result::ok)
                .find_map(|line| serde_json::from_str(&line).ok())
        });
        let mut held = Self {
            process,
            input,
            id: String::new()
        };
        match answer {
            Some(Answer::Holds { id, before }) => {
                held.id = id;
                Ok((held, before))
            }
            Some(Answer::Busy(why)) => Err(Code::Busy.mark(anyhow!(why))),
            Some(Answer::Failed(why)) => Err(anyhow!(why)),
            None if crate::process::stop_requested() => Err(Code::Cancelled
                .mark(anyhow!("Stopped before the system was changed."))),
            None => Err(Code::Permission.mark(anyhow!(
                "Changing the system needs root, which was not given."
            )))
        }
    }
}

impl Drop for HeldByHelper {
    fn drop(&mut self) {
        self.input.take();
        // The next command would find the lock taken otherwise.
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(5) {
            if !matches!(self.process.try_wait(), Ok(None)) {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

/// Holds the system's lock for the rest of this command, before it starts a
/// helper as root, and returns what that joins it with (see [`join`]). The
/// first time, a helper that holds it is started, which may wait for another
/// Zoi.
///
/// # Errors
///
/// Returns an error if the lock cannot be had, or if the system's packages
/// changed since this command began: it was planned with what was installed
/// then.
pub fn hold_system() -> Result<String> {
    let mut held = HELD_BY_HELPER
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if let Some(held) = &*held {
        return Ok(held.id.clone());
    }
    // `sudo` may ask for the password.
    let (new, before) = crate::screen::suspend(HeldByHelper::start)?;
    let seen = SEEN.lock().unwrap_or_else(PoisonError::into_inner).take();
    if seen.is_some_and(|seen| seen != system_record()) {
        let whom = before.map_or_else(
            || "another Zoi".to_string(),
            |holder| holder.to_string()
        );
        return Err(Code::Busy.mark(anyhow!(
            "The system's packages were changed by {whom} while this was \
             prepared. Run the command again."
        )));
    }
    let id = new.id.clone();
    *held = Some(new);
    Ok(id)
}

/// Releases the system's lock if a helper holds it for this process.
fn release_system() {
    HELD_BY_HELPER
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take();
}

/// `zoi helper hold-system-lock`: takes the system's lock for the Zoi that
/// started this one, says so, and holds it until standard input ends.
///
/// # Errors
///
/// Returns an error if what is asked for cannot be read. That the lock
/// cannot be had is an answer.
pub fn hold_for_caller() -> Result<()> {
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line)?;
    let request: Request = serde_json::from_str(&line)
        .context("Zoi starts this itself when it changes the system")?;
    // Also while it still waits.
    std::thread::spawn(|| {
        let mut rest = [0_u8; 64];
        let mut input = std::io::stdin().lock();
        while input.read(&mut rest).is_ok_and(|read| read > 0) {}
        std::process::exit(0);
    });
    let holder = Holder::new(
        request.pid,
        Invocation {
            command: invocation::shorten(&request.command, 400),
            user: invocation::user()
        }
    );
    let files = Files::own()?;
    let before = files.holder();
    let taken = files.take(&holder, request.timeout.map(Duration::from_secs));
    let answer = match &taken {
        Ok(_) => Answer::Holds {
            id: holder.id,
            before
        },
        Err(e) if Code::of(e) == Some(Code::Busy) => {
            Answer::Busy(format!("{e:#}"))
        }
        Err(e) => Answer::Failed(format!("{e:#}"))
    };
    if taken.is_ok() {
        // The Zoi that asked goes on after Ctrl+C, and so does this.
        crate::process::ignore_stop_signals();
    }
    let mut output = std::io::stdout().lock();
    serde_json::to_writer(&mut output, &answer)?;
    output.write_all(b"\n")?;
    output.flush()?;
    drop(output);
    while taken.is_ok() {
        std::thread::park();
    }
    Ok(())
}

/// Takes part in the lock that the Zoi which started this helper holds: `id`
/// is what [`hold_system`] returned there. Without one, takes the lock.
///
/// # Errors
///
/// Returns an error if that Zoi has ended and its lock with it, or the lock
/// cannot be taken.
pub fn join(id: Option<&str>) -> Result<LockGuard> {
    let Some(id) = id else {
        return acquire_lock();
    };
    let files = Files::own()?;
    let helpers = open_private(&files.helpers)?;
    // Another Zoi has it for a moment only when it has the lock already.
    helpers.lock_shared().context("Failed to join the lock")?;
    let holds = files.is_locked()
        && files.holder().is_some_and(|holder| holder.id == id);
    if !holds {
        return Err(anyhow!(
            "The Zoi that asked for this change has ended. Nothing was \
             changed."
        ));
    }
    LOCK_COUNT.set(1);
    Ok(LockGuard {
        file: Some(helpers),
        is_recursive: false
    })
}

/// A guard that releases the lock when dropped.
#[must_use = "dropping it releases the lock"]
pub struct LockGuard {
    /// The file handle holding the lock.
    file: Option<fs::File>,
    /// Whether this guard is a recursive acquisition.
    is_recursive: bool
}

impl LockGuard {
    /// Creates a no-op lock guard that does not hold any lock.
    pub fn noop() -> Self {
        Self {
            file: None,
            is_recursive: false
        }
    }

    /// Whether this guard took the lock: this thread did not hold it already,
    /// nor does the Zoi that started this one (see [`is_skipped`]).
    #[must_use]
    pub fn is_first(&self) -> bool {
        self.file.is_some()
    }

    /// Creates a recursive lock guard.
    pub fn recursive() -> Self {
        Self {
            file: None,
            is_recursive: true
        }
    }
}

impl Drop for LockGuard {
    fn drop(&mut self) {
        if self.is_recursive {
            LOCK_COUNT.set(LOCK_COUNT.get().saturating_sub(1));
        } else if self.file.is_some() {
            release_system();
            LOCK_COUNT.set(0);
            // What was seen counts for what was planned under this lock.
            SEEN.lock().unwrap_or_else(PoisonError::into_inner).take();
            // Only after the system's: who waits for this one may want both.
            self.file.take();
        }
    }
}
