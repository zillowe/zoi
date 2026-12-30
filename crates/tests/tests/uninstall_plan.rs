//! What an uninstall takes along, what it leaves and in which order: split
//! packages, collections, dependency cycles, packages a configuration no
//! longer lists, and the directories left empty.

use std::fs;
use std::path::{Path, PathBuf};

use tempfile::tempdir;
use zoi::cli::InstallScope;
use zoi::pkg::uninstall::plan::Installed;
use zoi::pkg::{local, resolve, types};
use zoi::{Scope, cmd};

mod common;

/// Points every directory Zoi uses into `root`.
fn isolate(ctx: &mut common::TestContextGuard, root: &Path) {
    ctx.set_env_var("HOME", root);
    ctx.set_env_var("XDG_DATA_HOME", root.join(".local/share"));
    ctx.set_env_var("XDG_STATE_HOME", root.join(".local/state"));
    ctx.set_env_var("XDG_CONFIG_HOME", root.join(".config"));
    ctx.set_env_var("XDG_CACHE_HOME", root.join(".cache"));
    ctx.set_env_var("ZOI_DB_DIR", root.join("db"));
    ctx.set_env_var("ZOI_TEST_SKIP_SERVICE_COMMANDS", "1");
    common::TestContextGuard::set_sysroot(root.to_path_buf());
    common::TestContextGuard::set_offline(true);
    common::TestContextGuard::set_pkg_dirs(Vec::new());
}

/// The manifest of `id` (`name[:sub]`) 1.0.0, needing `deps`.
fn manifest(
    id: &str,
    scope: Scope,
    explicit: bool,
    deps: &[&str]
) -> types::InstallManifest {
    let (name, sub) = id
        .split_once(':')
        .map_or((id, None), |(name, sub)| (name, Some(sub)));
    let mut manifest: types::InstallManifest =
        serde_json::from_value(serde_json::json!({
            "name": name,
            "version": "1.0.0",
            "sub_package": sub,
            "repo": "core",
            "registry_handle": "local",
            "scope": "user",
            "reason": "Direct",
            "package_type": "package",
            "description": "",
            "platform": "linux-amd64",
            "installed_files": []
        }))
        .expect("manifest");
    manifest.scope = scope;
    if !explicit {
        manifest.reason = types::InstallReason::Dependency {
            parent: "#local@core/some-parent@1.0.0".to_string()
        };
    }
    manifest.installed_dependencies = deps
        .iter()
        .map(|dep| format!("zoi:#local@core/{dep}@1.0.0"))
        .collect();
    manifest
}

/// Installs `manifest`, with a recipe that lists `main` as what the package
/// installs by default, and links it to its dependencies as install does.
fn stage(manifest: &types::InstallManifest, root: &Path) {
    local::write_manifest(manifest).expect("write manifest");
    let kind = match manifest.package_type {
        types::PackageType::Collection => "collection",
        _ => "package"
    };
    let subs = manifest.sub_package.as_ref().map_or_else(String::new, |_| {
        "sub_packages = { \"main\", \"cli\", \"dev\" }, main_subs = { \
         \"main\", \"cli\" },"
            .to_string()
    });
    let source = root.join(format!("{}.pkg.lua", manifest.name));
    fs::write(
        &source,
        format!(
            r#"metadata({{
  name = "{}",
  repo = "core",
  version = "{}",
  description = "test",
  type = "{kind}",
  maintainer = {{ name = "Zoi", email = "zoi@example.com" }},
  types = {{ "source" }},
  {subs}
}})
"#,
            manifest.name, manifest.version
        )
    )
    .expect("write recipe");
    local::persist_package_source(manifest, &source).expect("keep recipe");
    for dep in &manifest.installed_dependencies {
        let source = dep.strip_prefix("zoi:").expect("zoi dependency");
        let request = resolve::parse_source_string(source).expect("source");
        let dir = local::get_package_dir(
            manifest.scope,
            "local",
            "core",
            &request.name
        )
        .expect("package dir");
        local::add_dependent(&dir, &local::installed_manifest_source(manifest))
            .expect("link");
    }
}

/// Installs `id` for the user.
fn user(id: &str, explicit: bool, deps: &[&str], root: &Path) {
    stage(&manifest(id, Scope::User, explicit, deps), root);
}

/// Installs the collection `id` for the user.
fn collection(id: &str, deps: &[&str], root: &Path) {
    let mut manifest = manifest(id, Scope::User, true, deps);
    manifest.package_type = types::PackageType::Collection;
    stage(&manifest, root);
}

/// The names of what is installed in `scope`, sorted.
fn installed(scope: Scope) -> Vec<String> {
    let mut names: Vec<String> = local::get_installed_packages()
        .expect("installed packages")
        .into_iter()
        .filter(|m| m.scope == scope)
        .map(|m| match m.sub_package {
            Some(sub) => format!("{}:{sub}", m.name),
            None => m.name
        })
        .collect();
    names.sort();
    names
}

/// Runs `zoi uninstall --yes --scope user` for `packages`.
fn uninstall(packages: &[&str], keep_deps: bool) -> anyhow::Result<()> {
    cmd::uninstall::args::UninstallArgs {
        packages: packages.iter().map(ToString::to_string).collect(),
        scope: Some(InstallScope::User),
        local: false,
        global: false,
        verbose: false,
        save: false,
        recursive: false,
        keep_deps,
        remove_protected: false,
        dry_run: false,
        explain: false,
        plan_json: false
    }
    .run_with_plugins(true, None)
}

/// Runs `zoi uninstall --yes --scope system <package>`.
fn uninstall_from_system(
    package: &str,
    remove_protected: bool
) -> anyhow::Result<()> {
    let result = cmd::uninstall::args::UninstallArgs {
        packages: vec![package.to_string()],
        scope: Some(InstallScope::System),
        local: false,
        global: false,
        verbose: false,
        save: false,
        recursive: true,
        keep_deps: false,
        remove_protected,
        dry_run: false,
        explain: false,
        plan_json: false
    }
    .run_with_plugins(true, None);
    zoi_uninstall::protected::set_allowed(false);
    result
}

/// Runs `test` in an empty root of its own.
fn in_root(test: impl FnOnce(&Path)) {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let root: PathBuf = tmp.path().to_path_buf();
    isolate(&mut ctx, &root);
    test(&root);
}

#[test]
fn packages_go_in_the_order_they_need_each_other() {
    in_root(|root| {
        user("a-lib", true, &[], root);
        user("b-app", true, &["a-lib"], root);
        uninstall(&["a-lib", "b-app"], false).expect("uninstall");
        assert_eq!(installed(Scope::User), [] as [String; 0]);
    });
}

#[test]
fn a_package_others_need_is_refused_before_anything_changes() {
    in_root(|root| {
        user("lib", true, &[], root);
        user("app", true, &["lib"], root);
        user("other", true, &[], root);
        let error = uninstall(&["other", "lib"], false).expect_err("refused");
        assert!(error.to_string().contains("Nothing was removed"), "{error}");
        assert_eq!(installed(Scope::User), ["app", "lib", "other"]);
    });
}

#[test]
fn a_sub_package_goes_when_only_its_sibling_is_needed() {
    in_root(|root| {
        user("split:main", true, &[], root);
        user("split:dev", true, &["split:main"], root);
        user("app", true, &["split:main"], root);
        // Needed itself, by its sibling and by another package.
        uninstall(&["split:main"], false).expect_err("needed");
        uninstall(&["split:dev"], false).expect("uninstall");
        assert_eq!(installed(Scope::User), ["app", "split:main"]);
    });
}

#[test]
fn the_name_of_a_split_package_stands_for_its_sub_packages_in_the_scope() {
    in_root(|root| {
        user("split:main", true, &[], root);
        user("split:dev", true, &["split:main"], root);
        stage(&manifest("split:cli", Scope::System, true, &[]), root);
        uninstall(&["split"], false).expect("uninstall");
        assert_eq!(installed(Scope::User), [] as [String; 0]);
        assert_eq!(installed(Scope::System), ["split:cli"]);
    });
}

#[test]
fn a_collection_takes_what_it_brought_in_and_nothing_else() {
    in_root(|root| {
        user("brought", false, &["deep"], root);
        user("deep", false, &[], root);
        user("shared", false, &[], root);
        user("chosen", true, &[], root);
        user("app", true, &["shared"], root);
        collection("coll", &["brought", "shared", "chosen"], root);
        uninstall(&["coll"], false).expect("uninstall");
        assert_eq!(installed(Scope::User), ["app", "chosen", "shared"]);
    });
}

#[test]
fn a_collection_leaves_its_packages_with_keep_deps() {
    in_root(|root| {
        user("brought", false, &[], root);
        collection("coll", &["brought"], root);
        uninstall(&["coll"], true).expect("uninstall");
        assert_eq!(installed(Scope::User), ["brought"]);
    });
}

#[test]
fn a_collection_sub_package_leaves_what_its_sibling_brought_in() {
    in_root(|root| {
        user("one", false, &[], root);
        user("two", false, &[], root);
        user("both", false, &[], root);
        collection("coll:main", &["one", "both"], root);
        collection("coll:dev", &["two", "both"], root);
        uninstall(&["coll:dev"], false).expect("uninstall");
        assert_eq!(installed(Scope::User), ["both", "coll:main", "one"]);
        uninstall(&["coll"], false).expect("uninstall");
        assert_eq!(installed(Scope::User), [] as [String; 0]);
    });
}

#[test]
fn dependencies_that_need_each_other_go_together() {
    in_root(|root| {
        user("app", true, &["left"], root);
        user("left", false, &["right"], root);
        user("right", false, &["left"], root);
        uninstall(&["app"], false).expect("uninstall");
        assert_eq!(installed(Scope::User), [] as [String; 0]);
    });
}

#[test]
fn a_dependency_updated_since_still_goes() {
    in_root(|root| {
        let mut lib = manifest("lib", Scope::User, false, &[]);
        lib.version = "2.0.0".to_string();
        stage(&lib, root);
        // Records lib 1.0.0, which was installed at the time.
        user("app", true, &["lib"], root);
        uninstall(&["app"], false).expect("uninstall");
        assert_eq!(installed(Scope::User), [] as [String; 0]);
    });
}

#[test]
fn autoremove_removes_chains_and_cycles_in_one_run() {
    in_root(|root| {
        user("first", false, &["second"], root);
        user("second", false, &["third"], root);
        user("third", false, &["second"], root);
        user("used", false, &[], root);
        user("app", true, &["used"], root);
        cmd::autoremove::run(true, true).expect("dry run");
        assert_eq!(installed(Scope::User).len(), 5);
        cmd::autoremove::run(true, false).expect("autoremove");
        assert_eq!(installed(Scope::User), ["app", "used"]);
    });
}

#[test]
fn a_link_handed_over_by_a_replaced_package_counts() {
    in_root(|root| {
        user("app", true, &["old-name"], root);
        user("new-name", false, &[], root);
        let dir =
            local::get_package_dir(Scope::User, "local", "core", "new-name")
                .expect("package dir");
        local::add_dependent(&dir, "#local@core/app@1.0.0").expect("link");
        local::add_dependent(&dir, "#local@core/gone@1.0.0").expect("link");
        let all = local::get_installed_packages().expect("installed");
        let plan = Installed::new(all).expect("plan");
        let package = manifest("new-name", Scope::User, false, &[]);
        let needed_by: Vec<String> = plan
            .needed_by(&package, &[])
            .into_iter()
            .map(|m| m.name)
            .collect();
        assert_eq!(needed_by, ["app"]);
        assert!(plan.unused().is_empty());
    });
}

#[test]
fn what_system_lua_no_longer_lists_is_removed_completely() {
    in_root(|root| {
        let system = |id: &str, explicit: bool, deps: &[&str]| {
            stage(&manifest(id, Scope::System, explicit, deps), root);
        };
        // An older build of it is still stored: it must not come back.
        let mut old = manifest("dropped", Scope::System, true, &[]);
        old.version = "0.9.0".to_string();
        stage(&old, root);
        system("dropped", true, &["dropped-lib"]);
        system("dropped-lib", false, &[]);
        // `split` in system.lua means what it installs by default.
        system("split:main", true, &[]);
        system("split:cli", true, &[]);
        system("split:dev", true, &[]);
        system("still-needed", true, &[]);
        system("listed", true, &["still-needed"]);
        let config = zoi_system::config::SystemConfig {
            packages: vec!["@core/split".to_string(), "listed".to_string()],
            ..Default::default()
        };
        // A dry run says so first, and touches nothing.
        let before = installed(Scope::System);
        let mut plan = zoi_system::plan::Plan::default();
        cmd::system_plan::add_packages(&config, &mut plan);
        let changes = plan.section(zoi_system::plan::PACKAGES);
        for (kind, name) in [
            (zoi_system::plan::Kind::Remove, "core/dropped 1.0.0"),
            (zoi_system::plan::Kind::Remove, "core/dropped-lib 1.0.0"),
            (zoi_system::plan::Kind::Remove, "core/split:dev 1.0.0"),
            (zoi_system::plan::Kind::Change, "core/still-needed stays")
        ] {
            assert!(
                changes
                    .iter()
                    .any(|c| c.kind == kind && c.text.contains(name)),
                "{name}: {changes:?}"
            );
        }
        let going = zoi_system::plan::Kind::Remove;
        assert_eq!(changes.iter().filter(|c| c.kind == going).count(), 3);
        assert_eq!(installed(Scope::System), before);

        let problems = cmd::system::remove_undeclared_packages(&config);
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(
            installed(Scope::System),
            ["listed", "split:cli", "split:main", "still-needed"]
        );
        // It became a dependency, so the next apply leaves it alone.
        assert!(cmd::system::undeclared_system_packages(&config).is_empty());
    });
}

#[test]
fn directories_left_empty_go_with_the_files() {
    in_root(|root| {
        let mut app = manifest("app", Scope::System, true, &[]);
        let files = [
            "usr/bin/app",
            "usr/share/app/data/one",
            "usr/share/shared/app",
            "etc/app.d/app.conf",
            "opt/app/bin/app"
        ];
        for file in files {
            let path = root.join(file);
            fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
            fs::write(&path, "x").expect("write");
        }
        fs::write(root.join("usr/share/shared/other"), "x").expect("write");
        app.installed_files =
            files.iter().map(|f| format!("${{usrroot}}/{f}")).collect();
        stage(&app, root);
        zoi::pkg::uninstall::run("app", Some(Scope::System), true, true, false)
            .expect("uninstall");
        assert!(!root.join("usr/share/app").exists());
        assert!(!root.join("opt/app").exists());
        assert!(root.join("opt").is_dir());
        assert!(root.join("usr/bin").is_dir());
        assert!(root.join("usr/share/shared/other").exists());
        // An empty directory in /etc may be there on purpose.
        assert!(root.join("etc/app.d").is_dir());
    });
}

/// What its recipe protects and the configuration names is not removed by `-y`,
/// not on the side either, and what it needs stays with it.
#[test]
fn a_protected_package_only_goes_when_someone_insists() {
    use zoi_core::progress::Code;

    in_root(|root| {
        let write = |file: &str, content: &str| {
            let path = root.join(file);
            fs::create_dir_all(path.parent().expect("a directory"))
                .expect("mkdir");
            fs::write(path, content).expect("write");
        };
        let config =
            zoi_core::utils::get_system_config_dir().join("config.yaml");
        let config = config.to_str().expect("a path");
        let system = |id: &str, explicit: bool, deps: &[&str]| {
            stage(&manifest(id, Scope::System, explicit, deps), root);
        };
        system("shell", false, &[]);
        let mut base = manifest("base:main", Scope::System, false, &["shell"]);
        base.protected = true;
        stage(&base, root);
        system("tool", false, &[]);
        system("app", true, &["base:main", "tool"]);
        system("mine", true, &[]);

        uninstall_from_system("app", false).expect("nothing protects it");
        assert_eq!(installed(Scope::System), ["base:main", "mine", "shell"]);
        cmd::autoremove::run(true, false).expect("autoremove");
        assert_eq!(installed(Scope::System), ["base:main", "mine", "shell"]);

        let error = uninstall_from_system("base", false).expect_err("no");
        assert_eq!(Code::of(&error), Some(Code::Protected));
        let error = format!("{error:#}");
        assert!(error.contains("#local@core/base:main"), "{error}");
        assert!(error.contains("--remove-protected"), "{error}");
        assert!(error.contains("zoi unprotect @core/base:main"), "{error}");

        write(config, "protected_packages: ['@core/mine']\n");
        uninstall_from_system("mine", false).expect_err("it is named");
        write(
            config,
            "protected_packages: ['@core/mine']\npolicy: \
             {protected_packages_unoverridable: true}\n"
        );
        uninstall_from_system("mine", true).expect_err("the policy says no");
        assert_eq!(installed(Scope::System), ["base:main", "mine", "shell"]);

        write(config, "{}\n");
        uninstall_from_system("base", true).expect("someone insists");
        assert_eq!(installed(Scope::System), ["mine"]);
    });
}

/// `zoi protect` and `zoi unprotect` with what recipes, the system and the
/// user say.
#[test]
fn whoever_runs_the_system_decides_what_is_protected() {
    use zoi::cmd::protect::{protect, report, unprotect};

    /// The list `key` of what `zoi protect list --json` prints.
    fn listed(key: &str) -> serde_json::Value {
        let report = report().expect("a report");
        report.get(key).cloned().expect("the report has it")
    }
    /// Which packages are protected, by what, and how many they keep.
    fn protected() -> Vec<String> {
        let text = |package: &serde_json::Value, key: &str| {
            package
                .get(key)
                .map(ToString::to_string)
                .unwrap_or_default()
        };
        listed("packages")
            .as_array()
            .expect("a list")
            .iter()
            .map(|package| {
                format!(
                    "{} {} {}",
                    text(package, "name"),
                    text(package, "protected_by"),
                    text(package, "keeps")
                )
                .replace('"', "")
            })
            .collect()
    }
    let names = |list: &[&str]| -> Vec<String> {
        list.iter().map(ToString::to_string).collect()
    };

    in_root(|root| {
        let system = |id: &str, protected: bool, deps: &[&str]| {
            let mut manifest = manifest(id, Scope::System, true, deps);
            manifest.protected = protected;
            stage(&manifest, root);
        };
        system("libc", false, &[]);
        system("shell", false, &["libc"]);
        system("base:main", true, &["shell"]);
        system("app", false, &["base:main"]);
        system("ssh", false, &[]);
        let mut own = manifest("own", Scope::User, true, &[]);
        own.protected = true;
        stage(&own, root);
        assert_eq!(protected(), ["base recipe 2"], "not the user's");

        let file =
            zoi_core::utils::get_system_config_dir().join("config.yaml");
        fs::create_dir_all(file.parent().expect("a directory")).expect("mkdir");
        let text = "# By me.\njobs: 4 # enough\n\n# Last.\nsnapshots: off\n";
        fs::write(&file, text).expect("write");
        let read = || fs::read_to_string(&file).expect("read");

        // The recipe protects `base`: this has nothing to add.
        protect(&names(&["@core/base"])).expect("protected already");
        assert_eq!(read(), text);
        protect(&names(&["ssh", "@core/later"])).expect("protect");
        assert_eq!(
            read(),
            format!(
                "{text}protected_packages:\n- '@core/ssh'\n- '@core/later'\n"
            )
        );
        assert_eq!(protected(), ["base recipe 2", "ssh setting 0"]);
        assert_eq!(listed("not_installed"), serde_json::json!(["@core/later"]));
        uninstall_from_system("ssh", false).expect_err("it is protected");

        // Somebody's word is above that of a recipe, until it is taken back.
        unprotect(&names(&["base"])).expect("unprotect");
        assert_eq!(protected(), ["ssh setting 0"]);
        assert_eq!(listed("unprotected"), serde_json::json!(["@core/base"]));
        protect(&names(&["@core/base"])).expect("protect");
        assert_eq!(protected(), ["base recipe 2", "ssh setting 0"]);
        assert_eq!(listed("unprotected"), serde_json::json!([]));

        unprotect(&names(&["ssh", "later"])).expect("unprotect");
        assert_eq!(read(), text);
        uninstall_from_system("ssh", false).expect("not protected any more");
        let error = unprotect(&names(&["nothing"])).expect_err("no package");
        assert!(error.to_string().contains("not protected"), "{error}");
        unprotect(&names(&["shell"])).expect("it was not");
        assert_eq!(read(), text);
        protect(&names(&["app@1.0"])).expect_err("that is a pin");

        // A user's own list is that user's to change.
        let own = zoi_core::config_settings::path(false).expect("a path");
        fs::create_dir_all(own.parent().expect("a directory")).expect("mkdir");
        fs::write(&own, "protected_packages: ['@core/app']\n").expect("write");
        assert_eq!(protected(), ["app setting 3", "base recipe 2"]);
        unprotect(&names(&["app"])).expect("unprotect");
        assert_eq!(protected(), ["base recipe 2"]);
        assert_eq!(read(), text);

        // The policy is above all of it.
        unprotect(&names(&["base"])).expect("unprotect");
        let policy = "policy:\n  protected_packages_unoverridable: true\n";
        fs::write(&file, format!("{}{policy}", read())).expect("write");
        assert_eq!(protected(), ["base recipe 2"]);
        let error = unprotect(&names(&["app"])).expect_err("the policy");
        assert!(error.to_string().contains("policy"), "{error}");
    });
}

/// Zoi itself is only removed by saying so.
#[test]
fn zoi_cannot_be_unprotected() {
    in_root(|root| {
        let mut zoi = manifest("zoi", Scope::System, true, &[]);
        zoi.installed_files = vec!["${usrroot}/usr/bin/zoi".to_string()].into();
        stage(&zoi, root);
        let error = zoi::cmd::protect::unprotect(&["zoi".to_string()])
            .expect_err("no")
            .to_string();
        assert!(error.contains("--remove-protected"), "{error}");
        let file =
            zoi_core::utils::get_system_config_dir().join("config.yaml");
        assert!(!file.exists());
    });
}
