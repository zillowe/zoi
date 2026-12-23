//! Finding the installation's answers without `--config`: named on the live
//! system's kernel command line, or on a volume labelled [`LABEL`].
//!
//! - `zoios.config=<path or URL>` and `zoios.creds=<path or URL>` name the two
//!   files;
//! - without them, a volume labelled [`LABEL`] (a USB stick) holding
//!   `zoios-install.json`, and `zoios-credentials.json` beside it if there is
//!   one, is mounted read-only and read (as Anaconda reads a kickstart from
//!   `OEMDRV`);
//! - `zoios.drivers=` names a folder of drivers ([`crate::drivers`]) and
//!   `zoios.updates=` a newer installer ([`crate::updates`]);
//! - `zoios.silent` installs them without asking anything. A stick alone only
//!   fills in the answers: a machine is never erased because of what is plugged
//!   into it.

use std::path::{Path, PathBuf};

use crate::config::{CONFIG_FILE, CREDENTIALS_FILE};
use crate::run::Runner;

/// The volume label answers are looked for on.
pub const LABEL: &str = "ZOIOS-CFG";

/// Where that volume is mounted, read-only.
const MOUNT: &str = "/run/zoios-installer/answers";

/// The answers found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Answers {
    /// The configuration, a path or URL.
    pub config: String,
    /// The credentials, a path or URL.
    pub creds: Option<String>,
    /// Install without asking anything.
    pub silent: bool,
    /// Where they are from, for people.
    pub origin: String
}

/// The installer's options on a kernel command line.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BootOptions {
    /// `zoios.config=`.
    pub config: Option<String>,
    /// `zoios.creds=`.
    pub creds: Option<String>,
    /// `zoios.drivers=`.
    pub drivers: Option<String>,
    /// `zoios.updates=`.
    pub updates: Option<String>,
    /// `zoios.silent`.
    pub silent: bool
}

impl BootOptions {
    /// Reads them from the kernel command line `cmdline`; the last of a
    /// repeated option counts.
    #[must_use]
    pub fn parse(cmdline: &str) -> Self {
        let mut found = Self::default();
        for word in cmdline.split_whitespace() {
            let word = word.trim_matches('"');
            if let Some(value) = word.strip_prefix("zoios.config=") {
                found.config = Some(value.to_string());
            } else if let Some(value) = word.strip_prefix("zoios.creds=") {
                found.creds = Some(value.to_string());
            } else if let Some(value) = word.strip_prefix("zoios.drivers=") {
                found.drivers = Some(value.to_string());
            } else if let Some(value) = word.strip_prefix("zoios.updates=") {
                found.updates = Some(value.to_string());
            } else if matches!(word, "zoios.silent" | "zoios.silent=1") {
                found.silent = true;
            }
        }
        found.config = found.config.filter(|v| !v.is_empty());
        found.creds = found.creds.filter(|v| !v.is_empty());
        found.drivers = found.drivers.filter(|v| !v.is_empty());
        found.updates = found.updates.filter(|v| !v.is_empty());
        found
    }

    /// The running system's.
    #[must_use]
    pub fn running() -> Self {
        Self::parse(
            &std::fs::read_to_string("/proc/cmdline").unwrap_or_default()
        )
    }
}

/// The answers in the folder `dir`, if it holds a configuration.
fn in_folder(dir: &Path) -> Option<(String, Option<String>)> {
    let file = |name: &str| {
        let path = dir.join(name);
        path.is_file().then(|| path.to_string_lossy().into_owned())
    };
    Some((file(CONFIG_FILE)?, file(CREDENTIALS_FILE)))
}

/// Mounts the volume labelled [`LABEL`] read-only, unless it is mounted,
/// and returns where. `None` when there is none.
fn volume() -> Option<PathBuf> {
    let json = Runner::query(
        "lsblk",
        &["-J", "-l", "-o", "PATH,LABEL,FSTYPE,MOUNTPOINTS"]
    )
    .ok()?;
    let volume = crate::offline::parse_volumes(&json)
        .ok()?
        .into_iter()
        .find(|v| v.label.as_deref() == Some(LABEL))?;
    if let Some(point) = volume.mountpoints.iter().flatten().next() {
        return Some(PathBuf::from(point));
    }
    std::fs::create_dir_all(MOUNT).ok()?;
    Runner::query(
        "mount",
        &["-o", "ro,nosuid,nodev,noexec", &volume.path, MOUNT]
    )
    .ok()?;
    Some(PathBuf::from(MOUNT))
}

/// Puts the answers together from the boot options and the folder of the
/// labelled volume, which is looked for only when it is needed.
fn choose(
    boot: BootOptions,
    volume: impl FnOnce() -> Option<PathBuf>
) -> Option<Answers> {
    if let Some(config) = boot.config {
        return Some(Answers {
            config,
            creds: boot.creds,
            silent: boot.silent,
            origin: "the boot options".to_string()
        });
    }
    let (config, creds) = in_folder(&volume()?)?;
    Some(Answers {
        config,
        creds: boot.creds.or(creds),
        silent: boot.silent,
        origin: format!("the volume labelled {LABEL}")
    })
}

/// The answers this live system was started with, if any.
#[must_use]
pub fn find() -> Option<Answers> {
    choose(BootOptions::running(), volume)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn boot_options_name_the_answers() {
        let boot = BootOptions::parse(
            "quiet zoios.config=https://example.org/a.json zoios.silent \
             zoios.creds=/run/creds.json zoios.drivers=LABEL=ZOIOS-DRV \
             zoios.updates=/run/new"
        );
        assert_eq!(boot.config.as_deref(), Some("https://example.org/a.json"));
        assert_eq!(boot.creds.as_deref(), Some("/run/creds.json"));
        assert_eq!(boot.drivers.as_deref(), Some("LABEL=ZOIOS-DRV"));
        assert_eq!(boot.updates.as_deref(), Some("/run/new"));
        assert!(boot.silent);
        let none = BootOptions::parse("quiet zoios.config= zoios.drivers=");
        assert_eq!(none, BootOptions::default());
        let answers = choose(boot, || panic!("no volume is needed"))
            .expect("the boot options'");
        assert!(answers.silent);
    }

    #[test]
    fn a_labelled_volume_only_fills_in_the_answers() {
        let dir = tempfile::tempdir().expect("temporary directory");
        let path = dir.path().to_path_buf();
        let found = || choose(BootOptions::default(), || Some(path.clone()));
        assert_eq!(found(), None);
        std::fs::write(path.join(CONFIG_FILE), "{}").expect("written");
        let answers = found().expect("a configuration");
        assert!(!answers.silent);
        assert_eq!(answers.creds, None);
        std::fs::write(path.join(CREDENTIALS_FILE), "{}").expect("written");
        assert!(found().is_some_and(|a| a.creds.is_some()));
    }
}
