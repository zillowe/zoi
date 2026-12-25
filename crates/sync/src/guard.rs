//! What a sync checks and holds before it replaces a registry on disk: the
//! signature and age of the state a server offers, and the lock that keeps
//! two syncs out of the same database directory.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Result, anyhow};
use colored::Colorize;
use git2::{Oid, Repository};
use zoi_core::pgp::sequoia_openpgp::parse::Parse;
use zoi_core::pgp::sequoia_openpgp::serialize::MarshalInto;
use zoi_core::pgp::sequoia_openpgp::{Cert, Packet, PacketPile};
use zoi_core::{pgp, utils as core_utils};

/// The lock file of a database directory.
pub(crate) const LOCK_FILE: &str = ".sync.lock";

/// How long a sync waits for another one, unless `ZOI_LOCK_TIMEOUT` says
/// otherwise.
const LOCK_TIMEOUT_SECS: u64 = 600;

/// A registry state a sync refused, because of its signature or its age.
/// Fetching the same state in another way does not change the answer.
#[derive(Debug)]
pub(crate) struct RefusedState(String);

impl RefusedState {
    /// The error refusing a state because of `reason`.
    pub(crate) fn error(reason: String) -> anyhow::Error {
        anyhow::Error::new(Self(reason))
    }

    /// The error refusing a state older than the copy on disk, as `detail`
    /// tells.
    pub(crate) fn older(detail: &str) -> anyhow::Error {
        Self::error(format!(
            "The registry state offered is older than the one accepted before \
             ({detail}). Keeping the copy on disk. If the registry really \
             went back, accept its state with '--force'."
        ))
    }
}

impl std::fmt::Display for RefusedState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for RefusedState {}

/// What a fetched registry state must pass before it replaces the copy on
/// disk.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Acceptance<'a> {
    /// The keys it must be signed by; empty for a registry without
    /// authorities.
    pub(crate) authorities: &'a [String],
    /// Accept a state older than the copy on disk.
    pub(crate) allow_older: bool
}

/// Checks that commit `fetched` may replace `current` in `repo`: it is
/// signed by an authority, and not older than `current`.
///
/// # Errors
///
/// Returns a [`RefusedState`] when it may not.
pub(crate) fn accept_commit(
    repo: &Repository,
    current: Oid,
    fetched: Oid,
    check: Acceptance,
    verbose: bool
) -> Result<()> {
    crate::verify_commit(repo, fetched, check.authorities, verbose)
        .map_err(|e| RefusedState::error(e.to_string()))?;
    if check.allow_older
        || current == fetched
        || repo.graph_descendant_of(fetched, current).unwrap_or(false)
    {
        return Ok(());
    }
    if repo.graph_descendant_of(current, fetched).unwrap_or(false) {
        return Err(RefusedState::older(&format!(
            "commit {fetched} comes before {current}"
        )));
    }
    // The history was rewritten, or the clone is too shallow to tell: the
    // committer's dates decide.
    let committed = |oid: Oid| -> Result<i64> {
        Ok(repo.find_commit(oid)?.committer().when().seconds())
    };
    if committed(fetched)? < committed(current)? {
        return Err(RefusedState::older(&format!(
            "commit {fetched} was made before {current}"
        )));
    }
    Ok(())
}

/// When `data` was signed by one of `certs`, from the detached `signature`:
/// the newest of its signatures that verifies. Each is checked on its own,
/// so a signature somebody else added does not count.
pub(crate) fn signed_at(
    data: &[u8],
    signature: &[u8],
    certs: &[Cert]
) -> Option<SystemTime> {
    let pile = PacketPile::from_bytes(signature).ok()?;
    pile.descendants()
        .filter_map(|packet| {
            let Packet::Signature(made) = packet else {
                return None;
            };
            let time = made.signature_creation_time()?;
            let alone = MarshalInto::to_vec(packet).ok()?;
            pgp::verify_trusted_signature_bytes(data, &alone, certs.to_vec())
                .ok()?;
            Some(time)
        })
        .max()
}

/// How much older than the signature of a snapshot a commit with other
/// recipes can be, as commits are made while a snapshot is.
const SNAPSHOT_LAG_SECS: i64 = 24 * 60 * 60;

/// `time` in seconds since the Unix epoch.
pub(crate) fn seconds(time: SystemTime) -> Option<i64> {
    let since = time.duration_since(SystemTime::UNIX_EPOCH).ok()?;
    i64::try_from(since.as_secs()).ok()
}

/// When the commit checked out in `dir` was made; `None` when `dir` is not a
/// clone of Zoi's own.
pub(crate) fn committed_at(dir: &Path) -> Option<i64> {
    if dir.is_symlink() || !dir.join(".git").exists() {
        return None;
    }
    let repo = Repository::open(dir).ok()?;
    let commit = repo.head().ok()?.peel_to_commit().ok()?;
    Some(commit.committer().when().seconds())
}

/// When the snapshot at `artifact` was signed, with its signature next to it,
/// by one of `authorities`; `None` when it was not.
fn snapshot_signed_at(artifact: &Path, authorities: &[String]) -> Option<i64> {
    if authorities.is_empty() {
        return None;
    }
    let data = fs::read(artifact).ok()?;
    let signature = fs::read(crate::zrepo::signature_path(artifact)).ok()?;
    let certs = pgp::get_certs_by_name_or_fingerprint(authorities).ok()?;
    seconds(signed_at(&data, &signature, &certs)?)
}

/// When the registry state at `tree` was made: its commit, or the signature
/// of the snapshot at `artifact` it was unpacked from. `None` when nothing
/// tells.
pub(crate) fn state_made_at(
    tree: &Path,
    artifact: &Path,
    authorities: &[String]
) -> Option<i64> {
    if tree.is_symlink() || !tree.exists() {
        return None;
    }
    if tree.join(".git").exists() {
        return committed_at(tree);
    }
    snapshot_signed_at(artifact, authorities)
}

/// Checks that the verified clone at `clone` may replace the registry at
/// `tree`, which was unpacked from the snapshot at `artifact`: a snapshot is
/// signed after its commit was made, so a commit from long before it, with
/// other recipes, is an older state.
///
/// # Errors
///
/// Returns a [`RefusedState`] when it may not.
pub(crate) fn accept_clone(
    clone: &Path,
    tree: &Path,
    artifact: &Path,
    check: Acceptance
) -> Result<()> {
    if check.allow_older
        || tree.is_symlink()
        || !tree.exists()
        || tree.join(".git").exists()
    {
        return Ok(());
    }
    let (Some(offered), Some(accepted)) = (
        committed_at(clone),
        snapshot_signed_at(artifact, check.authorities)
    ) else {
        return Ok(());
    };
    if offered.saturating_add(SNAPSHOT_LAG_SECS) >= accepted
        || recipes(clone) == recipes(tree)
    {
        return Ok(());
    }
    Err(RefusedState::older(
        "its commit was made before the snapshot on disk"
    ))
}

/// The recipes and advisories in the registry at `root`, by path.
fn recipes(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    walkdir::WalkDir::new(root)
        .into_iter()
        .filter_map(std::result::Result::ok)
        .filter(|entry| {
            let name = entry.file_name().to_string_lossy();
            entry.file_type().is_file()
                && (name.ends_with(".pkg.lua") || name.ends_with(".sec.yaml"))
        })
        .filter_map(|entry| {
            let path = entry.path().strip_prefix(root).ok()?.to_path_buf();
            Some((path, fs::read(entry.path()).ok()?))
        })
        .collect()
}

/// `path` with `suffix` appended to its file name. Unlike
/// `Path::with_extension`, nothing is replaced: registry handles may
/// contain dots, and `a.x` and `a.y` must not share a path.
pub(crate) fn appended(path: &Path, suffix: &str) -> PathBuf {
    let mut name: OsString = path.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

/// The lock on a database directory, released when dropped.
pub(crate) struct SyncLock {
    /// The locked file; `None` where the directory cannot be locked.
    _file: Option<fs::File>
}

/// How long to wait for another sync.
fn lock_timeout() -> Duration {
    Duration::from_secs(
        std::env::var("ZOI_LOCK_TIMEOUT")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(LOCK_TIMEOUT_SECS)
    )
}

/// Locks the database directory `db_root` against other syncs, waiting for
/// one that is running. It is not the store lock: a sync does not wait for
/// a long install.
///
/// # Errors
///
/// Returns an error if another sync still runs after the timeout.
pub(crate) fn lock_db(db_root: &Path) -> Result<SyncLock> {
    let path = db_root.join(LOCK_FILE);
    let open = || {
        fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
    };
    let _ = fs::create_dir_all(db_root);
    let file = open().or_else(|_| {
        // `protect_db` leaves the directory read-only between syncs.
        let _ = core_utils::set_path_writable(db_root);
        open()
    });
    // A directory that cannot be written is not changed by a sync either.
    let Ok(file) = file else {
        return Ok(SyncLock { _file: None });
    };
    let start = Instant::now();
    let timeout = lock_timeout();
    let mut told = false;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(SyncLock { _file: Some(file) }),
            // A filesystem without locks.
            Err(fs::TryLockError::Error(_)) => {
                return Ok(SyncLock { _file: None });
            }
            Err(fs::TryLockError::WouldBlock) => {}
        }
        if start.elapsed() >= timeout {
            return Err(anyhow!(
                "Another 'zoi sync' is running on {}. Wait for it to finish, \
                 then try again.",
                db_root.display()
            ));
        }
        if !told {
            eprintln!(
                "{} Waiting for another 'zoi sync' to finish...",
                "::".bold().yellow()
            );
            told = true;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dotted_handles_do_not_share_a_path() {
        let root = Path::new("db");
        assert_ne!(
            appended(&root.join("a.x"), ".zoi-git"),
            appended(&root.join("a.y"), ".zoi-git")
        );
    }

    #[test]
    fn recipes_are_compared_without_what_only_one_transport_has() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (clone, tree) = (dir.path().join("clone"), dir.path().join("tree"));
        for root in [&clone, &tree] {
            fs::create_dir_all(root.join("core/a")).expect("a directory");
            fs::write(root.join("core/a/a.pkg.lua"), "1").expect("a recipe");
        }
        fs::write(tree.join("packages.json"), "{}").expect("an index");
        assert_eq!(recipes(&clone), recipes(&tree));
        fs::write(clone.join("core/a/a.pkg.lua"), "2").expect("a recipe");
        assert_ne!(recipes(&clone), recipes(&tree));
    }

    #[test]
    fn a_commit_from_long_before_the_snapshot_on_disk_is_refused() {
        use zoi_core::pgp::sequoia_openpgp::cert::CertBuilder;

        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        pgp::set_pgp_dir_override(Some(root.join("keys")));
        let (cert, _) = CertBuilder::general_purpose(["<clone@test>"])
            .generate()
            .expect("certificate");
        let public = MarshalInto::to_vec(&cert.armored()).expect("public key");
        pgp::add_key_from_bytes(&public, "clone", true).expect("keyring");
        let secret = root.join("secret.asc");
        let private =
            MarshalInto::to_vec(&cert.as_tsk().armored()).expect("tsk");
        fs::write(&secret, private).expect("secret key");
        let artifact = root.join("r.zrepo");
        fs::write(&artifact, "a snapshot").expect("snapshot");
        pgp::sign_detached(
            &artifact,
            &crate::zrepo::signature_path(&artifact),
            &secret.to_string_lossy()
        )
        .expect("signature");

        let (clone, tree) = (root.join("clone"), root.join("tree"));
        for at in [&clone, &tree] {
            fs::create_dir(at).expect("a directory");
            fs::write(at.join("a.pkg.lua"), "1").expect("a recipe");
        }
        let repo = Repository::init(&clone).expect("a repository");
        let commit = |time: i64| {
            let who = git2::Signature::new(
                "t",
                "t@example.invalid",
                &git2::Time::new(time, 0)
            )
            .expect("a name");
            let files = repo.index().expect("index").write_tree();
            let files = repo.find_tree(files.expect("a tree")).expect("tree");
            repo.set_head_detached(
                repo.commit(None, &who, &who, "c", &files, &[])
                    .expect("a commit")
            )
            .expect("checked out");
        };
        let authorities = [cert.fingerprint().to_hex()];
        let check = Acceptance {
            authorities: &authorities,
            allow_older: false
        };
        let accept =
            |check: Acceptance| accept_clone(&clone, &tree, &artifact, check);

        commit(1_000_000);
        accept(check).expect("the same recipes, signed again since");
        fs::write(clone.join("a.pkg.lua"), "0").expect("a recipe");
        let error = accept(check).expect_err("an older state");
        assert!(error.is::<RefusedState>(), "{error:#}");
        accept(Acceptance {
            allow_older: true,
            ..check
        })
        .expect("forced");
        commit(4_000_000_000);
        accept(check).expect("a newer state");
        assert_eq!(committed_at(&clone), Some(4_000_000_000));
        pgp::set_pgp_dir_override(None);
    }

    #[test]
    fn a_locked_directory_can_be_locked_again_once_released() {
        let dir = tempfile::tempdir().expect("tempdir");
        let held = lock_db(dir.path()).expect("first lock");
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(dir.path().join(LOCK_FILE))
            .expect("lock file");
        assert!(file.try_lock().is_err(), "the directory is locked");
        drop(held);
        assert!(file.try_lock().is_ok(), "and released again");
    }
}
