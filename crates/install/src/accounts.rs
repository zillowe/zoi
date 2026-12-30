//! The users and groups packages bring, created before their files.
//!
//! A package names the accounts it needs in `usr/lib/sysusers.d`, and its
//! files (or those of another package) belong to them. They have to be there
//! when the files are placed: a set-group-ID program whose group is missing
//! would be installed without its rights. So before the first package of a
//! transaction is installed, the declarations of all of them are read out of
//! their archives and carried out ([`create_expected`]).
//!
//! A new system has no `/etc/passwd` yet, and the package that brings it may
//! come later. Its file is put there first, then, so that the accounts are
//! added to that one.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, PoisonError};

use anyhow::{Context as _, Result, anyhow};
use colored::Colorize;
use serde::{Deserialize, Serialize};
use tar::Archive;
use zoi_core::accounts::{self, Declaration};
use zoi_core::types::Scope;
use zoi_core::{sysroot, utils};
use zstd::stream::read::Decoder as ZstdDecoder;

/// Where packages declare accounts.
const DECLARATIONS: &str = "${usrroot}/usr/lib/sysusers.d/";

/// The account databases, with the mode each has.
const DATABASES: &[(&str, u32)] = &[
    ("${usrroot}/etc/passwd", 0o644),
    ("${usrroot}/etc/group", 0o644),
    ("${usrroot}/etc/shadow", 0o600),
    ("${usrroot}/etc/gshadow", 0o600)
];

/// The most bytes read of one of these files.
const LARGEST: u64 = 4 * 1024 * 1024;

/// The files of one archive that say which accounts there are.
#[derive(Clone)]
pub(crate) struct Source {
    /// The archive.
    archive: PathBuf,
    /// The files, as the manifest names them, with their digests.
    files: Vec<(String, String)>
}

/// The sources of the packages that are about to be installed, with the root
/// they go to.
static EXPECTED: Mutex<Vec<(Option<PathBuf>, Source)>> = Mutex::new(Vec::new());

/// What is read out of the archives, for `zoi helper create-accounts`.
#[derive(Default, Serialize, Deserialize)]
pub struct Input {
    /// The declarations.
    declarations: Vec<Declaration>,
    /// The first content of account databases, by their place.
    databases: Vec<(String, String)>
}

/// Whether the file `tracked` of a package says which accounts there are.
fn is_about_accounts(tracked: &str) -> bool {
    tracked.strip_prefix(DECLARATIONS).is_some_and(|name| {
        !name.contains('/')
            && Path::new(name).extension() == Some("conf".as_ref())
    }) || is_database(tracked)
}

/// The account databases, as manifests name them. They are configuration
/// files, also when the package that brings them does not say so: replacing
/// one would take every other account away.
pub(crate) fn databases() -> impl Iterator<Item = &'static str> {
    DATABASES.iter().map(|(path, _)| *path)
}

/// Whether the file `tracked` of a package is an account database.
pub(crate) fn is_database(tracked: &str) -> bool {
    databases().any(|path| path == tracked)
}

impl Source {
    /// The one of the archive at `archive`, which installs `files` (their
    /// name in the manifest and their digest). `None` when none of them is
    /// about accounts.
    pub(crate) fn of<'a>(
        archive: &Path,
        files: impl Iterator<Item = (&'a str, &'a str)>
    ) -> Option<Self> {
        let files: Vec<(String, String)> = files
            .filter(|(tracked, _)| is_about_accounts(tracked))
            .map(|(tracked, digest)| (tracked.to_string(), digest.to_string()))
            .collect();
        (!files.is_empty()).then(|| Self {
            archive: archive.to_path_buf(),
            files
        })
    }
}

/// Whether accounts are kept in files Zoi may change: on Linux only.
fn has_databases() -> bool {
    cfg!(target_os = "linux")
}

/// Remembers `source`, a package that is installed into the system soon.
pub(crate) fn expect(source: Source) {
    if has_databases() {
        EXPECTED
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((sysroot::get_sysroot(), source));
    }
}

/// Creates the accounts of the packages that are about to be installed (see
/// [`expect`]), once: the first package calls it, and the ones installed
/// beside it wait. What cannot be created is told; the files that need it
/// are then reported when they are placed.
///
/// # Errors
///
/// Returns an error if [`create_or_warn`] does.
pub(crate) fn create_expected() -> Result<()> {
    let mut expected = EXPECTED.lock().unwrap_or_else(PoisonError::into_inner);
    if expected.is_empty() {
        return Ok(());
    }
    let root = sysroot::get_sysroot();
    let sources: Vec<Source> = expected
        .drain(..)
        .filter(|(of, _)| *of == root)
        .map(|(_, source)| source)
        .collect();
    // Still locked: another package must not start before this is done.
    let created = create_or_warn(&sources);
    drop(expected);
    created
}

/// Creates the accounts `sources` declare, as root through the helper when
/// it is needed. That an archive cannot be read or the accounts not be
/// written is a warning.
///
/// # Errors
///
/// Returns an error if the helper cannot be had: also when another Zoi
/// changed the system's packages meanwhile, which is told only once and must
/// end this install.
pub(crate) fn create_or_warn(sources: &[Source]) -> Result<()> {
    if !has_databases() || sources.is_empty() {
        return Ok(());
    }
    let input = match to_create(sources) {
        Ok(Some(input)) => input,
        Ok(None) => return Ok(()),
        Err(e) => {
            warn(&e);
            return Ok(());
        }
    };
    let created = if utils::system_scope_needs_escalation(Scope::System) {
        let helper = zoi_core::process::root_helper("create-accounts")?;
        run_helper(helper, &input)
    } else {
        carry_out(&input)
    };
    if let Err(e) = created {
        warn(&e);
    }
    Ok(())
}

/// Says that the accounts could not be created.
fn warn(error: &anyhow::Error) {
    eprintln!(
        "{} the users and groups of the packages could not be created: \
         {error:#}",
        "Warning:".yellow()
    );
}

/// What `sources` declare. `None` when that would take a password and there
/// is nothing to do.
///
/// # Errors
///
/// Returns an error if an archive or a database cannot be read.
fn to_create(sources: &[Source]) -> Result<Option<Input>> {
    let input = read(sources)?;
    if !utils::system_scope_needs_escalation(Scope::System) {
        return Ok(Some(input));
    }
    let root = sysroot::apply_sysroot("/");
    let todo = accounts::missing(&root, &input.declarations)?;
    let nothing =
        todo.is_empty() && (is_there(&root) || input.databases.is_empty());
    Ok((!nothing).then_some(input))
}

/// Has `helper` carry out `input`.
///
/// # Errors
///
/// Returns an error if it fails.
fn run_helper(mut helper: Command, input: &Input) -> Result<()> {
    let mut file = tempfile::NamedTempFile::new()?;
    serde_json::to_writer(&mut file, input)?;
    file.flush()?;
    helper.arg("--input-json").arg(file.path());
    let status = zoi_core::screen::status(&mut helper)?;
    if zoi_core::process::helper_succeeded(status) {
        Ok(())
    } else {
        Err(anyhow!("the helper failed (see above)"))
    }
}

/// Whether the system under `root` has users already.
fn is_there(root: &Path) -> bool {
    fs::symlink_metadata(root.join("etc/passwd")).is_ok()
}

/// Creates the accounts of `input` in the system that is installed into.
/// Changes system files, so it runs as root.
///
/// # Errors
///
/// Returns an error if a database cannot be read or written.
pub fn carry_out(input: &Input) -> Result<()> {
    let _umask = zoi_core::umask::SystemUmask::hold();
    let root = sysroot::apply_sysroot("/");
    if !is_there(&root) {
        for (place, mode) in DATABASES {
            let Some((_, text)) =
                input.databases.iter().find(|(name, _)| name == place)
            else {
                continue;
            };
            let path = root.join(place.trim_start_matches("${usrroot}/"));
            if fs::symlink_metadata(&path).is_err() {
                zoi_core::atomic::write(&path, text, *mode)?;
            }
        }
    }
    let created = accounts::create(&root, &input.declarations)?;
    for problem in &created.problems {
        eprintln!("{} {problem}", "Warning:".yellow());
    }
    if zoi_core::screen::shows_details() && !created.is_empty() {
        for (what, names) in [
            ("users", &created.users),
            ("groups", &created.groups),
            ("members", &created.members)
        ] {
            if !names.is_empty() {
                println!(
                    "{} New {what}: {}",
                    "::".bold().blue(),
                    names.join(", ")
                );
            }
        }
    }
    Ok(())
}

/// Reads the files of `sources`. One that is installed already with the same
/// content is not looked for in its archive, which would be unpacked up to
/// it.
///
/// # Errors
///
/// Returns an error if an archive cannot be read, or a file in it is not the
/// one the manifest names.
fn read(sources: &[Source]) -> Result<Input> {
    let mut input = Input::default();
    let root = sysroot::apply_sysroot("/");
    let has_users = is_there(&root);
    for source in sources {
        let files: Vec<&(String, String)> = source
            .files
            .iter()
            .filter(|(tracked, _)| !(has_users && is_database(tracked)))
            .collect();
        let mut contents: HashMap<&str, Vec<u8>> = HashMap::new();
        let mut wanted: HashSet<&str> = HashSet::new();
        for (tracked, digest) in &files {
            let path = root.join(tracked.trim_start_matches("${usrroot}/"));
            match fs::read(path) {
                Ok(data)
                    if zoi_core::hash::bytes_match_digest(&data, digest) =>
                {
                    contents.insert(digest, data);
                }
                _ => {
                    wanted.insert(digest);
                }
            }
        }
        wanted.retain(|digest| !contents.contains_key(digest));
        if !wanted.is_empty() {
            read_pool(&source.archive, wanted, &mut contents).with_context(
                || format!("Failed to read {}", source.archive.display())
            )?;
        }
        for (tracked, digest) in files {
            let Some(data) = contents.get(digest.as_str()) else {
                return Err(anyhow!(
                    "{} has no {tracked}",
                    source.archive.display()
                ));
            };
            let text = String::from_utf8_lossy(data).into_owned();
            if let Some(file) = tracked.strip_prefix(DECLARATIONS) {
                input.declarations.push(Declaration {
                    file: file.to_string(),
                    text
                });
            } else {
                input.databases.push((tracked.clone(), text));
            }
        }
    }
    Ok(input)
}

/// Reads the objects `wanted` out of the pool of `archive` into `contents`,
/// and stops at the last one.
///
/// # Errors
///
/// Returns an error if the archive cannot be read, or an object is not what
/// its name says.
fn read_pool<'a>(
    archive: &Path,
    mut wanted: HashSet<&'a str>,
    contents: &mut HashMap<&'a str, Vec<u8>>
) -> Result<()> {
    let mut archive = Archive::new(ZstdDecoder::new(File::open(archive)?)?);
    for entry in archive.entries()? {
        let mut entry = entry?;
        let path = entry.path()?.into_owned();
        let Some(key) = crate::pkg_install::pool_entry_key(&path) else {
            continue;
        };
        let Some(digest) = wanted.take(key.as_str()) else {
            continue;
        };
        if entry.size() > LARGEST {
            return Err(anyhow!("{key} is too large"));
        }
        let mut data = Vec::new();
        entry.read_to_end(&mut data)?;
        if !zoi_core::hash::bytes_match_digest(&data, digest) {
            return Err(anyhow!("{key} is damaged"));
        }
        contents.insert(digest, data);
        if wanted.is_empty() {
            break;
        }
    }
    Ok(())
}

/// Whether the account database at `path` has every account of the package's
/// version `incoming` already. Then the package has nothing to add to it, and
/// it is not kept beside it.
pub(crate) fn has_all_accounts(path: &Path, incoming: &str) -> bool {
    let Ok(now) = fs::read_to_string(path) else {
        return false;
    };
    let names = |text: &'_ str| -> HashSet<String> {
        text.lines()
            .filter_map(|line| line.split_once(':'))
            .map(|(name, _)| name.to_string())
            .collect()
    };
    names(incoming).is_subset(&names(&now))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_these_files_are_about_accounts() {
        for (file, is) in [
            ("${usrroot}/usr/lib/sysusers.d/git.conf", true),
            ("${usrroot}/usr/lib/sysusers.d/git.conf.old", false),
            ("${usrroot}/usr/lib/sysusers.d/a/git.conf", false),
            ("${pkgstore}/usr/lib/sysusers.d/git.conf", false),
            ("${usrroot}/etc/passwd", true),
            ("${usrroot}/etc/passwd-", false)
        ] {
            assert_eq!(is_about_accounts(file), is, "{file}");
        }
    }

    #[test]
    fn a_database_with_more_accounts_has_them_all() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("passwd");
        assert!(!has_all_accounts(&path, "root:x:0:0::/root:/bin/sh\n"));
        fs::write(&path, "root:x:0:0::/root:/bin/sh\nme:x:1:1::/:/x\n")
            .expect("write");
        assert!(has_all_accounts(&path, "root:x:0:0::/root:/bin/bash\n"));
        assert!(!has_all_accounts(
            &path,
            "root:x:0:0::/:/x\nnew:x:2:2::/:/x"
        ));
    }
}
