//! Declarative account management for ZoiOS.
//!
//! `system.lua` declares `users({...})` and `groups({...})` blocks, and this
//! module reconciles them against the real account databases. It edits
//! `/etc/passwd`, `/etc/shadow`, `/etc/group` and `/etc/gshadow` directly
//! instead of shelling out to `useradd`/`groupadd`.
//!
//! Why not shell out? Two reasons:
//!
//! - A sysroot (`--target /mnt`) has no running `nss`, so `useradd` without
//!   `-R` would create accounts on the *host*. `useradd -R` exists, but it is
//!   shadow-utils specific and not always present on a minimal build host.
//! - Editing the files ourselves means the same code path works for `zoi system
//!   distro build` (target does not exist yet) and for `zoi system apply`
//!   (target is the running root). Both are the same operation once a sysroot
//!   is set, which is what `zoi_core::sysroot` already gives us.
//!
//! Everything is idempotent: applying the same `system.lua` twice performs no
//! writes. That property is what makes `zoi system apply` safe to run on a
//! schedule.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use zoi_core::sysroot;

use crate::config::{GroupConfig, SystemConfig, UserConfig};
use crate::plan::{Change, described};

/// A previous kernel kept around as a boot fallback.
///
/// Zoi's upgrade removes the old package's files, which for a kernel means the
/// image and its module tree vanish. Without this the previous kernel could not
/// be booted after a bad update, which is the one situation where being able to
/// boot the old kernel matters most.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RetainedKernel {
    /// Kernel version string, e.g. `6.11.4-arch1-1`.
    pub version: String,
    /// Path of the preserved kernel image inside the retention directory.
    pub image: PathBuf,
    /// Path of the preserved initramfs, when one was captured.
    pub initrd: Option<PathBuf>,
    /// Path of the preserved module tree.
    pub modules: Option<PathBuf>,
    /// When the kernel was retained, as seconds since the Unix epoch.
    pub retained_at: u64
}

/// First UID handed out to a normal (non-system) account.
///
/// 1000 matches every mainstream distro, so a `ZoiOS` image behaves the way an
/// administrator expects when they read `/etc/passwd`.
const FIRST_USER_UID: u32 = 1000;

/// First GID handed out to a normal group. Matches `FIRST_USER_UID`.
const FIRST_USER_GID: u32 = 1000;

/// GID that owns group-readable shadow entries on a stock system.
const SHADOW_GROUP_GID: u32 = 42;

/// Permission bits for `/etc/passwd` and `/etc/group`, which every program
/// reads.
const ACCOUNTS_MODE: u32 = 0o644;

/// How long to wait for another program to release the lock on the account
/// databases, as `lckpwdf` does.
#[cfg(unix)]
const ACCOUNTS_LOCK_TIMEOUT: std::time::Duration =
    std::time::Duration::from_secs(15);

/// Permission bits for `/etc/shadow`: root-owned, group shadow, no world.
const SHADOW_MODE: u32 = 0o640;

/// Permission bits for `/etc/gshadow`.
const GSHADOW_MODE: u32 = 0o640;

/// Permission bits for `/etc/subuid` and `/etc/subgid`, world-readable as
/// shadow's tools create them.
const SUBID_MODE: u32 = 0o644;

/// The directory holding the SSH keys declared in `system.lua`, one file per
/// user: outside the home directories, so that a removed key is gone and a
/// user's own `~/.ssh/authorized_keys` is never touched.
const SSH_KEYS_DIR: &str = "etc/ssh/authorized_keys.d";

/// The sshd drop-in making it read [`SSH_KEYS_DIR`] too. sshd uses the first
/// value it finds, and the drop-ins come before `sshd_config`'s own.
const SSHD_DROP_IN: &str = "etc/ssh/sshd_config.d/10-zoi-authorized-keys.conf";

/// What [`SSHD_DROP_IN`] holds.
const SSHD_DROP_IN_TEXT: &str =
    "# Managed by Zoi: the ssh_keys of users({...}) in \
     /etc/zoi/system.lua.\nAuthorizedKeysFile .ssh/authorized_keys \
     /etc/ssh/authorized_keys.d/%u\n";

/// The first line of the key files Zoi writes; others are left alone.
const SSH_KEYS_HEADER: &str =
    "# Managed by Zoi: edit users({...}) in /etc/zoi/system.lua instead.\n";

/// The start of a home directory's name while it is being made: only a
/// finished one gets the name the account has.
const UNFINISHED_HOME: &str = ".zoi-home-";

/// The groups whose members may use sudo, as distributions set it up.
const ADMIN_GROUPS: &[&str] = &["wheel", "sudo", "admin"];

/// First subordinate ID handed out (`SUB_UID_MIN` in shadow's `login.defs`).
const SUB_ID_MIN: u64 = 100_000;

/// Number of subordinate IDs per user (`SUB_UID_COUNT` in `login.defs`).
const SUB_ID_COUNT: u64 = 65_536;

/// How [`reconcile_accounts`] and [`remove_accounts`] work.
#[derive(Debug, Default, Clone, Copy)]
pub struct AccountOptions<'a> {
    /// Say what would be done, and write nothing.
    pub dry_run: bool,
    /// Go on even if nobody can log in and administer the system after it.
    pub allow_lockout: bool,
    /// The configuration applied before this one. What it declared and the
    /// new one does not is taken back, and a password it declared already
    /// is not set again.
    pub previous: Option<&'a SystemConfig>
}

/// Records what actually changed so the caller can report it.
#[derive(Debug, Default)]
pub struct AccountReport {
    /// Groups created, in the order they were created.
    pub created_groups: Vec<String>,
    /// Groups whose gid, or membership, changed.
    pub updated_groups: Vec<String>,
    /// Users created, in the order they were created.
    pub created_users: Vec<String>,
    /// Users whose uid, gid, home, shell, password or groups changed.
    pub updated_users: Vec<String>,
    /// Home directories created for new users.
    pub created_homes: Vec<String>,
    /// Users removed because `system.lua` no longer declares them (their
    /// home directories are kept).
    pub removed_users: Vec<String>,
    /// Groups removed because `system.lua` no longer declares them.
    pub removed_groups: Vec<String>,
    /// Groups asked to be removed but kept, because they are still some
    /// user's primary group.
    pub kept_groups: Vec<String>,
    /// Declarations that could not be fully honoured, such as a group
    /// membership naming a group that does not exist.
    pub warnings: Vec<String>,
    /// In a dry run, each change in words, without password hashes.
    pub changes: Vec<Change>,
    /// Who could administer the system before, and who can after it.
    pub(crate) administrators: Administrators
}

impl AccountReport {
    /// Returns true when the reconciliation was a complete no-op.
    pub fn is_empty(&self) -> bool {
        self.created_groups.is_empty()
            && self.updated_groups.is_empty()
            && self.created_users.is_empty()
            && self.updated_users.is_empty()
            && self.removed_users.is_empty()
            && self.removed_groups.is_empty()
    }

    /// Human readable lines describing the report.
    #[must_use]
    pub fn lines(&self) -> Vec<String> {
        let mut lines = Vec::new();
        for (verb, kind, list) in [
            ("Created", "group", &self.created_groups),
            ("Created", "user", &self.created_users),
            ("Created", "home", &self.created_homes),
            ("Updated", "group", &self.updated_groups),
            ("Updated", "user", &self.updated_users),
            ("Removed", "user", &self.removed_users),
            ("Removed", "group", &self.removed_groups)
        ] {
            for name in list {
                lines.push(format!("{verb} {kind} '{name}'"));
            }
        }
        for warning in &self.warnings {
            lines.push(format!("Warning: {warning}"));
        }
        lines
    }
}

/// A single parsed line of `/etc/passwd`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PasswdEntry {
    /// Human readable name.
    name: String,
    /// Hash from the password database, or `x` when the entry has no password.
    password: String,
    /// Numeric user id.
    uid: u32,
    /// Numeric group id.
    gid: u32,
    /// Free-form comment field.
    gecos: String,
    /// Home directory path.
    home: String,
    /// Login shell path.
    shell: String
}

impl PasswdEntry {
    /// Parses one line of `/etc/passwd`.
    ///
    /// # Errors
    ///
    /// Returns an error if the line has too few fields to be a passwd entry, or
    /// if the uid or gid fields are not numbers.
    fn parse(line: &str) -> Result<Self> {
        let fields: Vec<&str> = line.split(':').collect();

        // Destructuring does the arity check and names the fields at the same
        // time, which removes the separate length check that would otherwise
        // have to be trusted to keep every index below in bounds.
        let [name, password, uid, gid, gecos, home, shell, ..] =
            fields.as_slice()
        else {
            bail!("Malformed passwd entry");
        };

        Ok(Self {
            name: (*name).to_string(),
            password: (*password).to_string(),
            uid: uid.parse().context("Bad UID in passwd entry")?,
            gid: gid.parse().context("Bad GID in passwd entry")?,
            gecos: (*gecos).to_string(),
            home: (*home).to_string(),
            shell: (*shell).to_string()
        })
    }

    /// Renders the entry back into its single-line database form.
    fn to_line(&self) -> String {
        format!(
            "{}:{}:{}:{}:{}:{}:{}",
            self.name,
            self.password,
            self.uid,
            self.gid,
            self.gecos,
            self.home,
            self.shell
        )
    }
}

/// Today, as the days since 1970-01-01 that `/etc/shadow` counts in.
fn days_since_epoch() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    (secs / 86_400).to_string()
}

/// A single parsed line of `/etc/shadow`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ShadowEntry {
    /// Human readable name.
    name: String,
    /// Content digest.
    hash: String,
    /// Days since the epoch of the last password change.
    last_change: String,
    /// Minimum password age in days.
    min: String,
    /// Maximum password age in days.
    max: String,
    /// Password expiry warning period in days.
    warn: String,
    /// Days of inactivity before the account is locked.
    inactive: String,
    /// Days since the epoch after which the account expires.
    expire: String,
    /// Account flags.
    flag: String
}

impl ShadowEntry {
    /// Parses one line of the database.
    fn parse(line: &str) -> Result<Self> {
        let fields: Vec<&str> = line.split(':').collect();

        let [
            name,
            hash,
            last_change,
            min,
            max,
            warn,
            inactive,
            expire,
            flag,
            ..
        ] = fields.as_slice()
        else {
            bail!("Malformed shadow entry");
        };

        // Every field but the hash is an ageing parameter, and all of them are
        // kept as strings so an unrecognised value round-trips untouched rather
        // than being silently normalised to zero.
        Ok(Self {
            name: (*name).to_string(),
            hash: (*hash).to_string(),
            last_change: (*last_change).to_string(),
            min: (*min).to_string(),
            max: (*max).to_string(),
            warn: (*warn).to_string(),
            inactive: (*inactive).to_string(),
            expire: (*expire).to_string(),
            flag: (*flag).to_string()
        })
    }

    /// Renders the entry back into its single-line database form.
    fn to_line(&self) -> String {
        format!(
            "{}:{}:{}:{}:{}:{}:{}:{}:{}",
            self.name,
            self.hash,
            self.last_change,
            self.min,
            self.max,
            self.warn,
            self.inactive,
            self.expire,
            self.flag
        )
    }

    /// Builds a shadow entry for a brand new account.
    ///
    /// `hash` is written verbatim so an administrator can paste the output of
    /// `zoi system secret hash` straight into `system.lua`. A user with no
    /// password gets `!`, which is "locked" to `crypt(3)`: no password can ever
    /// match it, but the account itself stays usable for `su -` from root and
    /// for SSH key login. That is deliberately different from `*` (also locked,
    /// but `su` refuses), because a locked-but-usable account is what you want
    /// when the key material arrives later.
    fn new(name: &str, hash: Option<&str>) -> Self {
        Self {
            name: name.to_string(),
            hash: hash
                .map_or_else(|| "!".into(), std::string::ToString::to_string),
            // The password was set today. `0` would mean "must change at
            // next login" (shadow(5)), which would throw away the password
            // the user just chose, at their first login.
            last_change: days_since_epoch(),
            min: "0".into(),
            max: "99999".into(),
            warn: "7".into(),
            inactive: String::new(),
            expire: String::new(),
            flag: String::new()
        }
    }
}

/// A single parsed line of `/etc/group`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct GroupEntry {
    /// Human readable name.
    name: String,
    /// Hash from the password database, or `x` when the entry has no password.
    password: String,
    /// Numeric group id.
    gid: u32,
    /// Members of this group.
    members: Vec<String>
}

impl GroupEntry {
    /// Parses one line of `/etc/group`.
    ///
    /// # Errors
    ///
    /// Returns an error if the line has too few fields to be a group entry, or
    /// if the gid field is not a number.
    fn parse(line: &str) -> Result<Self> {
        let fields: Vec<&str> = line.split(':').collect();

        let [name, password, gid, members, ..] = fields.as_slice() else {
            bail!("Malformed group entry");
        };

        // A trailing empty field means "no members", which is spelled as an
        // empty comma list on disk.
        let members = if members.is_empty() {
            Vec::new()
        } else {
            members
                .split(',')
                .map(std::string::ToString::to_string)
                .collect()
        };

        Ok(Self {
            name: (*name).to_string(),
            password: (*password).to_string(),
            gid: gid.parse().context("Bad GID in group entry")?,
            members
        })
    }

    /// Renders the entry back into its single-line database form.
    fn to_line(&self) -> String {
        format!(
            "{}:{}:{}:{}",
            self.name,
            self.password,
            self.gid,
            self.members.join(",")
        )
    }
}

/// A single parsed line of `/etc/gshadow`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct GshadowEntry {
    /// Human readable name.
    name: String,
    /// Hash from the password database, or `x` when the entry has no password.
    password: String,
    /// Administrators of this group.
    admins: Vec<String>,
    /// Members of this group.
    members: Vec<String>
}

impl GshadowEntry {
    /// Parses one line of `/etc/gshadow`.
    ///
    /// # Errors
    ///
    /// Returns an error if the line has too few fields to be a gshadow entry.
    fn parse(line: &str) -> Result<Self> {
        let fields: Vec<&str> = line.split(':').collect();

        let [name, password, admins, members, ..] = fields.as_slice() else {
            bail!("Malformed gshadow entry");
        };
        let split_list = |raw: &str| -> Vec<String> {
            if raw.is_empty() {
                Vec::new()
            } else {
                raw.split(',')
                    .map(std::string::ToString::to_string)
                    .collect()
            }
        };
        Ok(Self {
            name: (*name).to_string(),
            password: (*password).to_string(),
            admins: split_list(admins),
            members: split_list(members)
        })
    }

    /// Renders the entry back into its single-line database form.
    fn to_line(&self) -> String {
        format!(
            "{}:{}:{}:{}",
            self.name,
            self.password,
            self.admins.join(","),
            self.members.join(",")
        )
    }
}

/// The four account databases, parsed and ready to mutate.
#[derive(Clone)]
struct AccountDb {
    /// Password database entries.
    passwd: Vec<PasswdEntry>,
    /// Shadow password database entries.
    shadow: Vec<ShadowEntry>,
    /// Supplementary groups.
    groups: Vec<GroupEntry>,
    /// Group shadow database entries.
    gshadow: Vec<GshadowEntry>,
    /// True when we created the files ourselves and therefore own the task of
    /// creating `/etc/skel`.
    is_new: bool
}

impl AccountDb {
    /// Reads the account databases out of `root`, tolerating absent files.
    ///
    /// A fresh sysroot has no `/etc/passwd` at all, so every reader has to
    /// accept "file not found" as "empty database" rather than failing.
    fn load(root: &Path) -> Result<Self> {
        let passwd_path = root.join("etc/passwd");
        let is_new = !passwd_path.exists();

        let passwd = read_entries(&passwd_path, PasswdEntry::parse)?;
        let shadow =
            read_entries(&root.join("etc/shadow"), ShadowEntry::parse)?;
        let groups = read_entries(&root.join("etc/group"), GroupEntry::parse)?;
        let gshadow =
            read_entries(&root.join("etc/gshadow"), GshadowEntry::parse)?;

        Ok(Self {
            passwd,
            shadow,
            groups,
            gshadow,
            is_new
        })
    }

    /// Find passwd.
    fn find_passwd(&self, name: &str) -> Option<&PasswdEntry> {
        self.passwd.iter().find(|e| e.name == name)
    }

    /// Find group.
    fn find_group(&self, name: &str) -> Option<&GroupEntry> {
        self.groups.iter().find(|e| e.name == name)
    }

    /// Find gshadow.
    fn find_gshadow(&self, name: &str) -> Option<&GshadowEntry> {
        self.gshadow.iter().find(|e| e.name == name)
    }

    /// Writes all four files back, creating parent directories as needed.
    fn save(&self, root: &Path) -> Result<()> {
        let etc = root.join("etc");
        fs::create_dir_all(&etc)
            .with_context(|| format!("Failed to create {}", etc.display()))?;

        // Password field is `x` for every account: authentication is delegated
        // to PAM via /etc/shadow. Writing a real hash here would leak it to
        // every process that can read passwd.
        write_file(
            &etc.join("passwd"),
            &render(&self.passwd, PasswdEntry::to_line),
            ACCOUNTS_MODE
        )?;
        write_file(
            &etc.join("group"),
            &render(&self.groups, GroupEntry::to_line),
            ACCOUNTS_MODE
        )?;

        // A new file has the mode from the start: nobody else can read the
        // hashes in between. The chmod is for files that had another one.
        write_file(
            &etc.join("shadow"),
            &render(&self.shadow, ShadowEntry::to_line),
            SHADOW_MODE
        )?;
        write_file(
            &etc.join("gshadow"),
            &render(&self.gshadow, GshadowEntry::to_line),
            GSHADOW_MODE
        )?;
        set_mode(&etc.join("shadow"), SHADOW_MODE)?;
        set_mode(&etc.join("gshadow"), GSHADOW_MODE)?;

        Ok(())
    }

    /// Lowest unused UID at or above `start`.
    ///
    /// Scans rather than tracking a counter, so a hand-edited `/etc/passwd`
    /// cannot cause a collision later.
    fn next_free_uid(&self, start: u32) -> u32 {
        let used: HashSet<u32> = self.passwd.iter().map(|e| e.uid).collect();
        (start..u32::MAX)
            .find(|uid| !used.contains(uid))
            .unwrap_or(start)
    }

    /// Whether an account has `uid`.
    fn has_uid(&self, uid: u32) -> bool {
        self.passwd.iter().any(|e| e.uid == uid)
    }

    /// Lowest unused GID at or above `start`.
    fn next_free_gid(&self, start: u32) -> u32 {
        let used: HashSet<u32> = self.groups.iter().map(|e| e.gid).collect();
        (start..u32::MAX)
            .find(|gid| !used.contains(gid))
            .unwrap_or(start)
    }
}

/// Appends `value` to `list` only when it is not already present.
///
/// The report lists are deduplicated because a single user can be reported
/// through several independent changes (shadow hash plus group membership),
/// and printing "Updated user 'alice'" three times reads like a bug.
fn push_unique(list: &mut Vec<String>, value: &str) {
    if !list.iter().any(|v| v == value) {
        list.push(value.to_string());
    }
}

/// Reads a file into entry lines, returning empty when the file is absent.
fn read_optional(path: &Path) -> Result<Vec<String>> {
    match fs::read_to_string(path) {
        Ok(content) => Ok(content
            .lines()
            .map(str::trim_end)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .map(std::string::ToString::to_string)
            .collect()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => {
            Err(e).with_context(|| format!("Failed to read {}", path.display()))
        }
    }
}

/// Reads the entries of the database at `path`. An error says which entry it
/// is and not what is in it: that may be a password hash.
fn read_entries<T>(
    path: &Path,
    parse: fn(&str) -> Result<T>
) -> Result<Vec<T>> {
    read_optional(path)?
        .iter()
        .enumerate()
        .map(|(index, line)| {
            parse(line).with_context(|| {
                format!("Cannot read entry {} of {}", index + 1, path.display())
            })
        })
        .collect()
}

/// Joins rendered entries into file content, preserving declaration order.
fn render<T>(entries: &[T], to_line: fn(&T) -> String) -> String {
    let mut out = String::new();
    for entry in entries {
        out.push_str(&to_line(entry));
        out.push('\n');
    }
    out
}

/// Writes `content` to `path` in one step, only when it differs, and returns
/// whether it wrote. A new file gets `mode`. Skipping identical writes keeps
/// `apply` from touching mtimes, which would otherwise churn backups and trip
/// `changed-files` tooling.
fn write_file(path: &Path, content: &str, mode: u32) -> Result<bool> {
    if has_text(path, content) {
        return Ok(false);
    }
    zoi_core::atomic::write(path, content, mode)?;
    Ok(true)
}

/// Whether the file at `path` holds exactly `content`.
fn has_text(path: &Path, content: &str) -> bool {
    fs::read_to_string(path).is_ok_and(|text| text == content)
}

/// Applies a mode to a file that may not exist yet.
fn set_mode(path: &Path, mode: u32) -> Result<()> {
    if !path.exists() {
        return Ok(());
    }
    zoi_core::utils::set_mode(path, mode)
        .with_context(|| format!("Failed to chmod {}", path.display()))
}

/// Validates a login name against the portable subset of POSIX portable
/// usernames, so we reject a name that would produce an unparsable passwd file.
fn validate_username(name: &str) -> Result<()> {
    if name.is_empty() {
        bail!("Username must not be empty");
    }
    if name.len() > 32 {
        bail!("Username '{name}' is longer than the 32 character limit");
    }
    let mut chars = name.chars();
    let first = chars.next().expect("name was checked non-empty above");
    if !first.is_ascii_alphabetic() && first != '_' {
        bail!(
            "Username '{name}' must start with an ASCII letter or underscore"
        );
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.')
    {
        bail!("Username '{name}' contains an unsupported character");
    }
    Ok(())
}

/// The password hash `cfg` declares, as it is written in `system.lua`.
fn declared_password(cfg: &UserConfig) -> Option<&str> {
    cfg.password_hash.as_deref().filter(|hash| !hash.is_empty())
}

/// Whether `hash` can stand in `/etc/shadow`: a hash `crypt(3)` knows, or
/// one of the marks of an account without a password (`!`, `*`). Plain text
/// or an Argon2 hash would match no password, and a `:` or a line break
/// would break the file.
fn valid_password_hash(hash: &str) -> bool {
    hash.starts_with(['$', '!', '*'])
        && !hash.starts_with("$argon2")
        && !hash
            .chars()
            .any(|c| c == ':' || c.is_whitespace() || c.is_control())
}

/// Whether a password can match `hash` from `/etc/shadow`: one of the forms
/// `crypt(3)` makes, of the length it makes, or empty, which asks for none. A
/// mistyped or cut off hash looks like a password and lets nobody in.
fn matches_a_password(hash: &str) -> bool {
    /// Whether `text` has only the characters of a hash.
    fn is_plain(text: &str) -> bool {
        text.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '/')
    }
    let Some(rest) = hash.strip_prefix('$') else {
        // DES, plain and extended.
        return hash.is_empty()
            || (hash.len() == 13 && is_plain(hash))
            || (hash.len() == 20
                && hash.strip_prefix('_').is_some_and(is_plain));
    };
    let Some((method, rest)) = rest.split_once('$') else {
        return false;
    };
    // bcrypt has its salt and hash in one, and Sun's MD5 its rounds in the
    // method.
    let (length, fields) = match method {
        "1" => (22, 2..=2),
        "2a" | "2b" | "2x" | "2y" => (53, 2..=2),
        "5" | "sm3" => (43, 2..=3),
        "6" => (86, 2..=3),
        "7" => (43, 2..=2),
        "y" | "gy" | "sm3y" => (43, 3..=3),
        "sha1" => (28, 3..=3),
        _ if method == "md5" || method.starts_with("md5,") => (22, 2..=3),
        _ => return false
    };
    fields.contains(&rest.split('$').count())
        && rest
            .rsplit('$')
            .next()
            .is_some_and(|last| last.len() == length && is_plain(last))
}

/// Checks a `home` or `shell` (`what`) declared for user `name`: `:` or a
/// line break in it would break `/etc/passwd`.
fn check_user_path(what: &str, name: &str, path: &str) -> Result<()> {
    if !path.starts_with('/')
        || path.chars().any(|c| c == ':' || c.is_control())
    {
        bail!(
            "The {what} '{}' of user '{name}' must be an absolute path \
             without ':' or control characters",
            path.escape_debug()
        );
    }
    Ok(())
}

/// Validates a group name using the same rules portable usernames follow.
fn validate_group_name(name: &str) -> Result<()> {
    if name.is_empty() {
        bail!("Group name must not be empty");
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.')
    {
        bail!("Group name '{name}' contains an unsupported character");
    }
    Ok(())
}

/// Creates a group if it is missing and records the change.
///
/// A new group gets the `gid` `system.lua` declares, which must not belong
/// to another group, or else the lowest free GID from 1000.
///
/// An existing group is left alone, GID included (a different declared GID
/// is reported as a warning). `system.lua` is a source of truth for
/// *existence*, not for every attribute: `root`, `wheel`, `disk` and friends
/// ship in the base packages with deliberate GIDs and memberships, and a
/// declarative file that reassigns their GID on every apply would fight the
/// packages that own them (and orphan the files owned by the old GID).
///
/// # Errors
///
/// Returns an error if the name is invalid, or the declared GID belongs to
/// another group.
fn ensure_group(
    db: &mut AccountDb,
    name: &str,
    cfg: &GroupConfig,
    report: &mut AccountReport
) -> Result<u32> {
    validate_group_name(name)?;

    if let Some(existing) = db.find_group(name) {
        if let Some(gid) = cfg.gid
            && gid != existing.gid
        {
            report.warnings.push(format!(
                "group '{name}' already exists with GID {}, not the {gid} \
                 system.lua declares; its GID is left as it is",
                existing.gid
            ));
        }
        return Ok(existing.gid);
    }

    let gid = match cfg.gid {
        Some(gid) => {
            if let Some(other) = db.groups.iter().find(|g| g.gid == gid) {
                bail!(
                    "Group '{name}' cannot have GID {gid}: group '{}' already \
                     has it",
                    other.name
                );
            }
            gid
        }
        None => db.next_free_gid(FIRST_USER_GID)
    };

    add_group(db, name, gid);
    report.created_groups.push(name.to_string());
    Ok(gid)
}

/// Adds group `name` with `gid` to `/etc/group`, and to `/etc/gshadow`
/// unless it is there already (a half-written base image).
fn add_group(db: &mut AccountDb, name: &str, gid: u32) {
    db.groups.push(GroupEntry {
        name: name.to_string(),
        password: "x".into(),
        gid,
        members: Vec::new()
    });
    if db.find_gshadow(name).is_none() {
        db.gshadow.push(GshadowEntry {
            name: name.to_string(),
            password: "!".into(),
            admins: Vec::new(),
            members: Vec::new()
        });
    }
}

/// Who owns the directories in `/home` under `root`: each path in the
/// system, with its UID and GID. A `/home` kept from an earlier system has
/// some before their users exist.
fn home_owners(root: &Path) -> Vec<(String, u32, u32)> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        fs::read_dir(root.join("home"))
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| {
                let meta =
                    entry.metadata().ok().filter(fs::Metadata::is_dir)?;
                let name = entry.file_name().into_string().ok()?;
                if name.starts_with(UNFINISHED_HOME) {
                    return None;
                }
                Some((format!("/home/{name}"), meta.uid(), meta.gid()))
            })
            .collect()
    }
    #[cfg(not(unix))]
    {
        let _ = root;
        Vec::new()
    }
}

/// Applies one declared user to the account databases.
///
/// `owners` are the home directories there already ([`home_owners`]): a new
/// user gets the UID and GID its own belongs to, and no other user's.
/// `previous` is what the last applied `system.lua` declared for the user.
/// `dry_run` only changes the words of a warning.
///
/// Returns `true` when the account is new, so the caller knows it also owns
/// the home directory.
fn ensure_user(
    db: &mut AccountDb,
    name: &str,
    cfg: &UserConfig,
    previous: Option<&UserConfig>,
    owners: &[(String, u32, u32)],
    dry_run: bool,
    report: &mut AccountReport
) -> Result<bool> {
    validate_username(name)?;
    if let Some(home) = cfg.home.as_deref().filter(|h| !h.is_empty()) {
        check_user_path("home", name, home)?;
        // `/home/alice/../../../etc` would lead back out of the sysroot, and
        // let `system.lua` create directories on the build host.
        if home.split('/').any(|part| part == "..") {
            bail!(
                "Home directory '{home}' for user '{name}' must not contain \
                 '..' components"
            );
        }
    }
    if let Some(shell) = cfg.shell.as_deref().filter(|s| !s.is_empty()) {
        check_user_path("shell", name, shell)?;
    }

    let existing_entry = db.find_passwd(name).cloned();
    let is_new = existing_entry.is_none();

    // --- Pick a UID ---
    // An existing account keeps its UID. Changing a UID underneath a home
    // directory full of files would orphan every one of them.
    // A new account whose home directory is already there (a kept /home)
    // gets the UID its files belong to.
    let new_home = cfg
        .home
        .clone()
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| format!("/home/{name}"));
    let owner = owners
        .iter()
        .find(|(home, uid, _)| {
            *home == new_home && *uid >= FIRST_USER_UID && !db.has_uid(*uid)
        })
        .filter(|_| is_new);
    let uid = match (&existing_entry, owner) {
        (Some(entry), _) => entry.uid,
        (None, Some((_, uid, _))) => *uid,
        (None, None) => {
            // Nor one whose files are in another's home directory.
            let mut uid = db.next_free_uid(FIRST_USER_UID);
            while owners.iter().any(|(_, u, _)| *u == uid) {
                uid = db.next_free_uid(uid.saturating_add(1));
            }
            uid
        }
    };

    // --- Primary group ---
    // A same-named group, which is what every mainstream distro does. An
    // existing account without one keeps its GID. A new account gets a
    // private group named after it, as `useradd -U` makes, with the GID
    // equal to its UID when that is free: a GID with no group behind it
    // would leave its files owned by a nameless group.
    let primary_gid = if let Some(group) = db.find_group(name) {
        group.gid
    } else if let Some(entry) = &existing_entry {
        entry.gid
    } else {
        let taken = |gid: u32| db.groups.iter().any(|g| g.gid == gid);
        let gid = match owner {
            Some((_, _, gid)) if *gid >= FIRST_USER_GID && !taken(*gid) => *gid,
            _ if taken(uid) => db.next_free_gid(FIRST_USER_GID),
            _ => uid
        };
        add_group(db, name, gid);
        report.created_groups.push(name.to_string());
        gid
    };

    // --- Supplementary groups ---
    // Union of the declared groups and whatever the account already has,
    // except what only an earlier system.lua asked for: a membership some
    // package or person added stays. Nothing is implied: `wheel` (sudo) only
    // when declared, so a user who may not administer the machine cannot.
    let wanted_groups: Vec<String> = cfg.groups.clone().unwrap_or_default();

    let home = cfg
        .home
        .clone()
        .or_else(|| existing_entry.as_ref().map(|e| e.home.clone()))
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| format!("/home/{name}"));
    let shell = cfg
        .shell
        .clone()
        .or_else(|| existing_entry.as_ref().map(|e| e.shell.clone()))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "/bin/sh".to_string());

    // The declared password is the account's first one: it is written for a
    // new account, and again only when the declared value itself changed.
    // Otherwise every apply would put it back after `passwd`. A `ZOISEC:`
    // value is decrypted first, so an encrypted secret can be used directly.
    let set_password = is_new
        || !db.shadow.iter().any(|e| e.name == name)
        || previous.and_then(declared_password) != declared_password(cfg);
    let password_hash = match declared_password(cfg) {
        Some(value) if set_password => {
            let hash =
                crate::secret::decrypt_secret(value).with_context(|| {
                    format!("Failed to decrypt password for user '{name}'")
                })?;
            if !valid_password_hash(&hash) {
                bail!(
                    "The password_hash of user '{name}' is not a hash a login \
                     can check: make one with `zoi system secret hash`"
                );
            }
            Some(hash)
        }
        _ => None
    };

    // The full name is the comment's first field; a user's other fields
    // (office, phones), and a name set with chfn or in a desktop's settings
    // when none is declared, are kept.
    let old_gecos = existing_entry
        .as_ref()
        .map(|e| e.gecos.as_str())
        .filter(|g| !g.is_empty());
    let gecos = match cfg.full_name.as_deref().map(str::trim) {
        Some(full) if !full.is_empty() => {
            if !valid_full_name(full) {
                bail!(
                    "The full name of user '{name}' must not contain ':', ',' \
                     or control characters"
                );
            }
            match old_gecos.and_then(|g| g.split_once(',')) {
                Some((_, rest)) => format!("{full},{rest}"),
                None => full.to_string()
            }
        }
        _ => old_gecos.unwrap_or(name).to_string()
    };

    let new_entry = PasswdEntry {
        name: name.to_string(),
        password: "x".into(),
        uid,
        gid: primary_gid,
        gecos,
        home: home.clone(),
        shell
    };

    if let Some(existing) = &existing_entry {
        if *existing != new_entry {
            let slot = db
                .passwd
                .iter_mut()
                .find(|e| e.name == name)
                .expect("passwd entry exists");
            *slot = new_entry;
            report.updated_users.push(name.to_string());
        }
    } else {
        db.passwd.push(new_entry);
        report.created_users.push(name.to_string());
    }

    // --- Shadow ---
    // A new account with no password is locked (`!`). An existing account
    // keeps the hash it has unless there is one to set, see above.
    // Located by mutable reference rather than by index: the update needs both
    // halves of a compare-and-set, and holding the slot across the comparison
    // avoids re-searching the table.
    match db.shadow.iter_mut().find(|e| e.name == name) {
        Some(slot) => {
            // `clone_from` reuses the existing allocation when the new hash is
            // the same length, which is the common case for a re-run apply.
            if let Some(hash) = &password_hash
                && slot.hash != *hash
            {
                slot.hash.clone_from(hash);
                slot.last_change = days_since_epoch();
                push_unique(&mut report.updated_users, name);
            }
        }
        None => {
            db.shadow
                .push(ShadowEntry::new(name, password_hash.as_deref()));
        }
    }

    // --- Group membership ---
    for group in &wanted_groups {
        // Only touch groups that exist. A user declaring a group that no
        // package created is a configuration error, but failing the whole
        // apply over it would be worse: we report it and carry on.
        let Some(entry) = db.groups.iter_mut().find(|e| e.name == *group)
        else {
            report.warnings.push(if dry_run {
                format!(
                    "group '{group}' does not exist now: user '{name}' is \
                     added to it only if a package that is installed first \
                     makes it"
                )
            } else {
                format!(
                    "user '{name}' references group '{group}', which does not \
                     exist; skipped"
                )
            });
            continue;
        };

        if !entry.members.iter().any(|m| m == name) {
            entry.members.push(name.to_string());
            entry.members.sort();
            push_unique(&mut report.updated_users, name);
        }

        // Mirror into gshadow so `grpck` stays quiet.
        if let Some(gs) = db.gshadow.iter_mut().find(|e| e.name == *group) {
            if !gs.members.iter().any(|m| m == name) {
                gs.members.push(name.to_string());
                gs.members.sort();
            }
        } else {
            db.gshadow.push(GshadowEntry {
                name: group.clone(),
                password: "!".into(),
                admins: Vec::new(),
                members: vec![name.to_string()]
            });
        }
    }

    let dropped = previous
        .and_then(|p| p.groups.as_ref())
        .into_iter()
        .flatten()
        .filter(|group| !wanted_groups.contains(group));
    for group in dropped {
        if let Some(entry) = db.groups.iter_mut().find(|e| e.name == *group)
            && entry.members.iter().any(|m| m == name)
        {
            entry.members.retain(|m| m != name);
            push_unique(&mut report.updated_users, name);
        }
        if let Some(gs) = db.gshadow.iter_mut().find(|e| e.name == *group) {
            gs.members.retain(|m| m != name);
        }
    }

    Ok(is_new)
}

/// Creates a new user's home directory from `/etc/skel` when it is missing.
///
/// Copying `skel` rather than creating an empty directory is what makes a
/// `ZoiOS` account behave like a distro account: the administrator gets their
/// `.bashrc` and `.profile` instead of a bare `$HOME`.
///
/// It gets its name only once it is complete and its user's. Stopped in the
/// middle, it would otherwise look like a home that was there already, and
/// stay root's. With `dry_run` it is only reported.
fn create_home(
    db: &AccountDb,
    root: &Path,
    name: &str,
    dry_run: bool,
    report: &mut AccountReport
) -> Result<()> {
    let Some(entry) = db.find_passwd(name) else {
        return Ok(());
    };
    let home = entry.home.as_str();
    let home_path = root.join(home.trim_start_matches('/'));
    if home_path.exists() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            let owner = fs::metadata(&home_path)?.uid();
            if owner != entry.uid {
                report.warnings.push(format!(
                    "the home directory '{home}' of the new user '{name}' was \
                     there already and belongs to UID {owner}, not to {}",
                    entry.uid
                ));
            }
        }
        return Ok(());
    }
    if dry_run {
        report.created_homes.push(home.to_string());
        return Ok(());
    }

    let parent = home_path.parent().unwrap_or(root);
    fs::create_dir_all(parent)
        .with_context(|| format!("Failed to create {}", parent.display()))?;
    let unfinished = parent.join(format!("{UNFINISHED_HOME}{name}"));
    remove_any(&unfinished)?;
    let made = fill_home(db, &root.join("etc/skel"), &unfinished, name)
        .and_then(|()| Ok(fs::rename(&unfinished, &home_path)?));
    if let Err(e) = made {
        let _ = remove_any(&unfinished);
        return Err(e).with_context(|| {
            format!("Failed to create the home directory {home}")
        });
    }

    zoi_core::selinux::label_tree(&home_path);

    report.created_homes.push(home.to_string());
    Ok(())
}

/// Removes what is at `path`, if anything is.
fn remove_any(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(_) => Ok(())
    }
    .with_context(|| format!("Failed to remove {}", path.display()))
}

/// Makes the directory `path` with a copy of `skel`, all of it `name`'s and
/// closed to others from the start: the next user to log in must not be able
/// to read the previous one's private keys.
fn fill_home(
    db: &AccountDb,
    skel: &Path,
    path: &Path,
    name: &str
) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        fs::DirBuilder::new().mode(0o700).create(path)?;
    }
    #[cfg(not(unix))]
    fs::create_dir(path)?;
    if skel.is_dir() {
        copy_dir(skel, path)?;
    }
    #[cfg(unix)]
    chown_tree(path, name, db)?;
    #[cfg(not(unix))]
    let _ = (name, db);
    Ok(())
}

/// Gives a home directory just created, and the files copied into it from
/// `/etc/skel`, to its user. Symlinks are changed themselves, not followed.
#[cfg(unix)]
fn chown_tree(path: &Path, name: &str, db: &AccountDb) -> Result<()> {
    let Some(entry) = db.find_passwd(name) else {
        return Ok(());
    };
    match std::os::unix::fs::lchown(path, Some(entry.uid), Some(entry.gid)) {
        Ok(()) => {}
        // chown needs CAP_CHOWN. In an unprivileged container build the
        // ownership stays root, which is still a usable image.
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            return Ok(());
        }
        Err(e) => {
            return Err(e).with_context(|| {
                format!("Failed to chown {}", path.display())
            });
        }
    }
    if fs::symlink_metadata(path)?.is_dir() {
        for child in fs::read_dir(path)? {
            chown_tree(&child?.path(), name, db)?;
        }
    }
    Ok(())
}

/// Whether `name` can be a user's full name: `:` ends the passwd field and
/// `,` the name in it.
#[must_use]
pub fn valid_full_name(name: &str) -> bool {
    !name.chars().any(|c| c == ':' || c == ',' || c.is_control())
}

/// Whether `key` is one line of an `authorized_keys` file: a key type and
/// its base64, after options if there are any.
#[must_use]
pub fn valid_ssh_key(key: &str) -> bool {
    if key.trim_start().starts_with('#') || key.chars().any(char::is_control) {
        return false;
    }
    let words: Vec<&str> = key.split_whitespace().collect();
    words.windows(2).any(|pair| {
        let [kind, data] = pair else {
            return false;
        };
        ["ssh-", "ecdsa-", "sk-"].iter().any(|p| kind.starts_with(p))
            // Every key's data starts with the length of its type's name.
            && data.starts_with("AAAA")
            && data.len() >= 40
            && data
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "+/=".contains(c))
    })
}

/// Whether the key file at `path` is one Zoi wrote.
fn is_managed_key_file(path: &Path) -> bool {
    fs::read_to_string(path).is_ok_and(|t| t.starts_with(SSH_KEYS_HEADER))
}

/// Writes `name`'s declared SSH `keys` under `root`, or removes the file Zoi
/// wrote when there are none. Returns whether something changed, or with
/// `dry_run` would.
fn sync_ssh_keys(
    root: &Path,
    name: &str,
    keys: &[String],
    dry_run: bool
) -> Result<bool> {
    let path = root.join(SSH_KEYS_DIR).join(name);
    if keys.is_empty() {
        if !is_managed_key_file(&path) {
            return Ok(false);
        }
        if !dry_run {
            fs::remove_file(&path).with_context(|| {
                format!("Failed to remove {}", path.display())
            })?;
        }
        return Ok(true);
    }
    let mut text = SSH_KEYS_HEADER.to_string();
    for key in keys {
        text.push_str(key.trim());
        text.push('\n');
    }
    if dry_run {
        return Ok(!has_text(&path, &text));
    }
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)
            .with_context(|| format!("Failed to create {}", dir.display()))?;
        // sshd refuses keys others could write, and reads them as the user.
        set_mode(dir, 0o755)?;
    }
    let changed = write_file(&path, &text, 0o644)?;
    set_mode(&path, 0o644)?;
    Ok(changed)
}

/// The users under `root` with a key file Zoi wrote, sorted.
fn users_with_managed_keys(root: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(root.join(SSH_KEYS_DIR))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| is_managed_key_file(&entry.path()))
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect();
    names.sort();
    names
}

/// The sshd configuration files under `root`, besides [`SSHD_DROP_IN`], that
/// make sshd read keys from somewhere else than the usual place. sshd uses
/// one `AuthorizedKeysFile` only, so those keys and Zoi's exclude each
/// other.
fn other_key_settings(root: &Path) -> Vec<String> {
    let mut files = vec!["etc/ssh/sshd_config".to_string()];
    files.extend(
        fs::read_dir(root.join("etc/ssh/sshd_config.d"))
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| entry.file_name().into_string().ok())
            .map(|name| format!("etc/ssh/sshd_config.d/{name}"))
            .filter(|file| {
                file != SSHD_DROP_IN
                    && Path::new(file).extension().is_some_and(|e| e == "conf")
            })
    );
    files.retain(|file| {
        fs::read_to_string(root.join(file))
            .is_ok_and(|text| sets_other_key_files(&text))
    });
    files.sort();
    files
}

/// Whether the sshd configuration `text` sets an `AuthorizedKeysFile` for
/// all users (before any `Match`) that [`SSHD_DROP_IN`] does not include.
fn sets_other_key_files(text: &str) -> bool {
    for line in text.lines() {
        let mut words = line
            .split(|c: char| c.is_whitespace() || c == '=' || c == '"')
            .filter(|word| !word.is_empty());
        let keyword = words.next().unwrap_or_default();
        if keyword.eq_ignore_ascii_case("Match") {
            return false;
        }
        if keyword.eq_ignore_ascii_case("AuthorizedKeysFile") {
            return words.any(|path| {
                ![
                    ".ssh/authorized_keys",
                    "%h/.ssh/authorized_keys",
                    "/etc/ssh/authorized_keys.d/%u"
                ]
                .contains(&path)
            });
        }
    }
    false
}

/// Makes sshd read the declared keys while there are `any`: writes or removes
/// [`SSHD_DROP_IN`]. Returns whether it changed, or with `dry_run` would.
fn sync_sshd_drop_in(root: &Path, any: bool, dry_run: bool) -> Result<bool> {
    let path = root.join(SSHD_DROP_IN);
    if dry_run {
        Ok(if any {
            !has_text(&path, SSHD_DROP_IN_TEXT)
        } else {
            path.exists()
        })
    } else if any {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir).with_context(|| {
                format!("Failed to create {}", dir.display())
            })?;
        }
        let changed = write_file(&path, SSHD_DROP_IN_TEXT, 0o644)?;
        set_mode(&path, 0o644)?;
        Ok(changed)
    } else if path.exists() {
        fs::remove_file(&path)
            .with_context(|| format!("Failed to remove {}", path.display()))?;
        Ok(true)
    } else {
        Ok(false)
    }
}

/// Whether the file at `path` holds an SSH key.
fn holds_ssh_key(path: &Path) -> bool {
    fs::read_to_string(path).is_ok_and(|text| text.lines().any(valid_ssh_key))
}

/// Where `path`, a path inside the system under `root`, leads there: links
/// are read as that system reads them. `None` when they lead in a circle.
pub(crate) fn place_in(root: &Path, path: &Path) -> Option<PathBuf> {
    use std::path::Component;

    let parts = |path: &Path| -> Vec<_> {
        path.components()
            .rev()
            .filter(|part| {
                matches!(part, Component::Normal(_) | Component::ParentDir)
            })
            .map(|part| part.as_os_str().to_owned())
            .collect()
    };
    let mut place = root.to_path_buf();
    // The next one is at the end.
    let mut left = parts(path);
    let mut links = 0;
    while let Some(part) = left.pop() {
        if part == ".." {
            if place != root {
                place.pop();
            }
            continue;
        }
        let next = place.join(&part);
        let Ok(target) = fs::read_link(&next) else {
            place = next;
            continue;
        };
        links += 1;
        // As many as the kernel follows.
        if links > 40 {
            return None;
        }
        if target.has_root() {
            place = root.to_path_buf();
        }
        left.extend(parts(&target));
    }
    Some(place)
}

/// Whether the login shell `shell` of `/etc/passwd` is a program the system
/// under `root` has. Without one, `login` starts `/bin/sh`.
fn is_shell_there(root: &Path, shell: &str) -> bool {
    let shell = if shell.is_empty() { "/bin/sh" } else { shell };
    place_in(root, Path::new(shell))
        .and_then(|path| fs::metadata(path).ok())
        .is_some_and(|meta| {
            #[cfg(unix)]
            let runs = {
                use std::os::unix::fs::PermissionsExt as _;
                meta.permissions().mode() & 0o111 != 0
            };
            #[cfg(not(unix))]
            let runs = true;
            meta.is_file() && runs
        })
}

/// Somebody who can log in and administer the system.
#[derive(Debug, Clone, Default)]
pub(crate) struct Administrator {
    /// The login name.
    pub(crate) name: String,
    /// Whether it is root itself, who needs no `sudo`.
    pub(crate) is_root: bool,
    /// Whether there is a password; else it is only an SSH key.
    pub(crate) has_password: bool,
    /// The login shell in `/etc/passwd`.
    pub(crate) shell: String
}

/// Who can log in and administer the system around a change.
#[derive(Debug, Clone, Default)]
pub(crate) struct Administrators {
    /// Those who could before it.
    pub(crate) before: Vec<Administrator>,
    /// Those who can after it. In a dry run a shell that is missing counts
    /// when all depends on it, as a package may still bring it.
    pub(crate) after: Vec<Administrator>
}

/// Who in `db` can log in and administer the system: root and the members of
/// an [`ADMIN_GROUPS`] group, with a shell that `can_start`, and with a
/// password or an SSH key. `declared_key` says for a user whether their file
/// in [`SSH_KEYS_DIR`] has one; their own `authorized_keys` is looked up.
fn administrators(
    db: &AccountDb,
    root: &Path,
    declared_key: impl Fn(&str) -> bool,
    can_start: impl Fn(&str) -> bool
) -> Vec<Administrator> {
    let mut found = Vec::new();
    for user in &db.passwd {
        let is_root = user.uid == 0;
        let admin = is_root
            || db.groups.iter().any(|group| {
                ADMIN_GROUPS.contains(&group.name.as_str())
                    && (group.gid == user.gid
                        || group.members.contains(&user.name))
            });
        let shell = user.shell.rsplit('/').next().unwrap_or_default();
        if !admin
            || matches!(shell, "nologin" | "false")
            || !can_start(&user.shell)
        {
            continue;
        }
        let has_password = db.shadow.iter().any(|entry| {
            entry.name == user.name && matches_a_password(&entry.hash)
        });
        let own_keys = root
            .join(user.home.trim_start_matches('/'))
            .join(".ssh/authorized_keys");
        if has_password || declared_key(&user.name) || holds_ssh_key(&own_keys)
        {
            found.push(Administrator {
                name: user.name.clone(),
                is_root,
                has_password,
                shell: user.shell.clone()
            });
        }
    }
    found
}

/// An account that can log in and is meant to administer the system.
#[derive(Debug)]
pub(crate) struct AdminAccount {
    /// The login name.
    pub(crate) name: String,
    /// The user ID.
    pub(crate) uid: u32,
    /// The home directory.
    pub(crate) home: String,
    /// The groups it is in, by name.
    pub(crate) groups: Vec<String>,
    /// Whether it is root itself.
    pub(crate) is_root: bool,
    /// Whether there is a password.
    pub(crate) has_password: bool
}

/// The accounts of the system under `root` that are meant to administer it:
/// root and the members of an [`ADMIN_GROUPS`] group, with a shell that
/// starts. One that expires is left out. Whether they have an SSH key, and
/// may use `sudo`, is not looked at.
///
/// # Errors
///
/// Returns an error if the account files cannot be read.
pub(crate) fn admin_accounts(root: &Path) -> Result<Vec<AdminAccount>> {
    let db = AccountDb::load(root)?;
    let mut found = Vec::new();
    for user in &db.passwd {
        let groups: Vec<String> = db
            .groups
            .iter()
            .filter(|group| {
                group.gid == user.gid || group.members.contains(&user.name)
            })
            .map(|group| group.name.clone())
            .collect();
        let is_root = user.uid == 0;
        let admin = is_root
            || groups.iter().any(|g| ADMIN_GROUPS.contains(&g.as_str()));
        let shell = user.shell.rsplit('/').next().unwrap_or_default();
        let shadow = db.shadow.iter().find(|entry| entry.name == user.name);
        if !admin
            || matches!(shell, "nologin" | "false")
            || !is_shell_there(root, &user.shell)
            || shadow.is_some_and(|entry| !entry.expire.is_empty())
        {
            continue;
        }
        found.push(AdminAccount {
            name: user.name.clone(),
            uid: user.uid,
            home: user.home.clone(),
            groups,
            is_root,
            has_password: shadow
                .is_some_and(|entry| matches_a_password(&entry.hash))
        });
    }
    Ok(found)
}

/// Refuses a change after which nobody can log in and administer the system
/// any more. A system where nobody could `before` is not held back: it may
/// be one just being built.
fn check_lockout(
    before: &[Administrator],
    after: &[Administrator],
    allowed: bool
) -> Result<()> {
    if before.is_empty() || !after.is_empty() || allowed {
        return Ok(());
    }
    let names: Vec<&str> = before.iter().map(|a| a.name.as_str()).collect();
    bail!(
        "After this, nobody could log in and administer the system, so no \
         account was changed by this step. Until now these accounts can: {}. \
         In users({{...}}) in /etc/zoi/system.lua, leave one of them its \
         password (a whole hash from `zoi system secret hash`) or SSH key, a \
         login shell that is installed and the group wheel, and run `sudo zoi \
         system apply`. If nobody is to administer the system (also when a \
         rollback stopped here), declare that in system.lua and run `sudo zoi \
         system apply --anyway`",
        names.join(", ")
    )
}

/// [`administrators`] after a change to `db`. A preview runs before the
/// packages are installed, so a shell that is not there may still come: when
/// all depends on it, that is a warning in `report`.
fn administrators_after(
    db: &AccountDb,
    root: &Path,
    has_key: impl Fn(&str) -> bool,
    dry_run: bool,
    report: &mut AccountReport
) -> Vec<Administrator> {
    let there = |shell: &str| is_shell_there(root, shell);
    let found = administrators(db, root, &has_key, there);
    if !dry_run || !found.is_empty() {
        return found;
    }
    let found = administrators(db, root, &has_key, |_| true);
    if !found.is_empty() {
        let shells: Vec<String> = found
            .iter()
            .filter_map(|admin| db.find_passwd(&admin.name))
            .map(|user| format!("{} of {}", user.shell, user.name))
            .collect();
        report.warnings.push(format!(
            "the login shells of all administrators are missing ({}). Unless \
             a package in system.lua installs one, no account is changed",
            shells.join(", ")
        ));
    }
    found
}

/// A warning when administering the system takes `sudo`, and nobody has a
/// password to answer it with.
fn sudo_warning(administrators: &[Administrator]) -> Option<String> {
    if administrators.is_empty()
        || administrators.iter().any(|a| a.is_root || a.has_password)
    {
        return None;
    }
    let names: Vec<&str> =
        administrators.iter().map(|a| a.name.as_str()).collect();
    Some(format!(
        "the only administrators ({}) log in with an SSH key and have no \
         password, and sudo may ask for one. Give one of them a \
         password_hash, or make sure sudo asks for none (NOPASSWD)",
        names.join(", ")
    ))
}

/// Recursively copies `src` into `dst`, creating `dst` as needed.
///
/// `fs::copy` recurses manually instead of being handed to a helper crate
/// because the only thing we need is a plain byte copy of a small tree.
fn copy_dir(src: &Path, dst: &Path) -> Result<()> {
    fs::create_dir_all(dst)?;

    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        let target = dst.join(entry.file_name());

        if file_type.is_dir() {
            copy_dir(&entry.path(), &target)?;
        } else if file_type.is_symlink() {
            // Preserve symlinks from skel rather than resolving them, which is
            // how a real `useradd` behaves.
            let _ = fs::remove_file(&target);
            #[cfg(unix)]
            std::os::unix::fs::symlink(fs::read_link(entry.path())?, &target)?;
            #[cfg(not(unix))]
            fs::copy(entry.path(), &target)?;
        } else {
            fs::copy(entry.path(), &target)?;
        }
    }

    Ok(())
}

/// Reconciles `system.lua` groups and users against the account databases.
///
/// Groups are applied first because a user's supplementary memberships have to
/// resolve to real GIDs. Everything is written under the active sysroot, so the
/// same function serves both `zoi system apply` on a live machine and
/// `zoi system distro build` against a mounted target.
///
/// `dry_run` reports what would change without writing anything.
///
/// # Errors
///
/// Returns an error if any of the account databases cannot be read or
/// written under the active sysroot.
pub fn apply_accounts<S: std::hash::BuildHasher>(
    groups: &HashMap<String, GroupConfig, S>,
    users: &HashMap<String, UserConfig, S>,
    dry_run: bool
) -> Result<AccountReport> {
    let root = sysroot::get_sysroot().unwrap_or_else(|| PathBuf::from("/"));
    apply_accounts_in(&root, groups, users, dry_run)
}

/// The root-explicit form of [`apply_accounts`], for a system being built:
/// nothing was applied to it before, and nobody can be locked out of it.
///
/// The root is a parameter rather than read from the global sysroot so the
/// reconciliation logic can be tested against a temporary directory without
/// mutating process-wide state.
///
/// # Errors
///
/// Returns an error if a database is malformed, or cannot be read or
/// written under `root`.
pub fn apply_accounts_in<S: std::hash::BuildHasher>(
    root: &Path,
    groups: &HashMap<String, GroupConfig, S>,
    users: &HashMap<String, UserConfig, S>,
    dry_run: bool
) -> Result<AccountReport> {
    reconcile_accounts(
        root,
        groups,
        users,
        AccountOptions {
            dry_run,
            allow_lockout: true,
            previous: None
        }
    )
}

/// Makes the accounts under `root` what `groups` and `users` declare, as
/// [`apply_accounts_in`] does, compared with the configuration applied
/// before (see [`AccountOptions`]).
///
/// # Errors
///
/// Returns an error if a declaration is invalid, if a database is malformed
/// or cannot be read or written under `root`, or if nobody could log in and
/// administer the system afterwards and [`AccountOptions::allow_lockout`] is
/// not set.
pub fn reconcile_accounts<S: std::hash::BuildHasher>(
    root: &Path,
    groups: &HashMap<String, GroupConfig, S>,
    users: &HashMap<String, UserConfig, S>,
    options: AccountOptions<'_>
) -> Result<AccountReport> {
    if options.dry_run {
        let (report, _) =
            preview_accounts(root, groups, users, &[], &[], options)?;
        return Ok(report);
    }
    // From reading to writing.
    #[cfg(unix)]
    let _lock = zoi_core::accounts::lock(root, ACCOUNTS_LOCK_TIMEOUT)?;
    let mut db = AccountDb::load(root)?;
    let mut report = AccountReport::default();
    reconcile_in(&mut db, root, groups, users, options, &mut report)?;
    Ok(report)
}

/// What [`reconcile_accounts`] and then [`remove_accounts`] (for
/// `gone_users` and `gone_groups`) would do to the system under `root`, with
/// [`AccountReport::changes`]. Nothing is written, not even the lock.
///
/// Both work on the same databases in memory: somebody who may only go
/// because somebody new can administer the system is not refused.
///
/// The second value is why the accounts that are gone could not be removed,
/// when that is so; the report then has the other changes.
///
/// # Errors
///
/// As [`reconcile_accounts`].
pub(crate) fn preview_accounts<S: std::hash::BuildHasher>(
    root: &Path,
    groups: &HashMap<String, GroupConfig, S>,
    users: &HashMap<String, UserConfig, S>,
    gone_users: &[String],
    gone_groups: &[String],
    options: AccountOptions<'_>
) -> Result<(AccountReport, Option<anyhow::Error>)> {
    let options = AccountOptions {
        dry_run: true,
        ..options
    };
    let mut db = AccountDb::load(root)?;
    let before = db.clone();
    let mut report = AccountReport::default();
    reconcile_in(&mut db, root, groups, users, options, &mut report)?;

    let mut refused = None;
    if !gone_users.is_empty() || !gone_groups.is_empty() {
        let reconciled = db.clone();
        let mut removed = AccountReport::default();
        let has_key = |name: &str| will_have_key(root, users, name);
        match remove_in(
            &mut db,
            root,
            gone_users,
            gone_groups,
            &has_key,
            options,
            &mut removed
        ) {
            Ok(()) => {
                report
                    .updated_users
                    .retain(|name| !removed.removed_users.contains(name));
                report.removed_users = removed.removed_users;
                report.removed_groups = removed.removed_groups;
                report.kept_groups = removed.kept_groups;
                report.administrators.after = removed.administrators.after;
                for warning in &removed.warnings {
                    push_unique(&mut report.warnings, warning);
                }
            }
            Err(e) => {
                db = reconciled;
                refused = Some(e);
            }
        }
    }

    let mut changes = db_changes(&before, &db);
    changes.extend(
        report
            .created_homes
            .iter()
            .map(|home| Change::add(&format!("home directory {home}")))
    );
    // What is not in the databases: keys and subordinate IDs.
    changes.append(&mut report.changes);
    report.changes = changes;
    Ok((report, refused))
}

/// Whether user `name` can log in with a key once the declared `users` are
/// applied: a file Zoi wrote stays only for a user with `ssh_keys`.
fn will_have_key<S: std::hash::BuildHasher>(
    root: &Path,
    users: &HashMap<String, UserConfig, S>,
    name: &str
) -> bool {
    let file = root.join(SSH_KEYS_DIR).join(name);
    users
        .get(name)
        .and_then(|cfg| cfg.ssh_keys.as_ref())
        .is_some_and(|keys| !keys.is_empty())
        || (holds_ssh_key(&file) && !is_managed_key_file(&file))
}

/// How `after` differs from `before`, in words. A password is only said to
/// change.
fn db_changes(before: &AccountDb, after: &AccountDb) -> Vec<Change> {
    let mut changes = Vec::new();
    for group in &after.groups {
        match before.find_group(&group.name) {
            None => changes.push(Change::add(&format!(
                "group {} (GID {})",
                group.name, group.gid
            ))),
            Some(old) if old.gid != group.gid => {
                changes.push(Change::update(&format!(
                    "group {}: GID {} -> {}",
                    group.name, old.gid, group.gid
                )));
            }
            Some(_) => {}
        }
    }
    let hash = |db: &AccountDb, name: &str| {
        db.shadow
            .iter()
            .find(|entry| entry.name == name)
            .map(|entry| entry.hash.clone())
    };
    let member_of = |db: &AccountDb, name: &str| -> Vec<String> {
        db.groups
            .iter()
            .filter(|group| group.members.iter().any(|m| m == name))
            .map(|group| group.name.clone())
            .collect()
    };
    for user in &after.passwd {
        let name = user.name.as_str();
        let old = before.find_passwd(name);
        let mut words = Vec::new();
        if let Some(old) = old {
            for (what, old, new) in [
                ("GID", &old.gid.to_string(), &user.gid.to_string()),
                ("name", &old.gecos, &user.gecos),
                ("home", &old.home, &user.home),
                ("shell", &old.shell, &user.shell)
            ] {
                if old != new {
                    words.push(format!("{what} {old} -> {new}"));
                }
            }
            if hash(before, name) != hash(after, name) {
                words.push("the password changes".to_string());
            }
        } else {
            words.push(format!("UID {}", user.uid));
            words.push(format!("home {}", user.home));
            words.push(format!("shell {}", user.shell));
            if hash(after, name).is_none_or(|h| h.starts_with(['!', '*'])) {
                words.push("no password".to_string());
            }
        }
        let (was, is) = (member_of(before, name), member_of(after, name));
        for group in is.iter().filter(|group| !was.contains(group)) {
            words.push(format!("in group {group}"));
        }
        for group in was.iter().filter(|group| !is.contains(group)) {
            words.push(format!("no longer in group {group}"));
        }
        let text = described(&format!("user {name}"), &words);
        if old.is_none() {
            changes.push(Change::add(&text));
        } else if !words.is_empty() {
            changes.push(Change::update(&text));
        }
    }
    for user in &before.passwd {
        if after.find_passwd(&user.name).is_none() {
            changes.push(Change::remove(&format!(
                "user {} ({} is kept)",
                user.name, user.home
            )));
        }
    }
    for group in &before.groups {
        if after.find_group(&group.name).is_none() {
            changes.push(Change::remove(&format!("group {}", group.name)));
        }
    }
    changes
}

/// The work of [`reconcile_accounts`] on the databases `db`, read from
/// `root`. In a dry run only `db` changes, and what else would is added to
/// the report's `changes`.
fn reconcile_in<S: std::hash::BuildHasher>(
    db: &mut AccountDb,
    root: &Path,
    groups: &HashMap<String, GroupConfig, S>,
    users: &HashMap<String, UserConfig, S>,
    options: AccountOptions<'_>,
    report: &mut AccountReport
) -> Result<()> {
    let dry_run = options.dry_run;
    let key_file = |name: &str| root.join(SSH_KEYS_DIR).join(name);
    let administered = administrators(
        db,
        root,
        |name| holds_ssh_key(&key_file(name)),
        |shell| is_shell_there(root, shell)
    );

    // A brand new sysroot has no shadow group. Create it so a later package
    // that needs group-shadow ownership (openssh, sudo) has somewhere to
    // attach.
    if db.is_new && db.find_group("shadow").is_none() {
        db.groups.push(GroupEntry {
            name: "shadow".into(),
            password: "x".into(),
            gid: SHADOW_GROUP_GID,
            members: Vec::new()
        });
        db.gshadow.push(GshadowEntry {
            name: "shadow".into(),
            password: "!".into(),
            admins: Vec::new(),
            members: Vec::new()
        });
    }

    // Deterministic order: a sorted map means two machines applying the same
    // system.lua allocate UIDs in the same sequence and end up with identical
    // `/etc/passwd`. BTreeMap rather than iterating the HashMap directly.
    let sorted_groups: BTreeMap<&String, &GroupConfig> =
        groups.iter().collect();

    for (name, cfg) in &sorted_groups {
        ensure_group(db, name, cfg, report)?;
    }

    let sorted_users: BTreeMap<&String, &UserConfig> = users.iter().collect();

    // Before anything is written: a line that is not a key would be ignored
    // by sshd, and lock its owner out.
    for (name, cfg) in &sorted_users {
        for key in cfg.ssh_keys.iter().flatten() {
            if !valid_ssh_key(key) {
                bail!(
                    "An ssh_keys entry of user '{name}' is not an SSH public \
                     key (such as \"ssh-ed25519 AAAA... comment\")"
                );
            }
        }
        let file = key_file(name);
        if cfg.ssh_keys.as_ref().is_some_and(|keys| !keys.is_empty())
            && fs::symlink_metadata(&file).is_ok()
            && !is_managed_key_file(&file)
        {
            bail!(
                "User '{name}' has ssh_keys, but /{SSH_KEYS_DIR}/{name} was \
                 not written by Zoi: move the keys in it to ssh_keys, and \
                 delete it"
            );
        }
    }

    // Two passes: pass one resolves GIDs for every user so that a user who is
    // also declared as a group gets a deterministic UID even if their group
    // was only created moments ago. Pass two writes passwd/shadow.
    let owners = home_owners(root);
    let mut new_users: Vec<&String> = Vec::new();
    for (name, cfg) in &sorted_users {
        let before = options.previous.and_then(|c| c.users.get(*name));
        if ensure_user(db, name, cfg, before, &owners, dry_run, report)? {
            new_users.push(name);
        }
    }

    let still_administered = administrators_after(
        db,
        root,
        |name| will_have_key(root, users, name),
        dry_run,
        report
    );
    check_lockout(&administered, &still_administered, options.allow_lockout)?;
    report.warnings.extend(sudo_warning(&still_administered));
    report.administrators = Administrators {
        before: administered,
        after: still_administered
    };

    for name in new_users {
        create_home(db, root, name, dry_run, report)?;
    }

    if !dry_run {
        db.save(root)?;
    }

    for (name, cfg) in &sorted_users {
        let keys = cfg.ssh_keys.as_deref().unwrap_or_default();
        if !sync_ssh_keys(root, name, keys, dry_run)? {
            continue;
        }
        if dry_run {
            report.changes.push(Change::update(&if keys.is_empty() {
                format!("SSH keys of {name}: none")
            } else {
                format!("SSH keys of {name}: {}", keys.len())
            }));
        }
        if !report.created_users.iter().any(|u| u == *name) {
            push_unique(&mut report.updated_users, name);
        }
    }
    // Also for accounts Zoi did not create (root), or that are gone: a
    // key nothing declares any more must not log in.
    for name in users_with_managed_keys(root) {
        if !users.contains_key(&name)
            && sync_ssh_keys(root, &name, &[], dry_run)?
        {
            if dry_run {
                report
                    .changes
                    .push(Change::remove(&format!("SSH keys of {name}")));
            }
            if db.find_passwd(&name).is_some() {
                push_unique(&mut report.updated_users, &name);
            }
        }
    }
    let any_keys = users
        .values()
        .any(|cfg| cfg.ssh_keys.as_ref().is_some_and(|keys| !keys.is_empty()));
    if sync_sshd_drop_in(root, any_keys, dry_run)? {
        if dry_run {
            let file = format!("/{SSHD_DROP_IN}");
            report.changes.push(if any_keys {
                Change::add(&file)
            } else {
                Change::remove(&file)
            });
        }
        if root == Path::new("/") {
            report.warnings.push(
                "a running SSH server reads the new key settings after \
                 `systemctl reload sshd`"
                    .to_string()
            );
        }
        if any_keys {
            for file in other_key_settings(root) {
                report.warnings.push(format!(
                    "/{file} sets AuthorizedKeysFile, and so does \
                     /{SSHD_DROP_IN} for ssh_keys. sshd uses only the first \
                     one it reads, so keys in the other place do not work"
                ));
            }
        }
    }

    // Subordinate ID ranges, as `useradd` gives every normal account.
    // Without them rootless containers (podman, toolbox) cannot map
    // any IDs besides the user's own.
    for name in sorted_users.keys() {
        let Some(entry) = db.find_passwd(name) else {
            continue;
        };
        if entry.uid < FIRST_USER_UID {
            continue;
        }
        let uid_range = ensure_subid(root, "etc/subuid", name, dry_run)?;
        let gid_range = ensure_subid(root, "etc/subgid", name, dry_run)?;
        if !uid_range && !gid_range {
            continue;
        }
        if dry_run {
            report.changes.push(Change::add(&format!(
                "subordinate IDs of {name} (for containers without root)"
            )));
        }
        if !report.created_users.iter().any(|u| u == *name) {
            push_unique(&mut report.updated_users, name);
        }
    }

    Ok(())
}

/// Gives `name` a subordinate ID range in `file` (`etc/subuid` or
/// `etc/subgid` under `root`) when it has none yet.
///
/// Follows `useradd`'s defaults from shadow's `login.defs`: the first range
/// starts at `SUB_ID_MIN`, each range holds `SUB_ID_COUNT` IDs, and a new
/// range starts after the highest one already handed out. Existing lines are
/// kept as they are, comments included. Returns whether a range was added,
/// or with `dry_run` would be.
///
/// # Errors
///
/// Returns an error if the file cannot be read or written.
fn ensure_subid(
    root: &Path,
    file: &str,
    name: &str,
    dry_run: bool
) -> Result<bool> {
    let path = root.join(file);
    let content = match fs::read_to_string(&path) {
        Ok(content) => content,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => {
            return Err(e)
                .with_context(|| format!("Failed to read {}", path.display()));
        }
    };

    let mut next = SUB_ID_MIN;
    for line in content.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut fields = line.split(':');
        let owner = fields.next().unwrap_or_default();
        if owner == name {
            return Ok(false);
        }
        let start = fields.next().and_then(|s| s.parse::<u64>().ok());
        let count = fields.next().and_then(|s| s.parse::<u64>().ok());
        if let (Some(start), Some(count)) = (start, count) {
            next = next.max(start.saturating_add(count));
        }
    }

    // IDs are 32-bit, and `u32::MAX` itself is the invalid ID (-1).
    if next.saturating_add(SUB_ID_COUNT) > u64::from(u32::MAX) {
        return Ok(false);
    }
    if dry_run {
        return Ok(true);
    }

    let mut updated = content;
    if !updated.is_empty() && !updated.ends_with('\n') {
        updated.push('\n');
    }
    let updated = format!("{updated}{name}:{next}:{SUB_ID_COUNT}\n");

    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).with_context(|| {
            format!("Failed to create {}", parent.display())
        })?;
    }
    write_file(&path, &updated, SUBID_MODE)?;
    set_mode(&path, SUBID_MODE)?;
    Ok(true)
}

/// Applies only the `users` and `groups` sections of a parsed `system.lua`.
///
/// This is the call site used by `zoi system apply` and
/// `zoi system distro build`, so the two commands cannot drift apart on how
/// accounts are created.
///
/// # Errors
///
/// Returns an error if the account databases cannot be read or written.
pub fn apply_from_config(
    config: &SystemConfig,
    dry_run: bool
) -> Result<AccountReport> {
    apply_accounts(&config.groups, &config.users, dry_run)
}

/// Removes `users` and then `groups` from the account databases under
/// `root`: the accounts Zoi created for a `system.lua` that no longer
/// declares them.
///
/// A user's entries in `/etc/passwd` and `/etc/shadow` and its group
/// memberships go; its home directory is kept, so nothing it owned is lost
/// (its files are left owned by the now unused UID). A group that is still
/// some user's primary group is kept, with a warning. Names that do not
/// exist are skipped. With `dry_run` the report says what would be removed
/// and nothing is written.
///
/// # Errors
///
/// Returns an error if a database is malformed, or cannot be read or
/// written under `root`, or if nobody could log in and administer the system
/// afterwards and [`AccountOptions::allow_lockout`] is not set.
pub fn remove_accounts(
    root: &Path,
    users: &[String],
    groups: &[String],
    options: AccountOptions<'_>
) -> Result<AccountReport> {
    let dry_run = options.dry_run;
    // From reading to writing. A dry run writes nothing, not even the lock.
    #[cfg(unix)]
    let _lock = if dry_run {
        None
    } else {
        zoi_core::accounts::lock(root, ACCOUNTS_LOCK_TIMEOUT)?
    };
    let mut db = AccountDb::load(root)?;
    let mut report = AccountReport::default();
    let has_key =
        |name: &str| holds_ssh_key(&root.join(SSH_KEYS_DIR).join(name));
    remove_in(&mut db, root, users, groups, &has_key, options, &mut report)?;
    if !dry_run && !report.is_empty() {
        db.save(root)?;
        for name in &report.removed_users {
            sync_ssh_keys(root, name, &[], false)?;
        }
        let any_keys = !users_with_managed_keys(root).is_empty();
        sync_sshd_drop_in(root, any_keys, false)?;
    }
    Ok(report)
}

/// The work of [`remove_accounts`] on the databases `db`, which it does not
/// write. `has_key` says which users have an SSH key declared in
/// `system.lua`.
fn remove_in(
    db: &mut AccountDb,
    root: &Path,
    users: &[String],
    groups: &[String],
    has_key: &dyn Fn(&str) -> bool,
    options: AccountOptions<'_>,
    report: &mut AccountReport
) -> Result<()> {
    let administered =
        administrators(db, root, has_key, |shell| is_shell_there(root, shell));

    for name in users {
        if db.find_passwd(name).is_none() {
            continue;
        }
        db.passwd.retain(|e| e.name != *name);
        db.shadow.retain(|e| e.name != *name);
        for group in &mut db.groups {
            group.members.retain(|m| m != name);
        }
        for group in &mut db.gshadow {
            group.members.retain(|m| m != name);
            group.admins.retain(|m| m != name);
        }
        report.removed_users.push(name.clone());
    }

    for name in groups {
        let Some(gid) = db.find_group(name).map(|g| g.gid) else {
            continue;
        };
        if let Some(user) = db.passwd.iter().find(|u| u.gid == gid) {
            report.warnings.push(format!(
                "group '{name}' is kept: it is the primary group of user '{}'",
                user.name
            ));
            report.kept_groups.push(name.clone());
            continue;
        }
        db.groups.retain(|g| g.name != *name);
        db.gshadow.retain(|g| g.name != *name);
        report.removed_groups.push(name.clone());
    }

    let still_administered =
        administrators_after(db, root, has_key, options.dry_run, report);
    check_lockout(&administered, &still_administered, options.allow_lockout)?;
    report.warnings.extend(sudo_warning(&still_administered));
    report.administrators = Administrators {
        before: administered,
        after: still_administered
    };
    Ok(())
}

/// Prints a human readable summary of what [`apply_accounts`] changed.
pub fn print_report(report: &AccountReport) {
    use colored::Colorize;

    for group in &report.created_groups {
        println!("{} group '{}'", "Created".green(), group);
    }
    for user in &report.created_users {
        println!("{} user '{}'", "Created".green(), user);
    }
    for home in &report.created_homes {
        println!("{} home '{}'", "Created".green(), home);
    }
    for group in &report.updated_groups {
        println!("{} group '{}'", "Updated".yellow(), group);
    }
    for user in &report.updated_users {
        println!("{} user '{}'", "Updated".yellow(), user);
    }
    for user in &report.removed_users {
        println!("{} user '{}' (home kept)", "Removed".yellow(), user);
    }
    for group in &report.removed_groups {
        println!("{} group '{}'", "Removed".yellow(), group);
    }
    for warning in &report.warnings {
        println!("{} {}", "Warning:".yellow(), warning);
    }
    if report.is_empty() {
        println!("{} accounts already match system.lua", "::".dimmed());
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn temp_root() -> tempfile::TempDir {
        tempfile::tempdir().expect("temp dir")
    }

    /// Another program's lock on the databases is waited for. A process
    /// does not exclude itself, so the other one is a real one.
    #[cfg(unix)]
    #[test]
    fn the_account_databases_are_locked() {
        use std::io::Read as _;
        use std::time::Duration;

        let root = temp_root();
        let lock = zoi_core::accounts::lock(root.path(), Duration::ZERO)
            .expect("free")
            .expect("writable");
        drop(lock);

        let path = root.path().join("etc/.pwd.lock");
        let Ok(mut other) = std::process::Command::new("python3")
            .arg("-c")
            .arg(
                "import fcntl,sys\nf=open(sys.argv[1],'w')\nfcntl.lockf(f,\
                 fcntl.LOCK_EX)\nprint('x',end='',flush=True)\nsys.stdin.\
                 read()"
            )
            .arg(&path)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
        else {
            return; // no Python here
        };
        let mut ready = [0_u8; 1];
        other
            .stdout
            .as_mut()
            .expect("stdout")
            .read_exact(&mut ready)
            .expect("locked");
        let held = zoi_core::accounts::lock(root.path(), Duration::ZERO);
        drop(other.stdin.take());
        other.wait().expect("exit");
        assert!(held.expect_err("held").to_string().contains(".pwd.lock"));
        assert!(
            zoi_core::accounts::lock(root.path(), Duration::ZERO)
                .expect("free again")
                .is_some()
        );
    }

    fn cfg(
        groups: Option<Vec<&str>>,
        shell: Option<&str>,
        hash: Option<&str>
    ) -> UserConfig {
        UserConfig {
            password_hash: hash.map(ToString::to_string),
            groups: groups.map(|g| g.iter().map(ToString::to_string).collect()),
            shell: shell.map(ToString::to_string),
            ..Default::default()
        }
    }

    /// A made-up key of the right shape.
    const KEY: &str =
        "ssh-ed25519 \
         AAAAC3NzaC1lZDI1NTE5AAAAIAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA \
         a@b";

    /// Applies one user, `alice`, to `root`.
    fn apply_alice(root: &Path, user: UserConfig) -> Result<AccountReport> {
        apply_accounts_in(
            root,
            &HashMap::new(),
            &HashMap::from([("alice".to_string(), user)]),
            false
        )
    }

    #[test]
    fn ssh_keys_are_told_from_other_text() {
        assert!(valid_ssh_key(KEY));
        assert!(valid_ssh_key(&format!("command=\"echo hi\",no-pty {KEY}")));
        for bad in [
            "",
            "ssh-ed25519",
            "ssh-ed25519 short",
            "-----BEGIN OPENSSH PRIVATE KEY-----"
        ] {
            assert!(!valid_ssh_key(bad), "{bad}");
        }
        assert!(!valid_ssh_key(&format!("# {KEY}")));
        assert!(!valid_ssh_key(&format!("{KEY}\n{KEY}")));
    }

    #[test]
    fn ssh_keys_follow_system_lua() {
        let dir = temp_root();
        let root = dir.path();
        let with_key = UserConfig {
            ssh_keys: Some(vec![KEY.to_string()]),
            ..Default::default()
        };
        apply_alice(root, with_key.clone()).expect("apply");
        let file = root.join(SSH_KEYS_DIR).join("alice");
        let text = fs::read_to_string(&file).expect("keys");
        assert!(text.contains(KEY));
        assert!(root.join(SSHD_DROP_IN).exists());

        let again = apply_alice(root, with_key).expect("apply");
        assert!(again.is_empty(), "{:?}", again.lines());

        let without = apply_alice(root, UserConfig::default()).expect("apply");
        assert_eq!(without.updated_users, ["alice"]);
        assert!(!file.exists());
        assert!(!root.join(SSHD_DROP_IN).exists());
    }

    #[test]
    fn a_bad_ssh_key_changes_nothing() {
        let dir = temp_root();
        let user = UserConfig {
            ssh_keys: Some(vec!["not a key".to_string()]),
            ..Default::default()
        };
        assert!(apply_alice(dir.path(), user).is_err());
        assert!(!dir.path().join("etc/passwd").exists());
    }

    #[test]
    fn a_full_name_is_set_and_one_not_declared_is_kept() {
        let dir = temp_root();
        let gecos = || {
            let line = line_of(dir.path(), "etc/passwd", "alice");
            line.and_then(|l| l.split(':').nth(4).map(String::from))
        };
        let named = |name: &str| UserConfig {
            full_name: Some(name.to_string()),
            ..Default::default()
        };
        apply_alice(dir.path(), UserConfig::default()).expect("apply");
        assert_eq!(gecos().as_deref(), Some("alice"));
        apply_alice(dir.path(), named("Alice Example")).expect("apply");
        assert_eq!(gecos().as_deref(), Some("Alice Example"));
        apply_alice(dir.path(), UserConfig::default()).expect("apply");
        assert_eq!(gecos().as_deref(), Some("Alice Example"));
        assert!(apply_alice(dir.path(), named("a:b")).is_err());
    }

    #[test]
    fn username_validation_rejects_bad_names() {
        assert!(validate_username("alice").is_ok());
        assert!(validate_username("_svc").is_ok());
        assert!(validate_username("").is_err());
        assert!(validate_username("1alice").is_err());
        assert!(validate_username("alice smith").is_err());
        assert!(validate_username("alice;rm").is_err());
    }

    #[test]
    fn group_validation_rejects_bad_names() {
        assert!(validate_group_name("wheel").is_ok());
        assert!(validate_group_name("").is_err());
        assert!(validate_group_name("bad group").is_err());
    }

    #[test]
    fn parses_and_renders_passwd_roundtrip() {
        let line = "alice:x:1000:1000:alice:/home/alice:/bin/bash";
        let entry = PasswdEntry::parse(line).expect("parse");
        assert_eq!(entry.uid, 1000);
        assert_eq!(entry.gid, 1000);
        assert_eq!(entry.home, "/home/alice");
        assert_eq!(entry.shell, "/bin/bash");
        assert_eq!(entry.to_line(), line);
    }

    #[test]
    fn parses_group_membership_list() {
        let entry = GroupEntry::parse("wheel:x:10:alice,bob").expect("parse");
        assert_eq!(entry.gid, 10);
        assert_eq!(entry.members, vec!["alice".to_string(), "bob".to_string()]);
        assert_eq!(entry.to_line(), "wheel:x:10:alice,bob");
    }

    #[test]
    fn empty_group_member_list_parses_as_empty() {
        let entry = GroupEntry::parse("wheel:x:10:").expect("parse");
        assert_eq!(entry.members.len(), 0, "members: {:?}", entry.members);
        assert_eq!(entry.to_line(), "wheel:x:10:");
    }

    #[test]
    fn malformed_lines_are_rejected() {
        assert!(PasswdEntry::parse("alice:x:1000").is_err());
        assert!(GroupEntry::parse("wheel:x:10").is_err());
        assert!(PasswdEntry::parse("alice:x:notanumber:1000::::").is_err());
    }

    #[test]
    fn next_free_id_skips_used_values() {
        let db = AccountDb {
            passwd: vec![
                PasswdEntry {
                    name: "root".into(),
                    password: "x".into(),
                    uid: 0,
                    gid: 0,
                    gecos: String::new(),
                    home: "/root".into(),
                    shell: "/bin/sh".into()
                },
                PasswdEntry {
                    name: "alice".into(),
                    password: "x".into(),
                    uid: 1000,
                    gid: 1000,
                    gecos: String::new(),
                    home: "/home/alice".into(),
                    shell: "/bin/sh".into()
                },
            ],
            shadow: Vec::new(),
            groups: Vec::new(),
            gshadow: Vec::new(),
            is_new: false
        };
        assert_eq!(db.next_free_uid(FIRST_USER_UID), 1001);
        assert_eq!(db.next_free_gid(FIRST_USER_GID), FIRST_USER_GID);
    }

    /// A user of a kept `/home` gets the UID its files have, and a new user
    /// not one whose files are another's.
    #[test]
    fn new_users_get_the_uids_of_kept_homes() {
        let mut db = AccountDb {
            passwd: Vec::new(),
            shadow: Vec::new(),
            groups: Vec::new(),
            gshadow: Vec::new(),
            is_new: false
        };
        let owners = [
            ("/home/alice".to_string(), 1001, 1001),
            ("/home/carol".to_string(), 1000, 1000),
            ("/home/daemon".to_string(), 2, 2)
        ];
        let mut report = AccountReport::default();
        for name in ["alice", "bob", "daemon"] {
            let cfg = cfg(None, None, None);
            assert!(
                ensure_user(
                    &mut db,
                    name,
                    &cfg,
                    None,
                    &owners,
                    false,
                    &mut report
                )
                .expect("user")
            );
        }
        let ids: Vec<(&str, u32, u32)> = db
            .passwd
            .iter()
            .map(|e| (e.name.as_str(), e.uid, e.gid))
            .collect();
        assert_eq!(
            ids,
            [
                ("alice", 1001, 1001),
                ("bob", 1002, 1002),
                ("daemon", 1003, 1003)
            ]
        );
    }

    #[test]
    fn apply_creates_user_with_locked_password() {
        let root = temp_root();

        let users =
            HashMap::from([("alice".to_string(), cfg(None, None, None))]);
        let report =
            apply_accounts_in(root.path(), &HashMap::new(), &users, false)
                .expect("apply");

        assert_eq!(report.created_users, vec!["alice".to_string()]);

        let passwd =
            fs::read_to_string(root.path().join("etc/passwd")).expect("passwd");
        assert!(passwd.contains("alice:x:1000:1000:alice:/home/alice:/bin/sh"));

        let shadow =
            fs::read_to_string(root.path().join("etc/shadow")).expect("shadow");
        // No password declared means the account is locked, not empty.
        assert!(shadow.contains("alice:!:"));

        // The home directory is real, not just a passwd entry.
        assert!(root.path().join("home/alice").is_dir());
    }

    #[test]
    fn apply_is_idempotent() {
        let root = temp_root();

        let users =
            HashMap::from([("alice".to_string(), cfg(None, None, None))]);
        apply_accounts_in(root.path(), &HashMap::new(), &users, false)
            .expect("first apply");
        let second =
            apply_accounts_in(root.path(), &HashMap::new(), &users, false)
                .expect("second apply");

        assert!(
            second.is_empty(),
            "second apply should be a no-op: {second:?}"
        );
    }

    #[test]
    fn apply_gives_users_subordinate_id_ranges() {
        let root = temp_root();
        let etc = root.path().join("etc");
        fs::create_dir_all(&etc).expect("etc");
        // An existing range: the next one starts after it.
        fs::write(etc.join("subuid"), "# comment\nbob:100000:65536")
            .expect("subuid");

        let users = HashMap::from([
            ("alice".to_string(), cfg(None, None, None)),
            ("carol".to_string(), cfg(None, None, None))
        ]);
        apply_accounts_in(root.path(), &HashMap::new(), &users, false)
            .expect("apply");

        let subuid = fs::read_to_string(etc.join("subuid")).expect("subuid");
        assert_eq!(
            subuid,
            "# comment\nbob:100000:65536\nalice:165536:65536\ncarol:231072:\
             65536\n"
        );
        let gid_ranges =
            fs::read_to_string(etc.join("subgid")).expect("subgid");
        assert_eq!(gid_ranges, "alice:100000:65536\ncarol:165536:65536\n");

        // A second apply leaves the ranges alone.
        let second =
            apply_accounts_in(root.path(), &HashMap::new(), &users, false)
                .expect("second apply");
        assert!(second.is_empty(), "second apply: {second:?}");
        assert_eq!(
            fs::read_to_string(etc.join("subuid")).expect("subuid"),
            subuid
        );
    }

    #[test]
    fn apply_assigns_sequential_uids_in_sorted_order() {
        let root = temp_root();

        // Inserted in an order that does not match sorted order. The sorted
        // iteration is what makes the UID allocation deterministic.
        let mut users = HashMap::new();
        users.insert("zoe".to_string(), cfg(None, None, None));
        users.insert("alice".to_string(), cfg(None, None, None));
        apply_accounts_in(root.path(), &HashMap::new(), &users, false)
            .expect("apply");

        let passwd =
            fs::read_to_string(root.path().join("etc/passwd")).expect("passwd");
        let alice_uid = passwd
            .lines()
            .find(|l| l.starts_with("alice:"))
            .and_then(|l| l.split(':').nth(2))
            .expect("alice uid");
        let zoe_uid = passwd
            .lines()
            .find(|l| l.starts_with("zoe:"))
            .and_then(|l| l.split(':').nth(2))
            .expect("zoe uid");

        assert_eq!(alice_uid, "1000", "sorted order must drive allocation");
        assert_eq!(zoe_uid, "1001");
    }

    #[test]
    fn apply_adds_user_to_declared_groups() {
        let root = temp_root();

        let groups = HashMap::from([
            ("wheel".to_string(), GroupConfig { gid: None }),
            ("docker".to_string(), GroupConfig { gid: None })
        ]);
        let users = HashMap::from([(
            "alice".to_string(),
            cfg(Some(vec!["docker"]), None, None)
        )]);
        apply_accounts_in(root.path(), &groups, &users, false).expect("apply");

        let group_db =
            fs::read_to_string(root.path().join("etc/group")).expect("group");
        let docker = group_db
            .lines()
            .find(|l| l.starts_with("docker:"))
            .expect("docker line");
        assert!(
            docker.ends_with(":alice"),
            "unexpected docker line: {docker}"
        );

        // `wheel` exists but was not declared: it is not joined, so alice
        // gets no sudo.
        let wheel = group_db
            .lines()
            .find(|l| l.starts_with("wheel:"))
            .expect("wheel line");
        assert!(wheel.ends_with(':'), "alice must not join wheel: {wheel}");
    }

    #[test]
    fn missing_default_group_does_not_warn() {
        let root = temp_root();

        // No `wheel` group exists anywhere, and none is invented.
        let users =
            HashMap::from([("alice".to_string(), cfg(None, None, None))]);
        apply_accounts_in(root.path(), &HashMap::new(), &users, false)
            .expect("apply");

        let group_db =
            fs::read_to_string(root.path().join("etc/group")).expect("group");
        assert!(!group_db.contains("wheel"), "wheel must not be invented");
    }

    #[test]
    fn apply_honours_explicit_password_hash() {
        let root = temp_root();

        let hash = crate::secret::hash_password("hunter2").expect("hash");
        let users = HashMap::from([(
            "alice".to_string(),
            cfg(None, None, Some(&hash))
        )]);
        apply_accounts_in(root.path(), &HashMap::new(), &users, false)
            .expect("apply");

        let shadow =
            fs::read_to_string(root.path().join("etc/shadow")).expect("shadow");
        assert!(
            shadow.contains(&format!("alice:{hash}:")),
            "hash not stored verbatim"
        );
        // The last change is today, not 0 ("must change at next login").
        let last_change = shadow
            .lines()
            .find(|line| line.starts_with("alice:"))
            .and_then(|line| line.split(':').nth(2))
            .expect("alice's shadow entry");
        assert_eq!(last_change, days_since_epoch());
        assert_ne!(last_change, "0");
    }

    #[test]
    fn apply_updates_shell_and_home_on_existing_user() {
        let root = temp_root();

        apply_accounts_in(
            root.path(),
            &HashMap::new(),
            &HashMap::from([("alice".to_string(), cfg(None, None, None))]),
            false
        )
        .expect("first apply");

        let mut updated = cfg(None, Some("/bin/zsh"), None);
        updated.home = Some("/srv/alice".to_string());
        let report = apply_accounts_in(
            root.path(),
            &HashMap::new(),
            &HashMap::from([("alice".to_string(), updated)]),
            false
        )
        .expect("second apply");

        assert!(report.updated_users.contains(&"alice".to_string()));
        let passwd =
            fs::read_to_string(root.path().join("etc/passwd")).expect("passwd");
        assert!(passwd.contains("alice:x:1000:1000:alice:/srv/alice:/bin/zsh"));
    }

    #[test]
    fn apply_preserves_existing_uid() {
        let root = temp_root();

        // Pre-seed a passwd entry the way a base package would.
        fs::create_dir_all(root.path().join("etc"))
            .expect("create fixture directory");
        fs::write(
            root.path().join("etc/passwd"),
            "alice:x:1500:1500::/home/alice:/bin/sh\n"
        )
        .expect("write fixture file");

        apply_accounts_in(
            root.path(),
            &HashMap::new(),
            &HashMap::from([("alice".to_string(), cfg(None, None, None))]),
            false
        )
        .expect("apply");

        let passwd =
            fs::read_to_string(root.path().join("etc/passwd")).expect("passwd");
        let uid = passwd
            .lines()
            .find(|l| l.starts_with("alice:"))
            .and_then(|l| l.split(':').nth(2))
            .expect("uid");
        assert_eq!(uid, "1500", "existing UID must never be reassigned");
    }

    /// An administrator may be replaced by another in one step, in a dry run
    /// as in an apply; going without one is refused in both.
    #[test]
    fn a_preview_knows_the_new_administrator() {
        let root = temp_root();
        let root = root.path();
        let wheel = HashMap::from([(
            "wheel".to_string(),
            GroupConfig { gid: Some(10) }
        )]);
        let admin = |name: &str| {
            HashMap::from([(
                name.to_string(),
                cfg(Some(vec!["wheel"]), Some("/bin/bash"), Some(HASH))
            )])
        };
        put_program(root, "bin/bash");
        apply_accounts_in(root, &wheel, &admin("alice"), false).expect("apply");
        let gone = ["alice".to_string()];
        let options = AccountOptions::default();

        let (report, refused) = preview_accounts(
            root,
            &wheel,
            &admin("bob"),
            &gone,
            &gone,
            options
        )
        .expect("preview");
        assert!(refused.is_none(), "{refused:?}");
        assert_eq!(report.created_users, ["bob"]);
        assert_eq!(report.removed_users, ["alice"]);

        let (report, refused) = preview_accounts(
            root,
            &wheel,
            &HashMap::new(),
            &gone,
            &gone,
            options
        )
        .expect("preview");
        assert!(refused.is_some());
        assert!(report.changes.is_empty(), "{:?}", report.changes);
        let passwd =
            fs::read_to_string(root.join("etc/passwd")).expect("passwd");
        assert!(passwd.contains("alice:") && !passwd.contains("bob:"));
    }

    #[test]
    fn dry_run_writes_nothing() {
        let root = temp_root();

        let users =
            HashMap::from([("alice".to_string(), cfg(None, None, None))]);
        apply_accounts_in(root.path(), &HashMap::new(), &users, true)
            .expect("dry run");

        assert!(!root.path().join("etc/passwd").exists());
    }

    #[test]
    fn unknown_group_reference_is_reported_not_fatal() {
        let root = temp_root();

        let users = HashMap::from([(
            "alice".to_string(),
            cfg(Some(vec!["nosuchgroup"]), None, None)
        )]);
        let report =
            apply_accounts_in(root.path(), &HashMap::new(), &users, false)
                .expect("apply");
        assert_eq!(report.created_users, vec!["alice".to_string()]);
    }

    #[test]
    fn shadow_is_written_with_restrictive_mode() {
        let root = temp_root();

        let users =
            HashMap::from([("alice".to_string(), cfg(None, None, None))]);
        apply_accounts_in(root.path(), &HashMap::new(), &users, false)
            .expect("apply");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(root.path().join("etc/shadow"))
                .expect("stat")
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, SHADOW_MODE);
        }
    }

    #[test]
    fn home_path_cannot_escape_the_sysroot() {
        let root = temp_root();

        // A `system.lua` that declares `/home/alice/../../../etc` would, with
        // a plain `trim_start_matches('/')` + `join`, resolve back out of the
        // sysroot and create directories on the build host.
        let mut hostile = cfg(None, None, None);
        hostile.home = Some("/home/alice/../../../etc".to_string());

        let users = HashMap::from([("alice".to_string(), hostile)]);
        let err =
            apply_accounts_in(root.path(), &HashMap::new(), &users, false)
                .expect_err("a home containing '..' must be rejected");

        assert!(err.to_string().contains(".."), "unexpected error: {err}");
        let names = |dir: &Path| -> Vec<_> {
            fs::read_dir(dir)
                .expect("dir")
                .map(|e| e.expect("entry").file_name())
                .collect()
        };
        assert_eq!(names(root.path()), ["etc"], "no home is created");
        assert_eq!(
            names(&root.path().join("etc")),
            [".pwd.lock"],
            "and no account is written"
        );
    }

    #[test]
    fn home_is_populated_from_skel() {
        let root = temp_root();

        let skel = root.path().join("etc/skel");
        fs::create_dir_all(&skel).expect("create fixture directory");
        fs::write(skel.join(".profile"), "# skel\n")
            .expect("write fixture file");

        let users =
            HashMap::from([("alice".to_string(), cfg(None, None, None))]);
        apply_accounts_in(root.path(), &HashMap::new(), &users, false)
            .expect("apply");

        let profile = root.path().join("home/alice/.profile");
        assert!(profile.is_file(), "skel must be copied into the new home");
    }

    /// The line for `name` in `file` under `root`.
    fn line_of(root: &Path, file: &str, name: &str) -> Option<String> {
        fs::read_to_string(root.join(file))
            .ok()?
            .lines()
            .find(|l| l.split(':').next() == Some(name))
            .map(ToString::to_string)
    }

    #[test]
    fn declared_gid_is_used_for_a_new_group() {
        let root = temp_root();
        let groups = HashMap::from([(
            "docker".to_string(),
            GroupConfig { gid: Some(998) }
        )]);
        apply_accounts_in(root.path(), &groups, &HashMap::new(), false)
            .expect("apply");
        assert_eq!(
            line_of(root.path(), "etc/group", "docker").as_deref(),
            Some("docker:x:998:")
        );
    }

    #[test]
    fn declared_gid_taken_by_another_group_is_an_error() {
        let root = temp_root();
        fs::create_dir_all(root.path().join("etc")).expect("etc");
        fs::write(root.path().join("etc/group"), "video:x:998:\n")
            .expect("group");
        let groups = HashMap::from([(
            "docker".to_string(),
            GroupConfig { gid: Some(998) }
        )]);
        let err =
            apply_accounts_in(root.path(), &groups, &HashMap::new(), false)
                .expect_err("GID 998 belongs to video");
        assert!(err.to_string().contains("video"), "{err}");
    }

    #[test]
    fn existing_group_keeps_its_gid_with_a_warning() {
        let root = temp_root();
        fs::create_dir_all(root.path().join("etc")).expect("etc");
        fs::write(root.path().join("etc/group"), "docker:x:500:\n")
            .expect("group");
        let groups = HashMap::from([(
            "docker".to_string(),
            GroupConfig { gid: Some(998) }
        )]);
        let report =
            apply_accounts_in(root.path(), &groups, &HashMap::new(), false)
                .expect("apply");
        assert_eq!(report.warnings.len(), 1, "{report:?}");
        assert_eq!(
            line_of(root.path(), "etc/group", "docker").as_deref(),
            Some("docker:x:500:")
        );
    }

    #[test]
    fn a_new_user_gets_a_private_group() {
        let root = temp_root();
        fs::create_dir_all(root.path().join("etc")).expect("etc");
        // GID 1000 is taken, so the private group takes the next free one.
        fs::write(root.path().join("etc/group"), "users:x:1000:\n")
            .expect("group");
        let users =
            HashMap::from([("alice".to_string(), cfg(None, None, None))]);
        let report =
            apply_accounts_in(root.path(), &HashMap::new(), &users, false)
                .expect("apply");
        assert!(report.created_groups.contains(&"alice".to_string()));
        assert_eq!(
            line_of(root.path(), "etc/group", "alice").as_deref(),
            Some("alice:x:1001:")
        );
        assert_eq!(
            line_of(root.path(), "etc/passwd", "alice").as_deref(),
            Some("alice:x:1000:1001:alice:/home/alice:/bin/sh")
        );
        assert!(line_of(root.path(), "etc/gshadow", "alice").is_some());
    }

    #[test]
    fn removed_users_lose_their_account_but_keep_their_home() {
        let root = temp_root();
        let groups =
            HashMap::from([("docker".to_string(), GroupConfig { gid: None })]);
        let users = HashMap::from([(
            "alice".to_string(),
            cfg(Some(vec!["docker"]), None, None)
        )]);
        apply_accounts_in(root.path(), &groups, &users, false).expect("apply");
        assert!(root.path().join("home/alice").is_dir());

        // The private group goes after the user (it is no longer anyone's
        // primary group); a group still primary for someone is kept.
        let report = remove_accounts(
            root.path(),
            &["alice".to_string()],
            &["alice".to_string(), "docker".to_string()],
            AccountOptions::default()
        )
        .expect("remove");
        assert_eq!(report.removed_users, vec!["alice".to_string()]);
        assert_eq!(
            report.removed_groups,
            vec!["alice".to_string(), "docker".to_string()]
        );
        assert!(line_of(root.path(), "etc/passwd", "alice").is_none());
        assert!(line_of(root.path(), "etc/shadow", "alice").is_none());
        assert!(line_of(root.path(), "etc/group", "docker").is_none());
        assert!(root.path().join("home/alice").is_dir(), "home is kept");
    }

    #[test]
    fn a_primary_group_is_not_removed() {
        let root = temp_root();
        let users =
            HashMap::from([("alice".to_string(), cfg(None, None, None))]);
        apply_accounts_in(root.path(), &HashMap::new(), &users, false)
            .expect("apply");
        let report = remove_accounts(
            root.path(),
            &[],
            &["alice".to_string()],
            AccountOptions::default()
        )
        .expect("remove");
        assert_eq!(report.removed_groups, Vec::<String>::new());
        assert_eq!(report.warnings.len(), 1);
        assert!(line_of(root.path(), "etc/group", "alice").is_some());
    }

    /// `users` applied to `root` after `previous`, as on a running system.
    fn reapply(
        root: &Path,
        previous: &SystemConfig,
        users: &HashMap<String, UserConfig>
    ) -> Result<AccountReport> {
        reconcile_accounts(
            root,
            &HashMap::new(),
            users,
            AccountOptions {
                previous: Some(previous),
                ..AccountOptions::default()
            }
        )
    }

    /// A configuration that declares only alice, as `user`.
    fn only_alice(user: UserConfig) -> SystemConfig {
        SystemConfig {
            users: HashMap::from([("alice".to_string(), user)]),
            ..SystemConfig::default()
        }
    }

    /// Alice's password field in `etc/shadow`.
    fn alices_hash(root: &Path) -> String {
        line_of(root, "etc/shadow", "alice")
            .and_then(|l| l.split(':').nth(1).map(String::from))
            .expect("alice's shadow entry")
    }

    #[test]
    fn a_changed_password_is_not_put_back() {
        let dir = temp_root();
        let root = dir.path();
        let first = only_alice(cfg(None, None, Some("$y$first")));
        apply_alice(root, cfg(None, None, Some("$y$first"))).expect("apply");
        // As `passwd` does.
        let shadow = root.join("etc/shadow");
        let text = fs::read_to_string(&shadow).expect("shadow");
        fs::write(&shadow, text.replace("$y$first", "$y$mine"))
            .expect("passwd");

        let same = reapply(root, &first, &first.users).expect("again");
        assert!(same.is_empty(), "{:?}", same.lines());
        assert_eq!(alices_hash(root), "$y$mine");

        let second = only_alice(cfg(None, None, Some("$y$second")));
        reapply(root, &first, &second.users).expect("a new value");
        assert_eq!(alices_hash(root), "$y$second");
    }

    #[test]
    fn what_is_no_password_hash_is_refused() {
        let dir = temp_root();
        for bad in [
            "hunter2",
            "$argon2id$v=19$m=19456,t=2,p=1$c2FsdA$aGFzaA",
            "$y$a:b",
            "$y$a\nb",
            "$y$a b"
        ] {
            let user = cfg(None, None, Some(bad));
            let error = apply_alice(dir.path(), user).expect_err(bad);
            let error = format!("{error:#}");
            assert!(error.contains("password_hash"), "{error}");
            assert!(!error.contains(bad), "it may be a password: {error}");
        }
        assert!(!dir.path().join("etc/shadow").exists());
        for good in ["$6$salt$hash", "!", "*"] {
            assert!(valid_password_hash(good), "{good}");
        }
    }

    #[test]
    fn a_home_or_shell_that_breaks_passwd_is_refused() {
        let dir = temp_root();
        for bad in ["/bin/a:b", "/bin/a\nb", "bash"] {
            let user = cfg(None, Some(bad), None);
            assert!(apply_alice(dir.path(), user).is_err(), "{bad}");
            let user = UserConfig {
                home: Some(bad.to_string()),
                ..UserConfig::default()
            };
            assert!(apply_alice(dir.path(), user).is_err(), "{bad}");
        }
        assert!(!dir.path().join("etc/passwd").exists());
    }

    #[test]
    fn a_broken_shadow_file_does_not_show_a_hash() {
        let dir = temp_root();
        fs::create_dir_all(dir.path().join("etc")).expect("etc");
        fs::write(dir.path().join("etc/shadow"), "alice:$y$secret\n")
            .expect("shadow");
        let error = apply_alice(dir.path(), UserConfig::default())
            .expect_err("malformed");
        let error = format!("{error:#}");
        assert!(error.contains("entry 1"), "{error}");
        assert!(!error.contains("secret"), "{error}");
    }

    #[test]
    fn a_group_no_longer_declared_is_left() {
        let dir = temp_root();
        let root = dir.path();
        fs::create_dir_all(root.join("etc")).expect("etc");
        fs::write(
            root.join("etc/group"),
            "wheel:x:10:\nvideo:x:44:\nlibvirt:x:970:alice\n"
        )
        .expect("group");
        let first = only_alice(cfg(Some(vec!["wheel", "video"]), None, None));
        reapply(root, &SystemConfig::default(), &first.users).expect("apply");

        let second = only_alice(cfg(Some(vec!["video"]), None, None));
        let report = reapply(root, &first, &second.users).expect("apply");
        assert_eq!(report.updated_users, ["alice"]);
        for (group, line) in [
            ("wheel", "wheel:x:10:"),
            ("video", "video:x:44:alice"),
            // Added by a person or a package.
            ("libvirt", "libvirt:x:970:alice")
        ] {
            assert_eq!(
                line_of(root, "etc/group", group).as_deref(),
                Some(line)
            );
        }
        assert_eq!(
            line_of(root, "etc/gshadow", "wheel").as_deref(),
            Some("wheel:!::")
        );
    }

    #[test]
    fn keys_nothing_declares_any_more_are_removed() {
        let dir = temp_root();
        let root = dir.path();
        fs::create_dir_all(root.join("etc")).expect("etc");
        fs::write(root.join("etc/passwd"), "root:x:0:0:root:/root:/bin/sh\n")
            .expect("passwd");
        let with_key = HashMap::from([(
            "root".to_string(),
            UserConfig {
                ssh_keys: Some(vec![KEY.to_string()]),
                ..UserConfig::default()
            }
        )]);
        apply_accounts_in(root, &HashMap::new(), &with_key, false)
            .expect("apply");
        let keys = root.join(SSH_KEYS_DIR);
        assert!(keys.join("root").exists());
        fs::write(keys.join("bob"), format!("{KEY}\n")).expect("bob's own");

        let none = HashMap::new();
        apply_accounts_in(root, &HashMap::new(), &none, false).expect("apply");
        assert!(!keys.join("root").exists());
        assert!(!root.join(SSHD_DROP_IN).exists());
        assert!(keys.join("bob").exists(), "not written by Zoi");
    }

    #[test]
    fn a_key_file_of_somebody_else_is_not_overwritten() {
        let dir = temp_root();
        let file = dir.path().join(SSH_KEYS_DIR).join("alice");
        fs::create_dir_all(file.parent().expect("parent")).expect("dir");
        fs::write(&file, "# mine\n").expect("keys");
        let user = UserConfig {
            ssh_keys: Some(vec![KEY.to_string()]),
            ..UserConfig::default()
        };
        assert!(apply_alice(dir.path(), user).is_err());
        assert_eq!(fs::read_to_string(&file).expect("keys"), "# mine\n");
        assert!(!dir.path().join("etc/passwd").exists());
    }

    #[test]
    fn another_authorized_keys_file_is_warned_about() {
        let dir = temp_root();
        let config = dir.path().join("etc/ssh/sshd_config");
        fs::create_dir_all(config.parent().expect("parent")).expect("dir");
        fs::write(&config, "AuthorizedKeysFile /etc/ssh/keys/%u\n")
            .expect("sshd_config");
        let user = UserConfig {
            ssh_keys: Some(vec![KEY.to_string()]),
            ..UserConfig::default()
        };
        let report = apply_alice(dir.path(), user).expect("apply");
        assert!(
            report
                .warnings
                .iter()
                .any(|w| w.contains("/etc/ssh/sshd_config sets")),
            "{:?}",
            report.warnings
        );
        for usual in [
            "authorizedkeysfile .ssh/authorized_keys\n",
            "#AuthorizedKeysFile /x\n",
            "Match User git\nAuthorizedKeysFile /x\n"
        ] {
            assert!(!sets_other_key_files(usual), "{usual}");
        }
    }

    /// A made-up password hash of the right shape.
    const HASH: &str = "$y$j9T$F5Jx5fExrKuPp53xLKQ..1$X3DX6M94c7o.\
                        9agCG9G317fhZg9SqC.5i5rd.RhAtQ7";

    /// Installs a program at `path` in `root`.
    fn put_program(root: &Path, path: &str) {
        let path = root.join(path);
        fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        fs::write(&path, "").expect("program");
        zoi_core::utils::set_mode(&path, 0o755).expect("chmod");
    }

    /// A system with root locked and alice its administrator.
    fn alices_system(root: &Path) -> SystemConfig {
        fs::create_dir_all(root.join("etc")).expect("etc");
        put_program(root, "bin/sh");
        put_program(root, "usr/sbin/nologin");
        fs::write(root.join("etc/passwd"), "root:x:0:0:root:/root:/bin/sh\n")
            .expect("passwd");
        fs::write(root.join("etc/shadow"), "root:!:1:0:99999:7:::\n")
            .expect("shadow");
        fs::write(root.join("etc/group"), "root:x:0:\nwheel:x:10:\n")
            .expect("group");
        let config = only_alice(cfg(Some(vec!["wheel"]), None, Some(HASH)));
        reapply(root, &SystemConfig::default(), &config.users)
            .expect("a new administrator");
        config
    }

    #[test]
    fn the_last_administrator_is_kept() {
        let dir = temp_root();
        let root = dir.path();
        let before = alices_system(root);
        let accounts = || {
            ["passwd", "shadow", "group"].map(|file| {
                fs::read_to_string(root.join("etc").join(file)).expect(file)
            })
        };
        let old = accounts();

        for locked_out in [
            cfg(None, None, Some(HASH)),
            // Cut off, and of no known kind.
            cfg(Some(vec!["wheel"]), None, Some("$y$j9T$F5Jx5fExrK")),
            cfg(Some(vec!["wheel"]), None, Some("$not-a-hash")),
            cfg(Some(vec!["wheel"]), Some("/bin/bahs"), Some(HASH)),
            cfg(Some(vec!["wheel"]), None, Some("!")),
            cfg(Some(vec!["wheel"]), Some("/usr/sbin/nologin"), Some(HASH))
        ] {
            let after = only_alice(locked_out);
            let error = reapply(root, &before, &after.users)
                .expect_err("nobody could log in");
            let error = error.to_string();
            for part in ["can: alice.", "system.lua", "--anyway"] {
                assert!(error.contains(part), "{error}");
            }
            assert_eq!(accounts(), old);
        }
        let gone = ["alice".to_string()];
        let options = AccountOptions::default();
        assert!(remove_accounts(root, &gone, &[], options).is_err());
        assert_eq!(accounts(), old);

        let forced = AccountOptions {
            allow_lockout: true,
            ..options
        };
        let report =
            remove_accounts(root, &gone, &[], forced).expect("asked for");
        assert_eq!(report.removed_users, gone);
    }

    #[test]
    fn hashes_a_password_can_match_are_known() {
        let long = |length| "a".repeat(length);
        for good in [
            HASH.to_string(),
            String::new(),
            long(13),
            format!("$1$salt${}", long(22)),
            format!("$2b$12${}", long(53)),
            format!("$5$salt${}", long(43)),
            format!("$6$rounds=5000$salt${}", long(86)),
            format!("$md5,rounds=9$salt$${}", long(22))
        ] {
            assert!(matches_a_password(&good), "{good}");
        }
        for bad in [
            "!".to_string(),
            "*".to_string(),
            "x".to_string(),
            "$not-a-hash".to_string(),
            format!("!{HASH}"),
            format!("{HASH}a"),
            format!("$6$salt${}", long(43)),
            format!("$9$salt${}", long(43))
        ] {
            assert!(!matches_a_password(&bad), "{bad}");
        }
        for made in [
            crate::secret::hash_password("a").expect("hash"),
            crate::secret::hash_password("another one").expect("hash")
        ] {
            assert!(matches_a_password(&made), "{made}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn shells_are_looked_up_in_their_system() {
        use std::os::unix::fs::symlink;

        let dir = temp_root();
        let root = dir.path();
        put_program(root, "usr/bin/fish");
        symlink("usr/bin", root.join("bin")).expect("link");
        symlink("/usr/bin/fish", root.join("usr/bin/sh")).expect("link");
        symlink("circle", root.join("usr/bin/circle")).expect("link");
        fs::write(root.join("usr/bin/text"), "").expect("no program");
        for good in ["/bin/fish", "/bin/sh", "", "/../bin/fish"] {
            assert!(is_shell_there(root, good), "{good}");
        }
        for bad in ["/bin/bahs", "/bin", "/bin/circle", "/bin/text"] {
            assert!(!is_shell_there(root, bad), "{bad}");
        }
    }

    /// The packages of `system.lua` are installed before its accounts are
    /// made, but not in a preview.
    #[test]
    fn a_preview_warns_about_a_shell_that_is_still_to_come() {
        let dir = temp_root();
        let root = dir.path();
        let before = alices_system(root);
        let fish = cfg(Some(vec!["wheel"]), Some("/usr/bin/fish"), Some(HASH));
        let users = only_alice(fish).users;
        let options = AccountOptions {
            dry_run: true,
            previous: Some(&before),
            ..AccountOptions::default()
        };
        let (report, refused) =
            preview_accounts(root, &HashMap::new(), &users, &[], &[], options)
                .expect("a preview");
        assert!(refused.is_none(), "{refused:?}");
        assert!(
            report
                .warnings
                .iter()
                .any(|w| w.contains("/usr/bin/fish of alice")),
            "{:?}",
            report.warnings
        );
        assert!(reapply(root, &before, &users).is_err());
        put_program(root, "usr/bin/fish");
        reapply(root, &before, &users).expect("it is there now");
    }

    #[test]
    fn a_key_is_enough_to_stay_administrator() {
        let dir = temp_root();
        let root = dir.path();
        let before = alices_system(root);
        let with_key = UserConfig {
            ssh_keys: Some(vec![KEY.to_string()]),
            ..cfg(Some(vec!["wheel"]), None, Some("!"))
        };
        let after = only_alice(with_key);
        let report =
            reapply(root, &before, &after.users).expect("the key logs in");
        let warned = |report: &AccountReport| {
            report
                .warnings
                .iter()
                .any(|w| w.contains("(alice)") && w.contains("sudo"))
        };
        assert!(warned(&report), "{:?}", report.warnings);

        // With a password there is something to answer sudo with.
        let report = reapply(root, &after, &before.users).expect("apply");
        assert!(!warned(&report), "{:?}", report.warnings);
    }

    /// The home directory gets its name only when it is complete.
    #[cfg(unix)]
    #[test]
    fn a_home_that_could_not_be_made_is_made_the_next_time() {
        let dir = temp_root();
        let root = dir.path();
        let skel = root.join("etc/skel");
        fs::create_dir_all(&skel).expect("skel");
        // Opening a socket fails for every user, root too.
        let socket = skel.join("socket");
        let listener =
            std::os::unix::net::UnixListener::bind(&socket).expect("socket");
        assert!(apply_alice(root, UserConfig::default()).is_err());
        assert!(!root.join("home/alice").exists());
        assert!(!root.join("home/.zoi-home-alice").exists());

        drop(listener);
        fs::remove_file(&socket).expect("rm");
        fs::write(skel.join(".profile"), "# skel\n").expect("skel");
        // As if Zoi was stopped in the middle.
        fs::create_dir_all(root.join("home/.zoi-home-alice/x")).expect("left");
        let report = apply_alice(root, UserConfig::default()).expect("apply");
        assert_eq!(report.created_homes, ["/home/alice"]);
        assert!(root.join("home/alice/.profile").is_file());
        assert!(!root.join("home/alice/x").exists());
        assert!(!root.join("home/.zoi-home-alice").exists());
    }
}
