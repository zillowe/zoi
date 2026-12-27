//! The applications that `packages({...})` lists as `flatpak:ID`.
//!
//! They come from Flathub only, and into the user's own installation, which
//! needs no rights. What an application keeps is never deleted.

use std::collections::BTreeSet;
use std::io::Write as _;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};

use crate::plan::Change;

/// Flathub's own file for Flatpak, with the key its applications are signed
/// with, so that it does not matter who answers for Flathub's address.
pub const FLATHUB_FILE: &str = include_str!("../../data/flathub.flatpakrepo");

/// Where Flathub is.
pub const FLATHUB: &str = "https://dl.flathub.org/repo";

/// What such an entry starts with.
const PREFIX: &str = "flatpak:";

/// An application Zoi installed because a file lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlatpakEntry {
    /// Its ID.
    pub id: String,
    /// The `home.lua` that listed it.
    pub by: PathBuf
}

/// The application the entry `entry` of `packages` is, if it is one.
#[must_use]
pub fn id_of(entry: &str) -> Option<&str> {
    entry.trim().strip_prefix(PREFIX).map(str::trim)
}

/// Refuses what is not the ID of an application, which might be an option
/// or another remote's.
fn check_id(id: &str) -> Result<()> {
    let is_fine = id.split('.').count() > 2
        && id.split('.').all(|part| {
            part.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
                && part
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "_-".contains(c))
        });
    if is_fine {
        return Ok(());
    }
    if id.contains('@') {
        bail!(
            "'{PREFIX}{id}': an application of Flatpak has the version \
             Flathub offers, and none can be asked for"
        );
    }
    bail!("'{id}' is not the ID of an application, such as org.gimp.GIMP")
}

/// `flatpak` with `args`, for what is read.
fn ask(args: &[&str]) -> Result<String> {
    let output = Command::new("flatpak")
        .args(args)
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .output()
        .context("Flatpak could not be asked")?;
    if !output.status.success() {
        bail!(
            "Flatpak: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Runs `flatpak` with `args`, which shows what it does.
fn tell(args: &[&str]) -> Result<()> {
    let status = Command::new("flatpak")
        .args(args)
        .stdin(Stdio::null())
        .status()
        .context("Flatpak could not be run")?;
    if !status.success() {
        bail!("`flatpak {}` failed ({status})", args.join(" "));
    }
    Ok(())
}

/// The IDs of the applications in the installation `place`.
fn installed(place: &str) -> Result<BTreeSet<String>> {
    let printed = ask(&["list", place, "--app", "--columns=application"])?;
    Ok(printed
        .lines()
        .map(|line| line.trim().to_string())
        .collect())
}

/// The user's remote that is Flathub, whatever its name. `None` when there
/// is none yet.
fn flathub() -> Result<Option<String>> {
    let printed = ask(&["remotes", "--user", "--columns=name,url,options"])?;
    let mut is_taken = false;
    for line in printed.lines() {
        let mut columns = line.split('\t').map(str::trim);
        let name = columns.next().unwrap_or_default();
        let url = columns.next().unwrap_or_default();
        let is_signed = !columns
            .next()
            .is_some_and(|options| options.contains("no-gpg-verify"));
        if url.trim_end_matches('/') == FLATHUB && is_signed {
            return Ok(Some(name.to_string()));
        }
        is_taken |= name == "flathub";
    }
    if is_taken {
        bail!(
            "Flatpak has a source called flathub that is not Flathub, or \
             whose applications are not checked: `flatpak remotes --user -d` \
             shows it"
        );
    }
    Ok(None)
}

/// Flathub's name for Flatpak, after it was set up if need be.
fn set_up_flathub() -> Result<String> {
    if let Some(name) = flathub()? {
        return Ok(name);
    }
    let mut file =
        tempfile::Builder::new().suffix(".flatpakrepo").tempfile()?;
    file.write_all(FLATHUB_FILE.as_bytes())?;
    file.flush()?;
    println!("Setting up Flathub for your Flatpak applications...");
    let path = file.path().to_string_lossy().into_owned();
    tell(&["remote-add", "--user", "--from", "flathub", &path])?;
    Ok("flathub".to_string())
}

/// What is done with the applications.
#[derive(Debug, Default)]
pub struct FlatpakPlan {
    /// The IDs of those that are installed.
    pub install: Vec<String>,
    /// The IDs of those that go.
    pub remove: Vec<String>,
    /// The IDs of those that are gone already.
    forget: Vec<String>,
    /// What cannot be done.
    pub problems: Vec<String>
}

/// Decides which of the applications `wanted` are installed, and which of
/// `gone`, which Zoi had installed, are removed. Nothing is changed.
#[must_use]
pub fn plan(wanted: &[&str], gone: &[&str]) -> FlatpakPlan {
    let mut plan = FlatpakPlan::default();
    if wanted.is_empty() && gone.is_empty() {
        return plan;
    }
    if !zoi_core::utils::command_exists("flatpak") {
        // Those that go went with it, or come back with it.
        if let [first, ..] = wanted {
            plan.problems.push(format!(
                "{PREFIX}{first}: there is no Flatpak here; install it with \
                 your system's package manager"
            ));
        }
        return plan;
    }
    let found =
        installed("--user").and_then(|own| Ok((installed("--system")?, own)));
    let (everyone, own) = match found {
        Ok(found) => found,
        Err(e) => {
            plan.problems.push(format!("{e:#}"));
            return plan;
        }
    };
    for id in wanted {
        if let Err(e) = check_id(id) {
            plan.problems.push(format!("{e:#}"));
        } else if !own.contains(*id)
            && !everyone.contains(*id)
            && !plan.install.iter().any(|other| other == id)
        {
            plan.install.push((*id).to_string());
        }
    }
    for id in gone {
        if own.contains(*id) {
            plan.remove.push((*id).to_string());
        } else {
            plan.forget.push((*id).to_string());
        }
    }
    plan
}

impl FlatpakPlan {
    /// What it does, for a person.
    #[must_use]
    pub fn changes(&self) -> Vec<Change> {
        let install = self.install.iter().map(|id| Change::add(id));
        let remove = self
            .remove
            .iter()
            .map(|id| Change::remove(&format!("{id} (its data stays)")));
        install.chain(remove).collect()
    }

    /// Puts what may be Zoi's doing once this was carried out, or was
    /// interrupted, into `entries` of the record, as declared by `file`.
    pub fn announce(
        &self,
        file: &std::path::Path,
        entries: &mut Vec<FlatpakEntry>
    ) {
        for id in &self.install {
            entries.retain(|entry| entry.id != *id);
            entries.push(FlatpakEntry {
                id: id.clone(),
                by: file.to_path_buf()
            });
        }
    }

    /// Installs those that are to be. One that fails is taken out of
    /// `entries`: if it is there later, the user installed it.
    ///
    /// # Errors
    ///
    /// Returns an error that names those that failed.
    pub fn install(&self, entries: &mut Vec<FlatpakEntry>) -> Result<()> {
        if self.install.is_empty() {
            return Ok(());
        }
        let mut problems = Vec::new();
        let remote = set_up_flathub().map_err(|e| {
            entries.retain(|entry| !self.install.contains(&entry.id));
            e.context("Flathub cannot be used")
        })?;
        for id in &self.install {
            println!("Installing {id} from Flathub...");
            if let Err(e) =
                tell(&["install", "-y", "--user", "--app", &remote, id])
            {
                entries.retain(|entry| entry.id != *id);
                problems.push(format!("{PREFIX}{id}: {e:#}"));
            }
        }
        if problems.is_empty() {
            return Ok(());
        }
        Err(anyhow!("{}", problems.join("\n")))
    }

    /// Removes those that go, but not what they keep, and takes them out of
    /// `entries`. Returns what failed.
    pub fn remove(&self, entries: &mut Vec<FlatpakEntry>) -> Vec<String> {
        entries.retain(|entry| !self.forget.contains(&entry.id));
        let mut problems = Vec::new();
        for id in &self.remove {
            match tell(&["uninstall", "-y", "--user", "--app", id]) {
                Ok(()) => entries.retain(|entry| entry.id != *id),
                Err(e) => problems.push(format!("{PREFIX}{id}: {e:#}"))
            }
        }
        problems
    }
}

/// What is an application.
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_ids_are_taken() {
        assert_eq!(id_of("flatpak:org.gimp.GIMP"), Some("org.gimp.GIMP"));
        assert_eq!(id_of("@core/flatpak"), None);
        for id in ["org.gimp.GIMP", "com.github.tchx84.Flatseal", "a.b._7z-x"] {
            assert!(check_id(id).is_ok(), "{id}");
        }
        for id in ["", "gimp", "--user", "org.x.-y", "org.x.Y//beta", "a..b"] {
            assert!(check_id(id).is_err(), "{id}");
        }
        let error = check_id("org.gimp.GIMP@3.0").expect_err("a version");
        assert!(error.to_string().contains("version"), "{error}");
    }
}
