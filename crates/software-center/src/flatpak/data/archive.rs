//! A copy of a folder in a file, and bringing it back.
//!
//! The file is a tar archive packed with zstd: first what it says of itself
//! ([`ABOUT`]), then the content of the folder below [`INSIDE`]. It can come
//! from anywhere, so nothing in it leads out of the folder it is unpacked to,
//! and there is no more in it than it says.

use std::cell::Cell;
use std::fs::{self, File, OpenOptions, Permissions};
use std::io::{self, ErrorKind, Read};
use std::os::unix::fs::{
    MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _, symlink
};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use anyhow::{Context as _, Result, bail, ensure};
use nix::fcntl::{AT_FDCWD, OFlag, RenameFlags, renameat2};
use serde::Deserialize;
use tar::EntryType;
use zoi_core::progress::{self, Cancel, Event, Phase};

use super::{FORMAT, Label};
use crate::flatpak::is_id;
use crate::process::{Cancelled, Said, Stopper};

/// The name of what a copy says of itself.
const ABOUT: &str = "zoi-flatpak-data.json";

/// What the content of the folder is below.
const INSIDE: &str = "data";

/// What is not kept: applications can do without it.
const CACHE: &str = "cache";

/// The most bytes that a copy can say of itself.
const MOST_ABOUT: u64 = 64 * 1024;

/// The most bytes that a name and all around a file take.
const AROUND: u64 = 16 * 1024;

/// Said of a file that is something else.
const NO_COPY: &str = "This is no copy of the data of a Flatpak application \
                       that Zoi's Software Center made.";

/// Said of a copy that is not whole.
const DAMAGED: &str = "The copy is damaged, so nothing was changed.";

/// Said when something was changed while it was read.
const MOVED: &str =
    "Something in it was changed while it was copied. Try it again.";

/// How far it is, and whether to go on.
struct Far<'a> {
    /// The bytes of all.
    whole: u64,
    /// The bytes that are done.
    done: Cell<u64>,
    /// The part of a hundred that was told last.
    told: Cell<Option<u8>>,
    /// Cancels it.
    stopper: &'a Stopper,
    /// Is told how far it is.
    say: &'a (dyn Fn(Said) + Sync)
}

impl<'a> Far<'a> {
    /// The start of `whole` bytes.
    fn new(
        whole: u64,
        stopper: &'a Stopper,
        say: &'a (dyn Fn(Said) + Sync)
    ) -> Self {
        let far = Self {
            whole,
            done: Cell::new(0),
            told: Cell::new(None),
            stopper,
            say
        };
        far.tell(Cancel::Now);
        far
    }

    /// Tells how far it is, if that is news.
    fn tell(&self, cancel: Cancel) {
        let part = self
            .done
            .get()
            .saturating_mul(100)
            .checked_div(self.whole)
            .and_then(|part| u8::try_from(part.min(100)).ok());
        if part == self.told.get() && cancel == Cancel::Now && part.is_some() {
            return;
        }
        self.told.set(part);
        (self.say)(Said::Progress(progress::Line {
            event: Event::Phase {
                phase: Phase::Other,
                cancel
            },
            percent: part
        }));
    }

    /// Fails once it is cancelled.
    fn check(&self) -> Result<()> {
        if self.stopper.is_asked() {
            return Err(Cancelled.into());
        }
        Ok(())
    }

    /// The last look at that: it cannot be cancelled from then on.
    fn close(&self) -> Result<()> {
        self.tell(Cancel::No);
        self.check()
    }
}

/// Reads something and counts it.
struct Counted<'a, 'b, R> {
    /// What is read.
    from: R,
    /// The bytes that were read of it.
    read: u64,
    /// How far all of it is.
    far: &'a Far<'b>
}

impl<R: Read> Read for Counted<'_, '_, R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.far.check().map_err(io::Error::other)?;
        let count = self.from.read(buffer)?;
        let more = u64::try_from(count).unwrap_or_default();
        self.read += more;
        self.far.done.set(self.far.done.get() + more);
        self.far.tell(Cancel::Now);
        Ok(count)
    }
}

/// `result`, which is only that it was cancelled if it was.
fn unless_cancelled<T>(result: Result<T>, stopper: &Stopper) -> Result<T> {
    if result.is_err() && stopper.is_asked() {
        return Err(Cancelled.into());
    }
    result
}

// MARK: keeping

/// What something in the folder is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// A folder.
    Folder,
    /// A file with that many bytes.
    File(u64),
    /// A link.
    Link
}

/// All that is in `root` but its cache, by where it is there: a folder comes
/// before what is in it. Sockets and the like are nothing that can be kept.
fn walk(root: &Path) -> Result<Vec<(PathBuf, Kind)>> {
    let mut all = Vec::new();
    let mut open = vec![PathBuf::new()];
    while let Some(folder) = open.pop() {
        let place = root.join(&folder);
        let not_read = || format!("{} cannot be read", place.display());
        for entry in fs::read_dir(&place).with_context(not_read)? {
            let entry = entry.with_context(not_read)?;
            let path = folder.join(entry.file_name());
            if path == Path::new(CACHE) {
                continue;
            }
            // Of a link it is about the link.
            let meta = entry.metadata().with_context(not_read)?;
            let kind = if meta.is_dir() {
                open.push(path.clone());
                Kind::Folder
            } else if meta.is_file() {
                Kind::File(meta.len())
            } else if meta.is_symlink() {
                Kind::Link
            } else {
                continue;
            };
            all.push((path, kind));
        }
    }
    Ok(all)
}

/// The head of something in the archive, as `meta` has it.
fn head(kind: EntryType, meta: &fs::Metadata, bytes: u64) -> tar::Header {
    let mut head = tar::Header::new_gnu();
    head.set_entry_type(kind);
    head.set_mode(meta.mode() & 0o777);
    head.set_mtime(u64::try_from(meta.mtime()).unwrap_or_default());
    head.set_size(bytes);
    head
}

/// Adds the `kind` of thing at `path` in `root` to `archive`.
fn add<W: io::Write>(
    archive: &mut tar::Builder<W>,
    root: &Path,
    path: &Path,
    kind: Kind,
    far: &Far<'_>
) -> Result<()> {
    let place = root.join(path);
    let name = Path::new(INSIDE).join(path);
    let meta = fs::symlink_metadata(&place)?;
    match kind {
        Kind::Folder => {
            ensure!(meta.is_dir(), MOVED);
            let mut head = head(EntryType::Directory, &meta, 0);
            archive.append_data(&mut head, name, io::empty())?;
        }
        Kind::Link => {
            ensure!(meta.is_symlink(), MOVED);
            let target = fs::read_link(&place)?;
            let mut head = head(EntryType::Symlink, &meta, 0);
            archive.append_link(&mut head, name, target)?;
        }
        Kind::File(bytes) => {
            let file = OpenOptions::new()
                .read(true)
                .custom_flags(OFlag::O_NOFOLLOW.bits())
                .open(&place)?;
            let meta = file.metadata()?;
            ensure!(meta.is_file() && meta.len() == bytes, MOVED);
            let mut head = head(EntryType::Regular, &meta, bytes);
            let mut from = Counted {
                from: file.take(bytes),
                read: 0,
                far
            };
            archive.append_data(&mut head, name, &mut from)?;
            ensure!(from.read == bytes, MOVED);
        }
    }
    Ok(())
}

/// Makes a copy of the folder `home` as the file `to`, which says `label` of
/// itself. `still` is asked at the end whether it may be used.
pub(super) fn keep(
    home: &Path,
    to: &Path,
    label: &Label,
    stopper: &Stopper,
    say: &(dyn Fn(Said) + Sync),
    still: &dyn Fn() -> Result<()>
) -> Result<()> {
    let name = to.file_name().context("The copy needs a name.")?;
    let folder = to.parent().context("This is no place for a file.")?;
    let folder = fs::canonicalize(folder)
        .with_context(|| format!("{} is not there", folder.display()))?;
    let root = fs::canonicalize(home)?;
    ensure!(
        !folder.starts_with(&root),
        "The copy cannot be in the folder that it is a copy of."
    );
    let all = walk(&root)?;
    let label = Label {
        bytes: all
            .iter()
            .map(|(_, kind)| match kind {
                Kind::File(bytes) => *bytes,
                _ => 0
            })
            .sum(),
        count: u64::try_from(all.len())?,
        ..label.clone()
    };
    let far = Far::new(label.bytes, stopper, say);
    let made = || -> Result<()> {
        // Only the user can read it, and it only gets its name when it is
        // whole.
        let file =
            tempfile::NamedTempFile::new_in(&folder).with_context(|| {
                format!("Nothing can be written to {}", folder.display())
            })?;
        let mut packed = zstd::stream::write::Encoder::new(file, 3)?;
        packed.include_checksum(true)?;
        let mut archive = tar::Builder::new(packed);
        let about = serde_json::to_vec(&label)?;
        let mut head = head(EntryType::Regular, &fs::metadata(&root)?, 0);
        head.set_mode(0o600);
        head.set_size(u64::try_from(about.len())?);
        archive.append_data(&mut head, ABOUT, about.as_slice())?;
        for (path, kind) in &all {
            far.check()?;
            add(&mut archive, &root, path, *kind, &far).with_context(|| {
                format!("{} was not copied", path.display())
            })?;
        }
        let file = archive.into_inner()?.finish()?;
        still()?;
        file.as_file().sync_all()?;
        far.close()?;
        file.persist(folder.join(name))?;
        Ok(())
    };
    unless_cancelled(made(), stopper)
}

// MARK: bringing back

/// What is in the copy `path`, of which no more than `most` bytes are read.
fn open(
    path: &Path,
    most: u64
) -> Result<tar::Archive<io::Take<impl Read + use<>>>> {
    let file = OpenOptions::new()
        .read(true)
        // It does not wait for somebody to write to a pipe.
        .custom_flags(OFlag::O_NONBLOCK.bits())
        .open(path)
        .with_context(|| format!("{} cannot be read", path.display()))?;
    ensure!(file.metadata()?.is_file(), NO_COPY);
    let unpacked = zstd::stream::read::Decoder::new(file)?;
    Ok(tar::Archive::new(unpacked.take(most)))
}

/// The version of a copy, however it goes on.
#[derive(Deserialize)]
struct Format {
    /// It.
    format: u32
}

/// Reads what a copy says of itself from the start of `entries`.
fn read_about<R: Read>(entries: &mut tar::Entries<'_, R>) -> Result<Label> {
    let first = entries.next().context(NO_COPY)?.context(NO_COPY)?;
    ensure!(*first.path_bytes() == *ABOUT.as_bytes(), NO_COPY);
    let mut text = String::new();
    first
        .take(MOST_ABOUT)
        .read_to_string(&mut text)
        .context(NO_COPY)?;
    let Format { format } = serde_json::from_str(&text).context(NO_COPY)?;
    ensure!(
        format <= FORMAT,
        "A newer Zoi made this copy. Update Zoi to use it."
    );
    let label: Label = serde_json::from_str(&text).context(NO_COPY)?;
    ensure!(is_id(&label.id), NO_COPY);
    Ok(label)
}

/// What the copy `path` says of itself.
pub(super) fn read_label(path: &Path) -> Result<Label> {
    let mut archive = open(path, MOST_ABOUT + AROUND)?;
    read_about(&mut archive.entries()?)
}

/// Where something called `name` in a copy goes in the folder; `None` if that
/// is not in it.
fn inside(name: &Path) -> Option<&Path> {
    let path = name.strip_prefix(INSIDE).ok()?;
    let is_inside = path.components().next().is_some()
        && path.components().all(|c| matches!(c, Component::Normal(_)));
    is_inside.then_some(path)
}

/// Unpacks the copy `from`, which says `label` of itself, to the empty folder
/// `root`.
fn unpack(
    from: &Path,
    root: &Path,
    label: &Label,
    far: &Far<'_>
) -> Result<()> {
    let around = label.count.saturating_add(2).saturating_mul(AROUND);
    let most = label
        .bytes
        .saturating_add(around)
        .saturating_add(MOST_ABOUT);
    let mut archive = open(from, most)?;
    let mut entries = archive.entries()?;
    read_about(&mut entries)?;
    let (mut bytes, mut count) = (0_u64, 0_u64);
    let mut folders = Vec::new();
    let mut links = Vec::new();
    for entry in entries {
        far.check()?;
        let mut entry = entry.context(DAMAGED)?;
        let name = entry.path().context(DAMAGED)?.into_owned();
        let to = root.join(inside(&name).context(DAMAGED)?);
        let mode = entry.header().mode().context(DAMAGED)? & 0o777;
        count += 1;
        ensure!(count <= label.count, DAMAGED);
        match entry.header().entry_type() {
            EntryType::Directory => {
                fs::create_dir(&to)?;
                fs::set_permissions(&to, Permissions::from_mode(0o700))?;
                folders.push((to, mode));
            }
            EntryType::Regular => {
                let size = entry.size();
                bytes = bytes.saturating_add(size);
                ensure!(bytes <= label.bytes, DAMAGED);
                let seconds = entry.header().mtime().context(DAMAGED)?;
                let mut file = OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(&to)?;
                let mut content = Counted {
                    from: &mut entry,
                    read: 0,
                    far
                };
                io::copy(&mut content, &mut file)?;
                ensure!(content.read == size, DAMAGED);
                file.set_permissions(Permissions::from_mode(mode))?;
                let changed =
                    UNIX_EPOCH.checked_add(Duration::from_secs(seconds));
                file.set_modified(changed.context(DAMAGED)?)?;
            }
            EntryType::Symlink => {
                let target = entry.link_name().context(DAMAGED)?;
                links.push((to, target.context(DAMAGED)?.into_owned()));
            }
            _ => bail!(DAMAGED)
        }
    }
    ensure!(bytes == label.bytes && count == label.count, DAMAGED);
    // The checksum is at its end.
    io::copy(&mut archive.into_inner(), &mut io::sink()).context(DAMAGED)?;
    // Last, so nothing is written through a link.
    for (at, target) in links {
        symlink(target, at)?;
    }
    // What is in a folder comes after it, and may not be written to then.
    for (folder, mode) in folders.into_iter().rev() {
        fs::set_permissions(folder, Permissions::from_mode(mode))?;
    }
    Ok(())
}

/// Puts the copy `from`, which says `label` of itself, in the place of what
/// that application has in `dir`. `still` is asked directly before that
/// whether it may be done.
pub(super) fn bring(
    from: &Path,
    dir: &Path,
    label: &Label,
    stopper: &Stopper,
    say: &(dyn Fn(Said) + Sync),
    still: &dyn Fn() -> Result<()>
) -> Result<()> {
    let own = dir.join(&label.id);
    let is_there = match fs::symlink_metadata(&own) {
        Err(e) if e.kind() == ErrorKind::NotFound => false,
        meta => {
            ensure!(meta?.is_dir(), "{} is no folder.", own.display());
            true
        }
    };
    fs::create_dir_all(dir)?;
    // No ID begins like that, so Flatpak does not see it.
    let prefix = format!(".zoi-{}-", label.id);
    forget_rests(dir, &prefix);
    let new = tempfile::Builder::new().prefix(&prefix).tempdir_in(dir)?;
    let far = Far::new(label.bytes, stopper, say);
    let folder = File::open(dir)?;
    let unpacked = unpack(from, new.path(), label, &far).and_then(|()| {
        still()?;
        // All of it is on the disk before what was there goes.
        nix::unistd::syncfs(&folder)?;
        far.close()
    });
    if unpacked.is_err() {
        let _ = delete_all(new.path());
    }
    unless_cancelled(unpacked, stopper)?;
    // At once: there is always one of the two, and a whole one.
    let how = if is_there {
        RenameFlags::RENAME_EXCHANGE
    } else {
        RenameFlags::RENAME_NOREPLACE
    };
    if let Err(e) = renameat2(AT_FDCWD, new.path(), AT_FDCWD, &own, how) {
        let _ = delete_all(new.path());
        return Err(anyhow::Error::from(e).context(
            "The data could not be put in its place, so nothing was changed"
        ));
    }
    let old = new.keep();
    folder.sync_all()?;
    if is_there {
        delete_all(&old).with_context(|| {
            format!(
                "The data is back. What was there before could not all be \
                 deleted, and is in {}",
                old.display()
            )
        })?;
    }
    Ok(())
}

/// Deletes what is left in `dir` of an attempt that a crash ended: folders
/// whose names begin with `prefix`.
fn forget_rests(dir: &Path, prefix: &str) {
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let is_one = entry.file_name().to_string_lossy().starts_with(prefix)
            && entry.file_type().is_ok_and(|kind| kind.is_dir());
        if is_one {
            let _ = delete_all(&entry.path());
        }
    }
}

/// Lets the user change `dir` and all folders in it.
fn open_up(dir: &Path) {
    let _ = fs::set_permissions(dir, Permissions::from_mode(0o700));
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        // This does not follow links.
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            open_up(&entry.path());
        }
    }
}

/// Deletes the folder `dir`, also with folders in it that are read-only.
pub(super) fn delete_all(dir: &Path) -> Result<()> {
    if fs::remove_dir_all(dir).is_ok() {
        return Ok(());
    }
    open_up(dir);
    fs::remove_dir_all(dir).with_context(|| {
        format!("Not all of {} could be deleted", dir.display())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::flatpak::data::{kept, read_label};
    use crate::testing::fake::Fake;

    /// The application.
    const ID: &str = "org.example.Paint";

    /// A made-up Flatpak where `running` runs, and a folder where Paint keeps
    /// something of every kind.
    fn with_data(running: &str) -> (Fake, PathBuf) {
        let fake = Fake::new();
        fake.answer("ps", running, 0);
        let dir = fake.path().join("apps");
        let own = dir.join(ID);
        for folder in ["config/empty", "cache/much", "data/locked"] {
            fs::create_dir_all(own.join(folder)).expect("a folder");
        }
        for (path, text) in [
            ("config/settings", "dark"),
            ("cache/much/more", "x"),
            ("data/locked/key", "secret")
        ] {
            fs::write(own.join(path), text).expect("a file");
        }
        symlink("../config/settings", own.join("data/link")).expect("a link");
        symlink("/nowhere", own.join("data/gone")).expect("a link");
        for (path, mode) in [
            ("config/settings", 0o640),
            ("data/locked/key", 0o400),
            ("data/locked", 0o500)
        ] {
            fs::set_permissions(own.join(path), Permissions::from_mode(mode))
                .expect("changed");
        }
        let _ = std::os::unix::net::UnixListener::bind(own.join("socket"));
        (fake, dir)
    }

    /// What a copy says of itself.
    fn label() -> Label {
        Label::new(ID, Some("2.4".to_string()), 1_700_000_000)
    }

    /// All in the folder `root` with its mode, time and content.
    fn all_in(root: &Path) -> Vec<(PathBuf, u32, i64, String)> {
        let mut all: Vec<_> = walk(root)
            .expect("it is read")
            .into_iter()
            .map(|(path, kind)| {
                let at = root.join(&path);
                let meta = fs::symlink_metadata(&at).expect("it is there");
                let (time, content) = match kind {
                    Kind::Folder => (0, String::new()),
                    Kind::File(_) => {
                        (meta.mtime(), fs::read_to_string(&at).expect("a text"))
                    }
                    Kind::Link => {
                        let target = fs::read_link(&at).expect("a link");
                        (0, target.display().to_string())
                    }
                };
                (path, meta.mode() & 0o777, time, content)
            })
            .collect();
        all.sort();
        all
    }

    /// Makes a copy with `fake`.
    fn keep(fake: &Fake, dir: &Path, to: &Path) -> Result<()> {
        fake.flatpak().keep_data(
            &label(),
            dir,
            to,
            &Stopper::default(),
            &|_| {}
        )
    }

    /// Brings the copy `from` back with `fake`, as it says it is.
    fn bring(fake: &Fake, dir: &Path, from: &Path) -> Result<()> {
        let label = read_label(from)?;
        fake.flatpak().bring_data(
            &label,
            dir,
            from,
            &Stopper::default(),
            &|_| {}
        )
    }

    /// The names in `dir`.
    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .expect("a folder")
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn a_copy_brings_everything_back() {
        let (fake, dir) = with_data("org.example.Other\n");
        let own = dir.join(ID);
        let before = all_in(&own);
        assert_eq!(before.len(), 8, "{before:?}");
        let copy = fake.path().join("Paint.tar.zst");
        keep(&fake, &dir, &copy).expect("it is kept");
        let mode = fs::metadata(&copy).expect("a file").mode();
        assert_eq!(mode & 0o777, 0o600);
        let label = read_label(&copy).expect("a label");
        assert_eq!((label.id.as_str(), label.bytes), (ID, 10));
        assert_eq!(label.version.as_deref(), Some("2.4"));

        fs::write(own.join("config/settings"), "light").expect("a file");
        fs::write(own.join("config/new"), "new").expect("a file");
        bring(&fake, &dir, &copy).expect("it is back");
        assert_eq!(all_in(&own), before);
        // Neither the cache nor what was there before is left.
        assert!(!own.join("cache").exists() && !own.join("socket").exists());
        assert_eq!(names(&dir), [ID]);

        // Also where there is nothing.
        fake.flatpak().clear_data(ID, &dir).expect("it is deleted");
        assert_eq!(kept(ID, &dir).expect("it is told"), None);
        bring(&fake, &dir, &copy).expect("it is back");
        assert_eq!(all_in(&own), before);
        assert_eq!(kept(ID, &dir).expect("it is told"), Some(10));
    }

    #[test]
    fn one_that_runs_is_left_alone() {
        let (fake, dir) = with_data("org.example.Other\n");
        let copy = fake.path().join("copy");
        keep(&fake, &dir, &copy).expect("it is kept");
        let (fake, dir) = with_data("org.example.Other\norg.example.Paint\n");
        let before = all_in(&dir.join(ID));
        let to = fake.path().join("other");
        for result in [
            keep(&fake, &dir, &to),
            bring(&fake, &dir, &copy),
            fake.flatpak().clear_data(ID, &dir)
        ] {
            let error = result.expect_err("it runs");
            assert!(error.to_string().contains("Close it"), "{error:#}");
        }
        assert!(!to.exists());
        assert_eq!(all_in(&dir.join(ID)), before);
        assert_eq!(names(&dir), [ID]);
    }

    #[test]
    fn a_cancelled_one_leaves_nothing() {
        let (fake, dir) = with_data("");
        let copy = fake.path().join("copy");
        keep(&fake, &dir, &copy).expect("it is kept");
        let label = read_label(&copy).expect("a label");
        let before = all_in(&dir.join(ID));
        let flatpak = fake.flatpak();
        // In its middle, when it is told how far it is.
        let run = |keeps: bool| {
            let stopper = Stopper::default();
            let say = |_| stopper.stop();
            let to = fake.path().join("other");
            let result = if keeps {
                flatpak.keep_data(&label, &dir, &to, &stopper, &say)
            } else {
                flatpak.bring_data(&label, &dir, &copy, &stopper, &say)
            };
            let error = result.expect_err("it is cancelled");
            assert!(error.is::<Cancelled>(), "{error:#}");
        };
        let files = names(fake.path());
        run(true);
        run(false);
        assert_eq!(names(fake.path()), files);
        assert_eq!(names(&dir), [ID]);
        assert_eq!(all_in(&dir.join(ID)), before);
    }

    #[test]
    fn a_copy_is_not_made_where_it_copies() {
        let (fake, dir) = with_data("");
        let to = dir.join(ID).join("config/copy");
        keep(&fake, &dir, &to).expect_err("it is in itself");
        assert!(!to.exists());
        // Nor of what is somewhere else.
        let linked = fake.path().join("linked");
        fs::create_dir(&linked).expect("a folder");
        symlink(dir.join(ID), linked.join(ID)).expect("a link");
        keep(&fake, &linked, &fake.path().join("copy")).expect_err("a link");
        fake.flatpak().clear_data(ID, &linked).expect_err("a link");
        assert!(dir.join(ID).join("config/settings").exists());
    }

    /// Something in a made-up copy: its kind, name and content, or where it
    /// leads.
    type Odd<'a> = (EntryType, &'a str, &'a str);

    /// Writes a copy to `to` that says it has `bytes` and `count`, with
    /// `things` in it.
    fn made_up(to: &Path, [bytes, count]: [u64; 2], things: &[Odd<'_>]) {
        let label = Label {
            bytes,
            count,
            ..label()
        };
        let packed = zstd::stream::write::Encoder::new(
            File::create(to).expect("a file"),
            0
        );
        let mut archive = tar::Builder::new(packed.expect("an archive"));
        let about = serde_json::to_string(&label).expect("a label");
        let about = (EntryType::Regular, ABOUT, about.as_str());
        for (kind, name, content) in std::iter::once(&about).chain(things) {
            let mut head = tar::Header::new_gnu();
            head.set_entry_type(*kind);
            head.set_mode(0o4755);
            // Not the way that refuses names which lead out.
            let place = &mut head.as_old_mut().name;
            for (to, from) in place.iter_mut().zip(name.bytes()) {
                *to = from;
            }
            let mut text = content.as_bytes();
            if *kind == EntryType::Symlink || *kind == EntryType::Link {
                head.set_link_name_literal(text).expect("a link");
                text = &[];
            }
            head.set_size(text.len() as u64);
            head.set_cksum();
            archive.append(&head, text).expect("it is added");
        }
        let packed = archive.into_inner().expect("an archive");
        packed.finish().expect("a file");
    }

    #[test]
    fn nothing_in_a_copy_leads_out_of_the_folder() {
        use EntryType::{Directory, Fifo, Link, Regular, Symlink};
        let (fake, dir) = with_data("");
        let before = all_in(&dir.join(ID));
        let copy = fake.path().join("copy");
        let outside = fake.path().join("outside");
        fs::create_dir(&outside).expect("a folder");
        let out = outside.to_str().expect("a path");
        let absolute = format!("{out}/x");
        let cases: &[(&[Odd<'_>], [u64; 2])] = &[
            (&[(Regular, "data/../../outside/x", "y")], [1, 1]),
            (&[(Regular, &absolute, "y")], [1, 1]),
            (&[(Regular, "other/x", "y")], [1, 1]),
            (&[(Regular, "data", "y")], [1, 1]),
            // Through a link that it brings along.
            (
                &[(Symlink, "data/a", out), (Regular, "data/a/x", "y")],
                [1, 2]
            ),
            (&[(Link, "data/a", "/etc/passwd")], [0, 1]),
            (&[(Fifo, "data/a", "")], [0, 1]),
            // Not what it says it is.
            (&[(Regular, "data/x", "much")], [1, 1]),
            (&[(Regular, "data/x", "y")], [2, 1]),
            (
                &[(Directory, "data/a", ""), (Directory, "data/b", "")],
                [0, 1]
            ),
            (
                &[(Regular, "data/x", "y"), (Regular, "data/x", "y")],
                [2, 2]
            )
        ];
        for (things, sizes) in cases {
            made_up(&copy, *sizes, things);
            bring(&fake, &dir, &copy).expect_err("it is refused");
            assert_eq!(all_in(&dir.join(ID)), before, "{things:?}");
            assert_eq!(names(&dir), [ID], "{things:?}");
            assert_eq!(names(&outside), [] as [String; 0], "{things:?}");
        }
        // One that is right runs as nobody else.
        made_up(&copy, [1, 1], &[(Regular, "data/x", "y")]);
        bring(&fake, &dir, &copy).expect("it is back");
        let mode = fs::metadata(dir.join(ID).join("x")).expect("x").mode();
        assert_eq!(mode & 0o7777, 0o755);
    }

    #[test]
    fn a_damaged_copy_changes_nothing() {
        let (fake, dir) = with_data("");
        let before = all_in(&dir.join(ID));
        let copy = fake.path().join("copy");
        keep(&fake, &dir, &copy).expect("it is kept");
        let whole = fs::read(&copy).expect("the copy");
        let label = read_label(&copy).expect("a label");
        for length in [0, 10, whole.len() / 2, whole.len() - 1] {
            fs::write(&copy, whole.get(..length).expect("a part"))
                .expect("a file");
            fake.flatpak()
                .bring_data(&label, &dir, &copy, &Stopper::default(), &|_| {})
                .expect_err("it is not whole");
            assert_eq!(all_in(&dir.join(ID)), before, "{length}");
            assert_eq!(names(&dir), [ID], "{length}");
        }
        fs::write(&copy, "a letter").expect("a file");
        let error = read_label(&copy).expect_err("it is none");
        assert!(error.to_string().contains("no copy"), "{error:#}");
        read_label(&dir).expect_err("a folder");
        // Another one than was asked about.
        fs::write(&copy, &whole).expect("a file");
        let other = Label { made: 1, ..label };
        fake.flatpak()
            .bring_data(&other, &dir, &copy, &Stopper::default(), &|_| {})
            .expect_err("it is another one");
        assert_eq!(all_in(&dir.join(ID)), before);
    }

    #[test]
    fn what_a_crash_left_goes_with_the_next_one() {
        let (fake, dir) = with_data("");
        let copy = fake.path().join("copy");
        keep(&fake, &dir, &copy).expect("it is kept");
        let rest = dir.join(format!(".zoi-{ID}-abc"));
        fs::create_dir_all(rest.join("x")).expect("a folder");
        bring(&fake, &dir, &copy).expect("it is back");
        assert_eq!(names(&dir), [ID]);
    }
}
