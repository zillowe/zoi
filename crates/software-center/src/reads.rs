//! What the pages show besides the software on offer, read together with it
//! in the background: drawing must not read files.
//!
//! A page that needs more adds a field to [`Reads`] and reads it in
//! [`read`]. What takes long, or needs the administrator, is asked for when
//! its page is opened instead, and is a [`Load`](crate::app::Load) here
//! until then.

use std::path::PathBuf;

use zoi_core::alternatives::{self, AlternativeStatus};
use zoi_core::builtin::registry as builtin;
use zoi_core::config_settings;
use zoi_core::pgp::{self, ShownKey};
use zoi_core::pin::{self, PinnedPackage};
use zoi_core::shell_profile::{Found, finds_commands};
use zoi_core::types::Scope;
use zoi_plugins::PluginFile;
use zoi_plugins::extension::{self, Extension};

/// What was read.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Reads {
    /// The versions held.
    pub held: Held,
    /// The commands that several packages have.
    pub alternatives: Vec<AlternativeStatus>,
    /// The keys that are trusted.
    pub keys: Vec<ShownKey>,
    /// Where Zoi's main registry is.
    pub main: Address,
    /// The registries Zoi knows by itself and does not use.
    pub unused: Vec<Known>,
    /// The extensions that were added.
    pub added: Vec<Extension>,
    /// The plugins there are.
    pub plugins: Vec<PluginFile>,
    /// Whether Zoi keeps an audit log, which can be saved in a file.
    pub audited: bool,
    /// Whether the user's shell finds what is installed for the user;
    /// `None` when that cannot be told or changed.
    pub terminal: Option<Found>,
    /// The reports of Zoi's crashes, the newest first.
    pub crashes: Vec<Crash>,
    /// What is wrong in the configuration files.
    pub mistakes: Vec<Mistake>
}

/// A report of a crash, kept on this computer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Crash {
    /// Its file's name.
    pub file: String,
    /// When it was.
    pub when: String
}

/// Something wrong in a configuration file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mistake {
    /// The file.
    pub path: PathBuf,
    /// What is wrong.
    pub text: String
}

/// The crash report whose file is named `file`, such as
/// `zoi-20261226T101500Z-0198c1d2.zoicrash`.
fn crash(file: String) -> Crash {
    let when = file.split('-').nth(1).and_then(|time| {
        let part = |from: usize, to: usize| time.get(from..to);
        Some(format!(
            "{}-{}-{} at {}:{} UTC",
            part(0, 4)?,
            part(4, 6)?,
            part(6, 8)?,
            part(9, 11)?,
            part(11, 13)?
        ))
    });
    Crash {
        when: when.unwrap_or_else(|| file.clone()),
        file
    }
}

/// What is wrong in the configuration files.
fn mistakes() -> Vec<Mistake> {
    config_settings::check()
        .unwrap_or_default()
        .into_iter()
        .map(|problem| Mistake {
            path: problem.path,
            text: match problem.key {
                Some(key) => format!("{key}: {}", problem.message),
                None => problem.message
            }
        })
        .collect()
}

/// Whether the user's shell finds what is installed for the user.
fn terminal() -> Option<Found> {
    finds_commands(
        &zoi_core::utils::get_user_home()?,
        &zoi_core::utils::get_user_bin_dir().ok()?
    )
}

/// Where the main registry is.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Address {
    /// Its address, empty if that could not be read.
    pub url: String,
    /// Whether it is another one than Zoi comes with.
    pub changed: bool
}

/// A registry Zoi knows by itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Known {
    /// Its handle, which adds it.
    pub handle: String,
    /// The name people see.
    pub name: String,
    /// What it is.
    pub description: String
}

/// Where the main registry is, and the ones Zoi knows and does not use.
fn registries() -> (Address, Vec<Known>) {
    let config = zoi_core::config::read_config().unwrap_or_default();
    let all: Vec<_> = config
        .default_registry
        .iter()
        .chain(&config.added_registries)
        .collect();
    let unused = builtin::load_all()
        .into_iter()
        .filter(|known| {
            !all.iter()
                .any(|r| r.handle == known.handle || r.url == known.git)
        })
        .map(|known| Known {
            handle: known.handle,
            name: known.name,
            description: known.description
        })
        .collect();
    let url = config.default_registry.map(|r| r.url).unwrap_or_default();
    let own = builtin::get_set().ok().flatten().map(|r| r.git);
    (
        Address {
            changed: own.is_some_and(|own| own != url),
            url
        },
        unused
    )
}

/// Reads all of it. What cannot be read is taken for empty.
#[must_use]
pub fn read() -> Reads {
    let (main, unused) = registries();
    Reads {
        terminal: terminal(),
        crashes: zoi_telemetry::crash::list_crashes()
            .iter()
            .filter_map(|path| path.file_name())
            .map(|name| crash(name.to_string_lossy().into_owned()))
            .collect(),
        mistakes: mistakes(),
        keys: pgp::shown_keys().unwrap_or_default(),
        main,
        unused,
        audited: zoi_core::config::read_config()
            .is_ok_and(|config| config.audit_log_enabled),
        added: extension::added().unwrap_or_default(),
        plugins: zoi_plugins::plugin_files().unwrap_or_default(),
        held: Held {
            mine: pin::get_pinned_packages().unwrap_or_default(),
            everyones: pin::get_system_pinned_packages().unwrap_or_default()
        },
        alternatives: alternatives::status().unwrap_or_default()
    }
}

/// The packages that updates leave alone, or not every version of which is
/// allowed.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Held {
    /// Those the user holds, wherever they are installed.
    pub mine: Vec<PinnedPackage>,
    /// Those the administrator holds, of the system's packages.
    pub everyones: Vec<PinnedPackage>
}

impl Held {
    /// Whether nothing is held.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.mine.is_empty() && self.everyones.is_empty()
    }

    /// What holds the package `name` that is installed in `scope`, and who
    /// lets it go: the user, or the administrator.
    #[must_use]
    pub fn of(
        &self,
        name: &str,
        scope: Scope
    ) -> Option<(&PinnedPackage, Scope)> {
        let everyones = self
            .everyones
            .iter()
            .filter(|_| scope == Scope::System)
            .map(|pin| (pin, Scope::System));
        let mine = self.mine.iter().map(|pin| (pin, Scope::User));
        everyones.chain(mine).find(|(pin, _)| pin.is_for(name))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_crash_is_known_by_its_time() {
        let named = |file: &str| crash(file.to_string()).when;
        assert_eq!(
            named("zoi-20261226T101500Z-0198c1d2.zoicrash"),
            "2026-12-26 at 10:15 UTC"
        );
        assert_eq!(named("other.zoicrash"), "other.zoicrash");
    }

    #[test]
    fn a_held_version_is_let_go_by_who_holds_it() {
        let pin = |name: &str| PinnedPackage {
            source: name.to_string(),
            version: "1.2".to_string(),
            kind: pin::LockKind::Keep
        };
        let held = Held {
            mine: vec![pin("btop"), pin("kate")],
            everyones: vec![pin("kate"), pin("curl")]
        };
        let by = |name, scope| held.of(name, scope).map(|(_, by)| by);
        assert_eq!(by("btop", Scope::User), Some(Scope::User));
        assert_eq!(by("btop", Scope::System), Some(Scope::User));
        assert_eq!(by("kate", Scope::System), Some(Scope::System));
        assert_eq!(by("curl", Scope::System), Some(Scope::System));
        assert_eq!(by("curl", Scope::User), None, "that is only the system's");
    }
}
