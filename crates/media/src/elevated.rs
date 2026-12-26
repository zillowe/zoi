//! Writing a drive in another process. Windows gives the right to write
//! drives only to whole processes, and the window shall not have it: so a
//! second process of the same program does the writing, and nothing else.
//!
//! What it is told is no more than what the user confirmed. It looks at the
//! drives itself and has every guard of [`crate::write`]: whoever starts it
//! can only do with it what the window can.
//!
//! The two talk in lines of JSON over two pipes, one for each direction.

use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::drive::{DriveError, Drives, Identity};
use crate::job::{Job, Progress, Step};
use crate::write::{Order, WriteError, flash, restore};

/// The longest line, in bytes.
const MAX_LINE: u64 = 256 * 1024;

/// How often the other side hears how far it is, also when nothing changed.
const TICK: Duration = Duration::from_millis(200);

/// What is to be done.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Request {
    /// Write an image to a drive, as [`flash`] does.
    Write {
        /// The image.
        image: PathBuf,
        /// Its SHA-512 checksum.
        sha512: String,
        /// The drive that was confirmed.
        drive: Identity
    },
    /// Make a drive a normal one, as [`restore`] does.
    Restore {
        /// The drive that was confirmed.
        drive: Identity,
        /// What the drive is called then.
        label: String
    }
}

/// What the writing process says.
#[derive(Debug, Serialize, Deserialize)]
enum Answer {
    /// How far it is.
    Progress(Progress),
    /// How it went. The last line.
    Done(Result<(), WriteError>)
}

/// Does `request` here.
///
/// # Errors
///
/// As [`flash`] and [`restore`].
pub fn perform(
    drives: &dyn Drives,
    request: &Request,
    job: &Job
) -> Result<(), WriteError> {
    match request {
        Request::Write {
            image,
            sha512,
            drive
        } => {
            let order = Order {
                image,
                sha512,
                drive
            };
            flash(drives, order, job)
        }
        Request::Restore { drive, label } => restore(drives, drive, label, job)
    }
}

/// Does `request`, here or in a process that may.
///
/// Stopping does not wait for the system's question for a password: a drive
/// that is opened after that is closed again as it was.
///
/// # Errors
///
/// As [`perform`].
pub fn run(
    drives: Arc<dyn Drives>,
    request: &Request,
    job: &Job
) -> Result<(), WriteError> {
    if let Some(result) = drives.elsewhere(request, job) {
        return result;
    }
    let (out, done) = channel();
    let (request, working) = (request.clone(), job.clone());
    std::thread::spawn(move || {
        out.send(perform(drives.as_ref(), &request, &working)).ok();
    });
    loop {
        match done.recv_timeout(TICK) {
            Ok(result) => return result,
            Err(RecvTimeoutError::Disconnected) => {
                return Err(broken(&"writing ended unexpectedly"));
            }
            // The thread looks whether it was stopped once more after this
            // step, before it writes anything.
            Err(RecvTimeoutError::Timeout)
                if job.is_stopped()
                    && job.progress().step == Step::Preparing =>
            {
                return Err(WriteError::Cancelled);
            }
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
}

/// The error of a conversation that broke off.
fn broken(why: &impl ToString) -> WriteError {
    WriteError::Drive(DriveError::Failed(why.to_string()))
}

/// Says `what` in a line.
fn say(to: &mut impl Write, what: &impl Serialize) -> std::io::Result<()> {
    let mut line = serde_json::to_vec(what)?;
    line.push(b'\n');
    to.write_all(&line)?;
    to.flush()
}

/// The next line, `None` when the other side is gone or talks nonsense.
fn hear<T: DeserializeOwned>(from: &mut impl BufRead) -> Option<T> {
    let mut line = Vec::new();
    from.by_ref()
        .take(MAX_LINE)
        .read_until(b'\n', &mut line)
        .ok()?;
    if line.pop() != Some(b'\n') {
        return None;
    }
    serde_json::from_slice(&line).ok()
}

/// The writing process: does the one request that comes `from` the window,
/// and tells it how that goes. It stops when the window says anything more,
/// or is gone.
///
/// Returns whether it was done.
pub fn serve(
    drives: &dyn Drives,
    from: impl Read + Send + 'static,
    mut to: impl Write
) -> bool {
    let mut from = BufReader::new(from);
    let Some(request) = hear::<Request>(&mut from) else {
        return false;
    };
    let job = Job::new();
    let stopper = job.clone();
    // Not waited for: it ends with the pipe, or the process.
    std::thread::spawn(move || {
        from.read_exact(&mut [0]).ok();
        stopper.stop();
    });
    let result = std::thread::scope(|scope| {
        let (out, done) = channel();
        let (request, working) = (&request, job.clone());
        scope.spawn(move || {
            out.send(perform(drives, request, &working)).ok();
        });
        loop {
            match done.recv_timeout(TICK) {
                Ok(result) => return result,
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(broken(&"writing ended unexpectedly"));
                }
                Err(RecvTimeoutError::Timeout) => {
                    if say(&mut to, &Answer::Progress(job.progress())).is_err()
                    {
                        job.stop();
                    }
                }
            }
        }
    });
    let good = result.is_ok();
    say(&mut to, &Answer::Done(result)).is_ok() && good
}

/// The window's side: has the writing process do `request`, shows in `job`
/// how far it is, and tells it when `job` is stopped.
///
/// # Errors
///
/// As [`perform`], and if the other process ends without a word.
pub fn ask(
    request: &Request,
    from: impl Read,
    mut to: impl Write,
    job: &Job
) -> Result<(), WriteError> {
    say(&mut to, request).map_err(|e| broken(&e))?;
    let mut from = BufReader::new(from);
    let mut told = false;
    loop {
        match hear(&mut from) {
            Some(Answer::Progress(now)) => {
                let before = job.progress();
                if (before.step, before.total) != (now.step, now.total) {
                    job.begin(now.step, now.total);
                }
                job.done(now.done);
            }
            Some(Answer::Done(result)) => return result,
            None => {
                return Err(broken(&"the writing process ended unexpectedly"));
            }
        }
        if job.is_stopped() && !told {
            told = true;
            // One that is gone is noticed above.
            to.write_all(b"\n").and_then(|()| to.flush()).ok();
        }
    }
}

#[cfg(all(test, unix, feature = "testing"))]
mod tests {
    use std::io::Cursor;
    use std::os::unix::net::UnixStream;
    use std::time::Instant;

    use sha2::{Digest as _, Sha512};

    use super::*;
    use crate::testing::{Done, FakeDrives, Fault, stick};

    /// The drives of a window that may not write.
    struct Window(Arc<FakeDrives>);

    impl Drives for Window {
        fn list(
            &self,
            image: Option<&std::path::Path>
        ) -> Result<Vec<crate::drive::Drive>, DriveError> {
            self.0.list(image)
        }

        fn open_for_writing(
            &self,
            _: &Identity
        ) -> Result<Box<dyn crate::drive::OpenDrive>, DriveError> {
            Err(DriveError::NotAllowed)
        }

        fn eject(&self, _: &Identity) -> Result<(), DriveError> {
            Err(DriveError::NotAllowed)
        }

        fn format(&self, _: &Identity, _: &str) -> Result<(), DriveError> {
            Err(DriveError::NotAllowed)
        }

        fn elsewhere(
            &self,
            request: &Request,
            job: &Job
        ) -> Option<Result<(), WriteError>> {
            let (ours, theirs) = UnixStream::pair().expect("a pair");
            let drives = Arc::clone(&self.0);
            let serving = std::thread::spawn(move || {
                let from = theirs.try_clone().expect("the other half");
                serve(drives.as_ref(), from, theirs)
            });
            let from = ours.try_clone().expect("the other half");
            let result = ask(request, from, ours, job);
            assert_eq!(serving.join().expect("it ends"), result.is_ok());
            Some(result)
        }
    }

    /// A stick, a window, and a request to write 9 MiB to it.
    fn stage() -> (Arc<Window>, Request, tempfile::NamedTempFile, Vec<u8>) {
        let drives = FakeDrives::new();
        let drive = stick("a", "Some", "Stick", 64 << 20);
        drives.plug(drive.clone());
        let image: Vec<u8> = (0..9_u32 << 20).map(|n| (n >> 9) as u8).collect();
        let mut file = tempfile::NamedTempFile::new().expect("a file");
        file.write_all(&image).expect("the image");
        let request = Request::Write {
            image: file.path().to_path_buf(),
            sha512: hex::encode(Sha512::digest(&image)),
            drive: drive.identity
        };
        (Arc::new(Window(Arc::new(drives))), request, file, image)
    }

    #[test]
    fn another_process_writes_the_drive() {
        let (window, request, _file, image) = stage();
        let slow = Fault::Slow(Duration::from_millis(150));
        window.0.fault("/dev/fake-a", slow);
        let job = Job::new();
        assert_eq!(run(window.clone(), &request, &job), Ok(()));
        assert!(window.0.bytes("/dev/fake-a", 0, image.len()) == image);
        // The window saw how far it was.
        assert_eq!(job.progress().step, Step::ReadingBack);
        assert_eq!(job.progress().total, image.len() as u64);
        let Request::Write { drive, .. } = request else {
            unreachable!("it is one to write");
        };
        let restore = Request::Restore {
            drive,
            label: "USB".to_string()
        };
        assert_eq!(run(window.clone(), &restore, &Job::new()), Ok(()));
        let done = window.0.done();
        assert_eq!(done.last(), Some(&Done::Format("USB".to_string())));
    }

    #[test]
    fn the_other_process_has_the_guards_itself() {
        let (window, request, _file, _) = stage();
        window.0.change("/dev/fake-a", |drive| drive.system = true);
        assert_eq!(
            run(window.clone(), &request, &Job::new()),
            Err(WriteError::Refused(crate::drive::Refusal::System))
        );
        window.0.change("/dev/fake-a", |drive| {
            drive.system = false;
            drive.identity.serial = "another".to_string();
        });
        assert_eq!(
            run(window.clone(), &request, &Job::new()),
            Err(WriteError::Changed)
        );
        assert_eq!(window.0.done(), Vec::new());
    }

    #[test]
    fn stopping_reaches_the_other_process() {
        let (window, request, _file, image) = stage();
        let slow = Fault::Slow(Duration::from_millis(250));
        window.0.fault("/dev/fake-a", slow);
        let job = Job::new();
        job.stop();
        assert_eq!(
            run(window.clone(), &request, &job),
            Err(WriteError::Cancelled)
        );
        // As it was, or empty: that depends on how far it came.
        let start = window.0.bytes("/dev/fake-a", 0, 4096);
        assert_ne!(Some(start.as_slice()), image.get(..4096));
    }

    #[test]
    fn stopping_does_not_wait_for_the_password() {
        let (window, request, _file, _) = stage();
        let asks = Fault::AsksFor(Duration::from_secs(2));
        window.0.fault("/dev/fake-a", asks);
        let Request::Write { drive, .. } = &request else {
            unreachable!("it is one to write");
        };
        let restore = Request::Restore {
            drive: drive.clone(),
            label: "USB".to_string()
        };
        for request in [&request, &restore] {
            let job = Job::new();
            job.stop();
            let begun = Instant::now();
            let result = run(window.0.clone(), request, &job);
            assert_eq!(result, Err(WriteError::Cancelled));
            assert!(begun.elapsed() < Duration::from_secs(1));
        }
        // The password was given all the same.
        std::thread::sleep(Duration::from_secs(3));
        let opened = Done::Open("/dev/fake-a".to_string());
        assert_eq!(window.0.done(), [opened.clone(), opened]);
    }

    #[test]
    fn it_stops_when_the_window_is_gone() {
        let (window, request, _file, image) = stage();
        let slow = Fault::Slow(Duration::from_millis(250));
        window.0.fault("/dev/fake-a", slow);
        let mut line = Vec::new();
        say(&mut line, &request).expect("a line");
        // Nothing comes after the request: the pipe was closed.
        let mut said = Vec::new();
        assert!(!serve(window.0.as_ref(), Cursor::new(line), &mut said));
        let said = String::from_utf8(said).expect("text");
        assert!(
            said.ends_with("{\"Done\":{\"Err\":\"Cancelled\"}}\n"),
            "{said}"
        );
        // As it was, or empty: that depends on how far it came.
        let start = window.0.bytes("/dev/fake-a", 0, 4096);
        assert_ne!(Some(start.as_slice()), image.get(..4096));
    }

    #[test]
    fn nonsense_does_nothing() {
        let (window, _, _file, _) = stage();
        let long = vec![b' '; 300 * 1024];
        for text in [&b""[..], b"\n", b"{}\n", b"{\"Erase\":1}\n", &long] {
            let text = Cursor::new(text.to_vec());
            assert!(!serve(window.0.as_ref(), text, Vec::new()));
        }
        assert_eq!(window.0.done(), Vec::new());
        let request = Request::Restore {
            drive: stick("a", "Some", "Stick", 64 << 20).identity,
            label: "USB".to_string()
        };
        // One that is right, but too long.
        let mut line = serde_json::to_vec(&request).expect("text");
        line.extend(&long);
        line.push(b'\n');
        let line = Cursor::new(line);
        assert!(!serve(window.0.as_ref(), line, Vec::new()));
        assert_eq!(window.0.done(), Vec::new());
        // A process that dies has not written anything well.
        for text in [&b"{\"Done\":{\"Ok\""[..], b"{\"Done\":{\"Ok\":null}} "] {
            let answer = Cursor::new(text.to_vec());
            assert!(matches!(
                ask(&request, answer, Vec::new(), &Job::new()),
                Err(WriteError::Drive(DriveError::Failed(_)))
            ));
        }
    }
}
