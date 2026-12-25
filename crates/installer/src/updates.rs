//! A newer installer than the live system's, from a USB stick
//! (`--updates`, or `zoios.updates=` on the kernel command line): an
//! offline package set (see [`crate::offline`]) with it and Zoi. Zoi
//! verifies and installs them in the live system, and the installer starts
//! again as the new one.

use std::ffi::OsString;
use std::path::Path;

use anyhow::{Context, Result};

use crate::run::Runner;

/// Set for the installer started again, which does not look for updates.
const DONE: &str = "ZOIOS_INSTALLER_UPDATED";

/// The option naming the set.
const OPTION: &str = "--updates";

/// The arguments `args` without [`OPTION`] and its value.
fn without_option(args: impl Iterator<Item = OsString>) -> Vec<OsString> {
    let mut kept = Vec::new();
    let mut value = false;
    for arg in args {
        if std::mem::take(&mut value) {
            continue;
        }
        let text = arg.to_string_lossy();
        if text == OPTION {
            value = true;
        } else if !text.starts_with("--updates=") {
            kept.push(arg);
        }
    }
    kept
}

/// Installs the packages of the running installer from the set `spec` names
/// (a folder, or `LABEL=`), with `zoi`.
fn install(
    runner: &mut Runner,
    zoi: &str,
    spec: &str,
    name: &str
) -> Result<()> {
    let dir = crate::offline::resolve(runner, spec)?;
    runner.stage("Updating the installer");
    runner.run(
        zoi,
        &[
            "--yes",
            "--accept-advisory",
            "all",
            "--archives",
            &dir.to_string_lossy(),
            "update",
            "zoi",
            name
        ]
    )
}

/// Updates the running installer from the set `spec` names, or the one the
/// live system was started with, and starts it again. Returns when there
/// is nothing to do.
///
/// # Errors
///
/// Returns an error if the set does not verify, or the new installer does
/// not start.
pub fn apply(spec: Option<&str>, zoi: &str) -> Result<()> {
    if std::env::var_os(DONE).is_some() {
        return Ok(());
    }
    let boot = crate::answers::BootOptions::running().updates;
    let Some(spec) = spec.map(str::to_string).or(boot) else {
        return Ok(());
    };
    // As it was called: the update replaces the file it runs from.
    let program = std::env::args_os().next().context("this program")?;
    let name = Path::new(&program)
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    install(&mut Runner::new(false, None), zoi, &spec, &name)
        .context("updating the installer")?;
    let mut again = std::process::Command::new(&program);
    again
        .args(without_option(std::env::args_os().skip(1)))
        .env(DONE, "1");
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        Err(again.exec()).context("starting the new installer")
    }
    #[cfg(not(unix))]
    {
        let status = again.status().context("starting the new installer")?;
        std::process::exit(status.code().unwrap_or(1))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_new_installer_gets_the_other_arguments() {
        let args = ["--advanced", "--updates", "LABEL=NEW", "--dry-run"];
        let args = args.iter().map(OsString::from);
        assert_eq!(without_option(args), ["--advanced", "--dry-run"]);
        let args = ["--updates=/run/media/new", "--advanced"];
        let args = args.iter().map(OsString::from);
        assert_eq!(without_option(args), ["--advanced"]);
    }

    #[test]
    fn zoi_installs_the_update_from_the_set() {
        let dir = tempfile::tempdir().expect("dir");
        let mut runner = Runner::new(true, Some(dir.path()));
        install(&mut runner, "zoi", "LABEL=NEW/set", "zoios-installer")
            .expect("steps");
        let log = std::fs::read_to_string(dir.path().join("install.log"))
            .expect("log");
        assert!(log.contains("NEW/set update zoi zoios-installer"), "{log}");
    }
}
