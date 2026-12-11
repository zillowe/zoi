//! Locks (`zoi pin`) as solver constraints, and the fixes a failed
//! resolution suggests. Every test resolves recipes of a throwaway
//! registry.

use std::fs;
use std::path::PathBuf;

use tempfile::{TempDir, tempdir};
use zoi::pkg::install::pubgrub::{SolverOptions, set_solver_options};
use zoi::pkg::install::resolver::{DependencyGraph, resolve_dependency_graph};
use zoi::pkg::pin::{self, LockKind, PinnedPackage};
use zoi::pkg::{config, types};

mod common;

/// A throwaway registry `testreg` with the repository `core`.
struct Registry {
    /// Keeps the directory alive.
    _tmp: TempDir,
    /// Where the registry's recipes go.
    core: PathBuf
}

/// Creates the registry and makes it the default one.
fn registry(ctx: &mut common::TestContextGuard) -> Registry {
    let tmp = tempdir().expect("tempdir");
    let root = tmp.path().to_path_buf();
    let home = root.join("home");
    let db_dir = root.join("db");
    fs::create_dir_all(&home).expect("home");
    ctx.set_env_var("HOME", &home);
    ctx.set_env_var("ZOI_DB_DIR", &db_dir);
    common::TestContextGuard::set_sysroot(root.clone());
    let cfg = types::Config {
        default_registry: Some(types::Registry {
            handle: "testreg".to_string(),
            url: "https://example.invalid/testreg.git".to_string(),
            name: None,
            description: None,
            advisory_prefix: None,
            authorities: None,
            signing_keys: None
        }),
        repos: vec!["core".to_string()],
        ..Default::default()
    };
    config::write_user_config(&cfg).expect("config");
    let reg_root = db_dir.join("testreg");
    fs::create_dir_all(&reg_root).expect("registry dir");
    fs::write(
        reg_root.join("repo.yaml"),
        "name: testreg\nhandle: testreg\n"
    )
    .expect("repo.yaml");
    Registry {
        _tmp: tmp,
        core: reg_root.join("core")
    }
}

impl Registry {
    /// Adds the recipe `name`: `version` is a `metadata` field
    /// (`version = "1.0.0"` or a `versions` table), `deps` the body of its
    /// `dependencies({...})` call (none when empty).
    fn add(&self, name: &str, version: &str, deps: &str) {
        let dir = self.core.join(name);
        fs::create_dir_all(&dir).expect("package dir");
        let mut lua = format!(
            r#"metadata({{
  name = "{name}",
  repo = "core",
  {version},
  description = "{name}",
  maintainer = {{ name = "t", email = "t@example.com" }},
  types = {{ "source" }},
}})
"#
        );
        if !deps.is_empty() {
            lua.push_str("dependencies({ ");
            lua.push_str(deps);
            lua.push_str(" })\n");
        }
        fs::write(dir.join(format!("{name}.pkg.lua")), lua).expect("recipe");
    }
}

/// Resolves `sources` into the user scope.
fn resolve(sources: &[&str]) -> anyhow::Result<DependencyGraph> {
    let sources: Vec<String> =
        sources.iter().map(ToString::to_string).collect();
    resolve_dependency_graph(
        &sources,
        Some(types::Scope::User),
        false,
        true,
        false,
        None,
        true,
        None
    )
    .map(|(graph, _)| graph)
}

/// The resolved packages, as sorted `name@version`.
fn solved(graph: &DependencyGraph) -> Vec<String> {
    let mut out: Vec<String> = graph
        .nodes
        .values()
        .map(|n| format!("{}@{}", n.pkg.name, n.version))
        .collect();
    out.sort();
    out
}

/// Locks `name`.
fn lock(name: &str, kind: LockKind, version: &str) {
    let mut locks = pin::get_pinned_packages().expect("locks");
    locks.push(PinnedPackage {
        source: name.to_string(),
        version: version.to_string(),
        kind
    });
    pin::write_pinned_packages(&locks).expect("write locks");
}

/// Two versions of `b`, and `a` that needs `b` 2 or newer.
fn two_versions(reg: &Registry) {
    reg.add("b", r#"versions = { stable = "2.0.0", old = "1.0.0" }"#, "");
    reg.add(
        "a",
        r#"version = "1.0.0""#,
        r#"runtime = { "zoi:@core/b@>=2" }"#
    );
}

#[test]
fn without_locks_the_newest_version_is_picked() {
    let mut ctx = common::TestContextGuard::acquire();
    let reg = registry(&mut ctx);
    reg.add("b", r#"versions = { stable = "2.0.0", old = "1.0.0" }"#, "");
    reg.add(
        "a",
        r#"version = "1.0.0""#,
        r#"runtime = { "zoi:@core/b" }"#
    );

    let graph = resolve(&["a"]).expect("resolves");
    assert_eq!(solved(&graph), ["a@1.0.0", "b@2.0.0"]);
}

#[test]
fn keep_lock_holds_a_dependency_at_its_version() {
    let mut ctx = common::TestContextGuard::acquire();
    let reg = registry(&mut ctx);
    reg.add("b", r#"versions = { stable = "2.0.0", old = "1.0.0" }"#, "");
    reg.add(
        "a",
        r#"version = "1.0.0""#,
        r#"runtime = { "zoi:@core/b" }"#
    );
    lock("b", LockKind::Keep, "1.0.0");

    let graph = resolve(&["a"]).expect("resolves");
    assert_eq!(solved(&graph), ["a@1.0.0", "b@1.0.0"]);
}

#[test]
fn range_lock_failure_names_the_lock_and_suggests_unpinning() {
    let mut ctx = common::TestContextGuard::acquire();
    let reg = registry(&mut ctx);
    two_versions(&reg);
    lock("b", LockKind::Range, "<2");

    let err = format!("{:#}", resolve(&["a"]).expect_err("conflicts"));
    assert!(err.contains("b is held to <2 by `zoi pin`"), "{err}");
    assert!(err.contains("Possible solutions:"), "{err}");
    assert!(err.contains("remove the lock on b (held to <2)"), "{err}");
    assert!(err.contains("zoi unpin b && zoi install a"), "{err}");
}

#[test]
fn range_lock_that_allows_the_version_changes_nothing() {
    let mut ctx = common::TestContextGuard::acquire();
    let reg = registry(&mut ctx);
    two_versions(&reg);
    lock("b", LockKind::Range, "<3");

    let graph = resolve(&["a"]).expect("resolves");
    assert_eq!(solved(&graph), ["a@1.0.0", "b@2.0.0"]);
}

#[test]
fn forbidden_package_cannot_be_installed_or_depended_on() {
    let mut ctx = common::TestContextGuard::acquire();
    let reg = registry(&mut ctx);
    two_versions(&reg);
    lock("b", LockKind::Forbid, "");

    let err = format!("{:#}", resolve(&["a"]).expect_err("forbidden"));
    assert!(err.contains("b is forbidden by `zoi pin`"), "{err}");
    let err = format!("{:#}", resolve(&["b"]).expect_err("forbidden"));
    assert!(err.contains("b is forbidden"), "{err}");
}

#[test]
fn requested_version_conflict_suggests_another_version() {
    let mut ctx = common::TestContextGuard::acquire();
    let reg = registry(&mut ctx);
    two_versions(&reg);
    lock("b", LockKind::Range, "<2");

    let err = format!("{:#}", resolve(&["b@2.0.0"]).expect_err("conflicts"));
    assert!(err.contains("install another version of b"), "{err}");
    assert!(err.contains("zoi install b@1.0.0"), "{err}");
}

#[test]
fn unsatisfiable_request_suggests_skipping_it() {
    let mut ctx = common::TestContextGuard::acquire();
    let reg = registry(&mut ctx);
    reg.add("c", r#"version = "1.0.0""#, "");
    reg.add("ok", r#"version = "1.0.0""#, "");
    reg.add(
        "bad",
        r#"version = "1.0.0""#,
        r#"runtime = { "zoi:@core/c@>=5" }"#
    );

    let err = format!("{:#}", resolve(&["ok", "bad"]).expect_err("conflicts"));
    assert!(err.contains("skip bad"), "{err}");
    assert!(err.contains("zoi install ok"), "{err}");
}

/// Restores the solver options when dropped.
struct OptionsGuard;

impl Drop for OptionsGuard {
    fn drop(&mut self) {
        set_solver_options(SolverOptions::default());
    }
}

#[test]
fn choose_picks_an_options_entry_and_failures_suggest_the_other() {
    let mut ctx = common::TestContextGuard::acquire();
    let _options = OptionsGuard;
    let reg = registry(&mut ctx);
    reg.add("c", r#"version = "1.0.0""#, "");
    reg.add(
        "openssl",
        r#"version = "1.0.0""#,
        r#"runtime = { "zoi:@core/c@>=5" }"#
    );
    reg.add("libressl", r#"version = "1.0.0""#, "");
    reg.add(
        "a",
        r#"version = "1.0.0""#,
        r#"runtime = { options = { { name = "tls", desc = "TLS library", depends = { "zoi:@core/openssl", "zoi:@core/libressl" } } } }"#
    );

    set_solver_options(SolverOptions {
        choose: vec!["libressl".to_string()],
        ..SolverOptions::default()
    });
    let graph = resolve(&["a"]).expect("resolves");
    assert_eq!(solved(&graph), ["a@1.0.0", "libressl@1.0.0"]);

    set_solver_options(SolverOptions {
        choose: vec!["@core/openssl".to_string()],
        ..SolverOptions::default()
    });
    let err = format!("{:#}", resolve(&["a"]).expect_err("conflicts"));
    assert!(
        err.contains("choose @core/libressl for a's 'tls' option"),
        "{err}"
    );
    assert!(err.contains("--choose @core/libressl"), "{err}");
}

#[test]
fn old_pin_entries_read_as_keep_locks() {
    let mut ctx = common::TestContextGuard::acquire();
    let _reg = registry(&mut ctx);
    let state = zoi::pkg::utils::get_user_state_dir().expect("state dir");
    fs::create_dir_all(&state).expect("state dir");
    fs::write(
        state.join("pinned.json"),
        r#"[{ "source": "tool", "version": "1.0.0" }]"#
    )
    .expect("write");

    let lock = pin::lock_for("TOOL").expect("read").expect("locked");
    assert_eq!(lock.kind, LockKind::Keep);
    assert_eq!(lock.version, "1.0.0");
    assert_eq!(
        pin::get_pinned_version("tool").expect("read").as_deref(),
        Some("1.0.0")
    );
    assert!(lock.allows("1.0.0-3", |_, _| false));
    assert!(!lock.allows("1.0.1", |_, _| true));
}

#[test]
fn pin_command_writes_each_lock_kind() {
    let mut ctx = common::TestContextGuard::acquire();
    let reg = registry(&mut ctx);
    reg.add("b", r#"versions = { stable = "2.0.0", old = "1.0.0" }"#, "");

    zoi::cmd::pin::run_lock(
        "b@<2",
        &zoi::cmd::pin::LockRequest::default(),
        true
    )
    .expect("range lock");
    let lock = pin::lock_for("b").expect("read").expect("locked");
    assert_eq!((lock.kind, lock.version.as_str()), (LockKind::Range, "<2"));

    zoi::cmd::pin::run_lock(
        "b",
        &zoi::cmd::pin::LockRequest {
            max: Some("1.5"),
            ..Default::default()
        },
        true
    )
    .expect("max lock");
    let lock = pin::lock_for("b").expect("read").expect("locked");
    assert_eq!(
        (lock.kind, lock.version.as_str()),
        (LockKind::Range, "<=1.5")
    );

    zoi::cmd::pin::run_lock(
        "b",
        &zoi::cmd::pin::LockRequest {
            forbid: true,
            ..Default::default()
        },
        true
    )
    .expect("forbid");
    let locks = pin::get_pinned_packages().expect("read");
    assert_eq!(locks.len(), 1, "a new lock replaces the old one");
    assert_eq!(locks.first().map(|l| l.kind), Some(LockKind::Forbid));

    zoi::cmd::pin::run_lock(
        "b@1.0.0",
        &zoi::cmd::pin::LockRequest::default(),
        true
    )
    .expect("keep");
    let lock = pin::lock_for("b").expect("read").expect("locked");
    assert_eq!(
        (lock.kind, lock.version.as_str()),
        (LockKind::Keep, "1.0.0")
    );

    assert!(
        zoi::cmd::pin::run_lock(
            "b@>=",
            &zoi::cmd::pin::LockRequest::default(),
            true
        )
        .is_err(),
        "an unreadable range is refused"
    );

    zoi::cmd::unpin::run("b", true).expect("unpin");
    assert!(pin::lock_for("b").expect("read").is_none());
}
