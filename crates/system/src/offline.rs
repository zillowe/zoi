//! Offline updates: updates installed at the next boot, before anything
//! else runs, rather than into a running desktop.
//!
//! This is systemd's offline update scheme (`systemd.offline-updates(7)`)
//! as `PackageKit` drives it, so GNOME Software and KDE Discover work
//! unchanged against zoid:
//!
//! 1. A desktop asks zoid to download the updates (`UpdatePackages` with
//!    `ONLY_DOWNLOAD`): `zoi update --all --download-only` fetches and verifies
//!    every archive into the cache, and the update is *prepared*: [`PREPARED`]
//!    lists its `PackageKit` ids, [`PLAN`] what Zoi updates, and [`REGISTRIES`]
//!    holds the registries it was resolved with.
//! 2. `Offline.Trigger("reboot")` (or `"power-off"`) *triggers* it: the
//!    [`TRIGGER`] link `/system-update` makes the next boot start
//!    `system-update.target`, and [`ACTION`] says what to do after.
//! 3. At that boot `zoi-offline-update.service` runs `zoid offline-update`: the
//!    trigger is removed first (a failing update must not loop), the prepared
//!    update is installed with `zoi --offline update` from the registries in
//!    [`REGISTRIES`], whatever was synced since, showing progress through
//!    Plymouth, the outcome goes to [`RESULTS`], and the machine reboots or
//!    powers off. When an archive is missing or not the one it was, nothing is
//!    installed.
//! 4. The desktop reads [`RESULTS`] after the boot, and clears it
//!    (`Offline.ClearResults`).
//!
//! The files are `PackageKit`'s own, at its paths and in its formats
//! (`GKeyFile`): frontends read and watch some of them directly.
//! `zoi update` from a terminal stays live.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow};
use serde::{Deserialize, Serialize};

/// The prepared update's `PackageKit` ids (`[update] prepared_ids=`).
pub const PREPARED: &str = "var/lib/PackageKit/prepared-update";

/// What Zoi updates when the prepared update is installed (see
/// [`OfflinePlan`]).
pub const PLAN: &str = "var/lib/zoi/offline-update.json";

/// The registries as they were when the update was prepared, with their
/// indexes: a `ZOI_DB_DIR`.
pub const REGISTRIES: &str = "var/lib/zoi/offline-registries";

/// [`REGISTRIES`] of an update that is being prepared.
const NEW_REGISTRIES: &str = "var/lib/zoi/offline-registries.new";

/// The link whose presence makes systemd boot into `system-update.target`.
pub const TRIGGER: &str = "system-update";

/// What to do once the update is installed: `reboot` or `power-off`.
pub const ACTION: &str = "var/lib/PackageKit/offline-update-action";

/// The outcome of the last offline update (`PackageKit`'s name, spelling
/// included).
pub const RESULTS: &str = "var/lib/PackageKit/offline-update-competed";

/// The group of [`RESULTS`].
const RESULTS_GROUP: &str = "PackageKit Offline Update Results";

/// What to do after an offline update.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Reboot into the updated system.
    Reboot,
    /// Power off.
    PowerOff
}

impl Action {
    /// The name `PackageKit` uses (`reboot`, `power-off`).
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Reboot => "reboot",
            Self::PowerOff => "power-off"
        }
    }

    /// The action named `name`.
    ///
    /// # Errors
    ///
    /// Returns an error for anything but `reboot` and `power-off`.
    pub fn parse(name: &str) -> Result<Self> {
        match name.trim() {
            "reboot" => Ok(Self::Reboot),
            "power-off" => Ok(Self::PowerOff),
            other => Err(anyhow!(
                "'{other}' is not an offline update action (reboot, power-off)"
            ))
        }
    }
}

/// A prepared offline update: what [`PREPARED`] lists for desktops, and
/// what Zoi installs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OfflinePlan {
    /// The `PackageKit` ids of the updates, as the desktop showed them.
    pub package_ids: Vec<String>,
    /// The packages to update (`zoi update <sources>`); empty with `all`.
    #[serde(default)]
    pub sources: Vec<String>,
    /// Update everything (`zoi update --all`).
    #[serde(default)]
    pub all: bool,
    /// Whether [`REGISTRIES`] belongs to it. A Zoi before 1.40 kept none.
    #[serde(default)]
    pub registries: bool,
    /// When it was prepared (RFC 3339).
    #[serde(default)]
    pub prepared_at: String
}

/// The outcome of an offline update, as [`RESULTS`] records it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OfflineResults {
    /// Whether the update was installed.
    pub success: bool,
    /// The `PackageKit` ids of the updated packages.
    pub package_ids: Vec<String>,
    /// On failure: a `PkErrorEnum` name (`transaction-error`, ...).
    pub error_code: Option<String>,
    /// On failure: what went wrong.
    pub error_details: Option<String>
}

/// `path` (relative to a system root) under `root`.
fn at(root: &Path, path: &str) -> PathBuf {
    root.join(path)
}

/// Writes `content` to `path`, creating its directory.
fn write(path: &Path, content: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).with_context(|| {
            format!("Failed to create {}", parent.display())
        })?;
    }
    fs::write(path, content)
        .with_context(|| format!("Failed to write {}", path.display()))
}

/// Removes `path` if it is there (a file or a link).
fn remove(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e)
            .with_context(|| format!("Failed to remove {}", path.display())),
        _ => Ok(())
    }
}

/// Escapes a `GKeyFile` value (backslash, newline, tab, carriage return).
fn keyfile_escape(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('\n', "\\n")
        .replace('\t', "\\t")
        .replace('\r', "\\r")
}

/// Reverses [`keyfile_escape`].
fn keyfile_unescape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some('s') => out.push(' '),
            Some(other) => out.push(other),
            None => out.push('\\')
        }
    }
    out
}

/// The value of `key` in `group` of the `GKeyFile` `content`, unescaped.
fn keyfile_value(content: &str, group: &str, key: &str) -> Option<String> {
    keyfile_raw_value(content, group, key).map(|v| keyfile_unescape(&v))
}

/// The value of `key` in `group` of the `GKeyFile` `content`, as written
/// (escapes kept).
fn keyfile_raw_value(content: &str, group: &str, key: &str) -> Option<String> {
    let mut in_group = false;
    for line in content.lines() {
        let line = line.trim();
        if let Some(name) =
            line.strip_prefix('[').and_then(|l| l.strip_suffix(']'))
        {
            in_group = name == group;
            continue;
        }
        if in_group
            && let Some((k, v)) = line.split_once('=')
            && k.trim() == key
        {
            return Some(v.trim().to_string());
        }
    }
    None
}

/// Removes the directory `path` if it is there.
fn remove_dir(path: &Path) -> Result<()> {
    match fs::remove_dir_all(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e)
            .with_context(|| format!("Failed to remove {}", path.display())),
        _ => Ok(())
    }
}

/// Where to copy the registries for an update of the system under `root` that
/// is being prepared: nothing is there. An update prepared before keeps its
/// own until [`keep_registries`].
///
/// # Errors
///
/// Returns an error if what an earlier try left cannot be removed.
pub fn new_registries(root: &Path) -> Result<PathBuf> {
    let new = at(root, NEW_REGISTRIES);
    remove_dir(&new)?;
    Ok(new)
}

/// Makes the registries copied to [`new_registries`] those of the prepared
/// update. [`write_prepared`] comes next.
///
/// # Errors
///
/// Returns an error if they cannot be moved.
pub fn keep_registries(root: &Path) -> Result<()> {
    let kept = at(root, REGISTRIES);
    remove_dir(&kept)?;
    fs::rename(at(root, NEW_REGISTRIES), &kept)
        .with_context(|| format!("Failed to write {}", kept.display()))
}

/// Records `plan` as the prepared offline update of the system under
/// `root`: [`PLAN`] for Zoi, [`PREPARED`] for desktops. A triggered update
/// stays triggered.
///
/// # Errors
///
/// Returns an error if a file cannot be written.
pub fn write_prepared(root: &Path, plan: &OfflinePlan) -> Result<()> {
    write(&at(root, PLAN), &serde_json::to_string_pretty(plan)?)?;
    let mut ids = String::new();
    for id in &plan.package_ids {
        // A `GKeyFile` string list: each item ends with `;`, which an id
        // (`name;version;arch;data`) holds itself, escaped.
        ids.push_str(&keyfile_escape(id).replace(';', "\\;"));
        ids.push(';');
    }
    write(
        &at(root, PREPARED),
        &format!("[update]\nprepared_ids={ids}\n")
    )
}

/// The prepared offline update of the system under `root`, if any.
#[must_use]
pub fn read_prepared(root: &Path) -> Option<OfflinePlan> {
    let content = fs::read_to_string(at(root, PLAN)).ok()?;
    serde_json::from_str(&content).ok()
}

/// The `PackageKit` ids [`PREPARED`] lists (what `GetPrepared` answers).
#[must_use]
pub fn prepared_ids(root: &Path) -> Vec<String> {
    let Ok(content) = fs::read_to_string(at(root, PREPARED)) else {
        return Vec::new();
    };
    let Some(raw) = keyfile_raw_value(&content, "update", "prepared_ids")
    else {
        return Vec::new();
    };
    // Split on unescaped `;`.
    let mut ids = Vec::new();
    let mut current = String::new();
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.next() {
                Some('n') => current.push('\n'),
                Some('t') => current.push('\t'),
                Some('r') => current.push('\r'),
                Some('s') => current.push(' '),
                Some(next) => current.push(next),
                None => {}
            },
            ';' => {
                if !current.is_empty() {
                    ids.push(std::mem::take(&mut current));
                }
            }
            _ => current.push(c)
        }
    }
    if !current.is_empty() {
        ids.push(current);
    }
    ids
}

/// Whether an offline update is prepared on the system under `root`.
#[must_use]
pub fn is_prepared(root: &Path) -> bool {
    at(root, PLAN).is_file()
}

/// Whether the system under `root` boots into its prepared update next.
#[must_use]
pub fn is_triggered(root: &Path) -> bool {
    at(root, TRIGGER).symlink_metadata().is_ok()
}

/// What happens after the triggered update, when it is triggered.
#[must_use]
pub fn trigger_action(root: &Path) -> Option<Action> {
    if !is_triggered(root) {
        return None;
    }
    let action = fs::read_to_string(at(root, ACTION)).ok();
    Some(
        action
            .and_then(|a| Action::parse(&a).ok())
            .unwrap_or(Action::Reboot)
    )
}

/// Makes the next boot of the system under `root` install its prepared
/// update, then `action`.
///
/// # Errors
///
/// Returns an error if no update is prepared, or the trigger cannot be
/// written.
pub fn trigger(root: &Path, action: Action) -> Result<()> {
    if !is_prepared(root) {
        return Err(anyhow!("No offline updates have been prepared"));
    }
    write(&at(root, ACTION), action.as_str())?;
    let link = at(root, TRIGGER);
    remove(&link)?;
    #[cfg(unix)]
    std::os::unix::fs::symlink(Path::new("/").join(PREPARED), &link)
        .with_context(|| format!("Failed to create {}", link.display()))?;
    Ok(())
}

/// Stops the next boot from installing the prepared update (which stays
/// prepared).
///
/// # Errors
///
/// Returns an error if the trigger cannot be removed.
pub fn cancel(root: &Path) -> Result<()> {
    remove(&at(root, TRIGGER))?;
    remove(&at(root, ACTION))
}

/// Drops the prepared update (and its trigger): it was installed, or the
/// system changed under it.
///
/// # Errors
///
/// Returns an error if a file cannot be removed.
pub fn clear_prepared(root: &Path) -> Result<()> {
    cancel(root)?;
    remove(&at(root, PLAN))?;
    remove(&at(root, PREPARED))?;
    remove_dir(&at(root, REGISTRIES))
}

/// Writes the outcome of an offline update.
///
/// # Errors
///
/// Returns an error if [`RESULTS`] cannot be written.
pub fn write_results(root: &Path, results: &OfflineResults) -> Result<()> {
    let mut lines = vec![
        format!("[{RESULTS_GROUP}]"),
        format!("Success={}", results.success),
    ];
    if !results.package_ids.is_empty() {
        lines.push(format!(
            "Packages={}",
            keyfile_escape(&results.package_ids.join(","))
        ));
    }
    if let Some(code) = &results.error_code {
        lines.push(format!("ErrorCode={}", keyfile_escape(code)));
    }
    if let Some(details) = &results.error_details {
        lines.push(format!("ErrorDetails={}", keyfile_escape(details)));
    }
    lines.push(String::new());
    write(&at(root, RESULTS), &lines.join("\n"))
}

/// The outcome of the last offline update, if one is recorded.
#[must_use]
pub fn read_results(root: &Path) -> Option<OfflineResults> {
    let content = fs::read_to_string(at(root, RESULTS)).ok()?;
    let value = |key| keyfile_value(&content, RESULTS_GROUP, key);
    Some(OfflineResults {
        success: value("Success").as_deref() == Some("true"),
        package_ids: value("Packages")
            .map(|p| {
                p.split(',')
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .collect()
            })
            .unwrap_or_default(),
        error_code: value("ErrorCode"),
        error_details: value("ErrorDetails")
    })
}

/// Forgets the outcome of the last offline update.
///
/// # Errors
///
/// Returns an error if [`RESULTS`] cannot be removed.
pub fn clear_results(root: &Path) -> Result<()> {
    remove(&at(root, RESULTS))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// A plan for `ids`.
    fn plan(ids: &[&str]) -> OfflinePlan {
        OfflinePlan {
            package_ids: ids.iter().map(|i| (*i).to_string()).collect(),
            all: true,
            ..OfflinePlan::default()
        }
    }

    #[test]
    fn prepare_trigger_cancel_and_clear() {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path();
        assert!(!is_prepared(root));
        assert!(trigger(root, Action::Reboot).is_err());

        let prepared =
            plan(&["bash;5.3-1;noarch;core", "zoi:main;1.39.0;noarch;core"]);
        write_prepared(root, &prepared).expect("prepare");
        assert!(is_prepared(root));
        assert_eq!(read_prepared(root), Some(prepared.clone()));
        assert_eq!(prepared_ids(root), prepared.package_ids);
        let file = fs::read_to_string(root.join(PREPARED)).expect("file");
        assert!(
            file.starts_with("[update]\nprepared_ids=bash\\;5.3-1"),
            "{file}"
        );

        assert_eq!(trigger_action(root), None);
        trigger(root, Action::PowerOff).expect("trigger");
        assert!(is_triggered(root));
        assert_eq!(trigger_action(root), Some(Action::PowerOff));
        assert_eq!(
            fs::read_link(root.join(TRIGGER)).expect("link"),
            Path::new("/").join(PREPARED)
        );
        // Triggering again replaces the action.
        trigger(root, Action::Reboot).expect("again");
        assert_eq!(trigger_action(root), Some(Action::Reboot));

        cancel(root).expect("cancel");
        assert!(!is_triggered(root));
        assert!(is_prepared(root), "cancelling keeps the update prepared");

        trigger(root, Action::Reboot).expect("trigger");
        clear_prepared(root).expect("clear");
        assert!(!is_prepared(root) && !is_triggered(root));
        assert_eq!(prepared_ids(root), Vec::<String>::new());
    }

    #[test]
    fn a_prepared_update_keeps_its_registries() {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path();
        let prepare = |state: &str| {
            let new = new_registries(root).expect("a place");
            assert!(!new.exists());
            fs::create_dir_all(&new).expect("directory");
            fs::write(new.join("state"), state).expect("file");
        };
        let kept = || fs::read_to_string(root.join(REGISTRIES).join("state"));
        prepare("first");
        keep_registries(root).expect("keep");
        // One that is not finished does not touch them.
        prepare("second");
        assert_eq!(kept().expect("kept"), "first");
        prepare("third");
        keep_registries(root).expect("keep again");
        assert_eq!(kept().expect("kept"), "third");
        clear_prepared(root).expect("clear");
        assert!(kept().is_err());
    }

    #[test]
    fn results_round_trip_in_packagekits_format() {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path();
        assert_eq!(read_results(root), None);

        let ok = OfflineResults {
            success: true,
            package_ids: vec!["bash;5.3-1;noarch;core".to_string()],
            ..OfflineResults::default()
        };
        write_results(root, &ok).expect("write");
        let file = fs::read_to_string(root.join(RESULTS)).expect("file");
        assert_eq!(
            file,
            "[PackageKit Offline Update \
             Results]\nSuccess=true\nPackages=bash;5.3-1;noarch;core\n"
        );
        assert_eq!(read_results(root), Some(ok));

        let failed = OfflineResults {
            success: false,
            error_code: Some("transaction-error".to_string()),
            error_details: Some("line one\nline two".to_string()),
            ..OfflineResults::default()
        };
        write_results(root, &failed).expect("write");
        assert_eq!(read_results(root), Some(failed));

        clear_results(root).expect("clear");
        assert_eq!(read_results(root), None);
        clear_results(root).expect("clearing nothing is fine");
    }

    #[test]
    fn actions_have_packagekits_names() {
        assert_eq!(Action::parse("reboot").expect("reboot"), Action::Reboot);
        assert_eq!(
            Action::parse("power-off").expect("power-off"),
            Action::PowerOff
        );
        assert_eq!(Action::PowerOff.as_str(), "power-off");
        assert!(Action::parse("halt").is_err());
    }
}
