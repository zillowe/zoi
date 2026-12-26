//! Something that takes a while: how far it is, and stopping it.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use serde::{Deserialize, Serialize};

/// What is being done.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize,
)]
pub enum Step {
    /// Getting ready: asking the server, or waiting for the password.
    #[default]
    Preparing,
    /// Downloading the image.
    Downloading,
    /// Comparing the image with its checksum.
    Checking,
    /// Writing the image to the drive.
    Writing,
    /// Reading the drive back.
    ReadingBack,
    /// The last things: telling the system, and ejecting.
    Finishing
}

/// How far a job is.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize,
)]
pub struct Progress {
    /// What is being done.
    pub step: Step,
    /// The bytes of this step that are done.
    pub done: u64,
    /// All its bytes; 0 when that is not known.
    pub total: u64
}

/// A job. Its clones are the same job: one does it, another watches it and
/// can stop it.
#[derive(Debug, Clone, Default)]
pub struct Job {
    /// How far it is.
    progress: Arc<Mutex<Progress>>,
    /// Whether it shall stop.
    stopped: Arc<AtomicBool>
}

impl Job {
    /// A new job.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Begins the step `step` with `total` bytes to do.
    pub fn begin(&self, step: Step, total: u64) {
        *self.lock() = Progress {
            step,
            done: 0,
            total
        };
    }

    /// Says how much of the step is done.
    pub fn done(&self, done: u64) {
        self.lock().done = done;
    }

    /// Says how much of the step is done, and of how much.
    pub fn done_of(&self, done: u64, total: u64) {
        let mut progress = self.lock();
        progress.done = done;
        progress.total = total;
    }

    /// How far it is.
    #[must_use]
    pub fn progress(&self) -> Progress {
        *self.lock()
    }

    /// Asks it to stop, which it does as soon as it safely can.
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::SeqCst);
    }

    /// Whether it was asked to stop.
    #[must_use]
    pub fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::SeqCst)
    }

    /// The progress, locked.
    fn lock(&self) -> std::sync::MutexGuard<'_, Progress> {
        self.progress.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
