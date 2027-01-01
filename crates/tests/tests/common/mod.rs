#![allow(dead_code)]

use std::collections::{BTreeMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock};

use zoi::pkg::{offline, pkgdir, sysroot};
use zoi_core::types::{
    MappedFile, PoolFileEntry, PooledZpaManifest, Scope, ScopeMapping,
    SubPackageMapping
};

pub(crate) mod registry;

/// The `file://` URL of the directory `path`.
pub(crate) fn file_url(path: &Path) -> String {
    let path = zoi_core::utils::with_forward_slashes(&path.to_string_lossy());
    format!("file:///{}", path.trim_start_matches('/'))
}

/// `path`, absolute on this platform: Windows has a drive in front of it.
pub(crate) fn absolute(path: &str) -> PathBuf {
    std::path::absolute(path).expect("an absolute path")
}

/// Checks that the `latest` link in `package_dir` leads to `version`: by its
/// name alone, but on Windows, whose junctions need a whole path.
pub(crate) fn assert_latest(package_dir: &Path, version: &str) {
    let target = std::fs::read_link(package_dir.join("latest"))
        .expect("the latest link");
    if cfg!(windows) {
        assert_eq!(target, package_dir.join(version));
    } else {
        assert_eq!(target, Path::new(version));
    }
}

/// What the shell of a recipe's `cmd` (`pwsh` on Windows, else `bash`)
/// replaces by the environment variable `name`, or by `unset`.
pub(crate) fn shell_variable(name: &str) -> String {
    if cfg!(windows) {
        format!(
            "$(if (Test-Path env:{name}) {{ $env:{name} }} else {{ 'unset' }})"
        )
    } else {
        format!("\"${{{name}-unset}}\"")
    }
}

/// A command for a recipe's `cmd` that prints `value`, as the shell reads
/// it.
pub(crate) fn shell_print(value: &str) -> String {
    if cfg!(windows) {
        format!("Write-Output {value}")
    } else {
        format!("printf %s {value}")
    }
}

/// A command for a recipe's `cmd` that writes `value`, as the shell reads
/// it, to `file`, without a line break.
pub(crate) fn shell_write(value: &str, file: &str) -> String {
    if cfg!(windows) {
        format!("Set-Content -NoNewline -LiteralPath '{file}' -Value {value}")
    } else {
        format!("printf %s {value} > '{file}'")
    }
}

/// Writes a package archive to `path`: of the package `name`, with `recipe`,
/// for the user's and a project's scope. It installs `files` (destination and
/// content).
pub(crate) fn write_zpa(
    path: &Path,
    name: &str,
    recipe: &str,
    files: &[(&str, &str)]
) {
    let files: Vec<(&str, &[u8])> = files
        .iter()
        .map(|(dest, content)| (*dest, content.as_bytes()))
        .collect();
    write_zpa_bytes(path, name, None, recipe, &files);
}

/// As [`write_zpa`], with files of any bytes. With a `version`, the archive
/// says which build it is. `name` can name a sub-package, as `name:sub`.
pub(crate) fn write_zpa_bytes(
    path: &Path,
    name: &str,
    version: Option<&str>,
    recipe: &str,
    files: &[(&str, &[u8])]
) {
    let (name, sub) = name.split_once(':').unwrap_or((name, ""));
    let mut mapping = ScopeMapping::default();
    let mut pool = BTreeMap::new();
    let mut contents = BTreeMap::new();
    for (dest, content) in files {
        let hash = zoi_core::hash::bytes_digest(content);
        mapping.files.push(MappedFile {
            dest: (*dest).to_string(),
            hash: hash.clone(),
            mode: 0o644,
            mtime: None,
            owner: None,
            group: None,
            capabilities: None
        });
        pool.insert(
            hash.clone(),
            PoolFileEntry {
                size: content.len() as u64
            }
        );
        contents.insert(format!("pool/{hash}"), content.to_vec());
    }
    let scopes = BTreeMap::from([
        (Scope::User, mapping.clone()),
        (Scope::Project, mapping)
    ]);
    let mut manifest = serde_json::to_value(&PooledZpaManifest {
        version: "2".to_string(),
        pool,
        mappings: BTreeMap::from([(
            sub.to_string(),
            SubPackageMapping {
                scopes,
                ..Default::default()
            }
        )])
    })
    .expect("manifest");
    if let Some(version) = version
        && let Some(manifest) = manifest.as_object_mut()
    {
        manifest.insert(
            "package_identity".to_string(),
            serde_json::json!({
                "name": name,
                "sub_package": sub,
                "version": version,
                "revision": "1"
            })
        );
    }
    let manifest = manifest.to_string().into_bytes();
    let mut entries = vec![
        (format!("{name}.pkg.lua"), recipe.as_bytes().to_vec()),
        ("manifest.json".to_string(), manifest),
    ];
    entries.extend(contents);

    let file = std::fs::File::create(path).expect("create archive");
    let encoder = zstd::stream::write::Encoder::new(file, 0)
        .expect("zstd encoder")
        .auto_finish();
    let mut builder = tar::Builder::new(encoder);
    for (entry, data) in &entries {
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder
            .append_data(&mut header, entry, data.as_slice())
            .expect("append entry");
    }
    builder.into_inner().expect("finish tar");
}

fn test_context_mutex() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

pub(crate) struct TestContextGuard {
    _lock: MutexGuard<'static, ()>,
    /// The throwaway home directory every test runs with, so nothing a
    /// test does reaches the real user's Zoi data (its database, store,
    /// configuration or lockfile).
    _home: Option<tempfile::TempDir>,
    previous_env: Vec<(String, Option<OsString>)>,
    captured_keys: HashSet<String>,
    previous_cwd: Option<PathBuf>,
    previous_sysroot: Option<std::path::PathBuf>,
    previous_offline: bool,
    previous_pkg_dirs: Vec<PathBuf>
}

impl TestContextGuard {
    pub(crate) fn acquire() -> Self {
        // The lock only serializes environment/working-directory mutations
        // between tests. A panic while another test holds the lock poisons it;
        // recover rather than failing so a single failure doesn't cascade and
        // mask the results of the remaining tests.
        let lock = test_context_mutex()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let previous_sysroot = sysroot::get_sysroot();

        let home = tempfile::Builder::new()
            .prefix("zoi-test-home-")
            .tempdir()
            .expect("test home should be created");
        let home_path = home.path().to_path_buf();
        let mut guard = Self {
            _lock: lock,
            _home: Some(home),
            previous_env: Vec::new(),
            captured_keys: HashSet::new(),
            previous_cwd: None,
            previous_sysroot,
            previous_offline: offline::is_offline(),
            previous_pkg_dirs: pkgdir::get_pkg_dirs()
        };

        guard.set_env_var("ZOI_TEST", "1");
        zoi_core::screen::capture();
        // macOS reaches it through a link, and the current directory never
        // has one in its path.
        if cfg!(target_os = "macos")
            && let Ok(real) = std::env::temp_dir().canonicalize()
        {
            guard.set_env_var("TMPDIR", real);
        }
        // Every user directory Zoi uses derives from these: a test that
        // forgets to isolate itself still never writes to the real home.
        guard.set_env_var("HOME", &home_path);
        for key in [
            "XDG_DATA_HOME",
            "XDG_CONFIG_HOME",
            "XDG_CACHE_HOME",
            "XDG_STATE_HOME",
            "ZOI_DB_DIR",
            "ZOI_TEST_SYSTEM_DB_DIR",
            "SUDO_USER",
            "DOAS_USER"
        ] {
            guard.remove_env_var(key);
        }
        // Root's keyring is the system's, whatever `HOME` is.
        if zoi_core::utils::is_effective_root() {
            zoi_core::pgp::set_pgp_dir_override(Some(home_path.join("pgps")));
        }
        guard
    }

    pub(crate) fn set_env_var(&mut self, key: &str, value: impl AsRef<OsStr>) {
        // What names the home directory on Windows.
        if cfg!(windows) && key == "HOME" {
            self.set_env_var("USERPROFILE", value.as_ref());
        }
        if self.captured_keys.insert(key.to_string()) {
            self.previous_env
                .push((key.to_string(), std::env::var_os(key)));
        }
        // SAFETY: This is used in a test environment where we ensure thread
        // safety through other means or by running tests sequentially.
        unsafe { std::env::set_var(key, value.as_ref()) };
    }

    /// Unsets `key` for the rest of the test; restored on drop.
    pub(crate) fn remove_env_var(&mut self, key: &str) {
        if self.captured_keys.insert(key.to_string()) {
            self.previous_env
                .push((key.to_string(), std::env::var_os(key)));
        }
        // SAFETY: as for `set_env_var`.
        unsafe { std::env::remove_var(key) };
    }

    pub(crate) fn set_sysroot(path: std::path::PathBuf) {
        sysroot::set_sysroot(path);
    }

    pub(crate) fn set_current_dir(&mut self, path: &Path) {
        if self.previous_cwd.is_none() {
            self.previous_cwd = std::env::current_dir().ok();
        }
        std::env::set_current_dir(path).expect("test cwd should be set");
    }

    pub(crate) fn set_offline(enabled: bool) {
        offline::set_offline(enabled);
    }

    pub(crate) fn set_pkg_dirs(dirs: Vec<PathBuf>) {
        pkgdir::set_pkg_dirs(dirs);
    }
}

impl Drop for TestContextGuard {
    fn drop(&mut self) {
        if let Some(previous_cwd) = &self.previous_cwd {
            let _ = std::env::set_current_dir(previous_cwd);
        }
        for (key, value) in self.previous_env.iter().rev() {
            if let Some(previous) = value {
                // SAFETY: Restoring environment variables in a controlled test
                // environment.
                unsafe { std::env::set_var(key, previous) };
            } else {
                // SAFETY: Removing temporary environment variables in a
                // controlled test environment.
                unsafe { std::env::remove_var(key) };
            }
        }
        if let Some(previous) = &self.previous_sysroot {
            sysroot::set_sysroot(previous.clone());
        } else {
            sysroot::clear_sysroot();
        }
        offline::set_offline(self.previous_offline);
        pkgdir::set_pkg_dirs(self.previous_pkg_dirs.clone());
        let _ = zoi_core::overwrite::set_patterns(&[]);
        zoi_core::advisories::set_accepted(&[]);
        zoi_core::pgp::set_pgp_dir_override(None);
        // The test's databases are gone after it, but would stay open: with
        // many tests in a program, that reaches macOS's limit of 256 files.
        zoi_db::close_cached_connections();
    }
}
