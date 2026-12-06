//! ZoiOS-only dependencies a host provides itself are left out of an
//! installation on other systems, with what only they needed.

use std::collections::{HashMap, HashSet};

use zoi::pkg::install::compat::{
    HostProvided, prune_host_provided_with, spec_for
};
use zoi::pkg::install::resolver::{DependencyGraph, InstallNode};
use zoi::pkg::types;

/// A node `@core/<name>[:sub]`, pulled in by `parent` (or asked for).
fn node(
    name: &str,
    sub: Option<&str>,
    zoios: Option<bool>,
    compat: Option<types::Compat>,
    parent: Option<&str>
) -> InstallNode {
    InstallNode {
        pkg: types::Package {
            name: name.to_string(),
            repo: "core".to_string(),
            version: Some("1.0".to_string()),
            zoios,
            compat,
            ..Default::default()
        },
        version: "1.0".to_string(),
        revision: "1".to_string(),
        sub_package: sub.map(str::to_string),
        repo_type: "official".to_string(),
        description: "test".to_string(),
        reason: parent.map_or(types::InstallReason::Direct, |p| {
            types::InstallReason::Dependency {
                parent: p.to_string()
            }
        }),
        source: name.to_string(),
        registry_handle: "zoidberg".to_string(),
        chosen_options: vec![],
        chosen_optionals: vec![],
        dependencies: vec![],
        git_sha: None
    }
}

fn libc_compat() -> types::Compat {
    types::Compat {
        libs: vec!["libc.so.6".to_string()],
        hints: [("dnf".to_string(), "glibc".to_string())].into(),
        ..Default::default()
    }
}

/// tool -> glibc:main -> filesystem; tool -> zlib; glibc:main -> zlib.
fn graph() -> DependencyGraph {
    let mut nodes = HashMap::new();
    nodes.insert("tool".to_string(), node("tool", None, None, None, None));
    nodes.insert(
        "glibc:main".to_string(),
        node(
            "glibc",
            Some("main"),
            Some(true),
            Some(libc_compat()),
            Some("tool")
        )
    );
    nodes.insert(
        "filesystem".to_string(),
        node("filesystem", None, Some(true), None, Some("glibc:main"))
    );
    nodes.insert(
        "zlib".to_string(),
        node("zlib", None, None, None, Some("tool"))
    );
    let edges = |list: &[&str]| -> HashSet<String> {
        list.iter().map(|s| (*s).to_string()).collect()
    };
    let mut adj = HashMap::new();
    adj.insert("$root".to_string(), edges(&["tool"]));
    adj.insert("tool".to_string(), edges(&["glibc:main", "zlib"]));
    adj.insert("glibc:main".to_string(), edges(&["filesystem", "zlib"]));
    DependencyGraph { nodes, adj }
}

#[test]
fn a_provided_dependency_and_what_only_it_needed_are_left_out() {
    let mut graph = graph();
    let provided = prune_host_provided_with(&mut graph, false, |_| true);

    assert_eq!(
        provided,
        [HostProvided {
            name: "@core/glibc:main".to_string(),
            needed_by: Some("tool".to_string())
        }]
    );
    let mut left: Vec<_> = graph.nodes.keys().cloned().collect();
    left.sort();
    // filesystem was only there for glibc; zlib is also needed by tool.
    assert_eq!(left, ["tool", "zlib"]);
    assert!(!graph.adj.contains_key("glibc:main"));
    assert!(
        !graph
            .adj
            .get("tool")
            .is_some_and(|children| children.contains("glibc:main"))
    );
}

#[test]
fn nothing_is_left_out_when_the_host_lacks_it_or_on_zoios() {
    let mut graph = graph();
    assert_eq!(
        prune_host_provided_with(&mut graph, false, |_| false),
        Vec::<HostProvided>::new()
    );
    assert_eq!(graph.nodes.len(), 4);

    let mut graph = self::graph();
    assert_eq!(
        prune_host_provided_with(&mut graph, true, |_| true),
        Vec::<HostProvided>::new()
    );
    assert_eq!(graph.nodes.len(), 4);
}

#[test]
fn a_requested_package_is_never_left_out() {
    let mut nodes = HashMap::new();
    nodes.insert(
        "glibc:main".to_string(),
        node("glibc", Some("main"), Some(true), Some(libc_compat()), None)
    );
    let mut graph = DependencyGraph {
        nodes,
        adj: HashMap::from([(
            "$root".to_string(),
            HashSet::from(["glibc:main".to_string()])
        )])
    };
    assert_eq!(
        prune_host_provided_with(&mut graph, false, |_| true),
        Vec::<HostProvided>::new()
    );
    assert_eq!(graph.nodes.len(), 1);
}

#[test]
fn a_sub_package_uses_its_own_compat_table() {
    let libgcc = types::Compat {
        libs: vec!["libgcc_s.so.1".to_string()],
        ..Default::default()
    };
    let pkg = types::Package {
        compat: Some(libc_compat()),
        sub_compat: Some([("libgcc".to_string(), libgcc.clone())].into()),
        ..Default::default()
    };
    assert_eq!(spec_for(&pkg, Some("libgcc")), Some(&libgcc));
    assert_eq!(spec_for(&pkg, Some("main")), Some(&libc_compat()));
    assert_eq!(spec_for(&pkg, None), Some(&libc_compat()));
}

#[test]
fn compat_is_read_from_a_recipe() {
    let dir = tempfile::tempdir().expect("tempdir");
    let recipe = dir.path().join("glibc.pkg.lua");
    std::fs::write(
        &recipe,
        r#"
metadata({
    name = "glibc",
    repo = "core",
    version = "2.44",
    description = "GNU C Library",
    maintainer = { name = "test", email = "test@example.com" },
    types = { "source" },
    zoios = true,
    compat = {
        libs = { "libc.so.6" },
        version = { command = "ldd --version", min = "2.35" },
        hints = { dnf = "glibc", apt = "libc6" },
    },
    sub_compat = {
        libgcc = { libs = { "libgcc_s.so.1" }, instead = "@main/other" },
    },
})
"#
    )
    .expect("write recipe");
    let pkg = zoi::pkg::lua::parser::parse_lua_package(
        recipe.to_str().expect("utf-8 path"),
        None,
        None,
        true
    )
    .expect("parse recipe");
    let compat = pkg.compat.expect("compat table");
    assert_eq!(compat.libs, ["libc.so.6"]);
    assert_eq!(compat.hints.get("apt").map(String::as_str), Some("libc6"));
    let version = compat.version.expect("version");
    assert_eq!(version.min, "2.35");
    let sub = pkg.sub_compat.expect("sub_compat");
    assert_eq!(
        sub.get("libgcc").and_then(|c| c.instead.as_deref()),
        Some("@main/other")
    );
}

/// A recipe with `zoios = <value>` (or none), parsed.
fn parse_zoios(value: Option<&str>) -> Option<bool> {
    let dir = tempfile::tempdir().expect("tempdir");
    let recipe = dir.path().join("tool.pkg.lua");
    let line = value.map_or_else(String::new, |v| format!("zoios = {v},"));
    std::fs::write(
        &recipe,
        format!(
            r#"
metadata({{
    name = "tool",
    repo = "core",
    version = "1.0",
    description = "Test package",
    maintainer = {{ name = "test", email = "test@example.com" }},
    types = {{ "source" }},
    {line}
}})
"#
        )
    )
    .expect("write recipe");
    zoi::pkg::lua::parser::parse_lua_package(
        recipe.to_str().expect("utf-8 path"),
        None,
        None,
        true
    )
    .expect("parse recipe")
    .zoios
}

#[test]
fn a_recipe_without_zoios_works_on_every_system() {
    // Not "non-ZoiOS only": Lua's nil used to become false.
    assert_eq!(parse_zoios(None), None);
    assert_eq!(parse_zoios(Some("true")), Some(true));
    assert_eq!(parse_zoios(Some("false")), Some(false));
}
