//! Hooks have a `/tmp` of their own and no network, unless they say that they
//! need them.
#![cfg(target_os = "linux")]

use std::collections::HashSet;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

use zoi::pkg::hooks::global::{GlobalHook, HookTargets, HookWhen};
use zoi::pkg::hooks::{HookType, global, run_hooks};
use zoi::pkg::types::{Hooks, PlatformOrStringVec, Scope};

mod common;

/// Whether this machine lets the tests create the namespaces.
fn has_namespaces() -> bool {
    let mut args = vec!["--mount", "--net"];
    if !zoi_core::utils::is_effective_root() {
        args.push("--map-current-user");
    }
    args.push("true");
    Command::new("unshare")
        .args(args)
        .status()
        .is_ok_and(|status| status.success())
}

/// A home outside `/tmp`, where hooks still find it.
fn home() -> tempfile::TempDir {
    tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir")
}

/// What a hook sees: whether the file `$1` in `/tmp` is there, and the names
/// of the network devices. It also leaves a file in `/tmp`.
fn look(marker: &str, out: &str) -> String {
    format!(
        "{{ [ -e '{marker}' ] && echo shared || echo own; tail -n +3 \
         /proc/net/dev | cut -d: -f1 | tr -d ' ' | sort | tr '\\n' ' '; }} > \
         '{out}'; touch '{marker}.hook'"
    )
}

/// A file in the shared `/tmp`, removed at the end with what a hook left.
struct Marker(PathBuf);

impl Marker {
    /// Creates it.
    fn new(name: &str) -> Self {
        let path =
            PathBuf::from(format!("/tmp/zoi-{name}-{}", std::process::id()));
        fs::write(&path, "").expect("write");
        Self(path)
    }

    /// Its path.
    fn path(&self) -> String {
        self.0.display().to_string()
    }

    /// Whether a hook left its file in the shared `/tmp`.
    fn has_company(&self) -> bool {
        PathBuf::from(format!("{}.hook", self.path())).exists()
    }
}

impl Drop for Marker {
    fn drop(&mut self) {
        let _ = fs::remove_file(format!("{}.hook", self.path()));
        let _ = fs::remove_file(&self.0);
    }
}

#[test]
fn package_hooks_have_their_own_tmp_and_no_network() {
    let mut ctx = common::TestContextGuard::acquire();
    if !has_namespaces() {
        return;
    }
    let home = home();
    ctx.set_env_var("HOME", home.path());
    zoi_core::sysroot::clear_sysroot();
    let marker = Marker::new("package");
    let out = home.path().join("out").display().to_string();
    let mut hooks = Hooks {
        post_install: Some(PlatformOrStringVec::StringVec(vec![look(
            &marker.path(),
            &out
        )])),
        ..Default::default()
    };
    run_hooks(&hooks, HookType::PostInstall, Scope::System).expect("hook");
    let seen = fs::read_to_string(&out).expect("output");
    assert_eq!(seen.trim_end(), "own\nlo");
    assert!(!marker.has_company());

    hooks.shared_tmp = true;
    run_hooks(&hooks, HookType::PostInstall, Scope::System).expect("hook");
    let seen = fs::read_to_string(&out).expect("output");
    assert_eq!(seen.trim_end(), "shared\nlo");
    assert!(marker.has_company());

    hooks.network = true;
    run_hooks(&hooks, HookType::PostInstall, Scope::System).expect("hook");
    let seen = fs::read_to_string(&out).expect("output");
    let host = fs::read_to_string("/proc/net/dev").expect("devices");
    assert_eq!(
        seen.lines().nth(1).unwrap_or_default().split(' ').count() - 1,
        host.lines().skip(2).count(),
        "{seen}"
    );
}

#[test]
fn global_hooks_say_what_they_need() {
    let mut ctx = common::TestContextGuard::acquire();
    if !has_namespaces() {
        return;
    }
    let home = home();
    ctx.set_env_var("HOME", home.path());
    zoi_core::sysroot::clear_sysroot();
    let marker = Marker::new("global");
    let out = home.path().join("out").display().to_string();
    let run = |more: &str| {
        let mut hook: GlobalHook = serde_yaml::from_str(&format!(
            "name: test-look\ndescription: test\ntrigger:\n  packages: \
             [app]\naction:\n  when: PostTransaction\n  exec: |\n    \
             {}\n{more}",
            look(&marker.path(), &out)
        ))
        .expect("a hook");
        hook.is_builtin = true;
        let failed = global::run_matching_hooks(
            &[hook],
            HookWhen::PostTransaction,
            &[HookTargets {
                operation: "install".to_string(),
                files: Vec::new(),
                packages: vec!["app".to_string()]
            }],
            Scope::System,
            &mut HashSet::new()
        )
        .expect("hooks run");
        assert!(failed.is_empty(), "{failed:?}");
        fs::read_to_string(&out).expect("output")
    };
    assert_eq!(run("").trim_end(), "own\nlo");
    assert!(run("  shared_tmp: true\n").starts_with("shared\nlo"));
    assert!(run("  network: true\n").starts_with("own\n"));
}

/// A hook finds the files of a home in `/tmp`.
#[test]
fn a_home_in_tmp_stays_visible() {
    let mut ctx = common::TestContextGuard::acquire();
    let home = tempfile::tempdir_in("/tmp").expect("tempdir");
    ctx.set_env_var("HOME", home.path());
    zoi_core::sysroot::clear_sysroot();
    let hooks = Hooks {
        post_install: Some(PlatformOrStringVec::StringVec(vec![format!(
            "touch '{}/seen'",
            home.path().display()
        )])),
        ..Default::default()
    };
    run_hooks(&hooks, HookType::PostInstall, Scope::User).expect("hook");
    assert!(home.path().join("seen").exists());
}
