//! Requesting a split package without a sub-package resolves the
//! dependencies of its `main_subs`, and installs every one of them.

use std::fs;
use std::path::Path;

use tempfile::tempdir;
use zoi::pkg::{install, types};

mod common;

fn write_pkg(dir: &Path, name: &str, extra: &str) {
    fs::write(
        dir.join(format!("{name}.pkg.lua")),
        format!(
            r#"metadata({{
  name = "{name}",
  repo = "core",
  version = "1.0.0",
  description = "{name}",
  maintainer = {{ name = "t", email = "t@example.com" }},
  types = {{ "source" }},
{extra}
}})
"#
        )
    )
    .expect("write pkg.lua");
}

fn resolve(source: &str) -> Vec<String> {
    let (graph, _) = install::resolver::resolve_dependency_graph(
        &[source.to_string()],
        Some(types::Scope::User),
        false,
        true,
        false,
        None,
        true,
        None
    )
    .expect("resolves");
    let mut names: Vec<String> = graph
        .nodes
        .values()
        .map(|n| match &n.sub_package {
            Some(sub) => format!("{}:{sub}", n.pkg.name),
            None => n.pkg.name.clone()
        })
        .collect();
    names.sort();
    names
}

#[test]
fn split_package_without_sub_resolves_main_subs_dependencies() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let root = tmp.path().to_path_buf();
    ctx.set_env_var("HOME", &root);
    common::TestContextGuard::set_sysroot(root.clone());

    write_pkg(&root, "leafmain", "");
    write_pkg(&root, "leafdev", "");
    write_pkg(
        &root,
        "coll",
        r#"  type = "collection",
  sub_packages = { "main", "dev" },
  main_subs = { "main" },
"#
    );
    let coll = root.join("coll.pkg.lua");
    let mut lua = fs::read_to_string(&coll).expect("read");
    lua.push_str(
        r#"
dependencies({
  runtime = {
    sub_packages = {
      main = { required = { "zoi:./leafmain.pkg.lua" } },
      dev = { required = { "zoi:./leafdev.pkg.lua" } },
    },
  },
})
"#
    );
    fs::write(&coll, lua).expect("write");
    let coll = coll.to_string_lossy().to_string();

    let plain = resolve(&coll);
    assert!(plain.contains(&"leafmain".to_string()), "{plain:?}");
    assert!(!plain.contains(&"leafdev".to_string()), "{plain:?}");

    let dev = resolve(&format!("{coll}:dev"));
    assert!(dev.contains(&"leafdev".to_string()), "{dev:?}");
    assert!(!dev.contains(&"leafmain".to_string()), "{dev:?}");
}

/// Resolves `source`, failing with the resolver's error message.
fn resolve_err(source: &str) -> String {
    install::resolver::resolve_dependency_graph(
        &[source.to_string()],
        Some(types::Scope::User),
        false,
        true,
        false,
        None,
        true,
        None
    )
    .err()
    .map(|e| format!("{e:#}"))
    .unwrap_or_default()
}

#[test]
fn split_package_without_sub_installs_every_main_sub_as_requested() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let root = tmp.path().to_path_buf();
    ctx.set_env_var("HOME", &root);
    common::TestContextGuard::set_sysroot(root.clone());

    write_pkg(
        &root,
        "multi",
        r#"  sub_packages = { "main", "cli", "doc" },
  main_subs = { "main", "cli" },
"#
    );
    let source = root.join("multi.pkg.lua").to_string_lossy().to_string();

    assert_eq!(resolve(&source), ["multi:cli", "multi:main"]);

    // Every requested package is installed as asked for, so nothing (the
    // host-provided pruning, autoremove) takes it for a dependency.
    let (graph, _) = install::resolver::resolve_dependency_graph(
        std::slice::from_ref(&source),
        Some(types::Scope::User),
        false,
        true,
        false,
        None,
        true,
        None
    )
    .expect("resolves");
    assert!(
        graph
            .nodes
            .values()
            .all(|n| matches!(n.reason, types::InstallReason::Direct)),
        "{:?}",
        graph.nodes.values().map(|n| &n.reason).collect::<Vec<_>>()
    );
}

#[test]
fn unknown_sub_packages_are_named_in_the_error() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let root = tmp.path().to_path_buf();
    ctx.set_env_var("HOME", &root);
    common::TestContextGuard::set_sysroot(root.clone());

    write_pkg(
        &root,
        "multi",
        r#"  sub_packages = { "main", "cli" },
  main_subs = { "main" },
"#
    );
    write_pkg(&root, "plain", "");
    let multi = root.join("multi.pkg.lua").to_string_lossy().to_string();
    let plain = root.join("plain.pkg.lua").to_string_lossy().to_string();

    let err = resolve_err(&format!("{multi}:nope"));
    assert!(err.contains("has no sub-package 'nope'"), "{err}");
    assert!(err.contains("main, cli"), "{err}");
    let err = resolve_err(&format!("{plain}:nope"));
    assert!(err.contains("not a split package"), "{err}");
}
