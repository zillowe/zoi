//! The helper's end of the conversation.

use std::fs::File;
use std::io::{self, BufReader};
use std::os::fd::AsFd as _;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use libflatpak::gio;
use libflatpak::prelude::*;
use nix::unistd::{dup2_stdin, dup2_stdout};

use crate::protocol::{Message, PULSE, Reply, Request, VERSION, receive, send};

/// How long cancelled work may take to end once nobody waits for it any
/// more.
const PATIENCE: Duration = Duration::from_mins(1);

/// The conversation with the Software Center.
pub(super) struct Channel {
    /// Where to say something.
    out: Arc<Mutex<File>>,
    /// The answers to what was asked.
    replies: Receiver<Reply>,
    /// Cancels the work.
    cancel: gio::Cancellable
}

/// Says `message`. When nobody hears it any more, the work is cancelled.
fn say(out: &Mutex<File>, cancel: &gio::Cancellable, message: &Message) {
    let mut out = out.lock().unwrap_or_else(PoisonError::into_inner);
    if send(&mut *out, message).is_err() {
        cancel.cancel();
    }
}

/// Hears what is said while the work is done, until the Software Center is
/// gone or says something that makes no sense: both cancel the work.
fn listen(
    mut from: BufReader<File>,
    replies: &Sender<Reply>,
    cancel: &gio::Cancellable
) {
    while let Ok(Some(reply)) = receive(&mut from) {
        if reply == Reply::Cancel {
            cancel.cancel();
        }
        // One that nobody asked for is never read.
        let _ = replies.send(reply);
    }
    cancel.cancel();
}

impl Channel {
    /// Takes over standard input and output, greets, and hears the request.
    ///
    /// The programs Flatpak starts, such as those that update the menus,
    /// print to standard output and must not be taken for the helper. So
    /// that leads to standard error from now on, and nothing is read from
    /// standard input.
    pub(super) fn open() -> io::Result<(Self, Request)> {
        let from = File::from(io::stdin().as_fd().try_clone_to_owned()?);
        let out = File::from(io::stdout().as_fd().try_clone_to_owned()?);
        dup2_stdin(File::open("/dev/null")?)?;
        dup2_stdout(io::stderr())?;

        let mut from = BufReader::new(from);
        let out = Arc::new(Mutex::new(out));
        let cancel = gio::Cancellable::new();
        say(&out, &cancel, &Message::Hello { protocol: VERSION });
        let request = receive(&mut from)?.ok_or_else(|| {
            io::Error::new(io::ErrorKind::UnexpectedEof, "nothing was asked")
        })?;

        let (tell, replies) = channel();
        let stop = cancel.clone();
        thread::spawn(move || {
            listen(from, &tell, &stop);
            // What waits for a reply gets none.
            drop(tell);
            thread::sleep(PATIENCE);
            std::process::exit(1);
        });
        let (pulse, stop) = (Arc::clone(&out), cancel.clone());
        thread::spawn(move || {
            loop {
                thread::sleep(Duration::from_secs(PULSE));
                say(&pulse, &stop, &Message::Alive);
            }
        });
        let opened = Self {
            out,
            replies,
            cancel
        };
        Ok((opened, request))
    }

    /// What cancels the work.
    pub(super) fn cancel(&self) -> &gio::Cancellable {
        &self.cancel
    }

    /// Says `message`.
    pub(super) fn say(&self, message: &Message) {
        say(&self.out, &self.cancel, message);
    }

    /// Asks `question`, and waits for the answer. When there is none, it is
    /// no.
    pub(super) fn ask(&self, question: &Message) -> bool {
        self.say(question);
        self.replies.recv().is_ok_and(|reply| reply == Reply::Go)
    }
}
