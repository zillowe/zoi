//! Comparing a btrfs snapshot of `/` with another or the running system, and
//! getting single files back from it (`zoi system snapshot status`, `diff`
//! and `restore`).
//!
//! Only what a snapshot holds is looked at: another filesystem or subvolume
//! mounted in one of the two roots is left out. No symbolic link is followed,
//! as one in a snapshot leads into the running system.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{CString, OsStr, OsString};
use std::fs::{self, File, Metadata};
use std::io::{BufRead as _, BufReader, ErrorKind, Read as _};
use std::os::fd::{AsRawFd as _, OwnedFd};
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::{FileTypeExt as _, MetadataExt as _, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use nix::fcntl::{OFlag, open, openat, renameat};
use nix::libc;
use nix::sys::stat::{Mode, fstat, mkdirat};
use nix::unistd::{UnlinkatFlags, fsync, syncfs, unlinkat};

/// Zoi's own records: files in here belong together, so one alone is not
/// restored.
const ZOI_DATA: &str = "/var/lib/zoi";

/// How much of two files is compared at once.
const BLOCK: usize = 64 * 1024;

/// How something differs between two roots.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Difference {
    /// Only the second root has it.
    Added,
    /// Only the first root has it.
    Removed,
    /// Both have it, but not the same: `type`, `contents`, `mode`, `owner`
    /// and `attributes` (extended ones: `SELinux` labels, ACLs, file
    /// capabilities) say in what.
    Changed(Vec<&'static str>)
}

/// Something that is not the same in two roots.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    /// Its absolute path in both roots.
    pub path: PathBuf,
    /// How it differs.
    pub difference: Difference,
    /// Whether it is a directory (in the first root, if it is there). What
    /// is in an added or removed one is not listed.
    pub is_dir: bool
}

impl Change {
    /// Whether [`restore`] can bring back what the first root has.
    #[must_use]
    pub fn is_restorable(&self) -> bool {
        match self.difference {
            Difference::Added => false,
            Difference::Removed => true,
            Difference::Changed(_) => !self.is_dir
        }
    }
}

/// The absolute path `path` without its leading `/`.
///
/// # Errors
///
/// Returns an error if it is not absolute or has a `..` in it.
fn relative(path: &Path) -> Result<PathBuf> {
    if !path.is_absolute() {
        bail!("'{}' is not a whole path, from /", path.display());
    }
    let mut relative = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(name) => relative.push(name),
            Component::ParentDir => {
                bail!("'{}' has a '..' in it", path.display())
            }
            _ => {}
        }
    }
    Ok(relative)
}

/// What is at `path`, not following a link; `None` when nothing is.
fn look(path: &Path) -> Result<Option<Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(meta) => Ok(Some(meta)),
        Err(e)
            if matches!(
                e.kind(),
                ErrorKind::NotFound | ErrorKind::NotADirectory
            ) =>
        {
            Ok(None)
        }
        Err(e) => {
            Err(e).with_context(|| format!("Failed to read {}", path.display()))
        }
    }
}

/// Refuses `path` when a directory on the way to it from `root` is a link.
fn check_no_links(root: &Path, path: &Path) -> Result<()> {
    let mut current = root.to_path_buf();
    for name in path.parent().into_iter().flat_map(Path::components) {
        current.push(name);
        if look(&current)?.is_some_and(|meta| meta.is_symlink()) {
            bail!(
                "{} is a link: give the path it leads to instead",
                current.display()
            );
        }
    }
    Ok(())
}

/// The names in the directory at `path`; none when it is gone.
fn names(path: &Path) -> Result<Vec<OsString>> {
    let entries = match fs::read_dir(path) {
        Ok(entries) => entries,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => {
            return Err(e)
                .with_context(|| format!("Failed to read {}", path.display()));
        }
    };
    entries
        .map(|entry| Ok(entry?.file_name()))
        .collect::<std::io::Result<Vec<_>>>()
        .with_context(|| format!("Failed to read {}", path.display()))
}

/// Opens the regular file at `path`, never waiting for one that became a
/// pipe since.
fn open_file(path: &Path) -> Result<BufReader<File>> {
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .with_context(|| format!("Failed to open {}", path.display()))?;
    Ok(BufReader::with_capacity(BLOCK, file))
}

/// Whether the files at `old` and `new` have the same bytes in them.
fn same_bytes(old: &Path, new: &Path) -> Result<bool> {
    let (mut old, mut new) = (open_file(old)?, open_file(new)?);
    loop {
        let (left, right) = (old.fill_buf()?, new.fill_buf()?);
        let length = left.len().min(right.len());
        if length == 0 {
            return Ok(left.len() == right.len());
        }
        if left.get(..length) != right.get(..length) {
            return Ok(false);
        }
        old.consume(length);
        new.consume(length);
    }
}

/// Calls `read` with a buffer until what it returns the length of fits, first
/// with none to learn that. `None` when there is nothing to read: the
/// filesystem has no extended attributes, or it went meanwhile.
fn read_attribute(
    path: &Path,
    read: impl Fn(*mut u8, usize) -> isize
) -> Result<Option<Vec<u8>>> {
    use nix::errno::Errno;

    loop {
        let result =
            Errno::result(read(std::ptr::null_mut(), 0)).and_then(|length| {
                let mut value = vec![0; usize::try_from(length).unwrap_or(0)];
                if value.is_empty() {
                    return Ok(value);
                }
                let length =
                    Errno::result(read(value.as_mut_ptr(), value.len()))?;
                value.truncate(usize::try_from(length).unwrap_or(0));
                Ok(value)
            });
        match result {
            Ok(value) => return Ok(Some(value)),
            // It grew meanwhile.
            Err(Errno::ERANGE) => {}
            Err(Errno::ENODATA | Errno::ENOTSUP | Errno::ENOENT) => {
                return Ok(None);
            }
            Err(e) => {
                return Err(e).with_context(|| {
                    format!(
                        "Failed to read the attributes of {}",
                        path.display()
                    )
                });
            }
        }
    }
}

/// The extended attributes of what is at `path`, not following a link.
fn attributes(path: &Path) -> Result<BTreeMap<CString, Vec<u8>>> {
    let c_path = CString::new(path.as_os_str().as_bytes())?;
    let names = read_attribute(path, |buffer, size| {
        // SAFETY: The path ends with a NUL, and `buffer` has `size` bytes.
        unsafe { libc::llistxattr(c_path.as_ptr(), buffer.cast(), size) }
    })?;
    let mut found = BTreeMap::new();
    for name in names.unwrap_or_default().split(|byte| *byte == 0) {
        if name.is_empty() {
            continue;
        }
        let name = CString::new(name)?;
        let value = read_attribute(path, |buffer, size| {
            // SAFETY: As above; the name ends with a NUL, too.
            unsafe {
                libc::lgetxattr(
                    c_path.as_ptr(),
                    name.as_ptr(),
                    buffer.cast(),
                    size
                )
            }
        })?;
        if let Some(value) = value {
            found.insert(name, value);
        }
    }
    Ok(found)
}

/// In what the things at `old` and `new` differ.
fn differences(
    (old, old_meta): (&Path, &Metadata),
    (new, new_meta): (&Path, &Metadata)
) -> Result<Vec<&'static str>> {
    // A snapshot keeps the inode numbers and the time of the last change,
    // which no program can set: with both the same, nothing was touched.
    let version =
        |meta: &Metadata| (meta.ino(), meta.ctime(), meta.ctime_nsec());
    if version(old_meta) == version(new_meta) {
        return Ok(Vec::new());
    }
    let kind = old_meta.file_type();
    if kind != new_meta.file_type() {
        return Ok(vec!["type"]);
    }
    let same = if kind.is_file() {
        old_meta.len() == new_meta.len() && same_bytes(old, new)?
    } else if kind.is_symlink() {
        fs::read_link(old)? == fs::read_link(new)?
    } else if kind.is_block_device() || kind.is_char_device() {
        old_meta.rdev() == new_meta.rdev()
    } else {
        true
    };
    let mut found = Vec::new();
    if !same {
        found.push("contents");
    }
    if old_meta.mode() != new_meta.mode() {
        found.push("mode");
    }
    if (old_meta.uid(), old_meta.gid()) != (new_meta.uid(), new_meta.gid()) {
        found.push("owner");
    }
    if attributes(old)? != attributes(new)? {
        found.push("attributes");
    }
    Ok(found)
}

/// Two roots being compared.
struct Roots<'a> {
    /// The first root, and its device number.
    old: (&'a Path, u64),
    /// The second root, and its device number.
    new: (&'a Path, u64)
}

impl Roots<'_> {
    /// Adds what differs at `path` (relative), and below it, to `changes`.
    fn walk(&self, path: &Path, changes: &mut Vec<Change>) -> Result<()> {
        let old = self.old.0.join(path);
        let new = self.new.0.join(path);
        let (old_meta, new_meta) = (look(&old)?, look(&new)?);
        // Something mounted there, or a subvolume: not in a snapshot.
        let elsewhere = |meta: Option<&Metadata>, device: u64| {
            meta.is_some_and(|meta| meta.dev() != device)
        };
        if elsewhere(old_meta.as_ref(), self.old.1)
            || elsewhere(new_meta.as_ref(), self.new.1)
        {
            return Ok(());
        }
        let mut add = |difference, is_dir| {
            changes.push(Change {
                path: Path::new("/").join(path),
                difference,
                is_dir
            });
        };
        match (old_meta, new_meta) {
            (None, None) => {}
            (None, Some(meta)) => add(Difference::Added, meta.is_dir()),
            (Some(meta), None) => add(Difference::Removed, meta.is_dir()),
            (Some(old_meta), Some(new_meta)) => {
                let found = differences((&old, &old_meta), (&new, &new_meta));
                let found = match found {
                    Ok(found) => found,
                    // Deleted while it was looked at.
                    Err(_) if look(&new)?.is_none() => return Ok(()),
                    Err(e) => return Err(e)
                };
                if !found.is_empty() {
                    add(Difference::Changed(found), old_meta.is_dir());
                }
                if old_meta.is_dir() && new_meta.is_dir() {
                    let mut all: BTreeSet<OsString> =
                        names(&old)?.into_iter().collect();
                    all.extend(names(&new)?);
                    for name in all {
                        self.walk(&path.join(name), changes)?;
                    }
                }
            }
        }
        Ok(())
    }
}

/// What is not the same in the root at `new` as in the one at `old`, sorted
/// by path: at and below the absolute `paths`, or everywhere without any.
///
/// # Errors
///
/// Returns an error if a path is not absolute, leads through a link or is in
/// neither root, or something cannot be read.
pub fn compare(
    old: &Path,
    new: &Path,
    paths: &[PathBuf]
) -> Result<Vec<Change>> {
    let device = |root: &Path| -> Result<u64> {
        Ok(fs::symlink_metadata(root)
            .with_context(|| format!("Failed to read {}", root.display()))?
            .dev())
    };
    let roots = Roots {
        old: (old, device(old)?),
        new: (new, device(new)?)
    };
    let mut changes = Vec::new();
    if paths.is_empty() {
        roots.walk(Path::new(""), &mut changes)?;
    }
    for path in paths {
        let inside = relative(path)?;
        check_no_links(old, &inside)?;
        check_no_links(new, &inside)?;
        if look(&old.join(&inside))?.is_none()
            && look(&new.join(&inside))?.is_none()
        {
            bail!("There is no {} in either of the two", path.display());
        }
        roots.walk(&inside, &mut changes)?;
    }
    changes.sort_by(|a, b| a.path.cmp(&b.path));
    changes.dedup();
    Ok(changes)
}

/// The text of the file at the absolute `path` in `root`, to show: empty when
/// there is no such file, `None` when it is something else, not text or
/// longer than `limit` bytes.
///
/// # Errors
///
/// Returns an error if the path is not absolute or the file cannot be read.
pub fn text_of(root: &Path, path: &Path, limit: u64) -> Result<Option<String>> {
    let path = root.join(relative(path)?);
    let Some(meta) = look(&path)? else {
        return Ok(Some(String::new()));
    };
    if !meta.is_file() || meta.len() > limit {
        return Ok(None);
    }
    let mut bytes = Vec::new();
    open_file(&path)?.take(limit).read_to_end(&mut bytes)?;
    Ok(String::from_utf8(bytes).ok().filter(|t| !t.contains('\0')))
}

/// Opens the directory `path` below `root`. Nothing on the way can be a link
/// or on another filesystem or subvolume, even if it is replaced meanwhile.
fn open_dir(root: &Path, path: &Path) -> Result<OwnedFd> {
    let flags = OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_CLOEXEC;
    let mut dir = open(root, flags, Mode::empty())
        .with_context(|| format!("Failed to open {}", root.display()))?;
    let device = fstat(&dir)?.st_dev;
    let mut current = root.to_path_buf();
    for name in path {
        current.push(name);
        let next = openat(&dir, name, flags | OFlag::O_NOFOLLOW, Mode::empty())
            .with_context(|| {
                format!(
                    "{} is not a directory that can be opened",
                    current.display()
                )
            })?;
        if fstat(&next)?.st_dev != device {
            bail!("{} is not part of the snapshotted root", current.display());
        }
        dir = next;
    }
    Ok(dir)
}

/// The path `name` in the open directory `dir`, for other programs too. It
/// stays the same directory whatever is renamed.
fn path_in(dir: &OwnedFd, name: &OsStr) -> PathBuf {
    PathBuf::from(format!(
        "/proc/{}/fd/{}",
        std::process::id(),
        dir.as_raw_fd()
    ))
    .join(name)
}

/// Puts what `change` found in `snapshot` back in the root `live`, with its
/// owner, permissions, times, extended attributes and `SELinux` label.
///
/// It is copied beside its place first and then renamed, so what was there
/// is replaced in one step or not at all. A directory takes the place of
/// nothing but a missing one.
///
/// # Errors
///
/// Returns an error if it cannot be copied or put in its place, or is one of
/// Zoi's own records.
pub fn restore(snapshot: &Path, live: &Path, change: &Change) -> Result<()> {
    let path = relative(&change.path)?;
    let shown = change.path.display();
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        bail!("All of / is restored with 'zoi system snapshot rollback' only");
    };
    if Path::new("/").join(&path).starts_with(ZOI_DATA) {
        bail!(
            "{shown} is one of Zoi's records, which have to match the \
             installed packages: 'zoi system snapshot rollback' restores them"
        );
    }
    if !change.is_restorable() {
        bail!("{shown} cannot be restored on its own");
    }
    let from = open_dir(snapshot, parent)?;
    let to = open_dir(live, parent).with_context(|| {
        format!("There is no place for {shown}: restore its directory first")
    })?;

    // Only root can look into it: what is copied may be secret.
    let work = OsString::from(format!(".zoi-restore-{}", std::process::id()));
    mkdirat(&to, work.as_os_str(), Mode::S_IRWXU)
        .with_context(|| format!("Failed to write beside {shown}"))?;
    let result = copy_and_place(&from, &to, &work, name)
        .with_context(|| format!("Failed to restore {shown}"));
    if result.is_err() {
        let _ = fs::remove_dir_all(path_in(&to, &work));
    }
    result
}

/// Copies `name` from the directory `from` into `work` in the directory
/// `to`, renames it to its place in `to` and removes `work`. All of it is on
/// the disk then.
fn copy_and_place(
    from: &OwnedFd,
    to: &OwnedFd,
    work: &OsStr,
    name: &OsStr
) -> Result<()> {
    let work_dir = openat(
        to,
        work,
        OFlag::O_RDONLY
            | OFlag::O_DIRECTORY
            | OFlag::O_NOFOLLOW
            | OFlag::O_CLOEXEC,
        Mode::empty()
    )?;
    let copy = path_in(&work_dir, name);
    let output = Command::new("cp")
        .args(["--archive", "--reflink=auto", "--no-target-directory", "--"])
        .arg(path_in(from, name))
        .arg(&copy)
        .output()
        .context("Failed to run cp")?;
    if !output.status.success() {
        bail!("{}", String::from_utf8_lossy(&output.stderr).trim());
    }
    if fs::symlink_metadata(&copy)?.is_file() {
        open_file(&copy)?.get_ref().sync_all()?;
    } else {
        // A directory may have many files in it.
        syncfs(&work_dir)?;
    }
    renameat(&work_dir, name, to, name)?;
    unlinkat(to, work, UnlinkatFlags::RemoveDir)?;
    fsync(to).context("It is in its place, but may not last a power cut")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::{PermissionsExt as _, symlink};

    use super::*;

    /// A snapshot and a live root in a temporary directory.
    struct Fixture {
        /// The temporary directory.
        dir: tempfile::TempDir
    }

    impl Fixture {
        /// Both roots, each with an `/etc`.
        fn new() -> Self {
            let fixture = Self {
                dir: tempfile::tempdir().expect("tempdir")
            };
            for root in [fixture.old(), fixture.new_root()] {
                fs::create_dir_all(root.join("etc")).expect("mkdir");
            }
            fixture
        }

        /// The snapshot.
        fn old(&self) -> PathBuf {
            self.dir.path().join("snapshot")
        }

        /// The live root.
        fn new_root(&self) -> PathBuf {
            self.dir.path().join("live")
        }

        /// Writes `text` to `path` in the snapshot.
        fn in_snapshot(&self, path: &str, text: &str) {
            fs::write(self.old().join(path), text).expect("write");
        }

        /// Writes `text` to `path` in the live root.
        fn in_live(&self, path: &str, text: &str) {
            fs::write(self.new_root().join(path), text).expect("write");
        }

        /// The changes below `paths`.
        fn changes(&self, paths: &[&str]) -> Result<Vec<Change>> {
            let paths: Vec<PathBuf> = paths.iter().map(PathBuf::from).collect();
            compare(&self.old(), &self.new_root(), &paths)
        }

        /// Restores everything below `path` that can be.
        fn restore(&self, path: &str) -> Result<()> {
            for change in self.changes(&[path])? {
                if change.is_restorable() {
                    restore(&self.old(), &self.new_root(), &change)?;
                }
            }
            Ok(())
        }
    }

    /// A change of the file at `path`.
    fn change(path: &str, difference: Difference) -> Change {
        Change {
            path: path.into(),
            difference,
            is_dir: false
        }
    }

    #[test]
    fn every_kind_of_change_is_found() {
        let fixture = Fixture::new();
        let (old, new) = (fixture.old(), fixture.new_root());
        for name in ["same", "text", "mode"] {
            fixture.in_snapshot(&format!("etc/{name}"), "one");
            fixture.in_live(&format!("etc/{name}"), "one");
        }
        // As long as before: only the bytes tell.
        fixture.in_live("etc/text", "two");
        fs::set_permissions(
            new.join("etc/mode"),
            fs::Permissions::from_mode(0o600)
        )
        .expect("chmod");
        fs::set_permissions(
            old.join("etc/mode"),
            fs::Permissions::from_mode(0o640)
        )
        .expect("chmod");
        symlink("a", old.join("etc/link")).expect("link");
        symlink("b", new.join("etc/link")).expect("link");
        symlink("a", old.join("etc/kind")).expect("link");
        fixture.in_live("etc/kind", "a");
        fixture.in_live("etc/new", "x");
        fs::create_dir(old.join("etc/gone")).expect("mkdir");
        fixture.in_snapshot("etc/gone/file", "x");

        let changed = |what| Difference::Changed(vec![what]);
        let expected = [
            Change {
                is_dir: true,
                ..change("/etc/gone", Difference::Removed)
            },
            change("/etc/kind", changed("type")),
            change("/etc/link", changed("contents")),
            change("/etc/mode", changed("mode")),
            change("/etc/new", Difference::Added),
            change("/etc/text", changed("contents"))
        ];
        assert_eq!(fixture.changes(&[]).expect("compare"), expected);
        assert_eq!(
            fixture.changes(&["/etc/new", "/etc/new"]).expect("compare"),
            [change("/etc/new", Difference::Added)]
        );
    }

    #[test]
    fn only_text_is_shown() {
        let fixture = Fixture::new();
        fixture.in_snapshot("etc/conf", "a\n");
        fixture.in_snapshot("etc/binary", "a\0b");
        symlink("conf", fixture.old().join("etc/link")).expect("link");
        let text = |path: &str, limit| {
            text_of(&fixture.old(), Path::new(path), limit).expect("read")
        };
        assert_eq!(text("/etc/conf", 10).as_deref(), Some("a\n"));
        assert_eq!(text("/etc/conf", 1), None);
        assert_eq!(text("/etc/none", 10).as_deref(), Some(""));
        assert_eq!(text("/etc/binary", 10), None);
        assert_eq!(text("/etc/link", 10), None);
    }

    #[test]
    fn paths_that_lead_elsewhere_are_refused() {
        let fixture = Fixture::new();
        let outside = fixture.dir.path().join("outside");
        fs::create_dir(&outside).expect("mkdir");
        fs::write(outside.join("file"), "x").expect("write");
        symlink(&outside, fixture.old().join("link")).expect("link");
        for path in [
            "etc",
            "/etc/../../outside/file",
            "/link/file",
            "/etc/missing"
        ] {
            assert!(fixture.changes(&[path]).is_err(), "{path}");
        }

        // Also when it becomes a link after the comparison.
        let found = change("/link/file", Difference::Removed);
        let (old, new) = (fixture.old(), fixture.new_root());
        assert!(restore(&old, &new, &found).is_err());
        fs::remove_file(old.join("link")).expect("rm");
        fs::create_dir(old.join("link")).expect("mkdir");
        fixture.in_snapshot("link/file", "y");
        symlink(&outside, new.join("link")).expect("link");
        assert!(restore(&old, &new, &found).is_err());
        assert_eq!(
            fs::read_to_string(outside.join("file")).expect("read"),
            "x"
        );
        let up = change("/../outside/file", Difference::Removed);
        assert!(restore(&old, &new, &up).is_err());
    }

    #[test]
    fn zoi_records_and_the_whole_root_are_not_restored() {
        let fixture = Fixture::new();
        for root in [fixture.old(), fixture.new_root()] {
            fs::create_dir_all(root.join("var/lib/zoi")).expect("mkdir");
        }
        fixture.in_snapshot("var/lib/zoi/record", "x");
        assert!(fixture.restore("/var/lib/zoi").is_err());
        assert!(!fixture.new_root().join("var/lib/zoi/record").exists());
        let root = Change {
            is_dir: true,
            ..change("/", Difference::Removed)
        };
        assert!(restore(&fixture.old(), &fixture.new_root(), &root).is_err());
    }

    #[test]
    fn files_come_back_as_they_were() {
        let fixture = Fixture::new();
        let (old, new) = (fixture.old(), fixture.new_root());
        fixture.in_snapshot("etc/conf", "before");
        fs::set_permissions(
            old.join("etc/conf"),
            fs::Permissions::from_mode(0o640)
        )
        .expect("chmod");
        fixture.in_live("etc/conf", "after");
        fixture.in_live("etc/mine", "stays");
        fs::create_dir(old.join("etc/gone")).expect("mkdir");
        fixture.in_snapshot("etc/gone/file", "x");
        symlink("conf", old.join("etc/link")).expect("link");

        fixture.restore("/etc").expect("restore");
        assert_eq!(
            fs::read_to_string(new.join("etc/conf")).expect("read"),
            "before"
        );
        let mode = fs::metadata(new.join("etc/conf")).expect("meta").mode();
        assert_eq!(mode & 0o7777, 0o640);
        assert!(new.join("etc/gone/file").is_file());
        assert_eq!(
            fs::read_link(new.join("etc/link")).expect("link"),
            Path::new("conf")
        );
        // What is only in the live root stays, and nothing else is left.
        assert_eq!(
            fixture.changes(&[]).expect("compare"),
            [change("/etc/mine", Difference::Added)]
        );
    }

    /// Gives `path` the extended attribute `user.test`; whether its
    /// filesystem has such.
    fn set_attribute(path: &Path, value: &str) -> bool {
        let path =
            CString::new(path.as_os_str().as_bytes()).expect("no NUL in it");
        // SAFETY: Both strings end with a NUL, and the length is the value's.
        let result = unsafe {
            libc::lsetxattr(
                path.as_ptr(),
                c"user.test".as_ptr(),
                value.as_ptr().cast(),
                value.len(),
                0
            )
        };
        result == 0
    }

    /// `SELinux` labels and ACLs are such attributes.
    #[test]
    fn a_changed_attribute_is_found_and_restored() {
        let fixture = Fixture::new();
        for name in ["other", "gone", "same"] {
            fixture.in_snapshot(&format!("etc/{name}"), "x");
            fixture.in_live(&format!("etc/{name}"), "x");
            let old = fixture.old().join("etc").join(name);
            if !set_attribute(&old, "before") {
                eprintln!("skipped: no extended attributes here");
                return;
            }
        }
        let live = fixture.new_root().join("etc");
        assert!(set_attribute(&live.join("other"), "after"));
        assert!(set_attribute(&live.join("same"), "before"));
        let changed = || Difference::Changed(vec!["attributes"]);
        assert_eq!(
            fixture.changes(&[]).expect("compare"),
            [
                change("/etc/gone", changed()),
                change("/etc/other", changed())
            ]
        );
        fixture.restore("/etc").expect("restore");
        assert_eq!(fixture.changes(&[]).expect("compare"), []);
        let attributes = attributes(&live.join("gone")).expect("read");
        assert_eq!(
            attributes.get(c"user.test").map(Vec::as_slice),
            Some(b"before".as_slice())
        );
    }

    #[test]
    fn a_failed_restore_leaves_the_file_there() {
        let fixture = Fixture::new();
        // A file cannot take the place of a directory with things in it.
        fixture.in_snapshot("etc/x", "file");
        fs::create_dir(fixture.new_root().join("etc/x")).expect("mkdir");
        fixture.in_live("etc/x/data", "x");
        assert!(fixture.restore("/etc/x").is_err());
        assert_eq!(
            names(&fixture.new_root().join("etc")).expect("names"),
            ["x"]
        );
        assert!(fixture.new_root().join("etc/x/data").is_file());
    }
}
