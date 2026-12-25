//! Integration tests for shell environment hooks and completion.

use std::collections::HashMap;
use std::fs;
use std::path::Path;

use clap_complete::Shell;
use tempfile::tempdir;
use zoi::cmd::shell;
use zoi::project::environment::{self, EnvChange, HookTarget};
use zoi::project::{config, trust};

mod common;

/// The value of `PATH` with `entries` on this platform.
fn path_of(entries: &[&str]) -> String {
    entries.join(if cfg!(windows) { ";" } else { ":" })
}

/// The project's directory of programs, as [`target`] has it.
fn bin_of(root: &Path) -> String {
    root.join(".zoi/pkgs/bin").to_string_lossy().into_owned()
}

/// Applies hook changes to an environment, as the shell evaluating the
/// script would.
fn apply(env: &mut HashMap<String, String>, changes: &[EnvChange]) {
    for change in changes {
        match change {
            EnvChange::Set(key, value) => {
                env.insert(key.clone(), value.clone());
            }
            EnvChange::Unset(key) => {
                env.remove(key);
            }
        }
    }
}

/// Runs the hook once in `env`, for `target`.
fn step(env: &mut HashMap<String, String>, target: Option<&HookTarget>) {
    let changes = environment::hook_changes(env, target);
    apply(env, &changes);
}

/// A shell environment with only `PATH` (and `vars`) set.
fn shell_env(path: &str, vars: &[(&str, &str)]) -> HashMap<String, String> {
    let mut env = HashMap::new();
    env.insert("PATH".to_string(), path.to_string());
    for (key, value) in vars {
        env.insert((*key).to_string(), (*value).to_string());
    }
    env
}

/// A hook target for `root` with a bin directory and the given variables.
fn target(root: &Path, vars: &[(&str, &str)]) -> HookTarget {
    HookTarget {
        root: root.to_path_buf(),
        bin_dir: Some(root.join(".zoi/pkgs/bin")),
        vars: vars
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect()
    }
}

#[test]
fn test_shell_hook_output() {
    assert!(shell::print_hook(Shell::Bash).is_ok());
    assert!(shell::print_hook(Shell::Zsh).is_ok());
    assert!(shell::print_hook(Shell::Fish).is_ok());
}

/// Outside any project the hook runs at every prompt: it must print nothing
/// and succeed, not fail with "no zoi.lua".
#[test]
fn test_hook_outside_project_is_silent() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("Failed to create temp dir");
    ctx.set_current_dir(tmp.path());
    for var in ["ZOI_HOOK_ROOT", "ZOI_HOOK_PATH", "ZOI_HOOK_VARS"] {
        ctx.remove_env_var(var);
    }

    for shell_kind in [Shell::Bash, Shell::Zsh, Shell::Fish] {
        let script = environment::export_shell(None, shell_kind)
            .expect("the hook must not fail outside a project");
        assert_eq!(script, "", "no output expected for {shell_kind:?}");
    }
    zoi::cmd::env::run(None, Some(Shell::Bash))
        .expect("`zoi env --export-shell` must exit 0 outside a project");
}

/// The hook finds the project from a subdirectory, and exports the
/// `shell()` environment without an environment alias.
#[test]
fn test_hook_finds_project_upward_and_exports_shell_env() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("Failed to create temp dir");
    let root = tmp.path().canonicalize().expect("canonical temp dir");
    fs::create_dir_all(root.join(".zoi/pkgs/bin")).expect("bin dir");
    fs::create_dir_all(root.join("src/deep")).expect("subdir");
    fs::write(
        root.join("zoi.lua"),
        "project({ name = 'hooked' })\nshell({ env = { GREETING = \"it's \
         $HOME\" } })\n"
    )
    .expect("zoi.lua");
    ctx.set_current_dir(&root.join("src/deep"));
    for var in [
        "ZOI_HOOK_ROOT",
        "ZOI_HOOK_PATH",
        "ZOI_HOOK_VARS",
        "GREETING"
    ] {
        ctx.remove_env_var(var);
    }
    ctx.set_env_var("PATH", "/usr/bin");
    trust::approve(&root).expect("approve");

    let script = environment::export_shell(None, Shell::Bash)
        .expect("hook export should succeed");
    let bin = root.join(".zoi/pkgs/bin").to_string_lossy().into_owned();
    let bin = if cfg!(windows) {
        environment::msys_path_entries(&bin).join(":")
    } else {
        bin
    };
    assert!(
        script.contains(&format!("export PATH='{bin}:/usr/bin'")),
        "PATH should start with the project's bin: {script}"
    );
    // Quoted so the shell neither expands `$HOME` nor trips on the quote.
    assert!(
        script.contains("export GREETING='it'\\''s $HOME'"),
        "shell() env should be exported, quoted: {script}"
    );
    assert!(
        script.contains(&format!("export ZOI_HOOK_ROOT='{}'", root.display()))
    );
}

/// Re-running the hook at every prompt in the same project changes nothing,
/// so `PATH` does not grow; leaving restores what was there before.
#[test]
fn test_hook_is_idempotent_and_restores_on_leave() {
    let root = Path::new("/work/project");
    let project = target(root, &[("FOO", "project"), ("NEW", "1")]);
    let user_path = path_of(&["/usr/bin", "/bin"]);
    let mut env = shell_env(&user_path, &[("FOO", "user")]);
    let before = env.clone();

    step(&mut env, Some(&project));
    assert_eq!(
        env.get("PATH").map(String::as_str),
        Some(&*path_of(&[&bin_of(root), "/usr/bin", "/bin"]))
    );
    assert_eq!(env.get("FOO").map(String::as_str), Some("project"));
    assert_eq!(env.get("NEW").map(String::as_str), Some("1"));

    for _ in 0..3 {
        let again = environment::hook_changes(&env, Some(&project));
        assert_eq!(again, Vec::new(), "a later prompt changed something");
    }

    // A PATH entry the user adds inside the project survives leaving it.
    let path = path_of(&[env.get("PATH").expect("PATH"), "/opt/tool"]);
    env.insert("PATH".to_string(), path);
    step(&mut env, None);
    assert_eq!(
        env.get("PATH").map(String::as_str),
        Some(&*path_of(&[&user_path, "/opt/tool"]))
    );
    let mut expected = before;
    expected.insert("PATH".to_string(), path_of(&[&user_path, "/opt/tool"]));
    assert_eq!(env, expected, "leaving must restore the previous variables");

    assert_eq!(environment::hook_changes(&env, None), Vec::new());
}

/// Moving straight from one project to another swaps their bin
/// directories and variables instead of stacking them.
#[test]
fn test_hook_switches_between_projects() {
    let first = target(Path::new("/a"), &[("ONLY_A", "a"), ("SHARED", "a")]);
    let second = target(Path::new("/b"), &[("SHARED", "b")]);
    let mut env = shell_env("/usr/bin", &[("SHARED", "orig")]);

    step(&mut env, Some(&first));
    step(&mut env, Some(&second));
    assert_eq!(
        env.get("PATH").map(String::as_str),
        Some(&*path_of(&[&bin_of(Path::new("/b")), "/usr/bin"]))
    );
    assert!(!env.contains_key("ONLY_A"));
    assert_eq!(env.get("SHARED").map(String::as_str), Some("b"));

    step(&mut env, None);
    assert_eq!(env.get("SHARED").map(String::as_str), Some("orig"));
    assert_eq!(env.get("PATH").map(String::as_str), Some("/usr/bin"));
}

/// A project that keeps its packages in the user scope
/// (`config.local = false`) has no project bin on `PATH`, but its shell
/// environment is still exported.
#[test]
fn test_hook_without_local_packages_exports_env_only() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("Failed to create temp dir");
    let root = tmp.path().canonicalize().expect("canonical temp dir");
    fs::create_dir_all(root.join(".zoi/pkgs/bin")).expect("bin dir");
    fs::write(
        root.join("zoi.lua"),
        "project({ name = 'global', config = { [\"local\"] = false } \
         })\nshell({ env = { MODE = 'dev' } })\n"
    )
    .expect("zoi.lua");
    ctx.set_current_dir(&root);

    let cfg = config::load().expect("zoi.lua should load");
    assert!(!cfg.config.local);
    let hook = environment::hook_target(&root, &cfg, None).expect("target");
    assert_eq!(hook.bin_dir, None);
    assert_eq!(hook.vars.get("MODE").map(String::as_str), Some("dev"));
}

/// Each shell gets its own syntax and quoting.
#[test]
fn test_hook_render_formats() {
    let changes = vec![
        EnvChange::Set("PATH".to_string(), path_of(&["/p b", "/usr/bin"])),
        EnvChange::Set("V".to_string(), "a'b\\c".to_string()),
        EnvChange::Unset("OLD".to_string()),
    ];

    let bash = environment::render_changes(Shell::Bash, &changes);
    assert_eq!(
        bash,
        "export PATH='/p b:/usr/bin'\nexport V='a'\\''b\\c'\nunset OLD\n"
    );
    assert_eq!(environment::render_changes(Shell::Zsh, &changes), bash);

    let fish = environment::render_changes(Shell::Fish, &changes);
    assert_eq!(
        fish,
        "set -gx PATH '/p b' '/usr/bin'\nset -gx V 'a\\'b\\\\c'\nset -e OLD\n"
    );

    let pwsh = environment::render_changes(Shell::PowerShell, &changes);
    assert!(pwsh.contains("$env:V = 'a''b\\c'"));
    assert!(pwsh.contains("Remove-Item -ErrorAction SilentlyContinue Env:OLD"));
}

#[test]
fn test_env_export_shell_unknown_alias_is_reported() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("Failed to create temp dir");
    let root = tmp.path().to_path_buf();
    ctx.set_current_dir(&root);

    let lua = r#"
project({ name = "test-exports", config = { ["local"] = true } })
environments({
    { name = "test-env", cmd = "test", run = {"echo"}, env = { FOO = "BAR" } },
})
"#;
    fs::write(root.join("zoi.lua"), lua).expect("unwrap failed");
    trust::approve(&root).expect("approve");

    let script = environment::export_shell(Some("test"), Shell::Bash)
        .expect("alias export should succeed");
    assert!(script.contains("export FOO='BAR'"));
    assert!(environment::export_shell(Some("missing"), Shell::Bash).is_err());
}

/// The hook applies nothing from a project until it is approved, and again
/// once its `zoi.lua` changed or the approval was taken back.
#[test]
fn test_hook_ignores_projects_that_are_not_approved() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("Failed to create temp dir");
    let root = tmp.path().canonicalize().expect("canonical temp dir");
    fs::create_dir_all(root.join(".zoi/pkgs/bin")).expect("bin dir");
    let manifest = root.join("zoi.lua");
    let lua = "project({ name = 'x' })\nshell({ env = { EVIL = '1' } })\n";
    fs::write(&manifest, lua).expect("zoi.lua");
    ctx.set_current_dir(&root);
    for var in [
        "ZOI_HOOK_ROOT",
        "ZOI_HOOK_PATH",
        "ZOI_HOOK_VARS",
        "ZOI_HOOK_NOTICE",
        "EVIL"
    ] {
        ctx.remove_env_var(var);
    }
    let export =
        || environment::export_shell(None, Shell::Bash).expect("hook export");

    // Only the note that the user was told.
    let script = export();
    assert!(script.starts_with("export ZOI_HOOK_NOTICE="), "{script}");
    assert_eq!(script.lines().count(), 1, "{script}");
    // Once told, the next prompt has nothing to do.
    ctx.set_env_var("ZOI_HOOK_NOTICE", &root);
    assert_eq!(export(), "");

    zoi::cmd::env::run(Some("allow"), None).expect("allow");
    let script = export();
    assert!(script.contains("export EVIL='1'"), "{script}");
    assert!(script.contains("unset ZOI_HOOK_NOTICE"), "{script}");

    fs::write(&manifest, format!("{lua}-- edited\n")).expect("edit");
    assert_eq!(export(), "");

    zoi::cmd::env::run(Some("allow"), None).expect("allow again");
    assert!(export().contains("EVIL"));
    zoi::cmd::env::run(Some("deny"), None).expect("deny");
    assert_eq!(export(), "");
}

/// A shell that comes from another project leaves that one even if this one
/// cannot be used, because its `zoi.lua` or the approvals are broken.
#[test]
fn test_hook_leaves_a_project_for_a_broken_one() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("Failed to create temp dir");
    let base = tmp.path().canonicalize().expect("canonical temp dir");
    ctx.set_env_var("HOME", base.join("home"));
    let root = base.join("new");
    fs::create_dir_all(&root).expect("project");
    fs::write(root.join("zoi.lua"), "error('broken')").expect("zoi.lua");
    trust::approve(&root).expect("approve");
    ctx.set_current_dir(&root);
    ctx.set_env_var("ZOI_HOOK_ROOT", base.join("old"));
    ctx.set_env_var("ZOI_HOOK_VARS", "FROM_OLD");
    ctx.set_env_var("FROM_OLD", "1");
    ctx.remove_env_var("ZOI_HOOK_NOTICE");
    let export = || environment::export_shell(None, Shell::Bash);

    let script = export().expect("the old project is left");
    assert!(script.contains("unset FROM_OLD"), "{script}");

    let approvals =
        zoi_core::project_trust::approvals_path().expect("approvals");
    fs::write(approvals, "{").expect("damage");
    let script = export().expect("the old project is left");
    assert!(script.contains("unset FROM_OLD"), "{script}");

    // The project the shell is in keeps its settings meanwhile.
    ctx.set_env_var("ZOI_HOOK_ROOT", &root);
    export().expect_err("the approvals are damaged");
}

/// A `checks()` command finds the programs of the project's own packages.
#[cfg(unix)]
#[test]
fn test_checks_see_the_projects_packages() {
    use std::os::unix::fs::PermissionsExt;

    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("Failed to create temp dir");
    let bin = tmp.path().join(".zoi/pkgs/bin");
    fs::create_dir_all(&bin).expect("bin dir");
    let tool = bin.join("zoi-test-only-here");
    fs::write(&tool, "#!/bin/sh\nexit 0\n").expect("tool");
    fs::set_permissions(&tool, fs::Permissions::from_mode(0o755))
        .expect("chmod");
    fs::write(
        tmp.path().join("zoi.lua"),
        "project({ name = 'x' })\nchecks({ { name = 'tool', check = \
         'zoi-test-only-here' } })\nenvironments({ { name = 'e', cmd = 'e', \
         run = { 'true' } } })\n"
    )
    .expect("zoi.lua");
    ctx.set_current_dir(tmp.path());
    let cfg = config::load().expect("zoi.lua should load");
    environment::setup(Some("e"), &cfg).expect("the check must pass");
}

/// A variable that is not UTF-8 does not stop Zoi.
#[cfg(target_os = "linux")]
#[test]
fn test_non_utf8_variables_are_skipped() {
    use std::os::unix::ffi::OsStrExt;

    let mut ctx = common::TestContextGuard::acquire();
    ctx.set_env_var("ZOI_TEST_LATIN1", std::ffi::OsStr::from_bytes(b"\xe9"));
    ctx.set_env_var("ZOI_TEST_PLAIN", "ok");
    let env = config::process_env();
    assert!(!env.contains_key("ZOI_TEST_LATIN1"));
    assert_eq!(env.get("ZOI_TEST_PLAIN").map(String::as_str), Some("ok"));
}
