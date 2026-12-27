//! Running the installation's steps: commands and file writes, logged, or
//! only shown with `--dry-run`.
//!
//! Every change the installer makes to the machine goes through a
//! [`Runner`], so a dry run lists exactly what an installation would do, and
//! the log (`/var/log/zoios-installer/install.log`, copied into the installed
//! system) records it. Secrets passed on standard input are never logged, and
//! neither are the configuration's own commands, which may hold some
//! ([`Runner::run_unnamed`]).
//!
//! What a runner shows goes to a [`Progress`] sink: by default [`Terminal`],
//! which prints to standard output (and lets commands write to the
//! terminal); the graphical installer gives one of its own, which also
//! receives the commands' output ([`Progress::captures_output`]).

use std::fs::File;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;

use anyhow::{Context, Result, anyhow};
use colored::Colorize;

use crate::cleanup::Opened;

/// The directory the installation log is written to on the live system.
pub const LOG_DIR: &str = "/var/log/zoios-installer";

/// Something an installation shows while it runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event<'a> {
    /// A stage begins ([`Runner::stage`]).
    Stage(&'a str),
    /// A note about the current stage ([`Runner::note`]).
    Note(&'a str),
    /// A command is about to run (or, in a dry run, would): its line.
    Command(&'a str),
    /// A line of the (not secret) standard input a command is given.
    Input(&'a str),
    /// A file is written (or would be), with its permission bits.
    Write(&'a Path, u32),
    /// A file is copied (or would be).
    Copy(&'a Path, &'a Path),
    /// A line a command printed, when the sink captures output.
    Output(&'a str)
}

/// Where a [`Runner`] shows what it does.
pub trait Progress: Send {
    /// Shows `event`; `dry_run` is whether nothing is carried out.
    fn event(&mut self, event: Event<'_>, dry_run: bool);

    /// Whether commands' output is read and passed on as
    /// [`Event::Output`] (else it goes to the installer's own standard
    /// output and error, as on a terminal).
    fn captures_output(&self) -> bool {
        false
    }
}

/// The terminal: prints each event to standard output.
#[derive(Debug, Clone, Copy, Default)]
pub struct Terminal;

impl Progress for Terminal {
    fn event(&mut self, event: Event<'_>, dry_run: bool) {
        match event {
            Event::Stage(message) => {
                println!("{} {message}", "::".bold().blue());
            }
            Event::Note(message) => println!("   {message}"),
            Event::Command(line) => {
                let prefix = if dry_run { "would run" } else { "$" };
                println!("   {} {line}", prefix.dimmed());
            }
            Event::Input(line) => println!("     {}", line.dimmed()),
            Event::Write(path, mode) => {
                let verb = if dry_run { "would write" } else { "write" };
                println!("   {} {} ({mode:o})", verb.dimmed(), path.display());
            }
            Event::Copy(from, to) => {
                let verb = if dry_run { "would copy" } else { "copy" };
                println!(
                    "   {} {} -> {}",
                    verb.dimmed(),
                    from.display(),
                    to.display()
                );
            }
            Event::Output(line) => println!("{line}")
        }
    }
}

/// Runs, or with `dry_run` only shows, the installation's steps.
pub struct Runner {
    /// Show the steps without carrying them out.
    dry_run: bool,
    /// The log file, when one could be opened.
    log: Option<File>,
    /// Where the log is.
    log_path: Option<PathBuf>,
    /// The log on another machine, when the configuration names one.
    remote: Option<crate::remote_log::RemoteLog>,
    /// Environment variables for every command.
    environment: Vec<(&'static str, String)>,
    /// What the user has to see to when it is done.
    warnings: Vec<String>,
    /// What its commands left open.
    opened: Opened,
    /// Where what it does is shown.
    progress: Box<dyn Progress>
}

/// `program` and `args` as one shell-like line.
#[must_use]
pub fn command_line(program: &str, args: &[&str]) -> String {
    std::iter::once(program)
        .chain(args.iter().copied())
        .map(zoi_core::utils::shell_quote)
        .collect::<Vec<_>>()
        .join(" ")
}

impl Runner {
    /// A runner logging to `log_dir/install.log` (if it can be created).
    #[must_use]
    pub fn new(dry_run: bool, log_dir: Option<&Path>) -> Self {
        let log_path = log_dir.map(|d| d.join("install.log"));
        let log = log_path.as_ref().and_then(|path| {
            std::fs::create_dir_all(path.parent()?).ok()?;
            let mut options = File::options();
            options.create(true).append(true);
            // For root only: what the commands of a configuration print, or
            // where its files come from, is nobody else's business.
            #[cfg(unix)]
            std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
            let log = options.open(path).ok()?;
            // Also one that an older version left, which everybody may read.
            #[cfg(unix)]
            log.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(
                0o600
            ))
            .ok()?;
            Some(log)
        });
        Self {
            dry_run,
            log_path: log.as_ref().and(log_path),
            log,
            remote: None,
            environment: Vec::new(),
            warnings: Vec::new(),
            opened: Opened::default(),
            progress: Box::new(Terminal)
        }
    }

    /// This runner, showing what it does on `progress` instead of the
    /// terminal.
    #[must_use]
    pub fn with_progress(mut self, progress: Box<dyn Progress>) -> Self {
        self.progress = progress;
        self
    }

    /// A runner that shows and logs nothing, for steps taken while a screen
    /// is open.
    #[must_use]
    pub fn silent() -> Self {
        /// Shows nothing.
        struct Silent;

        impl Progress for Silent {
            fn event(&mut self, _: Event<'_>, _: bool) {}

            fn captures_output(&self) -> bool {
                true
            }
        }

        Self::new(false, None).with_progress(Box::new(Silent))
    }

    /// A runner that does nothing and does not show it, for what the steps
    /// return.
    #[must_use]
    pub fn silent_dry_run() -> Self {
        Self {
            dry_run: true,
            ..Self::silent()
        }
    }

    /// Whether this is a dry run.
    #[must_use]
    pub fn dry_run(&self) -> bool {
        self.dry_run
    }

    /// Where the log is, if there is one.
    #[must_use]
    pub fn log_path(&self) -> Option<&Path> {
        self.log_path.as_deref()
    }

    /// Sends the log to `server` too from now on (not in a dry run): see
    /// [`crate::remote_log`].
    pub fn log_to(&mut self, server: &str) {
        if !self.dry_run {
            self.remote = Some(crate::remote_log::RemoteLog::start(server));
        }
    }

    /// Gives every command from now on the environment variables `variables`
    /// as well.
    pub fn set_environment(&mut self, variables: Vec<(&'static str, String)>) {
        self.environment = variables;
    }

    /// Writes `line` to the log only.
    pub fn log(&mut self, line: &str) {
        if let Some(log) = &mut self.log {
            let _ = writeln!(log, "{line}");
        }
        if let Some(remote) = &self.remote {
            remote.send(line);
        }
    }

    /// Announces a stage of the installation.
    pub fn stage(&mut self, message: &str) {
        self.progress.event(Event::Stage(message), self.dry_run);
        self.log(&format!(":: {message}"));
    }

    /// Prints and logs a note.
    pub fn note(&mut self, message: &str) {
        self.progress.event(Event::Note(message), self.dry_run);
        self.log(&format!("   {message}"));
    }

    /// Prints and logs what did not work but does not stop the
    /// installation, and keeps it to be shown at the end.
    pub fn warn(&mut self, message: &str) {
        self.note(&format!("Warning: {message}"));
        self.warnings.push(message.to_string());
    }

    /// What did not work so far without stopping the installation.
    #[must_use]
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    /// What its commands left open so far, to be closed when the
    /// installation stops ([`Opened::close`]).
    #[must_use]
    pub fn opened(&self) -> Opened {
        self.opened.clone()
    }

    /// Notes that the partitions `nodes` were added to `disk` beside others.
    pub(crate) fn added_partitions(&mut self, disk: &str, nodes: Vec<String>) {
        if !self.dry_run {
            self.opened.note_partitions(disk, nodes);
        }
    }

    /// Prints and logs the step about to run.
    fn announce(&mut self, line: &str) {
        self.progress.event(Event::Command(line), self.dry_run);
        self.log(&format!("$ {line}"));
    }

    /// Runs `program` with `args`, its output going to the terminal (and the
    /// command to the log).
    ///
    /// # Errors
    ///
    /// Returns an error if it cannot be started or fails.
    pub fn run(&mut self, program: &str, args: &[&str]) -> Result<()> {
        self.run_inner(program, args, None)
    }

    /// Like [`Runner::run`], for a command of the configuration, which may
    /// hold a password or a token: only `name` (`custom command 2 of 3`) is
    /// shown, logged and in the error.
    ///
    /// # Errors
    ///
    /// Returns an error if it cannot be started or fails.
    pub fn run_unnamed(
        &mut self,
        name: &str,
        program: &str,
        args: &[&str]
    ) -> Result<()> {
        self.run_line(name, program, args, None)
    }

    /// Like [`Runner::run`], with `secret` on standard input (never shown or
    /// logged).
    ///
    /// # Errors
    ///
    /// Returns an error if it cannot be started or fails.
    pub fn run_with_secret(
        &mut self,
        program: &str,
        args: &[&str],
        secret: &str
    ) -> Result<()> {
        self.run_inner(program, args, Some(secret))
    }

    /// Like [`Runner::run`], with `input` (not secret, so it is shown and
    /// logged) on standard input.
    ///
    /// # Errors
    ///
    /// Returns an error if it cannot be started or fails.
    pub fn run_with_input(
        &mut self,
        program: &str,
        args: &[&str],
        input: &str
    ) -> Result<()> {
        for line in input.lines() {
            self.progress.event(Event::Input(line), self.dry_run);
            self.log(&format!("   < {line}"));
        }
        self.run_inner(program, args, Some(input))
    }

    /// Runs a step, feeding `stdin` if given.
    fn run_inner(
        &mut self,
        program: &str,
        args: &[&str],
        stdin: Option<&str>
    ) -> Result<()> {
        self.run_line(&command_line(program, args), program, args, stdin)?;
        if !self.dry_run {
            self.opened.note(program, args);
        }
        Ok(())
    }

    /// Runs a step shown as `line`, feeding `stdin` if given.
    fn run_line(
        &mut self,
        line: &str,
        program: &str,
        args: &[&str],
        stdin: Option<&str>
    ) -> Result<()> {
        self.announce(line);
        if self.dry_run {
            return Ok(());
        }
        let mut command = Command::new(program);
        command.args(args).envs(self.environment.clone());
        if stdin.is_some() {
            command.stdin(Stdio::piped());
        }
        let capture = self.progress.captures_output();
        if capture {
            command.stdout(Stdio::piped()).stderr(Stdio::piped());
        }
        let mut child = command
            .spawn()
            .with_context(|| format!("starting {program}"))?;
        // Read before writing standard input, so a command printing much
        // first cannot block on a full pipe.
        let lines = capture.then(|| {
            let (sender, lines) = mpsc::channel();
            forward_lines(child.stdout.take(), &sender);
            forward_lines(child.stderr.take(), &sender);
            lines
        });
        if let (Some(secret), Some(mut pipe)) = (stdin, child.stdin.take()) {
            pipe.write_all(secret.as_bytes())?;
        }
        // Until both pipes close.
        for line in lines.into_iter().flatten() {
            self.progress.event(Event::Output(&line), self.dry_run);
        }
        let status = child.wait()?;
        if status.success() {
            Ok(())
        } else {
            self.log(&format!("   failed: {status}"));
            Err(anyhow!("`{line}` failed ({status})"))
        }
    }

    /// Runs `program` with `args`, the environment variables `env` and
    /// `secret` on standard input, and returns what it prints, which is
    /// secret as well: only the command itself is shown and logged. Empty in
    /// a dry run.
    ///
    /// # Errors
    ///
    /// Returns an error if it cannot be started or fails, with what it
    /// printed on standard error.
    pub fn run_for_secret(
        &mut self,
        program: &str,
        args: &[&str],
        env: &[(&str, &str)],
        secret: &str
    ) -> Result<String> {
        let line = command_line(program, args);
        self.announce(&line);
        if self.dry_run {
            return Ok(String::new());
        }
        let mut child = Command::new(program)
            .args(args)
            .envs(env.iter().copied())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .with_context(|| format!("starting {program}"))?;
        if let Some(mut pipe) = child.stdin.take() {
            pipe.write_all(secret.as_bytes())?;
        }
        let output = child.wait_with_output()?;
        if !output.status.success() {
            self.log(&format!("   failed: {}", output.status));
            return Err(anyhow!(
                "`{line}` failed ({}): {}",
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        Ok(String::from_utf8(output.stdout)?)
    }

    /// Runs a command that only reads (`lsblk`, `blkid`), also in a dry
    /// run, and returns its standard output.
    ///
    /// # Errors
    ///
    /// Returns an error if it cannot be started or fails.
    pub fn query(program: &str, args: &[&str]) -> Result<String> {
        let output = Command::new(program)
            .args(args)
            .output()
            .with_context(|| format!("starting {program}"))?;
        if !output.status.success() {
            return Err(anyhow!(
                "`{}` failed: {}",
                command_line(program, args),
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    /// Runs a command that changes nothing, also in a dry run, with nothing
    /// on standard input, and returns what it printed and how it ended.
    ///
    /// # Errors
    ///
    /// Returns an error if it cannot be started.
    pub(crate) fn ask(
        &mut self,
        program: &str,
        args: &[&str]
    ) -> Result<std::process::Output> {
        self.announce(&command_line(program, args));
        Command::new(program)
            .args(args)
            .envs(self.environment.clone())
            .stdin(Stdio::null())
            .output()
            .with_context(|| format!("starting {program}"))
    }

    /// Writes `contents` to `path` with permission bits `mode`, creating its
    /// directory.
    ///
    /// # Errors
    ///
    /// Returns an error if it cannot be written.
    pub fn write(
        &mut self,
        path: &Path,
        contents: &str,
        mode: u32
    ) -> Result<()> {
        self.progress.event(Event::Write(path, mode), self.dry_run);
        self.log(&format!("write {} ({mode:o})", path.display()));
        if self.dry_run {
            return Ok(());
        }
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(path, contents)
            .with_context(|| format!("writing {}", path.display()))?;
        // The installer runs on Linux; elsewhere (it is built for every
        // platform with the workspace) the mode is only logged.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(
                path,
                std::fs::Permissions::from_mode(mode)
            )?;
        }
        Ok(())
    }

    /// Copies `from` to `to`, keeping its permission bits.
    ///
    /// # Errors
    ///
    /// Returns an error if it cannot be copied.
    pub fn copy(&mut self, from: &Path, to: &Path) -> Result<()> {
        self.progress.event(Event::Copy(from, to), self.dry_run);
        self.log(&format!("copy {} -> {}", from.display(), to.display()));
        if self.dry_run {
            return Ok(());
        }
        if let Some(dir) = to.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::copy(from, to)
            .with_context(|| format!("copying {}", from.display()))?;
        Ok(())
    }
}

/// Sends each line `pipe` gives to `sender`, from a thread of its own
/// (carriage returns, as progress bars print, also end a line).
fn forward_lines(
    pipe: Option<impl Read + Send + 'static>,
    sender: &mpsc::Sender<String>
) {
    let Some(pipe) = pipe else {
        return;
    };
    let sender = sender.clone();
    std::thread::spawn(move || {
        let mut reader = BufReader::new(pipe);
        let mut line = Vec::new();
        loop {
            line.clear();
            match reader.read_until(b'\n', &mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    let text = String::from_utf8_lossy(&line);
                    for part in text.split(['\r', '\n']) {
                        if !part.trim().is_empty()
                            && sender.send(part.to_string()).is_err()
                        {
                            return;
                        }
                    }
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_lines_quote_what_needs_it() {
        assert_eq!(
            command_line("mkfs.ext4", &["-L", "root", "/dev/vda2"]),
            "mkfs.ext4 -L root /dev/vda2"
        );
        assert_eq!(command_line("sh", &["-c", "a b"]), "sh -c 'a b'");
        assert_eq!(command_line("echo", &["it's"]), "echo \"it's\"");
    }

    #[test]
    fn a_dry_run_changes_nothing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut runner = Runner::new(true, Some(dir.path()));
        let target = dir.path().join("file");
        runner.write(&target, "x", 0o644).expect("write");
        runner.run("false", &[]).expect("not run");
        assert!(!target.exists());
        let log = std::fs::read_to_string(dir.path().join("install.log"))
            .expect("log");
        assert!(log.contains("$ false"), "{log}");
    }

    #[test]
    fn secrets_are_not_logged() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut runner = Runner::new(false, Some(dir.path()));
        runner
            .run_with_secret(
                "sh",
                &["-c", "read x; test \"${#x}\" = 7"],
                "hunter2\n"
            )
            .expect("runs");
        let log = std::fs::read_to_string(dir.path().join("install.log"))
            .expect("log");
        assert!(!log.contains("hunter2"), "{log}");
        assert!(runner.run("false", &[]).is_err());
    }

    /// Its mode is only for a file that is made.
    #[cfg(unix)]
    #[test]
    fn a_log_that_is_there_becomes_private() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("install.log");
        std::fs::write(&path, "before\n").expect("write");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644))
            .expect("chmod");
        Runner::new(false, Some(dir.path())).log("private");
        let mode = std::fs::metadata(&path).expect("log").permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        let log = std::fs::read_to_string(&path).expect("log");
        assert_eq!(log, "before\nprivate\n");
    }

    /// A command of the configuration may hold a token.
    #[cfg(unix)]
    #[test]
    fn unnamed_commands_and_the_log_are_private() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().expect("tempdir");
        let mut runner = Runner::new(false, Some(dir.path()));
        let error = runner
            .run_unnamed(
                "custom command 1 of 1",
                "sh",
                &["-c", "test hunter2 = x"]
            )
            .expect_err("it fails");
        let error = format!("{error:#}");
        assert!(error.contains("custom command 1 of 1"), "{error}");
        let path = dir.path().join("install.log");
        let log = std::fs::read_to_string(&path).expect("log");
        assert!(log.contains("$ custom command 1 of 1\n   failed"), "{log}");
        assert!(!log.contains("hunter2") && !error.contains("hunter2"));
        let mode = std::fs::metadata(&path).expect("meta").permissions();
        assert_eq!(mode.mode() & 0o777, 0o600);
    }

    /// Records what it is shown.
    struct Recorder(std::sync::Arc<std::sync::Mutex<Vec<String>>>);

    impl Progress for Recorder {
        fn event(&mut self, event: Event<'_>, dry_run: bool) {
            if let Ok(mut seen) = self.0.lock() {
                seen.push(format!("{event:?} {dry_run}"));
            }
        }

        fn captures_output(&self) -> bool {
            true
        }
    }

    #[test]
    fn a_progress_sink_sees_stages_commands_and_output() {
        let seen = std::sync::Arc::default();
        let mut runner = Runner::new(false, None)
            .with_progress(Box::new(Recorder(std::sync::Arc::clone(&seen))));
        runner.stage("Testing");
        runner
            .run("sh", &["-c", "echo out; echo err >&2"])
            .expect("runs");
        let seen = seen.lock().map(|s| s.join("\n")).unwrap_or_default();
        assert!(seen.contains("Stage(\"Testing\") false"), "{seen}");
        assert!(seen.contains("Command(\"sh -c 'echo out; echo err >&2'\")"));
        assert!(seen.contains("Output(\"out\")"), "{seen}");
        assert!(seen.contains("Output(\"err\")"), "{seen}");
    }
}
