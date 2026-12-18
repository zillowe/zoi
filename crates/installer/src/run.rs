//! Running the installation's steps: commands and file writes, logged, or
//! only shown with `--dry-run`.
//!
//! Every change the installer makes to the machine goes through a
//! [`Runner`], so a dry run lists exactly what an installation would do, and
//! the log (`/var/log/zoios-installer/install.log`, copied into the installed
//! system) records it. Secrets passed on standard input are never logged.

use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, anyhow};
use colored::Colorize;

/// The directory the installation log is written to on the live system.
pub const LOG_DIR: &str = "/var/log/zoios-installer";

/// Runs, or with `dry_run` only shows, the installation's steps.
pub struct Runner {
    /// Show the steps without carrying them out.
    dry_run: bool,
    /// The log file, when one could be opened.
    log: Option<File>,
    /// Where the log is.
    log_path: Option<PathBuf>
}

/// Quotes `arg` for display, as a shell would need it.
fn shell_quote(arg: &str) -> String {
    if !arg.is_empty()
        && arg
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./=:,@+%".contains(c))
    {
        arg.to_string()
    } else {
        format!("'{}'", arg.replace('\'', r"'\''"))
    }
}

/// `program` and `args` as one shell-like line.
#[must_use]
pub fn command_line(program: &str, args: &[&str]) -> String {
    std::iter::once(program)
        .chain(args.iter().copied())
        .map(shell_quote)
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
            File::options().create(true).append(true).open(path).ok()
        });
        Self {
            dry_run,
            log_path: log.as_ref().and(log_path),
            log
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

    /// Writes `line` to the log only.
    pub fn log(&mut self, line: &str) {
        if let Some(log) = &mut self.log {
            let _ = writeln!(log, "{line}");
        }
    }

    /// Announces a stage of the installation.
    pub fn stage(&mut self, message: &str) {
        println!("{} {message}", "::".bold().blue());
        self.log(&format!(":: {message}"));
    }

    /// Prints and logs a note.
    pub fn note(&mut self, message: &str) {
        println!("   {message}");
        self.log(&format!("   {message}"));
    }

    /// Prints and logs the step about to run.
    fn announce(&mut self, line: &str) {
        let prefix = if self.dry_run { "would run" } else { "$" };
        println!("   {} {line}", prefix.dimmed());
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
            println!("     {}", line.dimmed());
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
        let line = command_line(program, args);
        self.announce(&line);
        if self.dry_run {
            return Ok(());
        }
        let mut command = Command::new(program);
        command.args(args);
        if stdin.is_some() {
            command.stdin(Stdio::piped());
        }
        let mut child = command
            .spawn()
            .with_context(|| format!("starting {program}"))?;
        if let (Some(secret), Some(mut pipe)) = (stdin, child.stdin.take()) {
            pipe.write_all(secret.as_bytes())?;
        }
        let status = child.wait()?;
        if status.success() {
            Ok(())
        } else {
            self.log(&format!("   failed: {status}"));
            Err(anyhow!("`{line}` failed ({status})"))
        }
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
        let verb = if self.dry_run { "would write" } else { "write" };
        println!("   {} {} ({mode:o})", verb.dimmed(), path.display());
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
        let verb = if self.dry_run { "would copy" } else { "copy" };
        println!(
            "   {} {} -> {}",
            verb.dimmed(),
            from.display(),
            to.display()
        );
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
        assert_eq!(command_line("echo", &["it's"]), r"echo 'it'\''s'");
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
}
