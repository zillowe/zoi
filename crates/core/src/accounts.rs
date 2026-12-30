//! The users and groups of the system Zoi installs into: the running one,
//! or the one under `--root`.
//!
//! The owners of a package's files are looked up in the system the files go
//! to: a new system has other numbers than the one it is made on. Accounts
//! that packages bring in `sysusers.d` are created here before the first file
//! is given to them ([`create`]), without the tools of systemd, which a new
//! system does not have yet. `systemd-sysusers` run later finds them there.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::SystemTime;

use anyhow::{Context as _, Result, anyhow, bail};
use serde::{Deserialize, Serialize};

use crate::sysroot;

/// The highest number an account of a package gets by itself, as systemd
/// has it. The next ones count down from it.
const HIGHEST_SYSTEM_ID: u32 = 999;

/// The shell of an account nobody logs in to.
const NO_LOGIN: &str = "/usr/sbin/nologin";

/// What stands for a password that nothing matches, as `systemd-sysusers`
/// writes it.
const NO_PASSWORD: &str = "!*";

/// The mode of the files with passwords when Zoi creates them.
const SECRET_MODE: u32 = 0o600;

/// The mode of the files everybody reads.
const PUBLIC_MODE: u32 = 0o644;

/// The file whose lock `passwd`, `useradd` and `systemd-sysusers` hold while
/// they change the account databases.
#[cfg(unix)]
const LOCK: &str = "etc/.pwd.lock";

/// The two kinds of accounts.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Kind {
    /// A user, in `/etc/passwd`.
    User,
    /// A group, in `/etc/group`.
    Group
}

impl Kind {
    /// Its database, from the root.
    fn file(self) -> &'static str {
        match self {
            Self::User => "etc/passwd",
            Self::Group => "etc/group"
        }
    }

    /// What it is called.
    fn word(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Group => "group"
        }
    }
}

/// The names and numbers in one database.
#[derive(Default)]
struct Known {
    /// When the file was changed last, and its size: what tells that it has
    /// to be read again.
    stamp: Option<(SystemTime, u64)>,
    /// The number of each name.
    ids: HashMap<String, u32>,
    /// The first name of each number.
    names: HashMap<u32, String>
}

/// The databases read so far.
static KNOWN: Mutex<Option<HashMap<PathBuf, Known>>> = Mutex::new(None);

/// The root of the system that is installed into.
fn root() -> PathBuf {
    sysroot::get_sysroot().unwrap_or_else(|| PathBuf::from("/"))
}

/// Calls `find` with what the database of `kind` under `root` has now.
fn with_known<T>(root: &Path, kind: Kind, find: impl Fn(&Known) -> T) -> T {
    let path = crate::atomic::follow(&root.join(kind.file()));
    let stamp = fs::metadata(&path)
        .ok()
        .and_then(|meta| Some((meta.modified().ok()?, meta.len())));
    let mut guard = KNOWN.lock().unwrap_or_else(PoisonError::into_inner);
    let known = guard
        .get_or_insert_default()
        .entry(path.clone())
        .or_default();
    if stamp.is_none() || known.stamp != stamp {
        *known = Known {
            stamp,
            ..Known::default()
        };
        for line in fs::read_to_string(&path).unwrap_or_default().lines() {
            let mut fields = line.split(':');
            let (Some(name), Some(id)) = (fields.next(), fields.nth(1)) else {
                continue;
            };
            let Ok(id) = id.parse() else {
                continue;
            };
            known.ids.entry(name.to_string()).or_insert(id);
            known.names.entry(id).or_insert_with(|| name.to_string());
        }
    }
    find(known)
}

/// Forgets what was read, after Zoi itself changed a database: two changes
/// within one tick of the clock look the same.
fn forget() {
    *KNOWN.lock().unwrap_or_else(PoisonError::into_inner) = None;
}

/// Asks the running system, which can have accounts that are in no file (of
/// a directory server, say).
#[cfg(unix)]
fn ask_system(kind: Kind, name: &str) -> Option<u32> {
    match kind {
        Kind::User => nix::unistd::User::from_name(name)
            .ok()
            .flatten()
            .map(|user| user.uid.as_raw()),
        Kind::Group => nix::unistd::Group::from_name(name)
            .ok()
            .flatten()
            .map(|group| group.gid.as_raw())
    }
}

/// Asks the running system for the name of a number.
#[cfg(unix)]
fn ask_system_name(kind: Kind, id: u32) -> Option<String> {
    match kind {
        Kind::User => {
            nix::unistd::User::from_uid(nix::unistd::Uid::from_raw(id))
                .ok()
                .flatten()
                .map(|user| user.name)
        }
        Kind::Group => {
            nix::unistd::Group::from_gid(nix::unistd::Gid::from_raw(id))
                .ok()
                .flatten()
                .map(|group| group.name)
        }
    }
}

/// Windows has no such accounts.
#[cfg(not(unix))]
fn ask_system(_kind: Kind, _name: &str) -> Option<u32> {
    None
}

/// Windows has no such accounts.
#[cfg(not(unix))]
fn ask_system_name(_kind: Kind, _id: u32) -> Option<String> {
    None
}

/// The number of the account `name` in the system under `root`.
fn find(root: &Path, kind: Kind, name: &str) -> Option<u32> {
    if name == "root" {
        return Some(0);
    }
    with_known(root, kind, |known| known.ids.get(name).copied()).or_else(|| {
        (root == Path::new("/"))
            .then(|| ask_system(kind, name))
            .flatten()
    })
}

/// The number of `name`, which can be one already.
///
/// # Errors
///
/// Returns an error if there is no such account.
fn id_of(kind: Kind, name: &str) -> Result<u32> {
    if let Ok(id) = name.parse() {
        return Ok(id);
    }
    let root = root();
    find(&root, kind, name).ok_or_else(|| {
        anyhow!(
            "there is no {} '{name}' in {}",
            kind.word(),
            root.join(kind.file()).display()
        )
    })
}

/// The number of the user `name` in the system that is installed into. A
/// number stands for itself.
///
/// # Errors
///
/// Returns an error if there is no such user.
pub fn user_id(name: &str) -> Result<u32> {
    id_of(Kind::User, name)
}

/// The number of the group `name` in the system that is installed into. A
/// number stands for itself.
///
/// # Errors
///
/// Returns an error if there is no such group.
pub fn group_id(name: &str) -> Result<u32> {
    id_of(Kind::Group, name)
}

/// The name of a number, or the number when it has none.
fn name_of(kind: Kind, id: u32) -> String {
    if id == 0 {
        return "root".to_string();
    }
    let root = root();
    with_known(&root, kind, |known| known.names.get(&id).cloned())
        .or_else(|| {
            (root == Path::new("/"))
                .then(|| ask_system_name(kind, id))
                .flatten()
        })
        .unwrap_or_else(|| id.to_string())
}

/// The name of the user `uid` in the system that is installed into, or the
/// number when it has none.
#[must_use]
pub fn user_name(uid: u32) -> String {
    name_of(Kind::User, uid)
}

/// The name of the group `gid` in the system that is installed into, or the
/// number when it has none.
#[must_use]
pub fn group_name(gid: u32) -> String {
    name_of(Kind::Group, gid)
}

/// Takes the lock on the account databases under `root` that `passwd`,
/// `useradd` and `systemd-sysusers` take, so that none of them changes the
/// files between Zoi's reading and writing them. It is held until the file
/// is dropped.
///
/// `None` when the lock file cannot be created for want of permission: then
/// the databases cannot be written either, and what changes nothing still
/// works.
///
/// # Errors
///
/// Returns an error if another program still holds the lock after `timeout`.
#[cfg(unix)]
pub fn lock(
    root: &Path,
    timeout: std::time::Duration
) -> Result<Option<fs::File>> {
    use std::io::ErrorKind;
    use std::os::unix::fs::OpenOptionsExt as _;

    use nix::errno::Errno;
    use nix::fcntl::{FcntlArg, fcntl};
    use nix::libc;

    let path = root.join(LOCK);
    if let Some(etc) = path.parent() {
        fs::create_dir_all(etc)
            .with_context(|| format!("Failed to create {}", etc.display()))?;
    }
    let file = match fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&path)
    {
        Ok(file) => file,
        Err(e)
            if matches!(
                e.kind(),
                ErrorKind::PermissionDenied | ErrorKind::ReadOnlyFilesystem
            ) =>
        {
            return Ok(None);
        }
        Err(e) => {
            return Err(e)
                .with_context(|| format!("Failed to open {}", path.display()));
        }
    };
    let whole_file = libc::flock {
        l_type: libc::F_WRLCK as libc::c_short,
        l_whence: libc::SEEK_SET as libc::c_short,
        l_start: 0,
        l_len: 0,
        l_pid: 0
    };
    let start = std::time::Instant::now();
    loop {
        match fcntl(&file, FcntlArg::F_SETLK(&whole_file)) {
            Ok(_) => return Ok(Some(file)),
            Err(Errno::EACCES | Errno::EAGAIN | Errno::EINTR) => {}
            Err(e) => {
                return Err(e).with_context(|| {
                    format!("Failed to lock {}", path.display())
                });
            }
        }
        if start.elapsed() >= timeout {
            bail!(
                "Another program is changing the users and groups (it holds \
                 {}). Wait for it to finish, then try again.",
                path.display()
            );
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

/// A file of `sysusers.d` that a package brings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Declaration {
    /// Its name, such as `git.conf`. One of the same name in
    /// `/etc/sysusers.d` takes its place.
    pub file: String,
    /// What is in it.
    pub text: String
}

/// The number an account is to have.
#[derive(Debug, Clone, PartialEq, Eq)]
enum WantedId {
    /// Any free one.
    Any,
    /// This one, or any if it is taken.
    Number(u32),
    /// That of the owner of this file, or any without it.
    OwnerOf(PathBuf)
}

/// The group a user belongs to first.
#[derive(Debug, Clone, PartialEq, Eq)]
enum FirstGroup {
    /// The one with the user's name, created with it.
    Own,
    /// One that is there, by name or number.
    Other(String)
}

/// A user a declaration asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
struct WantedUser {
    /// The number.
    id: WantedId,
    /// The first group.
    group: FirstGroup,
    /// Whether the account is closed for every kind of login (`u!`).
    locked: bool,
    /// The full name.
    full_name: String,
    /// The home directory.
    home: String,
    /// The shell.
    shell: String
}

impl WantedUser {
    /// What the user `name` gets when nothing more is said about it.
    fn plain(name: &str) -> Self {
        let root = name == "root";
        Self {
            id: if root {
                WantedId::Number(0)
            } else {
                WantedId::Any
            },
            group: FirstGroup::Own,
            locked: false,
            full_name: String::new(),
            home: if root { "/root" } else { "/" }.to_string(),
            shell: if root { "/bin/sh" } else { NO_LOGIN }.to_string()
        }
    }
}

/// Everything declarations ask for.
#[derive(Default)]
struct Wanted {
    /// The users by name.
    users: BTreeMap<String, WantedUser>,
    /// The groups by name.
    groups: BTreeMap<String, WantedId>,
    /// Which user (first) belongs to which group.
    members: Vec<(String, String)>,
    /// The numbers accounts may get by themselves, if any are named.
    ranges: Vec<(u32, u32)>
}

/// The fields of a line of `sysusers.d`, which can be in quotes.
fn fields(line: &str) -> Vec<String> {
    let mut fields = Vec::new();
    let mut field: Option<String> = None;
    let mut quote = None;
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(open), c) if c == open => quote = None,
            (None, '"' | '\'') => {
                quote = Some(c);
                field.get_or_insert_default();
            }
            (_, '\\') => {
                field.get_or_insert_default().extend(chars.next());
            }
            (None, c) if c.is_whitespace() => fields.extend(field.take()),
            (_, c) => field.get_or_insert_default().push(c)
        }
    }
    fields.extend(field);
    fields
}

/// Whether `name` can be that of an account: none that would break a line of
/// a database, or lead somewhere else.
fn is_name(name: &str) -> bool {
    name.len() <= 32
        && name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

/// Whether `text` can stand in a field of a database.
fn is_field(text: &str) -> bool {
    !text.chars().any(|c| c == ':' || c.is_control())
}

/// Reads the number field of a line.
///
/// # Errors
///
/// Returns an error if it is none.
fn wanted_id(text: &str) -> Result<WantedId> {
    if text == "-" {
        return Ok(WantedId::Any);
    }
    if text.starts_with('/') {
        return Ok(WantedId::OwnerOf(PathBuf::from(text)));
    }
    match text.parse::<u32>() {
        // Both stand for "no user" where the kernel is asked.
        Ok(65_535 | u32::MAX) | Err(_) => {
            bail!("'{text}' is not a number for an account")
        }
        Ok(id) => Ok(WantedId::Number(id))
    }
}

impl Wanted {
    /// Adds what the line `line` asks for.
    ///
    /// # Errors
    ///
    /// Returns an error if it cannot be understood.
    fn add(&mut self, line: &str) -> Result<()> {
        let fields: Vec<String> = fields(line)
            .into_iter()
            .map(|field| field.replace("%%", "\u{0}"))
            .collect();
        // What the others stand for (`%m`, `%b`) differs from system to
        // system. None is known to be used for an account.
        if fields.iter().any(|field| field.contains('%')) {
            bail!("only %% is known of the % signs");
        }
        let fields: Vec<String> = fields
            .into_iter()
            .map(|field| field.replace('\u{0}', "%"))
            .collect();
        let field = |index: usize| {
            fields.get(index).map(String::as_str).filter(|f| *f != "-")
        };
        let kind = field(0).unwrap_or_default();
        let name = field(1).unwrap_or_default();
        if kind != "r" && !is_name(name) {
            bail!("'{name}' cannot be the name of an account");
        }
        match kind {
            "u" | "u!" => {
                let mut user = WantedUser::plain(name);
                user.locked = kind == "u!";
                if let Some(id) = field(2) {
                    // `/file` can have a colon, a number cannot.
                    let (id, group) = match id.split_once(':') {
                        Some((id, group)) if !id.starts_with('/') => {
                            (id, Some(group))
                        }
                        _ => (id, None)
                    };
                    user.id = wanted_id(id)?;
                    if let Some(group) = group {
                        user.group = FirstGroup::Other(group.to_string());
                    }
                }
                for (index, place) in [
                    (3, &mut user.full_name),
                    (4, &mut user.home),
                    (5, &mut user.shell)
                ] {
                    if let Some(text) = field(index) {
                        if !is_field(text) {
                            bail!("a field has a colon or a line break");
                        }
                        *place = text.to_string();
                    }
                }
                self.users.entry(name.to_string()).or_insert(user);
            }
            "g" => {
                let id = wanted_id(field(2).unwrap_or("-"))?;
                self.groups.entry(name.to_string()).or_insert(id);
            }
            "m" => {
                let group = field(2).unwrap_or_default();
                if !is_name(group) {
                    bail!("'{group}' cannot be the name of a group");
                }
                self.members.push((name.to_string(), group.to_string()));
            }
            "r" => {
                let range = field(2).unwrap_or_default();
                let (low, high) =
                    range.split_once('-').unwrap_or((range, range));
                let (low, high) = (low.parse()?, high.parse()?);
                if low == 0 || low > high {
                    bail!("'{range}' is not a range of numbers");
                }
                self.ranges.push((low, high));
            }
            _ => bail!("'{kind}' is not a type of line")
        }
        Ok(())
    }

    /// Reads `declarations` for the system under `root`, and says in
    /// `problems` which lines cannot be understood.
    fn read(
        root: &Path,
        declarations: &[Declaration],
        problems: &mut Vec<String>
    ) -> Self {
        let mut wanted = Self::default();
        let mut sorted: Vec<&Declaration> = declarations.iter().collect();
        sorted.sort_by(|a, b| a.file.cmp(&b.file));
        for declaration in sorted {
            // The administrator's file of the same name counts instead.
            let own =
                ["etc/sysusers.d", "run/sysusers.d"].iter().find_map(|dir| {
                    let path = root.join(dir).join(&declaration.file);
                    fs::read_to_string(crate::atomic::follow(&path)).ok()
                });
            let text = own.as_deref().unwrap_or(&declaration.text);
            for (index, line) in text.lines().enumerate() {
                let line = line.trim();
                if line.is_empty() || line.starts_with('#') {
                    continue;
                }
                if let Err(e) = wanted.add(line) {
                    problems.push(format!(
                        "line {} of {}: {e}",
                        index + 1,
                        declaration.file
                    ));
                }
            }
        }
        // `m` also asks for what it names.
        for (user, group) in &wanted.members {
            wanted
                .users
                .entry(user.clone())
                .or_insert_with(|| WantedUser::plain(user));
            wanted.groups.entry(group.clone()).or_insert(WantedId::Any);
        }
        wanted
    }
}

/// The lines of the four databases, as they are: what Zoi does not know
/// stays.
struct Databases {
    /// The root of the system.
    root: PathBuf,
    /// `/etc/passwd`.
    passwd: Vec<String>,
    /// `/etc/group`.
    group: Vec<String>,
    /// `/etc/shadow`.
    shadow: Vec<String>,
    /// `/etc/gshadow`.
    gshadow: Vec<String>,
    /// The numbers users have.
    uids: HashSet<u32>,
    /// The numbers groups have.
    gids: HashSet<u32>,
    /// The numbers declarations name, which no other account gets.
    named: HashSet<u32>,
    /// The numbers accounts get by themselves, from the highest.
    ranges: Vec<(u32, u32)>
}

/// The lines of the file at `path`, none if it is not there.
///
/// # Errors
///
/// Returns an error if it cannot be read.
fn lines(path: &Path) -> Result<Vec<String>> {
    match fs::read_to_string(crate::atomic::follow(path)) {
        Ok(text) => Ok(text.lines().map(str::to_string).collect()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => {
            Err(e).with_context(|| format!("Failed to read {}", path.display()))
        }
    }
}

/// The line of the account `name` in `lines`.
fn line_of<'a>(lines: &'a mut [String], name: &str) -> Option<&'a mut String> {
    lines.iter_mut().find(|line| {
        line.strip_prefix(name)
            .is_some_and(|rest| rest.starts_with(':'))
    })
}

/// Adds `line` to `lines`: before the lines with a `+`, which let another
/// source take over from there.
fn push(lines: &mut Vec<String>, line: String) {
    let at = lines
        .iter()
        .position(|line| line.starts_with('+'))
        .unwrap_or(lines.len());
    lines.insert(at, line);
}

/// Adds `user` to the list of names at the end of the line of `group`, and
/// returns whether it was not there yet.
fn join(lines: &mut [String], group: &str, user: &str) -> bool {
    let Some(line) = line_of(lines, group) else {
        return false;
    };
    let members = line.rsplit(':').next().unwrap_or_default();
    if members.split(',').any(|member| member == user) {
        return false;
    }
    if !members.is_empty() {
        line.push(',');
    }
    line.push_str(user);
    true
}

/// The days since 1970, as `/etc/shadow` counts, of today or of
/// `SOURCE_DATE_EPOCH`.
fn today() -> u64 {
    let seconds = std::env::var("SOURCE_DATE_EPOCH")
        .ok()
        .and_then(|text| text.parse().ok())
        .unwrap_or_else(|| {
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .map_or(0, |now| now.as_secs())
        });
    seconds / 86_400
}

/// The number of the account of `kind` that `path` under `root` belongs to.
/// `None` for root's: nobody was given that yet.
#[cfg(unix)]
fn owner_of(root: &Path, kind: Kind, path: &Path) -> Option<u32> {
    use std::os::unix::fs::MetadataExt as _;
    let path = root.join(path.strip_prefix("/").unwrap_or(path));
    let meta = fs::metadata(crate::atomic::follow(&path)).ok()?;
    let owner = match kind {
        Kind::User => meta.uid(),
        Kind::Group => meta.gid()
    };
    Some(owner).filter(|id| *id != 0)
}

/// Windows has no such owners.
#[cfg(not(unix))]
fn owner_of(_root: &Path, _kind: Kind, _path: &Path) -> Option<u32> {
    None
}

impl Databases {
    /// Those of the system under `root`, for what `wanted` asks. With
    /// `secrets`, the files with passwords too, which only root can read.
    ///
    /// # Errors
    ///
    /// Returns an error if one cannot be read.
    fn load(root: &Path, wanted: &Wanted, secrets: bool) -> Result<Self> {
        let secret = |file: &str| {
            if secrets {
                lines(&root.join(file))
            } else {
                Ok(Vec::new())
            }
        };
        let passwd = lines(&root.join(Kind::User.file()))?;
        let group = lines(&root.join(Kind::Group.file()))?;
        let ids = |lines: &[String]| {
            lines
                .iter()
                .filter_map(|line| line.split(':').nth(2)?.parse().ok())
                .collect()
        };
        let named = wanted
            .users
            .values()
            .map(|user| &user.id)
            .chain(wanted.groups.values())
            .filter_map(|id| match id {
                WantedId::Number(id) => Some(*id),
                _ => None
            })
            .collect();
        let mut ranges = wanted.ranges.clone();
        if ranges.is_empty() {
            ranges.push((1, HIGHEST_SYSTEM_ID));
        }
        Ok(Self {
            uids: ids(&passwd),
            gids: ids(&group),
            passwd,
            group,
            shadow: secret("etc/shadow")?,
            gshadow: secret("etc/gshadow")?,
            named,
            ranges,
            root: root.to_path_buf()
        })
    }

    /// Whether this is the running system.
    fn is_live(&self) -> bool {
        self.root == Path::new("/")
    }

    /// Whether no account of `kind` has the number `id`.
    fn is_free(&self, kind: Kind, id: u32) -> bool {
        let used = match kind {
            Kind::User => &self.uids,
            Kind::Group => &self.gids
        };
        let is_used = used.contains(&id)
            || (self.is_live() && ask_system_name(kind, id).is_some());
        !is_used
    }

    /// The number of the account `name`, if it is there.
    fn id(&mut self, kind: Kind, name: &str) -> Option<u32> {
        let lines = match kind {
            Kind::User => &mut self.passwd,
            Kind::Group => &mut self.group
        };
        line_of(lines, name)
            .and_then(|line| line.split(':').nth(2)?.parse().ok())
            .or_else(|| {
                self.is_live().then(|| ask_system(kind, name)).flatten()
            })
    }

    /// The number `wanted` asks for, if it says one.
    fn number(&self, kind: Kind, wanted: &WantedId) -> Option<u32> {
        match wanted {
            WantedId::Any => None,
            WantedId::Number(id) => Some(*id),
            WantedId::OwnerOf(path) => owner_of(&self.root, kind, path)
        }
    }

    /// A free number for an account of `kind`; for a user that gets a group
    /// of its own (`both`), one that is free for that too.
    ///
    /// # Errors
    ///
    /// Returns an error if all are taken.
    fn free_id(&self, kind: Kind, both: bool) -> Result<u32> {
        self.ranges
            .iter()
            .flat_map(|(low, high)| (*low..=*high).rev())
            .find(|id| {
                !self.named.contains(id)
                    && self.is_free(kind, *id)
                    && (!both || self.is_free(Kind::Group, *id))
            })
            .ok_or_else(|| anyhow!("no number is left for it"))
    }

    /// Adds the group `name` with the number `gid`.
    fn add_group(&mut self, name: &str, gid: u32) {
        push(&mut self.group, format!("{name}:x:{gid}:"));
        if line_of(&mut self.gshadow, name).is_none() {
            push(&mut self.gshadow, format!("{name}:{NO_PASSWORD}::"));
        }
        self.gids.insert(gid);
    }

    /// Creates the group `name`, unless it is there, and returns whether it
    /// did.
    ///
    /// # Errors
    ///
    /// Returns an error if no number is left.
    fn ensure_group(&mut self, name: &str, wanted: &WantedId) -> Result<bool> {
        if self.id(Kind::Group, name).is_some() {
            return Ok(false);
        }
        let gid = self
            .number(Kind::Group, wanted)
            .filter(|gid| self.is_free(Kind::Group, *gid))
            // As the user has it that is there without its group.
            .or_else(|| {
                self.id(Kind::User, name)
                    .filter(|gid| self.is_free(Kind::Group, *gid))
            });
        let gid = match gid {
            Some(gid) => gid,
            None => self.free_id(Kind::Group, false)?
        };
        self.add_group(name, gid);
        Ok(true)
    }

    /// Creates the user `name`, unless it is there, and returns whether it
    /// did. A group of its own is created with it.
    ///
    /// # Errors
    ///
    /// Returns an error if its first group is not there or no number is
    /// left.
    fn ensure_user(&mut self, name: &str, wanted: &WantedUser) -> Result<bool> {
        if self.id(Kind::User, name).is_some() {
            return Ok(false);
        }
        let own_group = match &wanted.group {
            FirstGroup::Own => self.id(Kind::Group, name),
            FirstGroup::Other(group) => Some(match group.parse() {
                Ok(gid) => gid,
                Err(_) => self
                    .id(Kind::Group, group)
                    .ok_or_else(|| anyhow!("there is no group '{group}'"))?
            })
        };
        let uid = self
            .number(Kind::User, &wanted.id)
            .filter(|uid| self.is_free(Kind::User, *uid))
            // The same number for both, where it can be.
            .or_else(|| {
                own_group
                    .filter(|_| wanted.group == FirstGroup::Own)
                    .filter(|gid| self.is_free(Kind::User, *gid))
            });
        let uid = match uid {
            Some(uid) => uid,
            None => self.free_id(Kind::User, own_group.is_none())?
        };
        let gid = if let Some(gid) = own_group {
            gid
        } else {
            let gid = if self.is_free(Kind::Group, uid) {
                uid
            } else {
                self.free_id(Kind::Group, false)?
            };
            self.add_group(name, gid);
            gid
        };
        push(
            &mut self.passwd,
            format!(
                "{name}:x:{uid}:{gid}:{}:{}:{}",
                wanted.full_name, wanted.home, wanted.shell
            )
        );
        if line_of(&mut self.shadow, name).is_none() {
            // Expired since 1970: no login with a key either.
            let expires = if wanted.locked { "1" } else { "" };
            push(
                &mut self.shadow,
                format!("{name}:{NO_PASSWORD}:{}:::::{expires}:", today())
            );
        }
        self.uids.insert(uid);
        Ok(true)
    }

    /// Writes the databases. The groups first: a user whose group is not
    /// there is worse than a group without users.
    ///
    /// # Errors
    ///
    /// Returns an error if one cannot be written.
    fn save(&self) -> Result<()> {
        for (file, lines, mode) in [
            ("etc/group", &self.group, PUBLIC_MODE),
            ("etc/gshadow", &self.gshadow, SECRET_MODE),
            ("etc/passwd", &self.passwd, PUBLIC_MODE),
            ("etc/shadow", &self.shadow, SECRET_MODE)
        ] {
            let path = self.root.join(file);
            let mut text = lines.join("\n");
            text.push('\n');
            let same = fs::read_to_string(crate::atomic::follow(&path))
                .is_ok_and(|now| now == text);
            if !same {
                crate::atomic::write(&path, text, mode)?;
            }
        }
        Ok(())
    }
}

/// What [`create`] did, or [`missing`] would do.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Created {
    /// The users.
    pub users: Vec<String>,
    /// The groups, but for those created with their user.
    pub groups: Vec<String>,
    /// The users that were put in a group.
    pub members: Vec<String>,
    /// What could not be done, and why.
    pub problems: Vec<String>
}

impl Created {
    /// Whether nothing changes.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.users.is_empty()
            && self.groups.is_empty()
            && self.members.is_empty()
    }
}

/// Puts what `wanted` asks for and is not there into `databases`.
fn apply(databases: &mut Databases, wanted: &Wanted, created: &mut Created) {
    // A number somebody asks for goes first, before another account gets it.
    let by_number = |id: &WantedId| usize::from(*id == WantedId::Any);
    let mut groups: Vec<_> = wanted.groups.iter().collect();
    groups.sort_by_key(|(_, id)| by_number(id));
    for (name, id) in groups {
        match databases.ensure_group(name, id) {
            Ok(true) => created.groups.push(name.clone()),
            Ok(false) => {}
            Err(e) => created.problems.push(format!("group '{name}': {e:#}"))
        }
    }
    let mut users: Vec<_> = wanted.users.iter().collect();
    users.sort_by_key(|(_, user)| by_number(&user.id));
    for (name, user) in users {
        match databases.ensure_user(name, user) {
            Ok(true) => created.users.push(name.clone()),
            Ok(false) => {}
            Err(e) => created.problems.push(format!("user '{name}': {e:#}"))
        }
    }
    for (user, group) in &wanted.members {
        if databases.id(Kind::User, user).is_some()
            && join(&mut databases.group, group, user)
        {
            join(&mut databases.gshadow, group, user);
            created.members.push(format!("{user} in {group}"));
        }
    }
}

/// What [`create`] would do for `declarations` in the system under `root`,
/// without changing anything.
///
/// # Errors
///
/// Returns an error if a database cannot be read.
pub fn missing(root: &Path, declarations: &[Declaration]) -> Result<Created> {
    let mut created = Created::default();
    let wanted = Wanted::read(root, declarations, &mut created.problems);
    let mut databases = Databases::load(root, &wanted, false)?;
    apply(&mut databases, &wanted, &mut created);
    Ok(created)
}

/// Creates the users and groups `declarations` ask for in the system under
/// `root`, as `systemd-sysusers` does (`man sysusers.d`). What is there stays
/// as it is.
///
/// # Errors
///
/// Returns an error if a database cannot be read or written, or another
/// program keeps them locked. A single account that cannot be created is in
/// [`Created::problems`].
pub fn create(root: &Path, declarations: &[Declaration]) -> Result<Created> {
    let created = missing(root, declarations)?;
    if created.is_empty() {
        return Ok(created);
    }
    #[cfg(unix)]
    let _lock = lock(root, std::time::Duration::from_secs(15))?;
    let mut created = Created::default();
    let wanted = Wanted::read(root, declarations, &mut created.problems);
    let mut databases = Databases::load(root, &wanted, true)?;
    apply(&mut databases, &wanted, &mut created);
    if !created.is_empty() {
        let saved = databases.save();
        forget();
        saved?;
    }
    Ok(created)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// A system with these accounts.
    fn system(passwd: &str, group: &str) -> tempfile::TempDir {
        let root = tempfile::tempdir().expect("tempdir");
        fs::create_dir_all(root.path().join("etc")).expect("mkdir");
        for (file, text) in [("passwd", passwd), ("group", group)] {
            fs::write(root.path().join("etc").join(file), text).expect("write");
        }
        root
    }

    /// A declaration in `x.conf`.
    fn declared(text: &str) -> [Declaration; 1] {
        [Declaration {
            file: "x.conf".to_string(),
            text: text.to_string()
        }]
    }

    /// The lines of a database.
    fn read(root: &tempfile::TempDir, file: &str) -> Vec<String> {
        lines(&root.path().join("etc").join(file)).expect("read")
    }

    #[test]
    fn a_user_gets_a_group_with_the_same_number() {
        let root = system("root:x:0:0::/root:/bin/sh\n", "root:x:0:\n");
        let text = "# comment\n\nu forgejo - \"Forgejo: no\" /var/lib/f\n";
        let created = create(root.path(), &declared(text)).expect("create");
        // A colon would break the line.
        assert_eq!(created.problems.len(), 1, "{created:?}");
        assert!(created.is_empty());

        let text = "u forgejo - \"A forge\" /var/lib/f /bin/bash\nu! x 14\n";
        create(root.path(), &declared(text)).expect("create");
        assert_eq!(
            read(&root, "passwd"),
            [
                "root:x:0:0::/root:/bin/sh",
                "x:x:14:14::/:/usr/sbin/nologin",
                "forgejo:x:999:999:A forge:/var/lib/f:/bin/bash"
            ]
        );
        assert_eq!(
            read(&root, "group"),
            ["root:x:0:", "x:x:14:", "forgejo:x:999:"]
        );
        let shadow = read(&root, "shadow");
        assert!(shadow.iter().any(|line| {
            line.starts_with("x:!*:") && line.ends_with(":::::1:")
        }));
        assert!(shadow.iter().any(|line| {
            line.starts_with("forgejo:!*:") && line.ends_with("::::::")
        }));
        for line in &shadow {
            assert_eq!(line.matches(':').count(), 8, "{line}");
        }

        // Again: nothing to do.
        assert!(
            create(root.path(), &declared(text))
                .expect("again")
                .is_empty()
        );
    }

    #[test]
    fn numbers_that_are_named_are_kept_free() {
        let root = system("", "taken:x:999:\n");
        let text = "g plain -\ng fixed 998\nu both 999\nr - 990-999\n";
        create(root.path(), &declared(text)).expect("create");
        assert_eq!(
            read(&root, "group"),
            [
                "taken:x:999:",
                "fixed:x:998:",
                "plain:x:997:",
                "both:x:996:"
            ]
        );
        // The user has the number asked for, its group another.
        assert_eq!(
            read(&root, "passwd"),
            ["both:x:999:996::/:/usr/sbin/nologin"]
        );
    }

    #[test]
    fn groups_can_be_named_and_joined() {
        let root = system("+::::::\n", "wheel:x:10:me\n+:::\n");
        let text = "u a -:wheel\nu b 5:10\nu c -:nowhere\nm a wheel\nm n new";
        let created = create(root.path(), &declared(text)).expect("create");
        assert_eq!(created.problems.len(), 1, "{created:?}");
        assert_eq!(
            read(&root, "group"),
            ["wheel:x:10:me,a", "new:x:999:n", "n:x:998:", "+:::"]
        );
        assert_eq!(
            read(&root, "passwd"),
            [
                "b:x:5:10::/:/usr/sbin/nologin",
                "a:x:999:10::/:/usr/sbin/nologin",
                "n:x:998:998::/:/usr/sbin/nologin",
                "+::::::"
            ]
        );
    }

    #[test]
    fn the_administrators_file_counts() {
        let root = system("", "");
        let dir = root.path().join("etc/sysusers.d");
        fs::create_dir_all(&dir).expect("mkdir");
        fs::write(dir.join("x.conf"), "g theirs 7\n").expect("write");
        create(root.path(), &declared("g ours 8\n")).expect("create");
        assert_eq!(read(&root, "group"), ["theirs:x:7:"]);
    }

    #[test]
    fn owners_are_those_of_the_root() {
        let root = system("svc:x:4242:7::/:/x\n", "svc:x:4343:\n");
        assert_eq!(find(root.path(), Kind::User, "svc"), Some(4242));
        assert_eq!(find(root.path(), Kind::Group, "svc"), Some(4343));
        // `nobody` is on every machine that runs this, but not in there.
        assert_eq!(find(root.path(), Kind::User, "nobody"), None);
        assert_eq!(find(root.path(), Kind::User, "root"), Some(0));
        create(root.path(), &declared("u new 77\n")).expect("create");
        assert_eq!(find(root.path(), Kind::User, "new"), Some(77));
    }
}
