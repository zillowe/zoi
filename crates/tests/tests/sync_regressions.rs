//! Regression tests for `zoi sync`: offline syncs, which configuration it
//! syncs and writes back, where it writes its indexes, advisories, repository
//! tiers, policy merging and package manager settings.
//!
//! Every test runs on a sysroot inside a temporary directory, so the system
//! configuration and databases are isolated too, and syncs only local
//! registries (no network).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use tempfile::{TempDir, tempdir};
use zoi::pkg::{config, db, types};

mod common;

/// An isolated environment: a sysroot, a home and a working directory, all
/// inside `tmp`.
struct Env {
    /// Holds the temporary directory for the test's lifetime.
    tmp: TempDir,
    /// Restores the environment on drop.
    _ctx: common::TestContextGuard
}

impl Env {
    /// Sets up the environment, with `ZOI_DB_DIR` at `<tmp>/db` unless
    /// `db_dir` is false.
    fn new(db_dir: bool) -> Self {
        let mut ctx = common::TestContextGuard::acquire();
        let tmp = tempdir().expect("tempdir");
        let home = tmp.path().join("home");
        fs::create_dir_all(&home).expect("home");
        ctx.set_env_var("HOME", &home);
        ctx.set_env_var("XDG_CONFIG_HOME", home.join(".config"));
        ctx.set_env_var("XDG_DATA_HOME", home.join(".local/share"));
        ctx.set_env_var("XDG_CACHE_HOME", home.join(".cache"));
        ctx.set_env_var("XDG_STATE_HOME", home.join(".local/state"));
        if db_dir {
            ctx.set_env_var("ZOI_DB_DIR", tmp.path().join("db"));
        } else {
            ctx.remove_env_var("ZOI_DB_DIR");
        }
        let work = tmp.path().join("work");
        fs::create_dir_all(&work).expect("work dir");
        ctx.set_current_dir(&work);
        common::TestContextGuard::set_sysroot(tmp.path().join("root"));
        common::TestContextGuard::set_offline(false);
        Self { tmp, _ctx: ctx }
    }

    /// The temporary directory everything lives in.
    fn path(&self) -> &Path {
        self.tmp.path()
    }

    /// Writes the system configuration (inside the sysroot).
    fn write_system_config(yaml: &str) {
        let path = zoi_core::utils::get_system_config_dir().join("config.yaml");
        fs::create_dir_all(path.parent().expect("parent")).expect("dir");
        fs::write(path, yaml).expect("system config");
    }
}

/// Writes a registry named `name` at `dir` holding `packages` (`(repo,
/// name, version)`), with `core` and `extra` active and `test` inactive.
fn make_registry(dir: &Path, name: &str, packages: &[(&str, &str, &str)]) {
    fs::create_dir_all(dir).expect("registry dir");
    fs::write(
        dir.join("repo.yaml"),
        format!(
            "version: \"2\"\nname: {name}\ndescription: Test \
             registry\nrepos:\n  - name: core\n    type: official\n    \
             active: true\n  - name: extra\n    type: official\n    active: \
             true\n  - name: test\n    type: official\n    active: false\n"
        )
    )
    .expect("repo.yaml");
    for (repo, pkg, version) in packages {
        let pkg_dir = dir.join(repo).join(pkg);
        fs::create_dir_all(&pkg_dir).expect("package dir");
        fs::write(
            pkg_dir.join(format!("{pkg}.pkg.lua")),
            format!(
                "metadata({{ name = '{pkg}', repo = '{repo}', version = \
                 '{version}', description = 'Test', maintainer = {{ name = \
                 'Test', email = 'test@example.com' }}, types = {{ 'source' \
                 }} }})\n"
            )
        )
        .expect("recipe");
    }
}

/// A registry entry for `url` under `handle`.
fn registry(handle: &str, url: &Path) -> types::Registry {
    types::Registry {
        handle: handle.to_string(),
        url: url.to_string_lossy().to_string(),
        ..Default::default()
    }
}

/// Writes the user configuration with `default` as its default registry.
fn write_user_default(default: types::Registry) {
    config::write_user_config(&types::Config {
        default_registry: Some(default),
        ..Default::default()
    })
    .expect("user config");
}

/// Runs a global `zoi sync` without package manager detection.
fn sync() -> anyhow::Result<()> {
    zoi_sync::run(false, false, true, false, None)
}

#[test]
fn offline_sync_keeps_a_snapshot_registry_with_authorities() {
    let env = Env::new(true);
    let local = env.path().join("local-reg");
    make_registry(&local, "localreg", &[("core", "hello", "1.0.0")]);

    // A registry published as a `.zrepo` snapshot: its tree is not a Git
    // repository, and it has authorities.
    let db_root = env.path().join("db");
    let snapshot = db_root.join("snap");
    make_registry(&snapshot, "snap", &[("core", "tool", "2.0.0")]);
    config::write_user_config(&types::Config {
        default_registry: Some(registry("localreg", &local)),
        added_registries: vec![types::Registry {
            handle: "snap".to_string(),
            url: "https://example.invalid/snap/repo.yaml".to_string(),
            authorities: Some(vec!["Snapshot Signer".to_string()]),
            ..Default::default()
        }],
        ..Default::default()
    })
    .expect("user config");

    common::TestContextGuard::set_offline(true);
    sync().expect("an offline sync should use the registry on disk");

    assert!(
        snapshot.join("repo.yaml").exists(),
        "the offline sync must not remove the snapshot registry"
    );
    assert!(
        snapshot.join("core/tool/tool.pkg.lua").exists(),
        "the snapshot registry's content must be kept"
    );
    assert!(
        db_root.join("snap.db").exists(),
        "a registry on disk without an index is indexed offline"
    );
}

#[test]
fn advisories_are_indexed_under_the_package_repository() {
    let env = Env::new(true);
    let local = env.path().join("local-reg");
    make_registry(&local, "localreg", &[("core", "curl", "8.0.0")]);
    fs::write(
        local.join("core/curl/ZSA-2026-0001.sec.yaml"),
        "id: ZSA-2026-0001\npackage: curl\nsummary: Test\nseverity: \
         high\naffected_range: \"<9.0.0\"\ndescription: Test\n"
    )
    .expect("advisory");
    write_user_default(registry("localreg", &local));

    sync().expect("sync");

    let all = db::list_all_advisories("localreg").expect("advisories");
    let repos: Vec<&str> = all.iter().map(|(_, repo)| repo.as_str()).collect();
    assert_eq!(repos, vec!["core"], "the advisory's repo is `core`");

    let in_core = zoi_db::get_advisories_for_package_in_repo(
        "localreg",
        Some("core"),
        "curl",
        None
    )
    .expect("query");
    assert_eq!(in_core.len(), 1, "the advisory applies to @core/curl");
    let in_extra = zoi_db::get_advisories_for_package_in_repo(
        "localreg",
        Some("extra"),
        "curl",
        None
    )
    .expect("query");
    assert!(
        in_extra.is_empty(),
        "an advisory for @core/curl is not about @extra/curl"
    );
}

#[test]
fn global_sync_in_a_project_writes_the_global_index() {
    let env = Env::new(false);
    let local = env.path().join("local-reg");
    make_registry(&local, "localreg", &[("core", "curl", "8.0.0")]);
    write_user_default(registry("localreg", &local));

    // A project with its own database, holding only a registry it declares,
    // which also has a `@core/curl`.
    let project_db = env.path().join("work/.zoi/pkgs/db");
    make_registry(
        &project_db.join("projreg"),
        "projreg",
        &[("core", "curl", "9.9.9")]
    );

    sync().expect("sync");

    let global = zoi_sync::global_db_root(None).expect("global db root");
    assert!(
        global.join("localreg.db").exists(),
        "the index belongs in the global database"
    );
    assert!(
        !project_db.join("localreg.db").exists(),
        "a global sync must not write into the project"
    );

    // The default registry is not the project's: `curl` resolves from the
    // global one, not from the project's own registry.
    let (_, version, ..) = zoi_resolver::resolve::resolve_package_and_version(
        "curl", None, true, true
    )
    .expect("curl should resolve");
    assert_eq!(version, "8.0.0");
}

#[test]
fn sync_uses_the_merged_configuration_and_writes_back_only_user_fields() {
    let env = Env::new(true);
    let sys_default = env.path().join("sys-default");
    let sys_added = env.path().join("sys-added");
    let user_default = env.path().join("user-default");
    make_registry(&sys_default, "sysdefault", &[("core", "a", "1.0.0")]);
    make_registry(&sys_added, "sysadded", &[("core", "b", "1.0.0")]);
    make_registry(&user_default, "userdefault", &[("core", "c", "1.0.0")]);

    Env::write_system_config(&format!(
        "default_registry:\n  handle: sysdefault\n  url: \
         {}\nadded_registries:\n  - handle: sysadded\n    url: {}\npolicy:\n  \
         default_registry_unoverridable: true\n",
        sys_default.display(),
        sys_added.display()
    ));
    // The user's own default is overridden by system policy; its handle is
    // left empty so a sync would have something to record.
    write_user_default(registry("", &user_default));
    let before = config::read_user_config().expect("user config");

    sync().expect("sync");

    let db_root = env.path().join("db");
    assert!(
        db_root.join("sysdefault.db").exists(),
        "system default synced"
    );
    assert!(
        db_root.join("sysadded.db").exists(),
        "system registry synced"
    );
    assert!(
        !db_root.join("userdefault.db").exists(),
        "a default the system policy overrides is not synced"
    );

    let after = config::read_user_config().expect("user config");
    assert_eq!(
        after.default_registry, before.default_registry,
        "the user's default registry is not replaced by the merged one"
    );
    assert!(
        after.added_registries.is_empty(),
        "system registries are not copied into the user config"
    );
}

#[test]
fn sync_records_a_resolved_handle_in_the_user_entry() {
    let env = Env::new(true);
    let local = env.path().join("local-reg");
    make_registry(&local, "localreg", &[("core", "a", "1.0.0")]);
    write_user_default(registry("", &local));

    sync().expect("sync");

    let after = config::read_user_config().expect("user config");
    let default = after.default_registry.expect("default registry");
    assert_eq!(default.handle, "localreg");
    assert_eq!(default.url, local.to_string_lossy());
}

#[test]
fn adding_a_repository_keeps_the_default_tiers_active() {
    let env = Env::new(true);
    make_registry(&env.path().join("db/localreg"), "localreg", &[]);
    write_user_default(registry("localreg", &env.path().join("unused")));

    assert_eq!(
        config::read_config().expect("config").repos,
        vec!["core", "extra"],
        "the registry's active tiers apply while none are configured"
    );

    config::add_repo("test").expect("add test");
    assert_eq!(
        config::read_config().expect("config").repos,
        vec!["core", "extra", "test"]
    );

    config::remove_repo("core").expect("remove core");
    assert_eq!(
        config::read_config().expect("config").repos,
        vec!["extra", "test"]
    );
}

#[test]
fn removing_a_default_tier_works_before_any_was_added() {
    let env = Env::new(true);
    make_registry(&env.path().join("db/localreg"), "localreg", &[]);
    write_user_default(registry("localreg", &env.path().join("unused")));

    config::remove_repo("core").expect("remove core");
    assert_eq!(config::read_config().expect("config").repos, vec!["extra"]);
}

#[test]
fn remote_policy_merges_post_quantum_and_unoverridable_flags() {
    let _env = Env::new(true);
    let cache = zoi_core::utils::get_system_cache_dir();
    fs::create_dir_all(&cache).expect("cache dir");
    fs::write(
        cache.join("policy.cache.yaml"),
        "max_delta_steps_unoverridable: true\nkernel_retention_unoverridable: \
         true\nsignature_enforcement:\n  enable: false\n  trusted_keys: []\n  \
         require_post_quantum: true\n"
    )
    .expect("policy cache");
    Env::write_system_config(
        "max_delta_steps: 5\nkernel_retention: 2\npolicy:\n  \
         signature_enforcement:\n    enable: true\n    trusted_keys: [a]\n"
    );
    config::write_user_config(&types::Config {
        max_delta_steps: 9,
        kernel_retention: 7,
        ..Default::default()
    })
    .expect("user config");

    let merged = config::read_config().expect("config");
    let enforcement = merged
        .policy
        .signature_enforcement
        .expect("signature enforcement");
    assert!(enforcement.enable);
    assert!(
        enforcement.require_post_quantum,
        "the remote policy's post-quantum requirement must survive the merge"
    );
    assert_eq!(merged.max_delta_steps, 5, "locked by the remote policy");
    assert_eq!(merged.kernel_retention, 2, "locked by the remote policy");
}

#[test]
fn configured_package_managers_are_honoured() {
    let _env = Env::new(true);
    config::write_user_config(&types::Config {
        package_managers: Some(vec!["apt".to_string()]),
        native_package_manager: Some("pacman".to_string()),
        ..Default::default()
    })
    .expect("user config");

    assert!(config::package_manager_allowed("apt"));
    assert!(config::package_manager_allowed("apt-get"), "same manager");
    assert!(!config::package_manager_allowed("brew"));
    assert_eq!(config::native_package_manager().as_deref(), Some("pacman"));

    config::write_user_config(&types::Config::default()).expect("config");
    assert!(
        config::package_manager_allowed("brew"),
        "without a configured list every manager may be used"
    );
}

#[test]
fn sync_records_detected_package_managers_outside_the_user_config() {
    let env = Env::new(true);
    config::write_user_config(&types::Config {
        package_managers: Some(vec!["custom-pm".to_string()]),
        ..Default::default()
    })
    .expect("user config");

    // Detection on (`no_pm` false); no registry is configured that could
    // reach the network: the default is a local one.
    let local = env.path().join("local-reg");
    make_registry(&local, "localreg", &[]);
    let mut cfg = config::read_user_config().expect("config");
    cfg.default_registry = Some(registry("localreg", &local));
    config::write_user_config(&cfg).expect("config");

    zoi_sync::run(false, false, false, false, None).expect("sync");

    let after = config::read_user_config().expect("config");
    assert_eq!(
        after.package_managers,
        Some(vec!["custom-pm".to_string()]),
        "a configured list is not overwritten by detection"
    );
}

#[test]
fn official_registry_set_by_url_keeps_its_authorities() {
    let _env = Env::new(true);
    let Some(set) = zoi_core::builtin::registry::get_set().expect("builtins")
    else {
        return;
    };
    // What `zoi sync set <url>` stores: the URL, no authorities.
    write_user_default(types::Registry {
        handle: String::new(),
        url: format!("{}/", set.git.trim_end_matches('/')),
        ..Default::default()
    });

    let merged = config::read_config().expect("config");
    let default = merged.default_registry.expect("default registry");
    let builtin = config::get_builtin_authorities();
    if builtin.is_empty() {
        assert!(default.authorities.is_none());
    } else {
        let authorities = default.authorities.expect("authorities");
        for key in builtin {
            assert!(authorities.contains(&key), "missing authority {key}");
        }
    }
}

/// Runs git with `args` in `dir`, returning its trimmed standard output.
fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .expect("git should run");
    assert!(output.status.success(), "git {args:?} failed");
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

#[test]
fn local_sync_does_not_move_a_local_registry_checkout() {
    let env = Env::new(true);
    let checkout: PathBuf = env.path().join("checkout");
    make_registry(&checkout, "localreg", &[("core", "a", "1.0.0")]);
    git(&checkout, &["init", "-q", "-b", "main"]);
    git(&checkout, &["config", "user.email", "test@example.com"]);
    git(&checkout, &["config", "user.name", "Test"]);
    git(&checkout, &["config", "commit.gpgsign", "false"]);
    git(&checkout, &["add", "."]);
    git(&checkout, &["commit", "-q", "-m", "first"]);
    let first = git(&checkout, &["rev-parse", "HEAD"]);
    make_registry(&checkout, "localreg", &[("core", "a", "2.0.0")]);
    git(&checkout, &["commit", "-q", "-am", "second"]);
    let second = git(&checkout, &["rev-parse", "HEAD"]);

    let work = env.path().join("work");
    fs::write(
        work.join("zoi.lua"),
        format!(
            "project({{ name = 'demo' }})\nregistries({{ localreg = {{ url = \
             '{}', revision = '{first}' }} }})\n",
            checkout.display()
        )
    )
    .expect("zoi.lua");

    zoi_sync::run_local(false, false, false, false).expect("local sync");

    assert_eq!(
        git(&checkout, &["rev-parse", "HEAD"]),
        second,
        "the user's checkout must stay where it was"
    );
    let synced = zoi_core::utils::get_db_base_dir(types::Scope::Project)
        .expect("project db");
    let synced = zoi_core::sysroot::apply_sysroot(synced).join("localreg");
    assert!(!synced.is_symlink(), "the registry is copied, not linked");
    assert_eq!(git(&synced, &["rev-parse", "HEAD"]), first);
}
