//! The installation, run on a thread of its own with the installer
//! library ([`install::install`]), its progress sent to the window.
//!
//! Before installing, the same installation runs as a dry run with a sink
//! that only collects the stages: that is the checklist the progress page
//! shows, exactly the stages the real run goes through.

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};

use zoios_installer::cleanup::Opened;
use zoios_installer::config::{Credentials, InstallConfig};
use zoios_installer::distro::Distro;
use zoios_installer::install::{self, Options};
use zoios_installer::run::{Event, LOG_DIR, Progress, Runner};

/// What kind of log line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineKind {
    /// A stage begins (`:: Installing Parlex Linux`).
    Stage,
    /// A command runs (`$ zoi ...`), or a file is written or copied.
    Command,
    /// A note, or a line of a command's input.
    Note,
    /// What a command printed.
    Output
}

/// What the installation thread says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Message {
    /// The stages the installation goes through, in order.
    Expected(Vec<String>),
    /// Where the log is written.
    Log(PathBuf),
    /// A stage begins.
    Stage(String),
    /// A line for the log view.
    Line(LineKind, String),
    /// Something did not work, without stopping the installation.
    Warning(String),
    /// What it left open when it stopped, sent before [`Message::Done`].
    Opened(Opened),
    /// Closing what it left open is over: what is still open, and why that
    /// could not be closed.
    Closed(Opened, Result<(), String>),
    /// It is over: the log's path, and the recovery key it made, if any, or
    /// why it failed.
    Done(Option<PathBuf>, Result<Option<String>, String>)
}

/// Sends a runner's events to the window.
struct Sink(Sender<Message>);

impl Progress for Sink {
    fn event(&mut self, event: Event<'_>, dry_run: bool) {
        let message = match event {
            Event::Stage(stage) => {
                let _ = self.0.send(Message::Stage(stage.to_string()));
                Message::Line(LineKind::Stage, format!(":: {stage}"))
            }
            Event::Note(note) => {
                Message::Line(LineKind::Note, format!("   {note}"))
            }
            Event::Command(line) => Message::Line(
                LineKind::Command,
                format!(
                    "   {} {line}",
                    if dry_run { "would run" } else { "$" }
                )
            ),
            Event::Input(line) => {
                Message::Line(LineKind::Note, format!("     {line}"))
            }
            Event::Write(path, mode) => Message::Line(
                LineKind::Command,
                format!(
                    "   {} {} ({mode:o})",
                    if dry_run { "would write" } else { "write" },
                    path.display()
                )
            ),
            Event::Copy(from, to) => Message::Line(
                LineKind::Command,
                format!(
                    "   {} {} -> {}",
                    if dry_run { "would copy" } else { "copy" },
                    from.display(),
                    to.display()
                )
            ),
            Event::Output(line) => {
                Message::Line(LineKind::Output, format!("   {line}"))
            }
        };
        let _ = self.0.send(message);
    }

    fn captures_output(&self) -> bool {
        true
    }
}

/// Collects the stages of a dry run.
struct Stages(Sender<String>);

impl Progress for Stages {
    fn event(&mut self, event: Event<'_>, _dry_run: bool) {
        if let Event::Stage(stage) = event {
            let _ = self.0.send(stage.to_string());
        }
    }
}

/// What the installation needs.
#[derive(Debug, Clone)]
pub struct Job {
    /// The distribution.
    pub distro: Distro,
    /// Where its definition came from.
    pub distro_source: Option<PathBuf>,
    /// The configuration.
    pub config: InstallConfig,
    /// The credentials.
    pub credentials: Credentials,
    /// The installation's options.
    pub options: Options,
    /// Only show the steps.
    pub dry_run: bool
}

/// The stages `job` goes through, from a dry run of it (empty if the dry
/// run fails early).
#[must_use]
pub fn expected_stages(job: &Job) -> Vec<String> {
    let (sender, stages) = mpsc::channel();
    let mut runner =
        Runner::new(true, None).with_progress(Box::new(Stages(sender)));
    let _ = install::install(
        &mut runner,
        &job.distro,
        &job.config,
        &job.credentials,
        &job.options
    );
    drop(runner);
    stages.into_iter().collect()
}

/// Where the log is written.
fn log_dir(dry_run: bool) -> PathBuf {
    if zoi_core::utils::is_effective_root() && !dry_run {
        PathBuf::from(LOG_DIR)
    } else {
        std::env::temp_dir().join("zoios-installer")
    }
}

/// Closes what a stopped installation left `opened`, on a thread of its own
/// and with the same log; its messages arrive on the receiver.
#[must_use]
pub fn close(mut opened: Opened, dry_run: bool) -> Receiver<Message> {
    let (sender, messages) = mpsc::channel();
    std::thread::spawn(move || {
        let mut runner = Runner::new(dry_run, Some(&log_dir(dry_run)))
            .with_progress(Box::new(Sink(sender.clone())));
        let result = opened.close(&mut runner).map_err(|e| format!("{e:#}"));
        let _ = sender.send(Message::Closed(opened, result));
    });
    messages
}

/// Starts `job` on a thread of its own; its messages arrive on the
/// receiver.
#[must_use]
pub fn start(job: Job) -> Receiver<Message> {
    let (sender, messages) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = sender.send(Message::Expected(expected_stages(&job)));
        let mut runner = Runner::new(job.dry_run, Some(&log_dir(job.dry_run)))
            .with_progress(Box::new(Sink(sender.clone())));
        if let Some(path) = runner.log_path() {
            let _ = sender.send(Message::Log(path.to_path_buf()));
        }
        if let Some(path) = &job.distro_source {
            runner.log(&format!("distribution definition: {}", path.display()));
        }
        let result = install::install(
            &mut runner,
            &job.distro,
            &job.config,
            &job.credentials,
            &job.options
        )
        .map_err(|e| format!("{e:#}"));
        let log = runner.log_path().map(std::path::Path::to_path_buf);
        for warning in runner.warnings() {
            let _ = sender.send(Message::Warning(warning.clone()));
        }
        if result.is_err() {
            let _ = sender.send(Message::Opened(runner.opened()));
        }
        let _ = sender.send(Message::Done(log, result));
    });
    messages
}
