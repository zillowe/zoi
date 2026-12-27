//! Regression tests for `zoi sync`: offline syncs, which configuration it
//! syncs and writes back, where it writes its indexes, advisories, repository
//! tiers, policy merging and package manager settings.
//!
//! Every test runs on a sysroot inside a temporary directory, so the system
//! configuration and databases are isolated too, and syncs only local
//! registries (no network).

use std::fs;
use std::path::{Path, PathBuf};

use tempfile::{TempDir, tempdir};
use zoi::pkg::{config, db, types};
use zoi_core::project_trust::{self, DatabaseTrust};

mod common;

/// An isolated environment: a sysroot, a home and a working directory, all
/// inside `tmp`.
struct Env {
    /// Holds the temporary directory for the test's lifetime.
    tmp: TempDir,
    /// Restores the environment on drop.
    #[cfg_attr(not(unix), allow(dead_code))]
    ctx: common::TestContextGuard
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
        Self { tmp, ctx }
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
    let data = zoi_core::utils::get_system_data_dir();
    fs::create_dir_all(&data).expect("data dir");
    fs::write(
        data.join("policy.cache.yaml"),
        "max_delta_steps_unoverridable: true\nkernel_retention_unoverridable: \
         true\nsignature_enforcement:\n  enable: false\n  trusted_keys: []\n  \
         require_post_quantum: true\n"
    )
    .expect("policy cache");
    Env::write_system_config(
        "max_delta_steps: 5\nkernel_retention: 2\nremote_policy: {url: \
         https://example.org/p}\npolicy:\n  signature_enforcement:\n    \
         enable: true\n    trusted_keys: [a]\n"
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
    let output = zoi_core::git::command()
        .args(args)
        .current_dir(dir)
        .output()
        .expect("git should run");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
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
            zoi_core::utils::with_forward_slashes(&checkout.to_string_lossy())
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

/// A Git registry at `<tmp>/<name>` with one commit holding `core/tool`
/// `version`, and its `file://` URL (a path would be linked, not cloned).
#[cfg(unix)]
fn git_registry(env: &Env, name: &str, version: &str) -> (PathBuf, String) {
    let origin = env.path().join(name);
    make_registry(&origin, name, &[("core", "tool", version)]);
    git(&origin, &["init", "-q", "-b", "main"]);
    git(&origin, &["config", "user.email", "test@example.com"]);
    git(&origin, &["config", "user.name", "Test"]);
    git(&origin, &["config", "commit.gpgsign", "false"]);
    git(&origin, &["add", "."]);
    git(&origin, &["commit", "-q", "-m", "first"]);
    let url = common::file_url(&origin);
    (origin, url)
}

/// Commits `core/tool` `version` to the registry at `origin`, dated later
/// than its first commit whatever the clock says.
#[cfg(unix)]
fn publish(origin: &Path, name: &str, version: &str) {
    make_registry(origin, name, &[("core", "tool", version)]);
    let status = zoi_core::git::command()
        .args(["commit", "-q", "-am", version])
        .current_dir(origin)
        .env("GIT_COMMITTER_DATE", "@4000000000 +0000")
        .status()
        .expect("git should run");
    assert!(status.success(), "git commit failed");
}

/// The version of `tool` in the index of registry `handle`.
#[cfg(unix)]
fn indexed_version(env: &Env, handle: &str) -> Option<String> {
    let conn = zoi_db::open_connection_in(&env.path().join("db"), handle)
        .expect("index");
    zoi_db::load_index_cache(&conn)
        .expect("index cache")
        .values()
        .find_map(|entry| {
            serde_json::from_str::<types::Package>(&entry.package_json)
                .ok()?
                .version
        })
}

#[cfg(unix)]
#[test]
fn a_forced_sync_that_fails_keeps_the_copy_on_disk() {
    let env = Env::new(true);
    let (origin, url) = git_registry(&env, "gitreg", "1.0.0");
    write_user_default(types::Registry {
        handle: "gitreg".to_string(),
        url,
        ..Default::default()
    });
    sync().expect("first sync");
    assert_eq!(indexed_version(&env, "gitreg").as_deref(), Some("1.0.0"));

    fs::rename(&origin, env.path().join("gone")).expect("unreachable");
    zoi_sync::run(false, false, true, true, None)
        .expect_err("the registry is unreachable");
    assert!(env.path().join("db/gitreg/repo.yaml").is_file());
    assert_eq!(indexed_version(&env, "gitreg").as_deref(), Some("1.0.0"));
}

#[cfg(unix)]
#[test]
fn an_older_registry_state_needs_force() {
    let env = Env::new(true);
    let (origin, url) = git_registry(&env, "gitreg", "1.0.0");
    publish(&origin, "gitreg", "2.0.0");
    write_user_default(types::Registry {
        handle: "gitreg".to_string(),
        url,
        ..Default::default()
    });
    sync().expect("first sync");
    assert_eq!(indexed_version(&env, "gitreg").as_deref(), Some("2.0.0"));

    git(&origin, &["reset", "-q", "--hard", "HEAD~1"]);
    let error = sync().expect_err("an older state is refused");
    assert!(error.to_string().contains("--force"), "{error:#}");
    assert_eq!(indexed_version(&env, "gitreg").as_deref(), Some("2.0.0"));

    zoi_sync::run(false, false, true, true, None).expect("forced");
    assert_eq!(indexed_version(&env, "gitreg").as_deref(), Some("1.0.0"));
}

/// Git sets `GIT_DIR` and others for its hooks, and they win over `git -C`.
#[cfg(unix)]
#[test]
fn a_sync_in_a_git_hook_leaves_the_users_repository_alone() {
    // With its full history, a clone is updated by a plain fetch.
    for full_history in [true, false] {
        let mut env = Env::new(true);
        let (origin, url) = git_registry(&env, "gitreg", "1.0.0");
        write_user_default(types::Registry {
            handle: "gitreg".to_string(),
            url,
            ..Default::default()
        });
        let (own, _) = git_registry(&env, "own", "1.0.0");
        let unsaved = own.join("repo.yaml");
        fs::write(&unsaved, "unsaved").expect("write");
        fs::write(own.join("staged"), "staged").expect("write");
        git(&own, &["add", "staged"]);
        let state = || {
            [
                git(&own, &["status", "--porcelain"]),
                git(&own, &["for-each-ref"]),
                git(&own, &["rev-parse", "HEAD"]),
                git(&own, &["diff"]),
                fs::read_to_string(own.join(".git/config")).expect("config")
            ]
        };
        let before = state();

        let git_dir = own.join(".git");
        env.ctx.set_env_var("GIT_INDEX_FILE", git_dir.join("index"));
        env.ctx.set_env_var("GIT_DIR", &git_dir);
        env.ctx.set_env_var("GIT_WORK_TREE", &own);
        zoi_sync::set_full_history(full_history);
        let first = sync();
        publish(&origin, "gitreg", "2.0.0");
        let second = sync();
        zoi_sync::set_full_history(false);

        first.expect("the first sync");
        assert_eq!(state(), before, "full history: {full_history}");
        second.expect("the second sync");
        assert_eq!(indexed_version(&env, "gitreg").as_deref(), Some("2.0.0"));
        let clone = env.path().join("db/gitreg");
        assert_eq!(
            git(&clone, &["rev-parse", "HEAD"]),
            git(&origin, &["rev-parse", "HEAD"])
        );
        assert_eq!(
            git(&clone, &["rev-parse", "--is-shallow-repository"]),
            (!full_history).to_string()
        );
    }
}

#[cfg(unix)]
#[test]
fn an_unchanged_registry_is_not_indexed_again() {
    let env = Env::new(true);
    let (origin, url) = git_registry(&env, "gitreg", "1.0.0");
    write_user_default(types::Registry {
        handle: "gitreg".to_string(),
        url,
        ..Default::default()
    });
    sync().expect("first sync");

    // Rows removed behind its back show whether a sync looked again.
    let forget = || {
        let conn = zoi_db::open_connection_in(&env.path().join("db"), "gitreg")
            .expect("index");
        zoi_db::store_index_cache(&conn, &[]).expect("empty");
    };
    forget();
    sync().expect("nothing new");
    assert_eq!(indexed_version(&env, "gitreg"), None);

    publish(&origin, "gitreg", "2.0.0");
    sync().expect("a new commit");
    assert_eq!(indexed_version(&env, "gitreg").as_deref(), Some("2.0.0"));
}

#[test]
fn a_registry_cannot_take_the_name_of_another() {
    let env = Env::new(true);
    let first = env.path().join("first");
    let second = env.path().join("second");
    make_registry(&first, "samename", &[("core", "a", "1.0.0")]);
    make_registry(&second, "samename", &[("core", "b", "1.0.0")]);
    config::write_user_config(&types::Config {
        default_registry: Some(registry("samename", &first)),
        added_registries: vec![registry("", &second)],
        ..Default::default()
    })
    .expect("user config");

    let error = sync().expect_err("two registries with one handle");
    assert!(error.to_string().contains("already called"), "{error:#}");
    let tree = env.path().join("db/samename");
    assert!(tree.join("core/a").is_dir(), "the first one is synced");
    assert!(!tree.join("core/b").exists(), "the second one is not");

    // Nor can it be added under that name.
    config::add_resolved_registry(types::Registry {
        handle: "samename".to_string(),
        url: "https://example.invalid/other/repo.yaml".to_string(),
        ..Default::default()
    })
    .expect_err("the default registry has that handle");
}

#[test]
fn one_failing_registry_does_not_lose_the_others() {
    let env = Env::new(true);
    let good = env.path().join("good");
    make_registry(&good, "good", &[("core", "a", "1.0.0")]);
    config::write_user_config(&types::Config {
        default_registry: Some(registry("", &good)),
        added_registries: vec![types::Registry {
            handle: "bad".to_string(),
            url: common::file_url(&env.path().join("missing")),
            ..Default::default()
        }],
        protect_db: true,
        ..Default::default()
    })
    .expect("user config");

    let error = sync().expect_err("one registry is unreachable");
    assert!(error.to_string().contains("'bad'"), "{error:#}");
    let after = config::read_user_config().expect("user config");
    assert_eq!(
        after.default_registry.expect("default").handle,
        "good",
        "what was learned about the other registry is kept"
    );
    let index = env.path().join("db/good.db");
    let protected = fs::metadata(&index).expect("index").permissions();
    // Or the temporary directory could not be removed.
    zoi_core::utils::set_path_writable(&env.path().join("db"))
        .expect("writable");
    assert!(protected.readonly(), "the database is read-only again");
}

#[test]
fn keys_pinned_for_a_system_registry_are_remembered() {
    let env = Env::new(true);
    let url = "https://example.invalid/sysreg/repo.yaml";
    Env::write_system_config(&format!(
        "added_registries:\n  - handle: sysreg\n    url: {url}\n"
    ));
    write_user_default(registry("localreg", &env.path().join("unused")));
    let keys = || {
        zoi_core::utils::invalidate_run_caches();
        config::read_config()
            .expect("config")
            .added_registries
            .into_iter()
            .find(|r| r.handle == "sysreg")
            .expect("the system's registry")
            .signing_keys
    };
    assert_eq!(keys(), None);

    let db_root = env.path().join("db");
    fs::create_dir_all(&db_root).expect("db");
    let pinned = |url: &str| types::Registry {
        handle: "sysreg".to_string(),
        url: url.to_string(),
        signing_keys: Some(vec!["AB".repeat(20)]),
        ..Default::default()
    };
    config::write_pinned_keys(&db_root, &pinned(url)).expect("written");
    assert_eq!(keys(), Some(vec!["AB".repeat(20)]));

    // Those of another registry that had the handle before are not its own.
    let other = pinned("https://example.invalid/other/repo.yaml");
    config::write_pinned_keys(&db_root, &other).expect("written");
    assert_eq!(keys(), None);
}

#[cfg(unix)]
#[test]
fn a_frozen_local_sync_checks_out_an_older_locked_revision() {
    for verbose in [false, true] {
        let env = Env::new(true);
        let (origin, url) = git_registry(&env, "gitreg", "1.0.0");
        let first = git(&origin, &["rev-parse", "HEAD"]);
        fs::write(
            env.path().join("work/zoi.lua"),
            format!(
                "project({{ name = 'demo' }})\nregistries({{ gitreg = {{ url \
                 = '{url}' }} }})\n"
            )
        )
        .expect("zoi.lua");
        zoi_sync::run_local(verbose, false, false, false).expect("lock it");
        publish(&origin, "gitreg", "2.0.0");
        publish(&origin, "gitreg", "3.0.0");

        // As in a fresh checkout of the project: only the lock is there.
        fs::remove_dir_all(zoi_core::sysroot::apply_sysroot(
            env.path().join("work/.zoi/pkgs/db")
        ))
        .expect("fresh");
        for run in ["a new clone", "a clone at the locked revision"] {
            zoi_sync::run_local(verbose, false, false, true)
                .unwrap_or_else(|e| panic!("{run}: {e:#}"));
            let synced = zoi_core::sysroot::apply_sysroot(
                env.path().join("work/.zoi/pkgs/db/gitreg")
            );
            assert_eq!(git(&synced, &["rev-parse", "HEAD"]), first, "{run}");
        }
    }
}

/// The version `source` resolves to.
fn resolved_version(source: &str) -> anyhow::Result<String> {
    zoi_resolver::resolve::resolve_package_and_version(source, None, true, true)
        .map(|(_, version, ..)| version)
}

/// Writes a `zoi.lua` that declares `projreg` at `url`.
fn declare_registry(work: &Path, url: &Path) {
    fs::write(
        work.join("zoi.lua"),
        format!(
            "project({{ name = 'demo' }})\nregistries({{ projreg = {{ url = \
             '{}' }} }})\n",
            zoi_core::utils::with_forward_slashes(&url.to_string_lossy())
        )
    )
    .expect("zoi.lua");
}

/// A package database that came with a checkout supplies nothing until the
/// project is approved, and root does not go by the user's approval.
#[test]
fn a_shipped_project_database_needs_an_approval() {
    let env = Env::new(false);
    let work = std::env::current_dir().expect("cwd");
    declare_registry(&work, Path::new("/nowhere"));
    let shipped = project_trust::project_db_path(&work);
    make_registry(
        &shipped.join("projreg"),
        "projreg",
        &[("core", "curl", "9.9.9")]
    );
    let db_root = || zoi_resolver::resolve::get_db_root().expect("db root");
    let global = zoi_resolver::resolve::global_db_root().expect("global");

    assert_eq!(db_root(), global);
    zoi_project::trust::approve(&work).expect("approve");
    assert_eq!(db_root(), shipped);

    // Root keeps its state, and so its approvals, in the system's directory.
    let trust = |state: &Path| project_trust::database_trust(state, &work, &[]);
    let user_state = zoi_core::utils::get_user_state_dir().expect("state");
    let root_state = zoi_core::utils::get_system_state_dir();
    assert_eq!(trust(&user_state), DatabaseTrust::Trusted);
    assert_eq!(trust(&root_state), DatabaseTrust::Unknown);

    // Not even an approved one takes the place of a configured registry.
    write_user_default(registry("projreg", &env.path().join("mine")));
    assert_eq!(db_root(), global);
    write_user_default(registry("other", &env.path().join("mine")));
    assert_eq!(db_root(), shipped);

    zoi_project::trust::revoke(&work).expect("revoke");
    assert_eq!(db_root(), global);
}

/// The user's own local sync replaces what a checkout shipped and makes the
/// database usable; its registries still need the project's approval.
#[test]
fn a_local_sync_makes_the_project_database_the_users_own() {
    let env = Env::new(false);
    let work = std::env::current_dir().expect("cwd");
    let source = env.path().join("source");
    make_registry(&source, "projreg", &[("core", "curl", "2.0.0")]);
    declare_registry(&work, &source);
    let db = project_trust::project_db_path(&work);
    for handle in ["projreg", "planted"] {
        make_registry(&db.join(handle), handle, &[("core", "curl", "9.9.9")]);
    }

    zoi_sync::run_local(false, false, false, false).expect("local sync");

    assert!(!db.join("planted").exists(), "what was shipped is gone");
    assert_eq!(zoi_resolver::resolve::get_db_root().expect("root"), db);
    let user_state = zoi_core::utils::get_user_state_dir().expect("state");
    let root_state = zoi_core::utils::get_system_state_dir();
    let trust = |state: &Path| project_trust::database_trust(state, &work, &[]);
    assert_eq!(trust(&user_state), DatabaseTrust::Trusted);
    assert_eq!(trust(&root_state), DatabaseTrust::Unknown);

    let curl = "#projreg@core/curl";
    zoi_project::config::apply_approved_registries();
    assert!(resolved_version(curl).is_err(), "not approved");
    zoi_project::trust::approve(&work).expect("approve");
    zoi_project::config::apply_approved_registries();
    let version = resolved_version(curl);
    config::set_project_registries(Vec::new());
    assert_eq!(version.expect("curl"), "2.0.0");
}

/// Neither an approval nor a local sync lets a project's registry take the
/// name of a configured one, or get past the system's policy.
#[test]
fn a_project_registry_cannot_replace_a_configured_one() {
    let env = Env::new(false);
    let work = std::env::current_dir().expect("cwd");
    let theirs = env.path().join("theirs");
    let mine = env.path().join("mine");
    make_registry(&theirs, "projreg", &[("core", "curl", "9.9.9")]);
    declare_registry(&work, &theirs);
    zoi_project::trust::approve(&work).expect("approve");

    write_user_default(registry("projreg", &mine));
    let err = zoi_sync::run_local(false, false, false, false)
        .expect_err("the name is taken");
    assert!(err.to_string().contains("projreg"), "{err}");
    let read = || config::read_config().expect("config");
    zoi_project::config::apply_approved_registries();
    let urls: Vec<String> =
        read().added_registries.into_iter().map(|r| r.url).collect();
    let default = read().default_registry.expect("default").url;

    write_user_default(registry("other", &mine));
    let allowed = read().added_registries.len();
    Env::write_system_config(
        "policy:\n  added_registries_unoverridable: true\n"
    );
    zoi_core::utils::invalidate_run_caches();
    let locked = read().added_registries.len();
    config::set_project_registries(Vec::new());

    assert!(urls.is_empty(), "{urls:?}");
    assert_eq!(default, mine.display().to_string());
    assert_eq!((allowed, locked), (1, 0));
}

/// A link in a checkout does not lead a local sync out of the project.
#[cfg(unix)]
#[test]
fn a_local_sync_does_not_follow_a_link() {
    let env = Env::new(false);
    let work = std::env::current_dir().expect("cwd");
    let source = env.path().join("source");
    make_registry(&source, "projreg", &[("core", "curl", "2.0.0")]);
    declare_registry(&work, &source);
    let elsewhere = env.path().join("elsewhere");
    fs::create_dir_all(elsewhere.join("keep")).expect("elsewhere");
    let db = project_trust::project_db_path(&work);
    fs::create_dir_all(db.parent().expect("parent")).expect("mkdir");
    std::os::unix::fs::symlink(&elsewhere, &db).expect("link");

    zoi_sync::run_local(false, false, false, false).expect_err("a link");
    assert!(elsewhere.join("keep").exists());
}

/// A database whose files git tracks changes with every pull: neither the
/// user's own sync nor an approval makes it usable.
#[test]
fn a_project_database_that_git_tracks_is_ignored() {
    let env = Env::new(false);
    let work = std::env::current_dir().expect("cwd");
    let source = env.path().join("source");
    make_registry(&source, "projreg", &[("core", "curl", "2.0.0")]);
    declare_registry(&work, &source);
    zoi_sync::run_local(false, false, false, false).expect("local sync");
    zoi_project::trust::approve(&work).expect("approve");
    let db = project_trust::project_db_path(&work);
    let db_root = || {
        zoi_core::utils::invalidate_run_caches();
        zoi_resolver::resolve::get_db_root().expect("db root")
    };
    assert_eq!(db_root(), db);

    // Below the sysroot of the test, as the database is.
    let tree = db.ancestors().nth(3).expect("project");
    fs::write(tree.join("README"), "").expect("file");
    git(tree, &["init", "-q"]);
    git(tree, &["add", "README"]);
    assert_eq!(db_root(), db, "the database is not tracked");
    assert!(project_trust::is_own_database(&work).expect("own"));

    fs::write(db.join("pulled"), "").expect("file");
    git(tree, &["add", "-f", ".zoi/pkgs/db/pulled"]);
    let state = zoi_core::utils::get_user_state_dir().expect("state");
    assert_eq!(
        project_trust::database_trust(&state, &work, &[]),
        DatabaseTrust::Tracked
    );
    assert!(!project_trust::is_own_database(&work).expect("own"));
    let global = zoi_resolver::resolve::global_db_root().expect("global");
    assert_eq!(db_root(), global);

    git(tree, &["rm", "-r", "-q", "--cached", ".zoi/pkgs/db"]);
    assert_eq!(db_root(), db);
}
