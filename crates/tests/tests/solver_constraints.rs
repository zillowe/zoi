//! Locks (`zoi pin`) as solver constraints, and the fixes a failed
//! resolution suggests. Every test resolves recipes of a throwaway
//! registry.

use std::fs;
use std::path::PathBuf;

use tempfile::{TempDir, tempdir};
use zoi::pkg::install::pubgrub::{SolverOptions, offers, set_solver_options};
use zoi::pkg::install::resolver::{
    DependencyGraph, outdated_dependencies, resolve_dependency_graph
};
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
        repos: vec!["core".to_string(), "extra".to_string()],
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
        self.add_in("core", name, version, deps);
    }

    /// [`Self::add`] in the repository `repo`.
    fn add_in(&self, repo: &str, name: &str, version: &str, deps: &str) {
        let dir = self.core.with_file_name(repo).join(name);
        fs::create_dir_all(&dir).expect("package dir");
        let mut lua = format!(
            r#"metadata({{
  name = "{name}",
  repo = "{repo}",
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

/// A conflict names who needs what, once each, and not how it was found.
#[test]
fn a_conflict_lists_what_each_package_needs() {
    let mut ctx = common::TestContextGuard::acquire();
    let reg = registry(&mut ctx);
    two_versions(&reg);
    for (name, needs) in [("old", "<2"), ("new", ">=2")] {
        let deps = format!(r#"runtime = {{ "zoi:@core/b@{needs}" }}"#);
        reg.add(name, r#"version = "1.0.0""#, &deps);
    }
    let conflict = || {
        let err = resolve(&["old", "new"]).expect_err("conflicts");
        format!("{err:#}")
    };
    let err = conflict();
    for line in [
        "\n  - you asked for @core/new",
        "\n  - you asked for @core/old",
        "\n  - @core/new 1.0.0 needs @core/b >=2\n",
        "\n  - @core/old 1.0.0 needs @core/b <2\n"
    ] {
        assert_eq!(err.matches(line).count(), 1, "{line}: {err}");
    }
    assert!(!err.contains("Because"), "{err}");
    // The same words every time.
    assert_eq!(conflict(), err);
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
    assert!(
        err.contains(
            "failed: these do not go together:\n  - you asked for @core/bad\n  \
             - @core/bad 1.0.0 needs @core/c >=5\n  - there is no @core/c >=5\n"
        ),
        "{err}"
    );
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
fn a_plan_presumes_a_choice_and_with_adds_an_optional_package() {
    let mut ctx = common::TestContextGuard::acquire();
    let _options = OptionsGuard;
    let reg = registry(&mut ctx);
    for name in ["pipewire", "pulse", "gmic"] {
        reg.add(name, r#"version = "1.0.0""#, "");
    }
    reg.add(
        "gimp",
        r#"version = "1.0.0""#,
        r#"runtime = { options = { { name = "sound", desc = "Which sound server?", depends = { "zoi:@core/pipewire: the usual one", "zoi:@core/pulse" } } }, optional = { "zoi:@core/gmic: more filters" } }"#
    );
    let error = format!("{:#}", resolve(&["gimp"]).expect_err("a choice"));
    assert!(error.contains("Which sound server?"), "{error}");
    assert!(error.contains("--choose"), "{error}");

    set_solver_options(SolverOptions {
        presume: true,
        ..SolverOptions::default()
    });
    let graph = resolve(&["gimp"]).expect("resolves");
    assert_eq!(solved(&graph), ["gimp@1.0.0", "pipewire@1.0.0"]);
    let gimp = graph
        .nodes
        .values()
        .find(|node| node.pkg.name == "gimp")
        .expect("gimp");
    let deps = gimp.pkg.dependencies.as_ref().expect("dependencies");
    let (choices, extras) =
        offers(deps, &[], &gimp.chosen_options, &gimp.chosen_optionals);
    let [choice] = choices.as_slice() else {
        panic!("one choice: {choices:?}");
    };
    assert_eq!(choice.question, "Which sound server?");
    assert!(!choice.many);
    let shown: Vec<_> = choice
        .options
        .iter()
        .map(|o| (o.package.as_str(), o.about.as_deref(), o.picked))
        .collect();
    assert_eq!(
        shown,
        [
            ("@core/pipewire", Some("the usual one"), true),
            ("@core/pulse", None, false)
        ]
    );
    let [extra] = extras.as_slice() else {
        panic!("one extra: {extras:?}");
    };
    assert_eq!(extra.about.as_deref(), Some("more filters"));
    assert!(!extra.picked);

    // Both are answered with the entries as they are written.
    set_solver_options(SolverOptions {
        choose: vec!["zoi:@core/pulse".to_string()],
        with: vec![extra.entry.clone()],
        ..SolverOptions::default()
    });
    let graph = resolve(&["gimp"]).expect("resolves");
    assert_eq!(solved(&graph), ["gimp@1.0.0", "gmic@1.0.0", "pulse@1.0.0"]);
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

#[test]
fn a_dependency_listed_twice_has_to_meet_both_entries() {
    let mut ctx = common::TestContextGuard::acquire();
    let reg = registry(&mut ctx);
    reg.add("b", r#"versions = { stable = "2.0.0", old = "1.0.0" }"#, "");
    reg.add(
        "a",
        r#"version = "1.0.0""#,
        r#"runtime = { "zoi:@core/b@<2", "zoi:@core/b@>=1" }"#
    );
    reg.add(
        "c",
        r#"version = "1.0.0""#,
        r#"runtime = { "zoi:@core/b@>=1", "zoi:@core/b@<2" }"#
    );

    let graph = resolve(&["a"]).expect("resolves");
    assert_eq!(solved(&graph), ["a@1.0.0", "b@1.0.0"]);
    let graph = resolve(&["c"]).expect("resolves");
    assert_eq!(solved(&graph), ["b@1.0.0", "c@1.0.0"]);
}

#[test]
fn an_alternative_with_a_missing_dependency_is_passed_over() {
    let mut ctx = common::TestContextGuard::acquire();
    let reg = registry(&mut ctx);
    reg.add(
        "broken",
        r#"version = "1.0.0""#,
        r#"runtime = { "zoi:@core/nowhere" }"#
    );
    reg.add("good", r#"version = "1.0.0""#, "");
    reg.add(
        "a",
        r#"version = "1.0.0""#,
        r#"runtime = { "(zoi:@core/broken or zoi:@core/good)" }"#
    );
    reg.add(
        "strict",
        r#"version = "1.0.0""#,
        r#"runtime = { "zoi:@core/broken" }"#
    );

    let graph = resolve(&["a"]).expect("resolves");
    assert_eq!(solved(&graph), ["a@1.0.0", "good@1.0.0"]);
    // Without another choice, the error names what is missing.
    let err = format!("{:#}", resolve(&["strict"]).expect_err("missing"));
    assert!(err.contains("nowhere"), "{err}");
}

#[test]
fn a_recommendation_with_a_missing_dependency_is_left_out() {
    let mut ctx = common::TestContextGuard::acquire();
    let reg = registry(&mut ctx);
    reg.add(
        "broken",
        r#"version = "1.0.0""#,
        r#"runtime = { "zoi:@core/nowhere" }"#
    );
    reg.add(
        "a",
        r#"version = "1.0.0""#,
        r#"runtime = { recommends = { "zoi:@core/broken" } }"#
    );

    let graph = resolve(&["a"]).expect("resolves");
    assert_eq!(solved(&graph), ["a@1.0.0"]);
}

#[test]
fn packages_of_the_same_name_in_two_repositories_are_both_kept() {
    let mut ctx = common::TestContextGuard::acquire();
    let reg = registry(&mut ctx);
    reg.add("tool", r#"version = "1.0.0""#, "");
    reg.add_in("extra", "tool", r#"version = "1.0.0""#, "");

    let graph = resolve(&["@core/tool", "@extra/tool"]).expect("resolves");
    let mut repos: Vec<&str> =
        graph.nodes.values().map(|n| n.pkg.repo.as_str()).collect();
    repos.sort_unstable();
    assert_eq!(repos, ["core", "extra"]);
}

/// The installed package `name` at `version`.
fn installed(name: &str, version: &str) -> types::InstallManifest {
    types::InstallManifest {
        name: name.to_string(),
        version: version.to_string(),
        epoch: 0,
        revision: "1".to_string(),
        sub_package: None,
        repo: "core".to_string(),
        repo_type: "official".to_string(),
        registry_handle: "testreg".to_string(),
        package_type: types::PackageType::Package,
        description: String::new(),
        reason: types::InstallReason::Direct,
        scope: types::Scope::User,
        bins: None,
        alternatives: None,
        conflicts: None,
        replaces: None,
        provides: None,
        detected_deps: None,
        backup: None,
        recommended: Vec::new(),
        protected: false,
        installed_dependencies: vec![],
        dependencies_v2: None,
        chosen_options: vec![],
        chosen_optionals: vec![],
        install_method: Some("test".to_string()),
        platform: String::new(),
        service: None,
        installed_files: vec![].into(),
        file_digests: None,
        signature_verified: false,
        archive: None,
        attributes: None,
        installed_size: None,
        sandbox: None,
        completions: None
    }
}

#[test]
fn an_installed_dependency_that_is_too_old_is_noticed() {
    let mut ctx = common::TestContextGuard::acquire();
    let reg = registry(&mut ctx);
    two_versions(&reg);
    let graph = resolve(&["a"]).expect("resolves");
    let b = graph
        .nodes
        .iter()
        .find(|(_, node)| node.pkg.name == "b")
        .map(|(id, _)| id.clone())
        .expect("b is in the graph");

    let kept = [(b.clone(), installed("b", "1.0.0"))];
    let outdated = outdated_dependencies(&graph, &kept);
    assert_eq!(outdated.len(), 1);
    let message = outdated.first().expect("one").to_string();
    assert!(message.contains("@core/a needs @core/b"), "{message}");
    assert!(message.contains("1.0.0 is installed"), "{message}");

    // Another version that fits is left alone.
    let kept = [(b, installed("b", "2.5.0"))];
    assert!(outdated_dependencies(&graph, &kept).is_empty());
}

#[test]
fn a_dependency_may_name_an_epoch() {
    let mut ctx = common::TestContextGuard::acquire();
    let reg = registry(&mut ctx);
    reg.add("lib", r#"version = "2.0.0", epoch = 1"#, "");
    let needs = |name: &str, req: &str| {
        reg.add(
            name,
            r#"version = "1.0.0""#,
            &format!(r#"runtime = {{ "zoi:@core/lib@{req}" }}"#)
        );
    };
    needs("epoch", ">=1_2.0");
    needs("plain", "<3");
    needs("later", ">=1_2.1");

    for name in ["epoch", "plain"] {
        let graph = resolve(&[name]).expect("resolves");
        assert!(solved(&graph).contains(&"lib@2.0.0".to_string()), "{name}");
        // A build from before the epoch is older, whatever its version.
        let id = graph
            .nodes
            .iter()
            .find(|(_, node)| node.pkg.name == "lib")
            .map(|(id, _)| id.clone())
            .expect("lib is in the graph");
        let kept = [(id, installed("lib", "9.0.0"))];
        assert_eq!(outdated_dependencies(&graph, &kept).len(), 1, "{name}");
    }
    resolve(&["later"]).expect_err("there is no such version");
    resolve(&["@core/lib@>=1_1.0"]).expect("the request may name it too");
}

/// Packages that need each other are all installed, after what they need
/// outside the circle; a recommendation is the first to give way.
#[test]
fn packages_that_need_each_other_have_an_order() {
    let mut ctx = common::TestContextGuard::acquire();
    let reg = registry(&mut ctx);
    let version = r#"version = "1.0.0""#;
    reg.add(
        "a",
        version,
        r#"runtime = { "zoi:@core/b", "zoi:@core/base" }"#
    );
    reg.add("b", version, r#"runtime = { "zoi:@core/a" }"#);
    reg.add("base", version, "");
    let graph = resolve(&["a"]).expect("resolves");

    let stages = graph.toposort();
    let place = |name: &str| {
        stages
            .iter()
            .position(|stage| stage.iter().any(|id| id.starts_with(name)))
            .unwrap_or_else(|| panic!("{name} is installed: {stages:?}"))
    };
    assert_eq!(stages.iter().map(Vec::len).sum::<usize>(), 3);
    assert!(place("base@") < place("a@"), "{stages:?}");
    assert!(place("b@") < place("a@"), "{stages:?}");

    let mut graph = graph;
    let id = |name: &str| format!("{name}@1.0.0");
    graph.recommended.insert((id("a"), id("b")));
    let order = graph.install_order();
    let after = |name: &str| {
        order
            .get(&id(name))
            .map(|ids| ids.iter().cloned().collect::<Vec<_>>())
            .expect("in the order")
    };
    assert_eq!(after("a"), [id("base")]);
    assert_eq!(after("b"), [id("a")]);
}

/// The same packages come out whatever order they were asked for in, and
/// every time: neither the order of the request nor that of a hash map
/// decides.
#[test]
fn the_order_of_the_request_does_not_change_the_answer() {
    let mut ctx = common::TestContextGuard::acquire();
    let reg = registry(&mut ctx);
    for name in ["x", "y", "z"] {
        reg.add(
            name,
            r#"versions = { stable = "2.0.0", old = "1.0.0" }"#,
            ""
        );
    }
    let one = r#"version = "1.0.0""#;
    reg.add(
        "one",
        one,
        r#"runtime = { "(zoi:@core/x or zoi:@core/y)" }"#
    );
    reg.add(
        "two",
        one,
        r#"runtime = { "(zoi:@core/y or zoi:@core/z)" }"#
    );
    reg.add("three", one, r#"runtime = { "zoi:@core/z@<2" }"#);
    reg.add(
        "four",
        one,
        r#"runtime = { "(zoi:@core/x or zoi:@core/z)" }"#
    );

    let orders = [
        ["one", "two", "three", "four"],
        ["four", "three", "two", "one"],
        ["two", "four", "one", "three"],
        ["three", "one", "four", "two"]
    ];
    let expected = solved(&resolve(&orders[0]).expect("resolves"));
    for order in orders.iter().cycle().take(20) {
        let graph = resolve(order).expect("resolves");
        assert_eq!(solved(&graph), expected, "{order:?}");
    }
}
