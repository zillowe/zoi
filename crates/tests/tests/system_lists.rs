//! Which package lists a user reads who has synced none: the system's, which
//! only root can change, until their own are there.

#![cfg(not(windows))]

use std::fs;
use std::path::{Path, PathBuf};

use tempfile::TempDir;
use zoi::cmd::search::find_packages;
use zoi::pkg::{config, db, resolve, types};
use zoi_core::types::Scope;
use zoi_core::utils;

mod common;

/// The default registry of these tests.
const REGISTRY: &str = "listed";

/// A user without lists, on a system that has some.
struct Machine {
    /// Keeps the environment of the test.
    ctx: common::TestContextGuard,
    /// The system's database root is in it.
    dir: TempDir
}

impl Machine {
    /// The system has the package `gimp`.
    fn new() -> Self {
        let mut ctx = common::TestContextGuard::acquire();
        let dir = tempfile::tempdir().expect("tempdir");
        ctx.set_current_dir(dir.path());
        common::TestContextGuard::set_offline(true);
        let machine = Self { ctx, dir };
        sync_into(&machine.system(), "gimp");
        config::write_user_config(&types::Config {
            default_registry: Some(types::Registry {
                handle: REGISTRY.to_string(),
                url: "https://example.invalid/listed.git".to_string(),
                ..Default::default()
            }),
            ..Default::default()
        })
        .expect("config");
        machine
    }

    /// The system's database root.
    fn system(&self) -> PathBuf {
        self.dir.path().join("system")
    }

    /// Gives the system its lists.
    fn show_the_systems(&mut self) {
        let system = self.system();
        self.ctx.set_env_var("ZOI_TEST_SYSTEM_DB_DIR", system);
        utils::invalidate_run_caches();
    }
}

/// The user's own database root.
fn own() -> PathBuf {
    utils::get_db_base_dir(Scope::User).expect("database root")
}

/// Leaves in `root` what a sync of a registry with the package `name` does.
fn sync_into(root: &Path, name: &str) {
    let tree = root.join(REGISTRY);
    let recipe = tree.join("core").join(name);
    fs::create_dir_all(&recipe).expect("registry");
    fs::write(
        tree.join("repo.yaml"),
        format!(
            "name: {REGISTRY}\nhandle: {REGISTRY}\ndescription: \
             test\nrepos:\n  - name: core\n    type: official\n    active: \
             true\n"
        )
    )
    .expect("repo.yaml");
    let recipe = recipe.join(format!("{name}.pkg.lua"));
    fs::write(
        &recipe,
        format!(
            r#"metadata({{
  name = "{name}",
  repo = "core",
  version = "1.0.0",
  description = "{name}",
  maintainer = {{ name = "t", email = "t@example.com" }},
  types = {{ "source" }}
}})
"#
        )
    )
    .expect("recipe");
    let pkg = zoi_lua::parser::parse_lua_package(
        recipe.to_str().expect("utf-8"),
        None,
        None,
        true
    )
    .expect("the recipe parses");
    let conn = db::open_connection_in(root, REGISTRY).expect("index");
    db::update_package(&conn, &pkg, REGISTRY, None, None, None)
        .expect("index entry");
    // What it does not have is not in the registry.
    db::set_meta(
        &conn,
        zoi::pkg::sync::INDEXED_STATE_META_KEY,
        "git:0123 linux-amd64 1.0.0"
    )
    .expect("state");
    drop(conn);
    db::close_cached_connections();
    utils::invalidate_run_caches();
}

/// The names a search for `term` finds.
fn found(term: &str) -> Vec<String> {
    let config = config::read_config().expect("config");
    find_packages(&config, term, None, None)
        .expect("a search")
        .into_iter()
        .map(|pkg| pkg.name)
        .collect()
}

/// The recipe that `@core/<name>` stands for.
fn recipe_of(name: &str) -> Option<PathBuf> {
    resolve::resolve_source(&format!("@core/{name}"), None, true, true)
        .ok()
        .map(|source| source.path)
}

#[test]
fn a_user_without_lists_reads_the_systems() {
    let mut machine = Machine::new();
    assert_eq!(found("gimp"), Vec::<String>::new());
    assert!(!db::has_lists(REGISTRY));
    assert!(recipe_of("gimp").is_none());

    machine.show_the_systems();
    let system = machine.system();
    assert_eq!(found("gimp"), ["gimp"]);
    assert!(db::has_lists(REGISTRY));
    let recipe = recipe_of("gimp").expect("a recipe");
    assert!(recipe.starts_with(&system), "{}", recipe.display());
    assert_eq!(
        config::read_config().expect("config").repos,
        ["core"],
        "as the system's repo.yaml says"
    );
    assert_eq!(config::get_all_repos().expect("repositories"), ["core"]);

    // They are only read, and nothing is made that looks like own ones.
    assert!(db::reads_system_lists(REGISTRY));
    let conn = db::open_connection(REGISTRY).expect("index");
    assert!(db::set_meta(&conn, "key", "value").is_err());
    drop(conn);
    assert!(!own().join(format!("{REGISTRY}.db")).exists());
    assert!(!own().join(REGISTRY).exists());
}

#[test]
fn an_empty_index_is_none_and_own_lists_come_first() {
    let mut machine = Machine::new();
    machine.show_the_systems();
    drop(db::open_connection_in(&own(), REGISTRY).expect("an empty index"));
    assert_eq!(found("gimp"), ["gimp"]);

    sync_into(&own(), "krita");
    assert!(!db::reads_system_lists(REGISTRY));
    assert_eq!(found("gimp"), Vec::<String>::new());
    assert_eq!(found("krita"), ["krita"]);
    let recipe = recipe_of("krita").expect("a recipe");
    assert!(recipe.starts_with(own()), "{}", recipe.display());
    assert!(recipe_of("gimp").is_none());
}

#[test]
fn other_databases_do_not_get_the_systems_lists() {
    let mut machine = Machine::new();
    machine.show_the_systems();
    let system = machine.system();
    let other = machine.dir.path().join("other");
    assert_eq!(utils::system_lists(&other, REGISTRY), Some(system));
    assert_eq!(utils::system_lists(&other, "unknown"), None);
    assert_eq!(utils::system_lists(&other, "../system/listed"), None);

    // A project that has the registry itself.
    sync_into(&other, "krita");
    assert_eq!(utils::system_lists(&other, REGISTRY), None);
    fs::remove_dir_all(&other).expect("remove");

    common::TestContextGuard::set_sysroot(machine.dir.path().join("root"));
    assert_eq!(utils::system_lists(&other, REGISTRY), None);
    zoi_core::sysroot::clear_sysroot();

    machine.ctx.set_env_var("ZOI_DB_DIR", &other);
    utils::invalidate_run_caches();
    assert_eq!(utils::system_lists(&other, REGISTRY), None);
    assert_eq!(found("gimp"), Vec::<String>::new());
}
