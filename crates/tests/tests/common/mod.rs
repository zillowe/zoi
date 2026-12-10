#![allow(dead_code)]

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock};

use zoi::pkg::{offline, pkgdir, sysroot};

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
        // Every user directory Zoi uses derives from these: a test that
        // forgets to isolate itself still never writes to the real home.
        guard.set_env_var("HOME", &home_path);
        for key in [
            "XDG_DATA_HOME",
            "XDG_CONFIG_HOME",
            "XDG_CACHE_HOME",
            "XDG_STATE_HOME",
            "ZOI_DB_DIR",
            "SUDO_USER",
            "DOAS_USER"
        ] {
            guard.remove_env_var(key);
        }
        guard
    }

    pub(crate) fn set_env_var(&mut self, key: &str, value: impl AsRef<OsStr>) {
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
    }
}
