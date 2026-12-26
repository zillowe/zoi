//! The process that writes: this program again, but as an administrator, and
//! without a window.
//!
//! The two talk over two pipes that only this user and administrators can
//! open. Each side makes sure that the other is the process it should be.
//! Who starts the writing process without the window gets no further than
//! with it: it has all guards itself.

use std::fs::{File, OpenOptions};
use std::hash::{BuildHasher as _, RandomState};
use std::io::{Error, ErrorKind};
use std::os::windows::fs::OpenOptionsExt as _;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::ERROR_CANCELLED;
use windows_sys::Win32::Storage::FileSystem::SECURITY_IDENTIFICATION;

use super::Disks;
use super::facts::is_pipe_name;
use super::system::{self, Process};
use crate::drive::{DriveError, Drives as _};
use crate::elevated::{Request, ask, serve};
use crate::job::Job;
use crate::write::{WriteError, confirmed};

/// The argument that makes this program the writing process. After it come
/// the end of the pipes' names and the number of the window's process.
pub const ARGUMENT: &str = "--elevated-writer";

/// How often to look whether the writing process is there.
const PAUSE: Duration = Duration::from_millis(50);

/// How long the writing process may take to open the pipes. It starts when
/// the user has answered Windows, so nobody has to hurry.
const LIMIT: Duration = Duration::from_mins(1);

/// The names of the pipes: what the window says, and what it hears.
fn names(end: &str) -> (String, String) {
    let name = format!(r"\\.\pipe\zoios-media-writer-{end}");
    (format!("{name}-request"), format!("{name}-answer"))
}

/// An error of the system.
fn failed(error: Error) -> WriteError {
    WriteError::Drive(DriveError::from(error))
}

/// Waits until `process` has opened `pipe`, but not for ever.
fn wait_for(process: &Process, pipe: &File) -> Result<(), Error> {
    let since = Instant::now();
    while !system::is_connected(pipe)? {
        if !process.is_running() {
            return Err(Error::other("the writing process ended"));
        }
        if since.elapsed() > LIMIT {
            return Err(Error::other("the writing process does not answer"));
        }
        std::thread::sleep(PAUSE);
    }
    if system::other_side(pipe, false)? != process.id() {
        return Err(Error::other("another program opened the pipe"));
    }
    Ok(())
}

/// What the writing process is started with, for pipes whose names end with
/// `end`.
pub(super) fn arguments(end: &str) -> String {
    format!("{ARGUMENT} {end} {}", std::process::id())
}

/// Starts this program as the writing process, for which Windows asks.
pub(super) fn start(end: &str) -> Result<Process, Error> {
    Process::start_elevated(&std::env::current_exe()?, &arguments(end))
}

/// Has a new process do `request`, after Windows asked the user. `start`
/// starts it, and gets the end of the pipes' names.
///
/// # Errors
///
/// As [`crate::elevated::perform`], and [`DriveError::NotAllowed`] if the
/// user said no.
pub(super) fn write(
    drives: Disks,
    request: &Request,
    job: &Job,
    start: impl FnOnce(&str) -> Result<Process, Error>
) -> Result<(), WriteError> {
    // Both processes look, and neither may leave it to the other. A user who
    // is no administrator allows this with the account of one. The writing
    // process then runs as that account and sees its home: only here is it
    // known that the drive does not hold the home of the user. The other one
    // looks again because it must not trust who started it, and because time
    // passed while Windows asked. So it is told nothing about homes.
    let request = match request {
        Request::Write {
            image,
            sha512,
            drive
        } => {
            confirmed(&drives, drive, Some(image))?;
            Request::Write {
                // The letters of network drives are only this user's.
                image: image
                    .canonicalize()
                    .map_err(|e| WriteError::Image(e.to_string()))?,
                sha512: sha512.clone(),
                drive: drive.clone()
            }
        }
        Request::Restore { drive, .. } => {
            confirmed(&drives, drive, None)?;
            request.clone()
        }
    };
    let end = format!(
        "{:016x}{:016x}",
        RandomState::new().hash_one(0),
        RandomState::new().hash_one(1)
    );
    let (ours, theirs) = names(&end);
    let to = system::make_pipe(&ours).map_err(failed)?;
    let from = system::make_pipe(&theirs).map_err(failed)?;
    let _awake = drives.stay_awake();
    let process = start(&end).map_err(|error| {
        let code = error.raw_os_error().map(i32::cast_unsigned);
        if code == Some(ERROR_CANCELLED) {
            WriteError::Drive(DriveError::NotAllowed)
        } else {
            failed(error)
        }
    })?;
    wait_for(&process, &to).map_err(failed)?;
    wait_for(&process, &from).map_err(failed)?;
    ask(&request, from, to, job)
}

/// The writing process: does the one request that comes from the window.
///
/// Returns whether it was done.
///
/// # Errors
///
/// Returns an error if it was not started by the window, or may not write
/// drives.
pub fn run(end: &str, window: u32) -> Result<bool, Error> {
    system::only_system_libraries()?;
    if !is_pipe_name(end) {
        return Err(ErrorKind::InvalidInput.into());
    }
    let drives = Disks::new();
    if !drives.may_write() {
        return Err(ErrorKind::PermissionDenied.into());
    }
    let (request, answer) = names(end);
    let open = |name: &str, write: bool| -> Result<File, Error> {
        let pipe = OpenOptions::new()
            .read(!write)
            .write(write)
            // The other side may know who this is, and not act as it.
            .security_qos_flags(SECURITY_IDENTIFICATION)
            .open(name)?;
        if system::other_side(&pipe, true)? != window {
            return Err(ErrorKind::PermissionDenied.into());
        }
        Ok(pipe)
    };
    let from = open(&request, false)?;
    let to = open(&answer, true)?;
    Ok(serve(&drives, from, to))
}
