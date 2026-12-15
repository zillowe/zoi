//! Regression tests for project workflows: `zoi install` without names,
//! plugin hooks on install, sub-packages and other managers in
//! `packages({...})`, `config.local`, project registries, `--frozen`
//! against an edited zoi.lua, and project-only telemetry opt-out.

use std::collections::{BTreeMap, HashMap};
use std::fs;

use tempfile::tempdir;
use zoi::cli::InstallScope;
use zoi::cmd;
use zoi::pkg::{plugin, types};
use zoi::project::{config, imports, lockfile, lua_config};

mod common;

/// Calls `zoi install` the way the CLI does with no package names.
fn install_project(
    plugin_manager: Option<&plugin::PluginManager>,
    scope: Option<InstallScope>
) -> anyhow::Result<()> {
    cmd::install::run(
        &[],
        None,
        false,
        false,
        true,
        scope,
        false,
        false,
        false,
        false,
        false,
        None,
        false,
        plugin_manager,
        false,
        false,
        false,
        false,
        3,
        false,
        false,
        false,
        None
    )
}

/// `zoi install` with no names installs the project from zoi.lua (here an
/// empty one) and records it in zoi.lock, instead of failing with "No
/// packages specified".
#[test]
fn install_without_names_installs_the_project() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    ctx.set_current_dir(tmp.path());
    ctx.set_env_var("HOME", tmp.path());
    zoi::pkg::frozen::set_frozen(false);
    fs::write(
        tmp.path().join("zoi.lua"),
        "project({ name = 'empty' })\npackages({})\n"
    )
    .expect("zoi.lua");

    install_project(None, None).expect("project install should succeed");

    let lock = lockfile::read_zoi_lock().expect("zoi.lock");
    assert!(
        lock.manifest.is_some(),
        "the project install should record zoi.lua in zoi.lock"
    );
}

/// Without zoi.lua, a plugin's `on_project_install` hook handles the
/// install; with no plugin to handle it the command still fails.
#[test]
fn install_without_names_runs_the_project_install_hook() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    ctx.set_current_dir(tmp.path());

    let err = install_project(None, None)
        .expect_err("no zoi.lua and no plugin must fail");
    assert!(err.to_string().contains("No packages specified"), "{err}");

    let pm = plugin::PluginManager::new().expect("plugin manager");
    pm.lua
        .load("zoi.on_project_install(function() return true end)")
        .exec()
        .expect("hook");
    install_project(Some(&pm), None).expect("the hook handles the install");
}

/// `zoi install` passes the plugin manager it is given to the install, so
/// install hooks registered by loaded plugins fire.
#[test]
fn install_args_use_the_loaded_plugins() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    ctx.set_current_dir(tmp.path());

    let pm = plugin::PluginManager::new().expect("plugin manager");
    pm.lua
        .load("zoi.on_project_install(function() return true end)")
        .exec()
        .expect("hook");
    let args = cmd::install::args::InstallArgs {
        sources: Vec::new(),
        repo: None,
        force: false,
        all_optional: false,
        scope: None,
        local: false,
        global: false,
        save: false,
        deps_only: false,
        build_deps_only: false,
        r#type: None,
        dry_run: false,
        build: false,
        frozen: false,
        explain: false,
        plan_json: false,
        retry: 3,
        verbose: false,
        purl: false,
        keep_siblings: false
    };
    args.run_with_plugins(true, Some(&pm))
        .expect("the loaded plugin's hook should handle the install");
}

/// A `:` in a package entry is an import reference only when the part
/// before it is a declared import; sub-packages and other managers pass
/// through untouched.
#[test]
fn package_entries_with_colons_are_not_import_references() {
    let tmp = tempdir().expect("tempdir");
    let manifest = tmp.path().join("zoi.lua");
    fs::write(
        &manifest,
        "project({ name = 'colons' })\npackages({ '@core/tool:cli', \
         'npm:lodash@4', 'tool:docs@1.0', '#reg@core/x:lib' })\n"
    )
    .expect("zoi.lua");
    let mut cfg = lua_config::load_zoi_lua(&manifest, &HashMap::new())
        .expect("config should load");
    let mut before = cfg.pkgs.clone();

    imports::resolve(&mut cfg, tmp.path())
        .expect("entries without imports must resolve");
    before.sort();
    let mut after = cfg.pkgs.clone();
    after.sort();
    assert_eq!(after, before);
}

/// `sub_packages` expands into one `name:sub` source per sub-package, and
/// the entry's settings apply to each.
#[test]
fn sub_packages_expand_into_sources() {
    let tmp = tempdir().expect("tempdir");
    let manifest = tmp.path().join("zoi.lua");
    fs::write(
        &manifest,
        r#"
project({ name = "subs" })
packages({
    ["@core/tool"] = {
        version = "1.0",
        sub_packages = { "cli", "lib" },
        options = { "zoi:@core/extra" },
        install_method = "source",
    },
})
"#
    )
    .expect("zoi.lua");
    let cfg = lua_config::load_zoi_lua(&manifest, &HashMap::new())
        .expect("config should load");

    assert_eq!(
        cfg.pkgs,
        vec![
            "@core/tool:cli@1.0".to_string(),
            "@core/tool:lib@1.0".to_string()
        ]
    );
    let spec = cfg
        .package_spec("core", "tool", Some("cli"))
        .expect("the sub-package uses the base entry");
    assert_eq!(spec.install_method.as_deref(), Some("source"));
    assert!(cfg.package_spec("core", "other", None).is_none());
}

/// `config.local` defaults to true; `local = false` sends project packages
/// to the global scope.
#[test]
fn config_local_selects_the_install_scope() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    ctx.set_current_dir(tmp.path());

    fs::write(
        tmp.path().join("zoi.lua"),
        "project({ name = 'default' })\n"
    )
    .expect("zoi.lua");
    let cfg = config::load().expect("config");
    assert!(cfg.config.local, "config.local defaults to true");
    assert_eq!(cfg.package_scope(), types::Scope::Project);
    assert_eq!(config::resolve_fallback_scope(), types::Scope::Project);

    fs::write(
        tmp.path().join("zoi.lua"),
        "project({ name = 'global', config = { [\"local\"] = false } })\n"
    )
    .expect("zoi.lua");
    let cfg = config::load().expect("config");
    assert!(!cfg.config.local);
    let global = zoi::pkg::utils::resolve_global_scope();
    assert_eq!(cfg.package_scope(), global);
    assert_eq!(config::resolve_fallback_scope(), global);
}

/// Project registries reach package resolution through the project's
/// config.yaml: `set` as the default registry, the others as added
/// registries. Entries written earlier are replaced, the user's own kept.
#[test]
fn project_registries_are_applied_by_type() {
    let tmp = tempdir().expect("tempdir");
    let root = tmp.path();
    let pkgs = root.join(".zoi/pkgs");
    fs::create_dir_all(&pkgs).expect("pkgs dir");
    fs::write(
        pkgs.join("config.yaml"),
        "jobs: 2\nadded_registries:\n  - handle: mine\n    url: \
         https://example.com/mine.git\n"
    )
    .expect("config.yaml");

    let registry = |url: &str, kind: Option<&str>| config::RegistrySpec {
        url: url.to_string(),
        revision: None,
        registry_type: kind.map(ToString::to_string)
    };
    let mut cfg = config::ProjectConfig {
        name: "regs".to_string(),
        registries: HashMap::new(),
        packages: Vec::new(),
        pkgs: Vec::new(),
        pkgs_v2: HashMap::new(),
        config: config::ProjectLocalConfig::default(),
        commands: Vec::new(),
        environments: Vec::new(),
        shell: None,
        imports: BTreeMap::new(),
        package_export: None
    };
    cfg.registries.insert(
        "corp".to_string(),
        registry("https://example.com/corp.git", Some("set"))
    );
    cfg.registries.insert(
        "extra".to_string(),
        registry("https://example.com/extra.git", None)
    );
    cfg.apply_registries(root).expect("apply");

    let written: types::Config = serde_yaml::from_str(
        &fs::read_to_string(pkgs.join("config.yaml")).expect("read")
    )
    .expect("config.yaml should stay a valid config");
    assert_eq!(
        written.default_registry.as_ref().map(|r| r.handle.as_str()),
        Some("corp")
    );
    let handles: Vec<&str> = written
        .added_registries
        .iter()
        .map(|r| r.handle.as_str())
        .collect();
    assert_eq!(handles, vec!["mine", "extra"]);
    assert_eq!(written.jobs, Some(2));

    // Dropping the registries from zoi.lua takes them out again.
    cfg.registries.clear();
    cfg.apply_registries(root).expect("apply");
    let written: types::Config = serde_yaml::from_str(
        &fs::read_to_string(pkgs.join("config.yaml")).expect("read")
    )
    .expect("config.yaml");
    assert!(written.default_registry.is_none());
    let handles: Vec<&str> = written
        .added_registries
        .iter()
        .map(|r| r.handle.as_str())
        .collect();
    assert_eq!(handles, vec!["mine"]);

    cfg.registries.insert(
        "bad".to_string(),
        registry("https://example.com/bad.git", Some("mirror"))
    );
    assert!(cfg.apply_registries(root).is_err(), "unknown type");
    cfg.registries.insert(
        "bad".to_string(),
        registry("https://example.com/bad.git", Some("set"))
    );
    cfg.registries.insert(
        "worse".to_string(),
        registry("https://example.com/worse.git", Some("set"))
    );
    assert!(
        cfg.apply_registries(root).is_err(),
        "two default registries"
    );
}

/// `--frozen` refuses a zoi.lua that changed after zoi.lock was written.
#[test]
fn frozen_refuses_an_edited_manifest() {
    let tmp = tempdir().expect("tempdir");
    let manifest = tmp.path().join("zoi.lua");
    fs::write(&manifest, "project({ name = 'frozen' })\n").expect("zoi.lua");
    let hash = format!(
        "sha512-{}",
        zoi::pkg::hash::calculate_file_hash(
            &manifest,
            zoi::pkg::hash::HashAlgorithm::Sha512
        )
        .expect("hash")
    );
    let lock = types::ZoiLockV2 {
        version: "2".to_string(),
        manifest: Some(types::LockManifestV2 {
            path: "zoi.lua".to_string(),
            hash
        }),
        ..Default::default()
    };
    lockfile::ensure_manifest_matches(&lock, &manifest)
        .expect("an unchanged zoi.lua matches");

    fs::write(&manifest, "project({ name = 'frozen' })\npackages({'x'})\n")
        .expect("edit");
    let err = lockfile::ensure_manifest_matches(&lock, &manifest)
        .expect_err("an edited zoi.lua must be refused");
    assert!(err.to_string().contains("changed since zoi.lock"), "{err}");
}

/// A project's config.yaml may turn telemetry off, never on.
#[test]
fn project_config_cannot_enable_telemetry() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let project = tmp.path().join("project");
    let user_config = tmp.path().join("config/zoi");
    fs::create_dir_all(project.join(".zoi/pkgs")).expect("project");
    fs::create_dir_all(&user_config).expect("user config");
    ctx.set_env_var("XDG_CONFIG_HOME", tmp.path().join("config"));
    ctx.set_env_var("HOME", tmp.path());
    ctx.set_current_dir(&project);

    fs::write(
        user_config.join("config.yaml"),
        "telemetry_enabled: false\n"
    )
    .expect("user");
    fs::write(
        project.join(".zoi/pkgs/config.yaml"),
        "telemetry_enabled: true\n"
    )
    .expect("project");
    assert!(
        !zoi::pkg::config::read_config()
            .expect("config")
            .telemetry_enabled,
        "a project must not opt the user into telemetry"
    );

    fs::write(user_config.join("config.yaml"), "telemetry_enabled: true\n")
        .expect("user");
    fs::write(
        project.join(".zoi/pkgs/config.yaml"),
        "telemetry_enabled: false\n"
    )
    .expect("project");
    assert!(
        !zoi::pkg::config::read_config()
            .expect("config")
            .telemetry_enabled,
        "a project may opt out"
    );
}

/// Without `--bin`, `zoi exec` runs the only binary or the one named after
/// the package, and asks for `--bin` otherwise.
#[test]
fn exec_default_binary() {
    let bins = |names: &[&str]| -> Vec<String> {
        names.iter().map(ToString::to_string).collect()
    };
    assert_eq!(
        cmd::exec::default_bin("rg", &bins(&["rg"])).expect("only"),
        "rg"
    );
    assert_eq!(
        cmd::exec::default_bin("node", &bins(&["npm", "node", "npx"]))
            .expect("named after the package"),
        "node"
    );
    assert!(cmd::exec::default_bin("tools", &bins(&["a", "b"])).is_err());
    assert!(cmd::exec::default_bin("none", &[]).is_err());
}
