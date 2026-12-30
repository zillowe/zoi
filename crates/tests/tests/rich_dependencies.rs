//! Boolean dependencies (`(a or b)`, `if`, `unless`, `with`) and weak ones
//! (`recommends`, `supplements`): parsing, validation and resolution
//! against a throwaway registry.

use std::fs;
use std::path::PathBuf;

use tempfile::{TempDir, tempdir};
use zoi::pkg::dependencies::{
    DepExpr, check_dependency, dependency_terms, parse_rich_dependency
};
use zoi::pkg::install::resolver::{DependencyGraph, resolve_dependency_graph};
use zoi::pkg::{config, db, local, types};

mod common;

/// A term of an expression.
fn term(s: &str) -> DepExpr {
    DepExpr::Term(s.to_string())
}

#[test]
fn parses_alternatives_conditions_and_descriptions() {
    let rich = parse_rich_dependency(
        "(zoi:@core/openssl or zoi:@core/libressl@>=3.0, <4):TLS backend"
    )
    .expect("parses");
    assert_eq!(
        rich.expr,
        DepExpr::Or(vec![
            term("zoi:@core/openssl"),
            term("zoi:@core/libressl@>=3.0, <4")
        ])
    );
    assert_eq!(rich.description.as_deref(), Some("TLS backend"));

    let rich = parse_rich_dependency(
        "(zoi:@core/gui if zoi:@core/gtk4 else (zoi:@core/tui and \
         native:ncurses))"
    )
    .expect("parses");
    assert_eq!(
        rich.expr,
        DepExpr::If {
            then: Box::new(term("zoi:@core/gui")),
            condition: Box::new(term("zoi:@core/gtk4")),
            otherwise: Some(Box::new(DepExpr::And(vec![
                term("zoi:@core/tui"),
                term("native:ncurses")
            ])))
        }
    );
    assert_eq!(
        dependency_terms(
            "(zoi:@core/gui if zoi:@core/gtk4 else zoi:@core/tui)"
        ),
        ["zoi:@core/gui", "zoi:@core/tui"],
        "conditions are not needed packages"
    );
    assert_eq!(dependency_terms("zoi:@core/plain"), ["zoi:@core/plain"]);
}

#[test]
fn rejects_malformed_expressions() {
    for bad in [
        "(zoi:@core/a or zoi:@core/b and zoi:@core/c)",
        "(zoi:@core/a or zoi:@core/b",
        "(zoi:@core/a or)",
        "(zoi:@core/a) trailing",
        "(zoi:@core/a else zoi:@core/b)",
        "(zoi:@core/a or bogus$(rm):x)"
    ] {
        assert!(parse_rich_dependency(bad).is_err(), "{bad} should fail");
    }
}

#[test]
fn check_warns_about_likely_mistakes() {
    let warnings =
        check_dependency("(zoi:@core/a with zoi:@core/b)").expect("parses");
    assert!(
        warnings.iter().any(|w| w.contains("'with'")),
        "{warnings:?}"
    );
    let warnings =
        check_dependency("(zoi:@core/a if native:gtk)").expect("parses");
    assert!(
        warnings.iter().any(|w| w.contains("not a Zoi package")),
        "{warnings:?}"
    );
    assert_eq!(
        check_dependency("(zoi:@core/a with zoi:@core/a@<2)").expect("parses"),
        Vec::<String>::new()
    );
}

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
    /// Adds the recipe `name` at `version`, with `deps` as the body of its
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

    /// Adds a plain package at 1.0.0 for each name.
    fn leaves(&self, names: &[&str]) {
        for name in names {
            self.add(name, r#"version = "1.0.0""#, "");
        }
    }
}

/// Resolves `sources` into the user scope.
fn resolve(sources: &[&str]) -> anyhow::Result<(DependencyGraph, Vec<String>)> {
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
}

/// The resolved packages' names, sorted.
fn names(graph: &DependencyGraph) -> Vec<String> {
    let mut out: Vec<String> =
        graph.nodes.values().map(|n| n.pkg.name.clone()).collect();
    out.sort();
    out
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

#[test]
fn or_takes_the_first_alternative_that_can_be_installed() {
    let mut ctx = common::TestContextGuard::acquire();
    let reg = registry(&mut ctx);
    reg.leaves(&["c", "d"]);
    reg.add(
        "a",
        r#"version = "1.0.0""#,
        r#"runtime = { "(zoi:@core/missing or zoi:@core/c or zoi:@core/d)" }"#
    );

    let (graph, _) = resolve(&["a"]).expect("resolves");
    assert_eq!(names(&graph), ["a", "c"]);
    let a = graph
        .nodes
        .values()
        .find(|n| n.pkg.name == "a")
        .expect("a in graph");
    assert!(
        a.dependencies.iter().any(|d| d.contains("@core/c")),
        "{:?}",
        a.dependencies
    );
}

#[test]
fn or_moves_on_when_an_alternative_conflicts() {
    let mut ctx = common::TestContextGuard::acquire();
    let reg = registry(&mut ctx);
    reg.leaves(&["c", "d"]);
    reg.add(
        "a",
        r#"version = "1.0.0""#,
        r#"runtime = { "(zoi:@core/c@>=2 or zoi:@core/d)" }"#
    );

    let (graph, _) = resolve(&["a"]).expect("resolves");
    assert_eq!(names(&graph), ["a", "d"]);
}

#[test]
fn or_prefers_an_installed_alternative() {
    let mut ctx = common::TestContextGuard::acquire();
    let reg = registry(&mut ctx);
    reg.leaves(&["c", "d"]);
    reg.add(
        "a",
        r#"version = "1.0.0""#,
        r#"runtime = { "(zoi:@core/c or zoi:@core/d)" }"#
    );
    local::write_manifest(&installed_manifest("d")).expect("manifest");

    let (graph, _) = resolve(&["a"]).expect("resolves");
    assert_eq!(names(&graph), ["a", "d"]);
}

/// Nothing more is installed when another package of the transaction, or the
/// request, brings an alternative with it.
#[test]
fn or_prefers_an_alternative_that_is_installed_anyway() {
    let mut ctx = common::TestContextGuard::acquire();
    let reg = registry(&mut ctx);
    reg.leaves(&["c", "d", "e"]);
    reg.add(
        "a",
        r#"version = "1.0.0""#,
        r#"runtime = { "(zoi:@core/c or zoi:@core/d or zoi:@core/e)" }"#
    );
    reg.add(
        "b",
        r#"version = "1.0.0""#,
        r#"runtime = { "zoi:@core/needs-d" }"#
    );
    reg.add(
        "needs-d",
        r#"version = "1.0.0""#,
        r#"runtime = { "zoi:@core/d" }"#
    );

    let solve = |sources: &[&str]| names(&resolve(sources).expect("solves").0);
    assert_eq!(solve(&["a"]), ["a", "c"]);
    assert_eq!(solve(&["a", "e"]), ["a", "e"]);
    assert_eq!(solve(&["a", "b"]), ["a", "b", "d", "needs-d"]);
    assert_eq!(solve(&["b", "a"]), ["a", "b", "d", "needs-d"]);
}

/// A dependency several packages provide does not fail with `--yes`: an
/// installed provider is taken, then one of the transaction (requested, or
/// needed by another package), then the first.
#[test]
fn a_virtual_dependency_takes_one_provider() {
    let mut ctx = common::TestContextGuard::acquire();
    let reg = registry(&mut ctx);
    let provider = r#"version = "1.0.0", provides = { "sql" }"#;
    for name in ["beta", "delta", "gamma"] {
        reg.add(name, provider, "");
    }
    reg.add("a", r#"version = "1.0.0""#, r#"runtime = { "zoi:sql" }"#);
    reg.add(
        "b",
        r#"version = "1.0.0""#,
        r#"runtime = { "zoi:@core/delta" }"#
    );

    let solve = |sources: &[&str]| names(&resolve(sources).expect("solves").0);
    assert_eq!(solve(&["a"]), ["a", "beta"]);
    assert_eq!(solve(&["a", "@core/gamma"]), ["a", "gamma"]);
    // Whatever the order they are solved in.
    assert_eq!(solve(&["a", "b"]), ["a", "b", "delta"]);
    assert_eq!(solve(&["b", "a"]), ["a", "b", "delta"]);
    // A typed virtual name, with one of its providers.
    assert_eq!(solve(&["sql"]), ["beta"]);
    assert_eq!(solve(&["sql", "gamma"]), ["gamma"]);

    local::write_manifest(&installed_manifest("gamma")).expect("manifest");
    assert_eq!(solve(&["a", "b"]), ["a", "b", "delta", "gamma"]);
}

#[test]
fn or_with_another_managers_package_records_it() {
    let mut ctx = common::TestContextGuard::acquire();
    let reg = registry(&mut ctx);
    reg.leaves(&["c"]);
    reg.add(
        "a",
        r#"version = "1.0.0""#,
        r#"runtime = { "(native:libfoo or zoi:@core/c)" }"#
    );

    let (graph, external) = resolve(&["a"]).expect("resolves");
    assert_eq!(names(&graph), ["a"]);
    assert_eq!(external, ["native:libfoo"]);
}

#[test]
fn if_and_unless_follow_what_is_installed_or_requested() {
    let mut ctx = common::TestContextGuard::acquire();
    let reg = registry(&mut ctx);
    reg.leaves(&["gtk", "gui", "tui", "docs"]);
    reg.add(
        "a",
        r#"version = "1.0.0""#,
        r#"runtime = { "(zoi:@core/gui if zoi:@core/gtk else zoi:@core/tui)", "(zoi:@core/docs unless zoi:@core/gtk)" }"#
    );

    let (graph, _) = resolve(&["a"]).expect("resolves");
    assert_eq!(names(&graph), ["a", "docs", "tui"]);

    let (graph, _) = resolve(&["a", "gtk"]).expect("resolves");
    assert_eq!(names(&graph), ["a", "gtk", "gui"]);
}

#[test]
fn conditions_see_packages_the_solve_pulls_in() {
    let mut ctx = common::TestContextGuard::acquire();
    let reg = registry(&mut ctx);
    reg.leaves(&["gtk", "gui"]);
    reg.add(
        "a",
        r#"version = "1.0.0""#,
        r#"runtime = { "zoi:@core/gtk", "(zoi:@core/gui if zoi:@core/gtk)" }"#
    );

    let (graph, _) = resolve(&["a"]).expect("resolves");
    assert_eq!(names(&graph), ["a", "gtk", "gui"]);
}

#[test]
fn with_on_one_package_intersects_its_ranges() {
    let mut ctx = common::TestContextGuard::acquire();
    let reg = registry(&mut ctx);
    reg.add(
        "c",
        r#"versions = { stable = "3.0.0", two = "2.0.0", one = "1.0.0" }"#,
        ""
    );
    reg.add(
        "a",
        r#"version = "1.0.0""#,
        r#"runtime = { "(zoi:@core/c@>=2 with zoi:@core/c@<3)" }"#
    );

    let (graph, _) = resolve(&["a"]).expect("resolves");
    assert_eq!(solved(&graph), ["a@1.0.0", "c@2.0.0"]);
}

#[test]
fn recommends_are_installed_unless_turned_off() {
    let mut ctx = common::TestContextGuard::acquire();
    let reg = registry(&mut ctx);
    reg.leaves(&["extra"]);
    reg.add(
        "a",
        r#"version = "1.0.0""#,
        r#"runtime = { recommends = { "zoi:@core/extra", "zoi:@core/missing" } }"#
    );

    let (graph, _) = resolve(&["a"]).expect("resolves");
    assert_eq!(names(&graph), ["a", "extra"]);
    assert!(
        graph.recommended.iter().any(
            |(from, to)| from.starts_with("a@") && to.starts_with("extra@")
        ),
        "{:?}",
        graph.recommended
    );

    ctx.set_env_var("ZOI_NO_RECOMMENDS", "1");
    let (graph, _) = resolve(&["a"]).expect("resolves");
    assert_eq!(names(&graph), ["a"]);
}

/// Records the packages of `graph` but for those in `without` as installed
/// in user scope.
fn install(graph: &DependencyGraph, without: &[&str]) {
    for node in graph.nodes.values() {
        if without.contains(&node.pkg.name.as_str()) {
            continue;
        }
        let mut pkg = node.pkg.clone();
        pkg.version = Some(node.version.clone());
        pkg.scope = types::Scope::User;
        let mut manifest = zoi_install::manifest::create_manifest(
            &pkg,
            node.reason.clone(),
            node.dependencies.clone(),
            None,
            Vec::new(),
            &node.registry_handle,
            node.repo_type.clone(),
            &[],
            &[],
            node.sub_package.clone(),
            std::collections::BTreeMap::new()
        )
        .expect("manifest");
        manifest.recommended.clone_from(&node.recommended);
        local::write_manifest(&manifest).expect("write");
    }
}

/// A recommended package can be removed on its own, is not left over while
/// it is there, and does not come back with the next build. One the next
/// build is the first to recommend does.
#[test]
fn a_removed_recommendation_stays_removed() {
    use zoi_uninstall::plan::Installed;

    let mut ctx = common::TestContextGuard::acquire();
    let reg = registry(&mut ctx);
    reg.leaves(&["extra", "needed", "new"]);
    reg.add(
        "a",
        r#"version = "1.0.0""#,
        r#"runtime = { required = { "zoi:@core/needed" }, recommends = { "zoi:@core/extra", "zoi:@core/new" } }"#
    );
    let (graph, _) = resolve(&["a"]).expect("resolves");
    assert_eq!(names(&graph), ["a", "extra", "needed", "new"]);
    // The installed build did not recommend `new` yet. A recipe is only read
    // once per process, so it is the manifest that says so.
    install(&graph, &["new"]);
    let mut a = local::get_installed_packages()
        .expect("installed")
        .into_iter()
        .find(|m| m.name == "a")
        .expect("it is installed");
    a.recommended.retain(|entry| !entry.contains("@core/new"));
    assert_ne!(a.recommended, Vec::<String>::new());
    local::write_manifest(&a).expect("write");

    let installed =
        Installed::new(local::get_installed_packages().expect("installed"))
            .expect("plan");
    let manifest = |name: &str| {
        local::get_installed_packages()
            .expect("installed")
            .into_iter()
            .find(|m| m.name == name)
            .expect("it is installed")
    };
    let is_a = |found: Vec<types::InstallManifest>| {
        found.iter().map(|m| m.name.as_str()).eq(["a"])
    };
    assert!(is_a(installed.needed_by(&manifest("needed"), &[])));
    assert!(installed.needed_by(&manifest("extra"), &[]).is_empty());
    assert!(is_a(installed.recommended_by(&manifest("extra"))));
    assert!(installed.unused().is_empty(), "nothing is left over");
    let mut left: Vec<String> = installed
        .unneeded_without(&[manifest("a")])
        .into_iter()
        .map(|m| m.name)
        .collect();
    left.sort();
    assert_eq!(left, ["extra", "needed"]);

    let extra = manifest("extra");
    let dir = local::get_package_dir(
        extra.scope,
        &extra.registry_handle,
        &extra.repo,
        &extra.name
    )
    .expect("directory");
    fs::remove_dir_all(dir).expect("removed");
    let (graph, _) = resolve(&["a"]).expect("resolves");
    assert_eq!(names(&graph), ["a", "needed", "new"]);
    // It stays declined after that update too.
    install(&graph, &[]);
    let (graph, _) = resolve(&["a"]).expect("resolves");
    assert_eq!(names(&graph), ["a", "needed", "new"]);
}

#[test]
fn a_recommendation_that_conflicts_is_left_out() {
    let mut ctx = common::TestContextGuard::acquire();
    let reg = registry(&mut ctx);
    reg.add("c", r#"versions = { stable = "2.0.0", old = "1.0.0" }"#, "");
    reg.add(
        "extra",
        r#"version = "1.0.0""#,
        r#"runtime = { "zoi:@core/c@>=2" }"#
    );
    reg.add(
        "a",
        r#"version = "1.0.0""#,
        r#"runtime = { required = { "zoi:@core/c@<2" }, recommends = { "zoi:@core/extra" } }"#
    );

    let (graph, _) = resolve(&["a"]).expect("a recommendation never fails");
    assert_eq!(solved(&graph), ["a@1.0.0", "c@1.0.0"]);
}

#[test]
fn supplements_join_the_package_they_supplement() {
    let mut ctx = common::TestContextGuard::acquire();
    let reg = registry(&mut ctx);
    reg.leaves(&["desktop", "unrelated"]);
    let supplements = r#"runtime = { supplements = { "zoi:@core/desktop" } }"#;
    reg.add("langpack", r#"version = "1.0.0""#, supplements);

    // The synced index is what tells the solver about supplements.
    let langpack = types::Package {
        name: "langpack".to_string(),
        repo: "core".to_string(),
        version: Some("1.0.0".to_string()),
        dependencies: Some(types::Dependencies {
            runtime: Some(types::DependencyGroup::Complex(
                types::ComplexDependencyGroup {
                    supplements: vec!["zoi:@core/desktop".to_string()],
                    ..Default::default()
                }
            )),
            build: None,
            test: None
        }),
        ..Default::default()
    };
    let conn = db::open_connection("testreg").expect("db");
    db::update_package(&conn, &langpack, "testreg", None, None, None)
        .expect("index");
    let listed = db::list_supplements("testreg").expect("list");
    assert_eq!(listed.len(), 1);

    let (graph, _) = resolve(&["desktop"]).expect("resolves");
    assert_eq!(names(&graph), ["desktop", "langpack"]);
    let node = graph
        .nodes
        .values()
        .find(|n| n.pkg.name == "langpack")
        .expect("langpack");
    assert!(
        matches!(&node.reason, types::InstallReason::Dependency { parent } if parent.contains("desktop")),
        "{:?}",
        node.reason
    );

    // Once removed it stays away.
    install(&graph, &["langpack"]);
    let (graph, _) = resolve(&["desktop"]).expect("resolves");
    assert_eq!(names(&graph), ["desktop"]);

    let (graph, _) = resolve(&["unrelated"]).expect("resolves");
    assert_eq!(names(&graph), ["unrelated"]);

    ctx.set_env_var("ZOI_NO_RECOMMENDS", "1");
    let (graph, _) = resolve(&["desktop"]).expect("resolves");
    assert_eq!(names(&graph), ["desktop"]);
}

#[test]
fn doctor_checks_boolean_and_weak_dependencies() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    ctx.set_current_dir(tmp.path());
    let recipe = tmp.path().join("bad.pkg.lua");
    fs::write(
        &recipe,
        r#"metadata({
  name = "bad",
  repo = "core",
  version = "1.0.0",
  description = "bad",
  maintainer = { name = "t", email = "t@example.com" },
  types = { "source" },
})
dependencies({
  runtime = {
    required = { "(zoi:@core/a or zoi:@core/b and zoi:@core/c)" },
    recommends = { "native:libfoo" },
  },
  build = { types = { source = { required = { "(zoi:@core/a or zoi:@core/b)" } } } },
})
"#
    )
    .expect("write");

    let report =
        zoi::pkg::package::doctor::run(&recipe, Some("linux-amd64"), None)
            .expect("doctor runs");
    let errors = report.errors.join("\n");
    assert!(errors.contains("mixed without parentheses"), "{errors}");
    assert!(
        errors.contains("only supported in runtime dependencies"),
        "{errors}"
    );
    let warnings = report.warnings.join("\n");
    assert!(warnings.contains("another manager's"), "{warnings}");
}

/// A manifest for `name` installed in the user scope.
fn installed_manifest(name: &str) -> types::InstallManifest {
    types::InstallManifest {
        name: name.to_string(),
        version: "1.0.0".to_string(),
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
        platform: zoi_core::utils::get_platform().unwrap_or_default(),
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
