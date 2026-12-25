//! Where `zoi search` looks: the registries' indexes, and the recipes only
//! where an index does not answer.

use std::path::Path;

use zoi::cmd::search::find_packages;
use zoi::pkg::{config, db, types};

mod common;

/// Handle of the default registry in these tests.
const DEFAULT: &str = "search-main";

/// Handle of the added registry in these tests.
const ADDED: &str = "search-added";

/// A registry entry for `handle`.
fn registry(handle: &str) -> types::Registry {
    types::Registry {
        handle: handle.to_string(),
        url: "https://example.invalid/registry.git".to_string(),
        ..Default::default()
    }
}

/// Configures both registries below `db_dir`. The default one has the recipe
/// `core/tool`, which its index does not know, so finding it shows that
/// recipes were evaluated.
fn setup(
    ctx: &mut common::TestContextGuard,
    db_dir: &Path
) -> anyhow::Result<types::Config> {
    ctx.set_env_var("ZOI_DB_DIR", db_dir);
    let config = types::Config {
        default_registry: Some(registry(DEFAULT)),
        added_registries: vec![registry(ADDED)],
        repos: vec!["core".to_string()],
        ..Default::default()
    };
    config::write_user_config(&config)?;

    let recipe_dir = db_dir.join(DEFAULT).join("core").join("tool");
    std::fs::create_dir_all(&recipe_dir)?;
    std::fs::write(
        recipe_dir.join("tool.pkg.lua"),
        r#"metadata({
  name = "tool",
  repo = "core",
  version = "1.0.0",
  description = "A tool",
  maintainer = { name = "t", email = "t@example.com" },
  types = { "source" }
})
"#
    )?;
    db::open_connection(DEFAULT)?;
    db::open_connection(ADDED)?;
    Ok(config)
}

/// The names a search for `term` finds in every registry.
fn names(config: &types::Config, term: &str) -> anyhow::Result<Vec<String>> {
    Ok(find_packages(config, term, None, None)?
        .into_iter()
        .map(|pkg| pkg.name)
        .collect())
}

/// Nothing found in the index a sync completed is the answer.
#[test]
fn a_complete_index_answers_without_the_recipes() -> anyhow::Result<()> {
    let mut ctx = common::TestContextGuard::acquire();
    let dir = tempfile::tempdir()?;
    let config = setup(&mut ctx, dir.path())?;
    db::set_meta(
        &db::open_connection(DEFAULT)?,
        zoi::pkg::sync::INDEXED_STATE_META_KEY,
        "git:0123 linux-amd64 1.0.0"
    )?;

    assert_eq!(names(&config, "tool")?, [] as [std::string::String; 0]);
    Ok(())
}

/// An index that names no tree (a local registry's, or an interrupted
/// sync's) and a missing one leave the answer to the recipes.
#[test]
fn recipes_answer_without_a_complete_index() -> anyhow::Result<()> {
    let mut ctx = common::TestContextGuard::acquire();
    let dir = tempfile::tempdir()?;
    let config = setup(&mut ctx, dir.path())?;
    assert_eq!(names(&config, "tool")?, ["tool"]);

    db::set_meta(
        &db::open_connection(DEFAULT)?,
        zoi::pkg::sync::INDEXED_STATE_META_KEY,
        ""
    )?;
    assert_eq!(names(&config, "tool")?, ["tool"]);

    db::close_cached_connections();
    for suffix in ["", "-wal", "-shm"] {
        let file = dir.path().join(format!("{DEFAULT}.db{suffix}"));
        if file.exists() {
            std::fs::remove_file(file)?;
        }
    }
    assert_eq!(names(&config, "tool")?, ["tool"]);
    Ok(())
}

/// A damaged index is replaced by its registry's recipes only: what another
/// registry's index found stays.
#[test]
fn a_damaged_index_does_not_hide_other_registries() -> anyhow::Result<()> {
    let mut ctx = common::TestContextGuard::acquire();
    let dir = tempfile::tempdir()?;
    let config = setup(&mut ctx, dir.path())?;
    let other = types::Package {
        name: "toolbox".to_string(),
        repo: "extra".to_string(),
        version: Some("1.0.0".to_string()),
        ..Default::default()
    };
    db::update_package(
        &db::open_connection(ADDED)?,
        &other,
        ADDED,
        None,
        None,
        None
    )?;
    db::close_cached_connections();
    for suffix in ["-wal", "-shm"] {
        let _ = std::fs::remove_file(
            dir.path().join(format!("{DEFAULT}.db{suffix}"))
        );
    }
    std::fs::write(dir.path().join(format!("{DEFAULT}.db")), "damaged")?;

    let mut found = names(&config, "tool")?;
    found.sort();
    assert_eq!(found, ["tool", "toolbox"]);
    Ok(())
}
