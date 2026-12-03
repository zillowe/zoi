//! Installing a package resolves its runtime dependencies only. Build
//! dependencies are installed by the build that needs them; in the install
//! graph they pulled in every package's build closure, whose cycles (gcc
//! builds with gcc) made every install fail once build dependencies were Zoi
//! packages.

use std::fs;

use tempfile::tempdir;
use zoi::pkg::{install, types};

mod common;

#[test]
fn install_graph_leaves_out_build_dependencies() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("failed to create temp dir");
    let root = tmp.path().to_path_buf();
    ctx.set_env_var("HOME", &root);
    common::TestContextGuard::set_sysroot(root.clone());

    // The build dependency does not exist anywhere: resolving it would fail.
    let recipe = root.join("tool.pkg.lua");
    fs::write(
        &recipe,
        r#"
metadata({
    name = "tool",
    repo = "core",
    version = "1.0.0",
    description = "Has only a build dependency",
    maintainer = { name = "test", email = "test@example.com" },
    types = { "source" },
})

dependencies({
    build = {
        types = {
            source = {
                required = { "zoi:@core/no-such-build-tool" },
            },
        },
    },
})
"#
    )
    .expect("write recipe");

    let source = recipe.to_string_lossy().to_string();
    let (graph, non_zoi_deps) = install::resolver::resolve_dependency_graph(
        std::slice::from_ref(&source),
        Some(types::Scope::User),
        false,
        true,
        false,
        None,
        true,
        None
    )
    .expect("build dependencies must not be resolved for an install");

    assert_eq!(non_zoi_deps, &[] as &[String]);
    assert_eq!(graph.nodes.len(), 1, "{:?}", graph.nodes.keys());
}
