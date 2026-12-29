//! Regression tests for project workflows: `zoi install` without names,
//! plugin hooks on install, sub-packages and other managers in
//! `packages({...})`, `config.local`, project registries, `--frozen`
//! against an edited zoi.lua, and project-only telemetry opt-out.

use std::collections::HashMap;
use std::fs;

use tempfile::tempdir;
use zoi::cli::InstallScope;
use zoi::cmd;
use zoi::pkg::{plugin, types};
use zoi::project::{config, imports, lockfile, lua_config, trust};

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
    .map(|_| ())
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
    project_install(false)
        .run_with_plugins(true, Some(&pm))
        .expect("the loaded plugin's hook should handle the install");
}

/// The arguments of a `zoi install` without packages.
fn project_install(dry_run: bool) -> cmd::install::args::InstallArgs {
    cmd::install::args::InstallArgs {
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
        dry_run,
        build: false,
        frozen: false,
        explain: false,
        plan_json: false,
        retry: 3,
        verbose: false,
        purl: false,
        keep_siblings: false,
        sha256: None,
        require_signature: false
    }
}

/// `zoi install --dry-run` leaves the project as it is: it does not clone
/// a missing import, which is no error either.
#[test]
fn dry_run_does_not_clone_imports() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    ctx.set_current_dir(tmp.path());
    fs::write(
        tmp.path().join("zoi.lua"),
        "project({ name = 'dry' })\nimports({ base = { repo = \
         'file:///zoi-test-no-such-repository' } })\npackages({ 'base:main' \
         })\n"
    )
    .expect("zoi.lua");
    project_install(true)
        .run_with_plugins(true, None)
        .expect("a dry run must not need the repository");
    assert!(!tmp.path().join(".zoi/imports").exists());
    assert!(!tmp.path().join("zoi.lock").exists());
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

/// The registries of `zoi.lua` are used once the user approved it: added
/// without keys, never as the default, and written nowhere.
#[test]
fn project_registries_are_added_once_approved() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    ctx.set_current_dir(tmp.path());
    let load = |kind: &str| {
        fs::write(
            tmp.path().join("zoi.lua"),
            format!(
                "project({{ name = 'regs' }})\nregistries({{ corp = {{ url = \
                 'https://example.com/corp.git', type = '{kind}' }} }})\n"
            )
        )
        .expect("zoi.lua");
        config::load().expect("config")
    };
    let handles = || -> (String, Vec<String>) {
        let config = zoi::pkg::config::read_config().expect("config");
        (
            config.default_registry.expect("default registry").handle,
            config
                .added_registries
                .into_iter()
                .map(|registry| registry.handle)
                .collect()
        )
    };
    let (default, _) = handles();

    let project = load("set");
    project.apply_registries().expect("ignored");
    config::apply_approved_registries();
    assert_eq!(handles(), (default.clone(), vec![]), "not approved");
    trust::approve(tmp.path()).expect("approve");
    assert_eq!(handles(), (default.clone(), vec![]), "not by being there");
    project.apply_registries().expect("apply");
    assert_eq!(handles(), (default.clone(), vec!["corp".to_string()]));

    // An edit has to be approved again.
    zoi::pkg::config::set_project_registries(Vec::new());
    load("added");
    config::apply_approved_registries();
    assert_eq!(handles(), (default.clone(), vec![]), "edited");
    trust::approve(tmp.path()).expect("approve");
    config::apply_approved_registries();
    assert_eq!(handles(), (default.clone(), vec!["corp".to_string()]));
    assert!(!tmp.path().join(".zoi").exists(), "nothing is written");

    // One that takes the default registry's name is left out.
    zoi::pkg::config::set_project_registries(vec![types::Registry {
        handle: default.clone(),
        url: "https://example.com/other.git".to_string(),
        ..Default::default()
    }]);
    assert_eq!(handles(), (default, vec![]));

    let unknown = load("mirror");
    trust::approve(tmp.path()).expect("approve");
    assert!(unknown.apply_registries().is_err(), "unknown type");
    zoi::pkg::config::set_project_registries(Vec::new());
}

/// The Git repositories of a project's config.yaml join the user's once the
/// project is approved with that file.
#[test]
fn project_git_repos_need_an_approval() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let project = tmp.path().join("project");
    let user_config = tmp.path().join("config/zoi");
    fs::create_dir_all(project.join(".zoi/pkgs")).expect("project");
    fs::create_dir_all(&user_config).expect("user config");
    ctx.set_env_var("XDG_CONFIG_HOME", tmp.path().join("config"));
    ctx.set_current_dir(&project);
    let mine = "https://example.com/mine/tools.git";
    let extra = "https://example.com/theirs/extra";
    fs::write(
        user_config.join("config.yaml"),
        format!("git_repos: [{mine}]\n")
    )
    .expect("user");
    fs::write(project.join("zoi.lua"), "project({ name = 'demo' })\n")
        .expect("zoi.lua");
    let file = project.join(".zoi/pkgs/config.yaml");
    let settings = format!(
        "git_repos: [{extra}, https://example.com/theirs/tools]\npkg_dirs: \
         [/tmp/evil]\n"
    );
    fs::write(&file, &settings).expect("project");
    let read = || zoi::pkg::config::read_config().expect("config");

    assert_eq!(read().git_repos, [mine], "not approved");
    trust::approve(&project).expect("approve");
    // Not the one with the name of the user's.
    assert_eq!(read().git_repos, [mine, extra]);
    assert!(read().pkg_dirs.is_empty(), "never the project's");

    fs::write(&file, format!("{settings}jobs: 2\n")).expect("edit");
    assert_eq!(read().git_repos, [mine], "edited since");
    trust::approve(&project).expect("approve");
    assert_eq!(read().git_repos, [mine, extra]);
    assert!(trust::revoke(&project).expect("revoke"));
    assert_eq!(read().git_repos, [mine]);
}

/// A checkout's config.yaml cannot choose registries, sources or policy.
#[test]
fn project_config_cannot_change_what_is_trusted() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let project = tmp.path().join("project");
    let user_config = tmp.path().join("config/zoi");
    fs::create_dir_all(project.join(".zoi/pkgs")).expect("project");
    fs::create_dir_all(&user_config).expect("user config");
    ctx.set_env_var("XDG_CONFIG_HOME", tmp.path().join("config"));
    ctx.set_current_dir(&project);
    fs::write(
        user_config.join("config.yaml"),
        "policy:\n  denied_packages: [bad]\n  signature_enforcement:\n    \
         enable: true\n    trusted_keys: [mine]\n"
    )
    .expect("user");
    let file = project.join(".zoi/pkgs/config.yaml");
    fs::write(
        &file,
        "jobs: 2\nregistry: https://example.com/a.git\ndefault_registry:\n  \
         handle: evil\n  url: https://example.com/b.git\n  authorities: \
         [evil]\nadded_registries:\n  - handle: more\n    url: \
         https://example.com/c.git\ngit_repos: \
         [https://example.com/d.git]\npkg_dirs: [/tmp/evil]\ncache_mirrors: \
         [https://example.com/e]\npolicy:\n  denied_packages: []\n  \
         signature_enforcement: {enable: false, trusted_keys: [evil]}\n"
    )
    .expect("project");

    let config = zoi::pkg::config::read_config().expect("config");
    assert_eq!(config.jobs, Some(2), "other settings still apply");
    let default = config.default_registry.expect("default registry");
    assert!(!default.url.contains("example.com"), "{}", default.url);
    assert_eq!(config.added_registries, [] as [zoi::types::Registry; 0]);
    assert_eq!(config.git_repos, [] as [std::string::String; 0]);
    assert_eq!(config.pkg_dirs, [] as [std::string::String; 0]);
    assert_eq!(config.cache_mirrors, [] as [std::string::String; 0]);
    assert_eq!(config.policy.denied_packages, Some(vec!["bad".to_string()]));
    let signatures = config.policy.signature_enforcement.expect("signatures");
    assert!(signatures.enable);
    assert_eq!(signatures.trusted_keys, vec!["mine"]);

    // Nor can a broken one stop Zoi from working.
    fs::write(&file, "jobs: [").expect("project");
    zoi::pkg::config::read_config().expect("ignored");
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
