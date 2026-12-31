//! `zoi update --all`, `zoi downgrade` and project installs against a
//! registry whose archives are in the archive cache: an update changes
//! nothing unless every package can be updated, replacements that fail do
//! not stop the others, and a project install only replaces an installed
//! package with `--frozen`.

use std::fs;
use std::path::{Path, PathBuf};

use tempfile::{TempDir, tempdir};
use zoi::cli::InstallScope;
use zoi::pkg::{config, local, plugin, resolve, transaction, types};
use zoi::{cmd, project};
use zoi_core::types::Scope;

mod common;

/// The registry of these tests.
const REGISTRY: &str = "testreg";

/// A registry with its archives, in an isolated home. Zoi is offline: an
/// archive that is not in the cache cannot be downloaded.
struct Fixture {
    /// Keeps the environment of the test.
    ctx: common::TestContextGuard,
    /// The home, sysroot and registry.
    tmp: TempDir
}

impl Fixture {
    /// An empty registry. With `hashes` it publishes the checksum of each
    /// archive.
    fn new(hashes: bool) -> Self {
        let mut ctx = common::TestContextGuard::acquire();
        let tmp = tempdir().expect("tempdir");
        let root = tmp.path();
        ctx.set_env_var("HOME", root);
        ctx.set_env_var("ZOI_DB_DIR", root.join("db"));
        ctx.set_env_var("ZOI_TEST_SKIP_SERVICE_COMMANDS", "1");
        ctx.set_current_dir(root);
        common::TestContextGuard::set_sysroot(root.to_path_buf());
        common::TestContextGuard::set_offline(true);
        common::TestContextGuard::set_pkg_dirs(Vec::new());
        zoi_core::frozen::set_frozen(false);
        config::write_user_config(&types::Config {
            default_registry: Some(types::Registry {
                handle: REGISTRY.to_string(),
                url: "https://example.invalid/testreg.git".to_string(),
                name: None,
                description: None,
                advisory_prefix: None,
                authorities: None,
                signing_keys: None
            }),
            repos: vec!["core".to_string()],
            ..Default::default()
        })
        .expect("config");

        let url =
            "https://example.invalid/{name}-{full_version}-{platform}.zpa";
        let hash = if hashes {
            format!("    hash: \"{url}.hash\"\n")
        } else {
            String::new()
        };
        let registry = root.join("db").join(REGISTRY);
        fs::create_dir_all(&registry).expect("registry");
        fs::write(
            registry.join("repo.yaml"),
            format!(
                "name: {REGISTRY}\nhandle: {REGISTRY}\ndescription: \
                 test\npkg:\n  - type: main\n    url: \"{url}\"\n{hash}"
            )
        )
        .expect("repo.yaml");
        Self { ctx, tmp }
    }

    /// Publishes `name` at `version`: its recipe, with the metadata fields
    /// `fields` and the dependencies `deps`, and its entry in the index.
    fn publish(&self, name: &str, version: &str, fields: &str, deps: &[&str]) {
        let dir = self
            .tmp
            .path()
            .join("db")
            .join(REGISTRY)
            .join("core")
            .join(name);
        fs::create_dir_all(&dir).expect("package directory");
        let path = dir.join(format!("{name}.pkg.lua"));
        fs::write(&path, recipe(name, version, fields, deps)).expect("recipe");
        let pkg = zoi_lua::parser::parse_lua_package(
            path.to_str().expect("utf-8"),
            None,
            Some(Scope::User),
            true
        )
        .expect("the recipe parses");
        let conn = zoi_db::open_connection(REGISTRY).expect("index");
        zoi_db::update_package(&conn, &pkg, REGISTRY, None, None, None)
            .expect("index entry");
    }

    /// Puts the archive of `name` at `version` into the archive cache and
    /// returns its path.
    fn cache_archive(name: &str, version: &str) -> PathBuf {
        let platform = zoi_core::utils::get_platform().expect("platform");
        let cache = zoi_core::cache::get_archive_cache_root().expect("cache");
        fs::create_dir_all(&cache).expect("cache directory");
        let archive = cache.join(format!("{name}-{version}-1-{platform}.zpa"));
        write_archive(&archive, name, version);
        archive
    }

    /// Publishes `hash` as the checksum of the archive of `name`.
    fn publish_hash(name: &str, hash: &str) {
        let conn = zoi_db::open_connection(REGISTRY).expect("index");
        let changed = conn
            .execute(
                "UPDATE packages SET archive_hash = ?1 WHERE name = ?2",
                [hash, name]
            )
            .expect("hash");
        assert_eq!(changed, 1, "{name} is in the index");
    }

    /// Publishes 2.0.0 of `name`, with its archive and checksum.
    fn publish_update(&self, name: &str) {
        self.publish(name, "2.0.0", "", &[]);
        let archive = Self::cache_archive(name, "2.0.0");
        Self::publish_hash(name, &checksum(&archive));
    }

    /// Publishes 2.0.0 of `name`, whose recipe has the metadata fields
    /// `fields` and which installs `files` (destination and content).
    fn publish_files(&self, name: &str, fields: &str, files: &[(&str, &str)]) {
        self.publish(name, "2.0.0", fields, &[]);
        let archive = Self::cache_archive(name, "2.0.0");
        write_archive_of(&archive, name, "2.0.0", fields, files);
        Self::publish_hash(name, &checksum(&archive));
    }

    /// Publishes `name` at 2.0.0, which needs `deps`, with its archive and
    /// checksum.
    fn publish_with_deps(&self, name: &str, deps: &[&str]) {
        self.publish(name, "2.0.0", "", deps);
        let archive = Self::cache_archive(name, "2.0.0");
        Self::publish_hash(name, &checksum(&archive));
    }

    /// Has the index list `files` for `name`, as a registry does.
    fn list_files(name: &str, files: &[&str]) {
        let conn = zoi_db::open_connection(REGISTRY).expect("index");
        let id = conn
            .query_row(
                "SELECT id FROM packages WHERE name = ?1",
                [name],
                |row| row.get(0)
            )
            .expect("a package of the index");
        let files: Vec<String> =
            files.iter().map(ToString::to_string).collect();
        zoi_db::index_package_files(&conn, id, &files).expect("file list");
    }

    /// Gives the registry a trusted key, which its archives have to be
    /// signed with from now on, and returns the file of its secret part.
    fn trust_a_key(&self) -> PathBuf {
        use zoi_core::pgp;
        use zoi_core::pgp::sequoia_openpgp::cert::CertBuilder;
        use zoi_core::pgp::sequoia_openpgp::serialize::SerializeInto;

        let (cert, _) = CertBuilder::general_purpose(["registry@test"])
            .generate()
            .expect("certificate");
        let public = cert.armored().to_vec().expect("public key");
        let secret = cert.as_tsk().armored().to_vec().expect("secret key");
        pgp::add_key_from_bytes(&public, "registry", true).expect("keyring");
        let mut config = config::read_user_config().expect("config");
        if let Some(registry) = &mut config.default_registry {
            registry.authorities = Some(vec![cert.fingerprint().to_hex()]);
        }
        config::write_user_config(&config).expect("config");
        let key = self.tmp.path().join("registry.key");
        fs::write(&key, secret).expect("write the key");
        key
    }

    /// Records `name` as installed at 1.0.0 for the user, with `files`
    /// (destination and content), which are written.
    fn installed_with(&self, name: &str, files: &[(&str, &str)]) {
        let mut manifest = self.installed(name, "1.0.0", Scope::User);
        for (dest, content) in files {
            manifest.installed_files.push((*dest).to_string());
            write_at(dest, content);
        }
        local::write_manifest(&manifest).expect("write manifest");
    }

    /// Records `name` as installed at `version` in `scope`.
    fn installed(
        &self,
        name: &str,
        version: &str,
        scope: Scope
    ) -> types::InstallManifest {
        let manifest: types::InstallManifest =
            serde_json::from_value(serde_json::json!({
                "name": name,
                "version": version,
                "repo": "core",
                "repo_type": "official",
                "registry_handle": REGISTRY,
                "scope": scope,
                "reason": "Direct",
                "package_type": "package",
                "platform":
                    zoi_core::utils::get_platform().expect("platform"),
                "installed_files": []
            }))
            .expect("manifest");
        local::write_manifest(&manifest).expect("write manifest");
        let source = self.tmp.path().join(format!("{name}-{version}.pkg.lua"));
        fs::write(&source, recipe(name, version, "", &[])).expect("recipe");
        local::persist_package_source(&manifest, &source).expect("persist");
        manifest
    }

    /// Records `name` as installed at 1.0.0 for the user, who asked for it if
    /// `is_direct`, and links it to `deps`, which it needs. The registry has
    /// that version, with its archive.
    fn installed_needing(
        &self,
        name: &str,
        is_direct: bool,
        deps: &[&str]
    ) -> types::InstallManifest {
        let sources: Vec<String> =
            deps.iter().map(|dep| format!("zoi:@core/{dep}")).collect();
        let sources: Vec<&str> = sources.iter().map(String::as_str).collect();
        self.publish(name, "1.0.0", "", &sources);
        let archive = Self::cache_archive(name, "1.0.0");
        Self::publish_hash(name, &checksum(&archive));
        let mut manifest = self.installed(name, "1.0.0", Scope::User);
        if !is_direct {
            manifest.reason = types::InstallReason::Dependency {
                parent: format!("#{REGISTRY}@core/some-parent@1.0.0")
            };
        }
        for dep in deps {
            manifest
                .installed_dependencies
                .push(format!("zoi:#{REGISTRY}@core/{dep}@1.0.0"));
            let dir =
                local::get_package_dir(Scope::User, REGISTRY, "core", dep)
                    .expect("package directory");
            local::add_dependent(
                &dir,
                &local::installed_manifest_source(&manifest)
            )
            .expect("link");
        }
        local::write_manifest(&manifest).expect("write manifest");
        manifest
    }
}

/// The recipe of `name` at `version`, with the metadata fields `fields` and
/// the runtime dependencies `deps`.
fn recipe(name: &str, version: &str, fields: &str, deps: &[&str]) -> String {
    let dependencies = if deps.is_empty() {
        String::new()
    } else {
        format!(
            "dependencies({{ runtime = {{ \"{}\" }} }})\n",
            deps.join("\", \"")
        )
    };
    format!(
        r#"metadata({{
  name = "{name}",
  repo = "core",
  version = "{version}",
  description = "{name}",
  maintainer = {{ name = "t", email = "t@example.com" }},
  types = {{ "pre-compiled" }},
  {fields}
}})
{dependencies}"#
    )
}

/// Writes the archive of `name` at `version`, with one file, to `path`.
fn write_archive(path: &Path, name: &str, version: &str) {
    let content = format!("{name} {version}");
    let files = [("${pkgstore}/share/data.txt", content.as_str())];
    write_archive_of(path, name, version, "", &files);
}

/// Writes the archive of `name` at `version` to `path`: its recipe has the
/// metadata fields `fields`, and it installs `files` (destination and
/// content).
fn write_archive_of(
    path: &Path,
    name: &str,
    version: &str,
    fields: &str,
    files: &[(&str, &str)]
) {
    common::write_zpa(path, name, &recipe(name, version, fields, &[]), files);
}

/// Signs `archive` with the secret key in the file `key`.
fn sign(archive: &Path, key: &Path) {
    let signature = zoi_install::installer::sidecar_signature(archive);
    zoi_core::pgp::sign_detached(
        archive,
        &signature,
        key.to_str().expect("utf-8")
    )
    .expect("sign");
}

/// The checksum of the file at `path`, as a registry publishes it.
fn checksum(path: &Path) -> String {
    zoi_core::hash::calculate_file_hash(path, zoi_core::hash::DEFAULT_ALGORITHM)
        .expect("checksum")
}

/// The installed build of `name` in `scope`, if any.
fn build_of(name: &str, scope: Scope) -> Option<types::InstallManifest> {
    let request =
        resolve::parse_source_string(&format!("@core/{name}")).expect("name");
    local::find_installed_manifests_matching(&request, scope)
        .expect("installed packages")
        .into_iter()
        .next()
}

/// The installed version of `name` in the user scope, if any.
fn version_of(name: &str) -> Option<String> {
    build_of(name, Scope::User).map(|m| m.version)
}

/// Runs `zoi update --all -y`.
fn update_all() -> anyhow::Result<()> {
    cmd::update::run(true, &[], true, false, false, false, false, false)
}

/// The packages whose updates `zoi update --all` holds back, with the
/// reasons its plan gives.
fn held_back() -> Vec<(String, String)> {
    let plan = cmd::update::plan_all(None, true, false).expect("a plan");
    let text = |held: &serde_json::Value, name: &str| {
        held.get(name)
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    let mut held: Vec<_> = plan
        .get("held_back")
        .and_then(serde_json::Value::as_array)
        .expect("a list")
        .iter()
        .map(|held| (text(held, "name"), text(held, "reason")))
        .collect();
    held.sort();
    held
}

/// Runs `zoi install -y --scope user` for `sources`.
fn install(sources: &[&str]) -> anyhow::Result<()> {
    install_with(sources, true, None).map(|_| ())
}

/// Runs `zoi install --scope user` for `sources` with the plugins of
/// `plugins`. Without `yes`, the answer to its question is no.
fn install_with(
    sources: &[&str],
    yes: bool,
    plugins: Option<&plugin::PluginManager>
) -> anyhow::Result<cmd::install::Outcome> {
    let sources: Vec<String> =
        sources.iter().map(ToString::to_string).collect();
    cmd::install::run(
        &sources,
        None,
        false,
        false,
        yes,
        Some(InstallScope::User),
        false,
        false,
        false,
        false,
        false,
        None,
        false,
        plugins,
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

/// A post-upgrade hook that fails leaves the new version installed, and runs
/// with each update until it works.
#[test]
#[cfg(unix)]
fn a_failed_post_upgrade_hook_runs_again() {
    let f = Fixture::new(true);
    // Hooks are skipped in a target without a shell. The configuration is
    // inside it.
    let config = config::read_user_config().expect("config");
    zoi_core::sysroot::clear_sysroot();
    config::write_user_config(&config).expect("config");
    f.installed_with("tool", &[]);
    let root = f.tmp.path();
    let (ready, ran) = (root.join("ready"), root.join("ran"));
    let hooks = format!(
        "}})\nhooks({{ shared_tmp = true, post_upgrade = {{ \"echo x >> '{}'; \
         test -e '{}'\" }} }})\nlocal _ = ({{",
        ran.display(),
        ready.display()
    );
    f.publish("tool", "2.0.0", &hooks, &[]);
    let archive = Fixture::cache_archive("tool", "2.0.0");
    Fixture::publish_hash("tool", &checksum(&archive));
    let runs = || {
        fs::read_to_string(&ran).map_or(0, |content| content.lines().count())
    };

    let named = ["tool".to_string()];
    let update_if = |names: &[String], yes, dry_run| {
        cmd::update::run_scoped(
            Some(Scope::User),
            names.is_empty(),
            names,
            yes,
            dry_run,
            false,
            false,
            false,
            false
        )
    };
    let update = |names: &[String], dry_run| update_if(names, true, dry_run);

    let error = update(&[], false).expect_err("the hook fails").to_string();
    assert!(
        error.contains("zoi update --scope user @core/tool"),
        "{error}"
    );
    assert_eq!(version_of("tool").as_deref(), Some("2.0.0"));
    assert_eq!(runs(), 1);

    // There is nothing to update, but the hook is left.
    let error = update(&[], false).expect_err("it fails again").to_string();
    assert!(error.contains("tool"), "{error}");
    assert_eq!(runs(), 2);

    // Who says no to the update of another package wants nothing to run.
    f.installed_with("other", &[]);
    f.publish_update("other");
    let both = vec!["tool".to_string(), "other".to_string()];
    for names in [Vec::new(), both] {
        update_if(&names, false, false).expect("refused");
        assert_eq!(version_of("other").as_deref(), Some("1.0.0"));
        assert_eq!(runs(), 2);
    }

    fs::write(&ready, "").expect("write");
    update(&named, true).expect("a dry run");
    assert_eq!(runs(), 2, "a dry run runs no hook");
    update(&named, false).expect("the hook works now");
    assert_eq!(runs(), 3);

    update(&[], false).expect("nothing is left");
    assert_eq!(runs(), 3);
}

/// The lockfile an install into the user scope writes.
fn user_lock() -> PathBuf {
    zoi_core::utils::get_user_state_dir()
        .expect("state directory")
        .join("pkgs")
        .join("zoi.lock")
}

/// The packages the only transaction there is changed, in order.
fn changed_packages() -> Vec<String> {
    let listed = transaction::list_transactions().expect("transactions");
    assert_eq!(listed.len(), 1, "{listed:?}");
    let entry = listed.first().expect("a transaction");
    transaction::read_transaction(&entry.id)
        .expect("its log")
        .operations
        .into_iter()
        .map(|operation| match operation {
            types::TransactionOperation::Install { manifest }
            | types::TransactionOperation::Uninstall { manifest } => {
                manifest.name
            }
            types::TransactionOperation::Upgrade { new_manifest, .. } => {
                new_manifest.name
            }
        })
        .collect()
}

/// Asserts that `first` is as it was before a failed update: its new build
/// was not even installed and taken back.
fn assert_first_is_untouched() {
    assert_eq!(version_of("first").as_deref(), Some("1.0.0"));
    let dir = local::get_package_dir(Scope::User, REGISTRY, "core", "first")
        .expect("package directory");
    assert!(dir.join("1.0.0-1").is_dir());
    assert!(!dir.join("2.0.0-1").exists());
    assert!(!user_lock().exists(), "nothing was ever installed");
}

#[test]
fn update_all_updates_every_package() {
    let fixture = Fixture::new(true);
    for name in ["first", "second"] {
        fixture.publish_update(name);
        fixture.installed(name, "1.0.0", Scope::User);
    }

    update_all().expect("update");

    for name in ["first", "second"] {
        let build = build_of(name, Scope::User).expect("installed");
        assert_eq!(build.version, "2.0.0", "{name}");
        let data = local::get_package_dir(Scope::User, REGISTRY, "core", name)
            .expect("package directory")
            .join("2.0.0-1/share/data.txt");
        assert_eq!(
            fs::read_to_string(data).expect("installed file"),
            format!("{name} 2.0.0")
        );
    }
    assert!(user_lock().exists());
}

#[test]
fn an_archive_that_cannot_be_downloaded_stops_the_update_before_it_starts() {
    let fixture = Fixture::new(true);
    fixture.publish_update("first");
    fixture.publish_update("second");
    fs::remove_file(Fixture::cache_archive("second", "2.0.0")).expect("remove");
    for name in ["first", "second"] {
        fixture.installed(name, "1.0.0", Scope::User);
    }

    let error = update_all().expect_err("an archive is missing");

    assert!(format!("{error:#}").contains("second"), "{error:#}");
    assert_first_is_untouched();
    assert_eq!(version_of("second").as_deref(), Some("1.0.0"));
}

#[test]
fn an_archive_with_another_checksum_stops_the_update_before_it_starts() {
    let fixture = Fixture::new(true);
    fixture.publish_update("first");
    fixture.publish_update("second");
    Fixture::publish_hash("second", &"0".repeat(128));
    for name in ["first", "second"] {
        fixture.installed(name, "1.0.0", Scope::User);
    }

    let error = update_all().expect_err("the checksum differs");

    assert!(
        format!("{error:#}").contains("Hash verification failed"),
        "{error:#}"
    );
    assert_first_is_untouched();
    assert_eq!(version_of("second").as_deref(), Some("1.0.0"));
}

#[test]
fn an_archive_with_a_bad_signature_stops_the_update_before_it_starts() {
    let fixture = Fixture::new(true);
    let key = fixture.trust_a_key();
    for name in ["first", "second"] {
        fixture.publish_update(name);
        sign(&Fixture::cache_archive(name, "2.0.0"), &key);
        fixture.installed(name, "1.0.0", Scope::User);
    }
    // Another archive, with the right checksum but the signature of the
    // first one.
    let archive = Fixture::cache_archive("second", "2.0.0");
    let files = [("${pkgstore}/share/data.txt", "something else")];
    write_archive_of(&archive, "second", "2.0.0", "", &files);
    Fixture::publish_hash("second", &checksum(&archive));

    let error = format!("{:#}", update_all().expect_err("a bad signature"));

    assert!(error.contains("Signature verification failed"), "{error}");
    assert!(error.contains("second"), "{error}");
    assert_first_is_untouched();
    assert_eq!(version_of("second").as_deref(), Some("1.0.0"));

    let archive = Fixture::cache_archive("second", "2.0.0");
    Fixture::publish_hash("second", &checksum(&archive));
    sign(&archive, &key);
    update_all().expect("both are signed");
    // Who signed them is kept, and found by the name of the key too.
    let signer = zoi::cmd::list::key_fingerprint("registry").expect("the key");
    let installed = build_of("first", Scope::User).expect("installed");
    let from = installed.archive.expect("its archive");
    assert_eq!(from.signers, [signer.as_str()]);
    let signed_by = |key: &str| {
        cmd::list::report(
            false,
            false,
            None,
            None,
            None,
            false,
            Some(key),
            false
        )
        .expect("list")
    };
    let listed = signed_by("registry");
    let listed = at(&listed, "/packages").as_array().expect("a list");
    assert_eq!(listed.len(), 2, "{listed:?}");
    for package in listed {
        assert_eq!(*at(package, "/signers"), serde_json::json!([signer]));
    }
    let nobody = signed_by(&"0".repeat(signer.len()));
    assert_eq!(*at(&nobody, "/packages"), serde_json::json!([]));
    assert!(
        from.digest
            .is_some_and(|digest| digest.starts_with("sha512-"))
    );
    assert!(installed.signature_verified);
    assert_eq!(version_of("first").as_deref(), Some("2.0.0"));
    assert_eq!(version_of("second").as_deref(), Some("2.0.0"));
}

/// A dependency that two updates add is installed once, before both.
#[test]
fn a_new_dependency_of_two_updates_is_installed_once_and_first() {
    let fixture = Fixture::new(true);
    fixture.publish_update("z-lib");
    for name in ["first", "second"] {
        fixture.publish_with_deps(name, &["zoi:@core/z-lib"]);
        fixture.installed(name, "1.0.0", Scope::User);
    }

    update_all().expect("update");

    let changed = changed_packages();
    assert_eq!(changed.len(), 3, "{changed:?}");
    assert_eq!(changed.first().map(String::as_str), Some("z-lib"));
    let lib = build_of("z-lib", Scope::User).expect("installed");
    assert!(
        matches!(lib.reason, types::InstallReason::Dependency { .. }),
        "{:?}",
        lib.reason
    );
}

#[test]
fn updates_are_installed_after_the_updates_they_need() {
    let fixture = Fixture::new(true);
    fixture.publish_with_deps("a", &["zoi:@core/b"]);
    fixture.publish_with_deps("b", &["zoi:@core/c"]);
    fixture.publish_update("c");
    for name in ["a", "b", "c"] {
        fixture.installed(name, "1.0.0", Scope::User);
    }

    update_all().expect("update");

    assert_eq!(changed_packages(), ["c", "b", "a"]);
}

/// Installed packages that need each other can still be updated.
#[test]
fn packages_that_need_each_other_are_updated() {
    let fixture = Fixture::new(true);
    fixture.publish_with_deps("first", &["zoi:@core/second"]);
    fixture.publish_with_deps("second", &["zoi:@core/first"]);
    for name in ["first", "second"] {
        fixture.installed(name, "1.0.0", Scope::User);
    }

    update_all().expect("update");

    for name in ["first", "second"] {
        assert_eq!(version_of(name).as_deref(), Some("2.0.0"), "{name}");
    }
}

/// An update that another package cannot work with is held back, and the
/// others are installed.
#[test]
fn an_update_another_package_cannot_use_is_held_back() {
    let fixture = Fixture::new(true);
    let channels = r#"versions = { stable = "2.0.0", old = "1.0.0" }"#;
    fixture.publish("lib", "2.0.0", channels, &[]);
    let archive = Fixture::cache_archive("lib", "2.0.0");
    Fixture::publish_hash("lib", &checksum(&archive));
    fixture.publish_with_deps("first", &["zoi:@core/lib@<2"]);
    for name in ["first", "lib"] {
        fixture.installed(name, "1.0.0", Scope::User);
    }
    let held = held_back();
    let [(name, reason)] = held.as_slice() else {
        panic!("one is held back: {held:?}");
    };
    assert_eq!(name, "lib");
    assert_eq!(reason, "@core/first needs @core/lib@<2");

    update_all().expect("update");

    assert_eq!(version_of("first").as_deref(), Some("2.0.0"));
    assert_eq!(version_of("lib").as_deref(), Some("1.0.0"));
    assert_eq!(changed_packages(), ["first"]);
}

/// Records a known security problem `id` of the versions `range` of `name`.
fn publish_advisory(id: &str, name: &str, range: &str) {
    let conn = zoi_db::open_connection(REGISTRY).expect("index");
    let advisory = types::Advisory {
        id: id.to_string(),
        package: name.to_string(),
        sub_package: None,
        summary: format!("a flaw in {name}"),
        severity: types::Severity::High,
        cvss: None,
        affected_range: range.to_string(),
        fixed_in: None,
        description: String::new(),
        references: None
    };
    zoi_db::update_advisory(&conn, &advisory, "core", REGISTRY)
        .expect("advisory");
}

/// What `zoi update --security` updates, with the problems that fixes, how
/// many updates it leaves out, and what it holds back.
fn security_plan() -> (Vec<(String, Vec<String>)>, u64, usize) {
    cmd::update::set_security_only(true);
    let plan = cmd::update::plan_all(None, true, false);
    cmd::update::set_security_only(false);
    let plan = plan.expect("a plan");
    assert_eq!(plan.get("error"), Some(&serde_json::Value::Null), "{plan}");
    let list = |value: &serde_json::Value, name: &str| {
        value
            .get(name)
            .and_then(serde_json::Value::as_array)
            .cloned()
            .expect("a list")
    };
    let text = |value: &serde_json::Value, name: &str| {
        value
            .get(name)
            .and_then(serde_json::Value::as_str)
            .expect("a text")
            .to_string()
    };
    let mut updates: Vec<_> = list(&plan, "packages")
        .iter()
        .map(|package| {
            let fixed = list(package, "advisories_fixed");
            let ids = fixed.iter().map(|a| text(a, "id")).collect();
            (text(package, "name"), ids)
        })
        .collect();
    updates.sort();
    let others = plan
        .pointer("/totals/not_security")
        .and_then(serde_json::Value::as_u64)
        .expect("a number");
    (updates, others, list(&plan, "held_back").len())
}

/// `--security` only installs what fixes a known problem of the installed
/// version.
#[test]
fn a_security_update_leaves_the_other_updates() {
    let fixture = Fixture::new(true);
    for name in ["fixed", "fine", "unfixed"] {
        fixture.publish_update(name);
        fixture.installed(name, "1.0.0", Scope::User);
    }
    assert_eq!(security_plan(), (Vec::new(), 3, 0));
    publish_advisory("T-1", "fixed", "<2.0.0");
    publish_advisory("T-2", "fine", "<1.0.0");
    publish_advisory("T-3", "unfixed", "<3");
    let fixed = vec![("fixed".to_string(), vec!["T-1".to_string()])];
    assert_eq!(security_plan(), (fixed, 2, 0));

    cmd::update::set_security_only(true);
    let updated = update_all();
    cmd::update::set_security_only(false);
    updated.expect("update");

    assert_eq!(changed_packages(), ["fixed"]);
}

/// A security update brings the updates it cannot do without: of what it
/// needs in a newer version, and of what does not work with it.
#[test]
fn a_security_update_brings_what_it_needs() {
    let fixture = Fixture::new(true);
    fixture.publish_with_deps("app", &["zoi:@core/lib@>=2"]);
    fixture.publish_with_deps("user", &["zoi:@core/lib"]);
    fixture.publish_update("lib");
    fixture.publish_update("other");
    for name in ["app", "lib", "other"] {
        fixture.installed(name, "1.0.0", Scope::User);
    }
    let mut user = fixture.installed("user", "1.0.0", Scope::User);
    user.dependencies_v2 = Some(types::DependenciesV2 {
        runtime: vec!["zoi:@core/lib@<2".to_string()],
        ..Default::default()
    });
    local::write_manifest(&user).expect("write manifest");
    publish_advisory("T-1", "app", "<2.0.0");

    let (updates, others, held) = security_plan();
    let names: Vec<&str> =
        updates.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(names, ["app", "lib", "user"]);
    assert_eq!((others, held), (1, 0));
}

/// A security update that cannot be installed is held back, and nothing is
/// updated only for it.
#[test]
fn a_held_security_update_brings_nothing() {
    let fixture = Fixture::new(true);
    fixture.publish_with_deps("app", &["zoi:@core/lib@>=2"]);
    fixture.publish_update("lib");
    fixture.publish_update("fixed");
    for name in ["app", "lib", "fixed"] {
        fixture.installed(name, "1.0.0", Scope::User);
    }
    // Nothing newer of it, and it needs the old one.
    fixture.publish("user", "1.0.0", "", &["zoi:@core/lib@<2"]);
    let mut user = fixture.installed("user", "1.0.0", Scope::User);
    user.dependencies_v2 = Some(types::DependenciesV2 {
        runtime: vec!["zoi:@core/lib@<2".to_string()],
        ..Default::default()
    });
    local::write_manifest(&user).expect("write manifest");
    publish_advisory("T-1", "app", "<2.0.0");
    publish_advisory("T-2", "fixed", "<2.0.0");

    let (updates, others, held) = security_plan();
    assert_eq!(updates, [("fixed".to_string(), vec!["T-2".to_string()])]);
    assert_eq!((others, held), (1, 1));
}

/// The doctor finds a dependency that is gone, and the command it names
/// brings it back as a dependency.
#[test]
fn the_doctor_mends_a_package_without_its_dependency() {
    let fixture = Fixture::new(true);
    fixture.installed_needing("lib", false, &[]);
    let mut app = fixture.installed_needing("app", true, &["lib"]);
    app.dependencies_v2 = Some(types::DependenciesV2 {
        runtime: vec!["zoi:@core/lib".to_string()],
        ..Default::default()
    });
    local::write_manifest(&app).expect("write manifest");
    let commands = || -> Vec<String> {
        cmd::doctor::findings()
            .into_iter()
            .filter(|finding| finding.id == "unmet-dependency")
            .map(|finding| finding.fix.expect("a fix").command.join(" "))
            .collect()
    };
    assert_eq!(commands(), [""; 0]);

    let dir = local::get_package_dir(Scope::User, REGISTRY, "core", "lib")
        .expect("package directory");
    fs::remove_dir_all(dir).expect("remove it");
    assert_eq!(commands(), ["install --deps-only --scope user @core/app"]);

    cmd::install::run(
        &["@core/app".to_string()],
        None,
        false,
        false,
        true,
        Some(InstallScope::User),
        false,
        false,
        false,
        true,
        false,
        None,
        false,
        None,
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
    .expect("install what is missing");
    assert_eq!(commands(), [""; 0]);
    let lib = build_of("lib", Scope::User).expect("installed");
    assert!(
        matches!(lib.reason, types::InstallReason::Dependency { .. }),
        "{:?}",
        lib.reason
    );
}

/// What `document` has at `path`.
fn at<'a>(
    document: &'a serde_json::Value,
    path: &str
) -> &'a serde_json::Value {
    document.pointer(path).expect("the document has it")
}

/// Sets the field `name` of `object`.
fn set(object: &mut serde_json::Value, name: &str, value: serde_json::Value) {
    object
        .as_object_mut()
        .expect("an object")
        .insert(name.to_string(), value);
}

/// `--json` of `list`, `search` and `show` has the documented fields.
#[test]
fn packages_are_printed_as_json() {
    let fixture = Fixture::new(true);
    fixture.publish_update("tool");
    fixture.publish("other", "3.0.0", "", &["zoi:@core/tool"]);
    fixture.installed("tool", "1.0.0", Scope::User);

    let installed = serde_json::json!({
        "name": "tool",
        "sub_package": null,
        "version": "1.0.0-1",
        "registry": REGISTRY,
        "repo": "core",
        "type": "package",
        "scope": "user",
        "reason": "explicit",
        "description": "",
        "installed_size": 0,
        "archive_digest": null,
        "signers": []
    });
    let list = |all, outdated| {
        cmd::list::report(all, outdated, None, None, None, false, None, false)
            .expect("list")
    };
    assert_eq!(
        list(false, false),
        serde_json::json!({
            "schema": "zoi.list.v1",
            "packages": [installed]
        })
    );
    let mut outdated = installed.clone();
    set(&mut outdated, "available_version", "2.0.0-1".into());
    assert_eq!(
        *at(&list(false, true), "/packages"),
        serde_json::json!([outdated])
    );

    let available = serde_json::json!({
        "name": "other",
        "sub_package": null,
        "version": "3.0.0-1",
        "registry": REGISTRY,
        "repo": "core",
        "type": "package",
        "description": "other",
        "license": "",
        "tags": []
    });
    let search = |term| {
        cmd::search::report(
            term, None, None, None, None, "name", false, false, false
        )
        .expect("search")
    };
    assert_eq!(
        search("other"),
        serde_json::json!({
            "schema": "zoi.search.v1",
            "packages": [available]
        })
    );
    assert_eq!(
        *at(&search("nothing-like-it"), "/packages"),
        serde_json::json!([])
    );
    let mut listed = available.clone();
    set(&mut listed, "installed", false.into());
    let all = list(true, false);
    let all = at(&all, "/packages").as_array().expect("a list");
    assert_eq!(all.len(), 2);
    assert!(all.contains(&listed), "{all:?}");

    let shown = cmd::show::report("tool", None).expect("show");
    assert_eq!(*at(&shown, "/schema"), "zoi.show.v1");
    assert_eq!(*at(&shown, "/package/version"), "2.0.0-1");
    assert_eq!(*at(&shown, "/installed"), serde_json::json!([installed]));
    let shown = cmd::show::report("@core/other", None).expect("show");
    assert_eq!(*at(&shown, "/installed"), serde_json::json!([]));
    assert_eq!(
        *at(&shown, "/package/dependencies"),
        serde_json::json!({
            "runtime": ["zoi:@core/tool"],
            "build": [],
            "test": []
        })
    );
}

/// A dry run says that an update cannot be resolved, as the update would;
/// its plan is a document that names the reason.
#[test]
fn a_dry_run_resolves_the_updates() {
    let fixture = Fixture::new(true);
    fixture.publish("lib", "1.0.0", "", &[]);
    fixture.publish("first", "2.0.0", "", &["zoi:@core/lib@>=2"]);
    fixture.installed("first", "1.0.0", Scope::User);
    let dry_run = |plan_json: bool| {
        let names: [String; 0] = [];
        cmd::update::run(
            true, &names, false, true, false, plan_json, false, false
        )
    };

    let error = dry_run(false).expect_err("no lib is new enough");
    assert!(
        format!("{error:#}").contains("could not be resolved"),
        "{error:#}"
    );
    dry_run(true).expect("the plan says so");

    fixture.publish_update("lib");
    dry_run(false).expect("lib is new enough");
    assert_eq!(version_of("lib"), None);
    assert_eq!(version_of("first").as_deref(), Some("1.0.0"));
}

/// The install hooks of plugins can change things, so they wait for the
/// checks and the user's answer.
#[test]
fn install_hooks_of_plugins_run_after_the_checks_and_the_question() {
    let fixture = Fixture::new(true);
    fixture.publish_files("first", r#"conflicts = { "other" }"#, &[]);
    fixture.publish("other", "1.0.0", "", &[]);
    fixture.installed("other", "1.0.0", Scope::User);
    fixture.publish_update("second");
    let plugins = plugin::PluginManager::new().expect("plugins");
    let lua = |code: &str| {
        plugins.lua.load(code).exec().expect("the script works");
    };
    lua("asked = 0; zoi.on_pre_install(function() asked = asked + 1 end)");

    install_with(&["@core/first"], true, Some(&plugins))
        .expect_err("it conflicts with other");
    lua("assert(asked == 0, 'it ran before the checks')");

    let outcome = install_with(&["@core/second"], false, Some(&plugins))
        .expect("declining is not an error");
    assert_eq!(outcome, cmd::install::Outcome::Declined);
    lua("assert(asked == 0, 'it ran before the answer')");
    assert_eq!(version_of("second"), None);

    let outcome =
        install_with(&["@core/second"], true, Some(&plugins)).expect("install");
    assert_eq!(outcome, cmd::install::Outcome::Installed);
    lua("assert(asked == 1, 'it ran once')");

    let outcome = install_with(&["@core/second"], true, Some(&plugins))
        .expect("it is there");
    assert_eq!(outcome, cmd::install::Outcome::NothingToDo);
}

#[test]
fn an_update_that_cannot_be_resolved_stops_the_others_before_they_start() {
    let fixture = Fixture::new(true);
    fixture.publish_update("first");
    fixture.publish("lib", "1.0.0", "", &[]);
    fixture.publish("second", "2.0.0", "", &["zoi:@core/lib@>=2"]);
    Fixture::cache_archive("second", "2.0.0");
    for name in ["first", "second"] {
        fixture.installed(name, "1.0.0", Scope::User);
    }

    let error = update_all().expect_err("no lib is new enough");

    assert!(
        format!("{error:#}").contains("Nothing was changed"),
        "{error:#}"
    );
    assert_first_is_untouched();
    assert_eq!(version_of("second").as_deref(), Some("1.0.0"));
}

/// A package that cannot be replaced stays, and neither stops the other
/// replacements nor counts as an update to its replacement.
#[test]
fn a_failed_replacement_does_not_stop_the_other_updates() {
    let fixture = Fixture::new(true);
    fixture.publish_update("first");
    fixture.publish("lib", "1.0.0", "", &[]);
    fixture.publish(
        "new-a",
        "2.0.0",
        r#"replaces = { "@core/old-a" }"#,
        &["zoi:@core/lib@>=2"]
    );
    fixture.publish("new-b", "2.0.0", r#"replaces = { "@core/old-b" }"#, &[]);
    let archive = Fixture::cache_archive("new-b", "2.0.0");
    Fixture::publish_hash("new-b", &checksum(&archive));
    for name in ["first", "old-a", "old-b"] {
        fixture.installed(name, "1.0.0", Scope::User);
    }

    let error = update_all().expect_err("old-a is reported");

    assert!(format!("{error:#}").contains("old-a"), "{error:#}");
    assert!(!format!("{error:#}").contains("old-b"), "{error:#}");
    assert_eq!(version_of("old-a").as_deref(), Some("1.0.0"));
    assert_eq!(version_of("new-a"), None);
    assert_eq!(version_of("old-b"), None);
    assert_eq!(version_of("new-b").as_deref(), Some("2.0.0"));
    assert_eq!(version_of("first").as_deref(), Some("2.0.0"));
}

/// A package named on the command line that another one replaced is done, also
/// while its old recipe is still published: it is not looked up again as a
/// package that is not installed.
#[test]
fn a_replaced_package_can_be_updated_by_its_old_name() {
    let fixture = Fixture::new(true);
    let replaces = r#"replaces = { "@core/old", "@core/older" }"#;
    fixture.publish_files("new", replaces, &[]);
    fixture.publish("old", "1.0.0", "", &[]);
    fixture.publish_update("first");
    for name in ["old", "older", "first"] {
        fixture.installed(name, "1.0.0", Scope::User);
    }
    let update = |names: &[&str], yes: bool, dry_run: bool| {
        let names: Vec<String> =
            names.iter().map(|name| format!("@core/{name}")).collect();
        cmd::update::run(
            false, &names, yes, dry_run, false, false, false, false
        )
    };

    // `old` has a recipe of its own, `older` does not.
    update(&["old", "older"], true, true).expect("what it would do");
    update(&["older"], false, false).expect("declining is not an error");
    assert_eq!(version_of("older").as_deref(), Some("1.0.0"));
    assert_eq!(version_of("new"), None);

    update(&["old", "first"], true, false).expect("replaced, and updated");
    assert_eq!(version_of("old"), None);
    assert_eq!(version_of("new").as_deref(), Some("2.0.0"));
    assert_eq!(version_of("first").as_deref(), Some("2.0.0"));
    update(&["older"], true, false).expect("its successor is there already");
    assert_eq!(version_of("older"), None);

    let error = update(&["old"], true, false).expect_err("it is gone");
    assert!(
        format!("{error:#}").contains("failed to update"),
        "{error:#}"
    );
}

/// The package that takes the place of the one named is updated if it was
/// installed before, at an older version.
#[test]
fn an_older_replacement_is_updated_with_the_package_it_replaces() {
    let fixture = Fixture::new(true);
    fixture.publish_files("new", r#"replaces = { "@core/old" }"#, &[]);
    fixture.publish("old", "1.0.0", "", &[]);
    for name in ["old", "new"] {
        fixture.installed(name, "1.0.0", Scope::User);
    }
    update_one("old").expect("replaced");
    assert_eq!(version_of("old"), None);
    assert_eq!(version_of("new").as_deref(), Some("2.0.0"));
}

/// A retired package that was removed is done too, and one that stays, as
/// others need it, has nothing to update.
#[test]
fn an_obsolete_package_can_be_updated_by_its_name() {
    let fixture = Fixture::new(true);
    fixture.publish("gone", "1.0.0", "", &[]);
    let registry =
        resolve::registry_dir(REGISTRY).expect("the registry's directory");
    fs::write(
        registry.join("obsolete.yaml"),
        "obsolete:\n  - package: \"@core/gone\"\n    reason: retired\n"
    )
    .expect("obsolete.yaml");
    fixture.installed("gone", "1.0.0", Scope::User);
    update_one("gone").expect("removed");
    assert_eq!(version_of("gone"), None);
}

/// Puts an `npm` into `PATH` that has every package and writes down what it
/// was asked, and returns that log.
#[cfg(unix)]
fn fake_npm(fixture: &mut Fixture) -> PathBuf {
    use std::os::unix::fs::PermissionsExt as _;

    let bin = fixture.tmp.path().join("fake-bin");
    let log = fixture.tmp.path().join("npm.log");
    fs::create_dir_all(&bin).expect("mkdir");
    let npm = bin.join("npm");
    fs::write(
        &npm,
        format!("#!/bin/sh\necho \"$@\" >> '{}'\n", log.display())
    )
    .expect("script");
    fs::set_permissions(&npm, fs::Permissions::from_mode(0o755))
        .expect("chmod");
    let path = std::env::var_os("PATH").unwrap_or_default();
    let dirs = std::iter::once(bin).chain(std::env::split_paths(&path));
    fixture
        .ctx
        .set_env_var("PATH", std::env::join_paths(dirs).expect("PATH"));
    log
}

/// The package managers of dependencies outside Zoi are asked by `zoi
/// update --all` too.
#[test]
#[cfg(unix)]
fn update_all_looks_after_dependencies_outside_zoi() {
    let mut fixture = Fixture::new(true);
    fixture.publish("first", "2.0.0", "", &["npm:left-pad"]);
    let archive = Fixture::cache_archive("first", "2.0.0");
    Fixture::publish_hash("first", &checksum(&archive));
    fixture.installed("first", "1.0.0", Scope::User);

    let log = fake_npm(&mut fixture);

    update_all().expect("update");

    assert_eq!(version_of("first").as_deref(), Some("2.0.0"));
    let asked = fs::read_to_string(&log).expect("npm was asked");
    assert!(asked.contains("left-pad"), "{asked}");
}

#[test]
fn a_downgraded_dependency_stays_a_dependency() {
    let fixture = Fixture::new(false);
    fixture.publish("dep", "2.0.0", "", &[]);
    Fixture::cache_archive("dep", "1.0.0");
    let installed = fixture.installed("dep", "2.0.0", Scope::User);
    let reason = types::InstallReason::Dependency {
        parent: "#testreg@core/app@1.0.0".to_string()
    };
    local::update_manifest_reason(&installed, reason.clone()).expect("reason");

    cmd::downgrade::run("dep", Some("1.0.0"), None, true, None)
        .expect("downgrade");

    let build = build_of("dep", Scope::User).expect("installed");
    assert_eq!(build.version, "1.0.0");
    assert_eq!(build.reason, reason);
}

/// Runs `zoi install` (with `--frozen` if `frozen`) in the project in the
/// current directory.
fn install_project(frozen: bool) -> anyhow::Result<()> {
    let result = cmd::install::run(
        &[],
        None,
        false,
        false,
        true,
        Some(InstallScope::Project),
        false,
        false,
        false,
        false,
        false,
        None,
        false,
        None,
        false,
        frozen,
        false,
        false,
        3,
        false,
        false,
        false,
        None
    );
    zoi_core::frozen::set_frozen(false);
    result.map(|_| ())
}

#[test]
fn only_a_frozen_project_install_replaces_another_version() {
    let mut fixture = Fixture::new(false);
    fixture.publish("tool", "2.0.0", "", &[]);
    Fixture::cache_archive("tool", "2.0.0");
    let project_dir = fixture.tmp.path().join("project");
    fs::create_dir_all(&project_dir).expect("mkdir");
    fixture.ctx.set_current_dir(&project_dir);
    fs::write(
        project_dir.join("zoi.lua"),
        "project({ name = \"test\" })\npackages({ \"@core/tool@2.0.0\" })\n"
    )
    .expect("zoi.lua");
    fixture.installed("tool", "1.0.0", Scope::Project);
    let version = || build_of("tool", Scope::Project).map(|m| m.version);

    install_project(false).expect("a mismatch is only a warning");
    assert_eq!(version().as_deref(), Some("1.0.0"));

    let mut lock = project::lockfile::read_zoi_lock().expect("zoi.lock");
    lock.installed_packages.insert(
        "@core/tool".to_string(),
        types::LockPackageDetailV2 {
            name: "tool".to_string(),
            repo: "core".to_string(),
            repo_type: "official".to_string(),
            version: "2.0.0".to_string(),
            revision: "1".to_string(),
            registry: REGISTRY.to_string(),
            why: "direct".to_string(),
            ..Default::default()
        }
    );
    project::lockfile::write_zoi_lock(&mut lock).expect("zoi.lock");

    install_project(true).expect("frozen install");
    assert_eq!(version().as_deref(), Some("2.0.0"));
}

/// Where the file with destination `dest` is.
fn place_of(dest: &str) -> PathBuf {
    zoi_core::utils::expand_placeholders(dest, Path::new(""), Scope::User)
        .expect("a destination")
        .into()
}

/// Writes `content` to the destination `dest`.
fn write_at(dest: &str, content: &str) {
    let path = place_of(dest);
    fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    fs::write(path, content).expect("write");
}

/// What the file with destination `dest` holds.
fn read_at(dest: &str) -> String {
    fs::read_to_string(place_of(dest)).expect("the file is there")
}

/// A file in the home directory that packages of these tests install.
const SHARED: &str = "${usrhome}/.config/shared.conf";

#[test]
fn yes_does_not_overwrite_a_file_of_another_package() {
    let fixture = Fixture::new(true);
    fixture.publish_update("first");
    fixture.publish_files("second", "", &[(SHARED, "second")]);
    fixture.publish("owner", "1.0.0", "", &[]);
    fixture.installed("first", "1.0.0", Scope::User);
    fixture.installed("second", "1.0.0", Scope::User);
    fixture.installed_with("owner", &[(SHARED, "owner")]);

    let error = format!("{:#}", update_all().expect_err("a file conflict"));

    assert!(error.contains("shared.conf"), "{error}");
    assert!(error.contains("owned by owner"), "{error}");
    assert_first_is_untouched();
    assert_eq!(version_of("second").as_deref(), Some("1.0.0"));
    assert_eq!(read_at(SHARED), "owner");

    // Another file being allowed does not help; this one does.
    let allow = |pattern: &str| {
        zoi_core::overwrite::set_patterns(&[pattern.to_string()])
            .expect("a pattern");
    };
    allow("*/other.conf");
    update_all().expect_err("still a file conflict");
    allow("*/shared.conf");
    update_all().expect("the user allowed it");
    assert_eq!(version_of("second").as_deref(), Some("2.0.0"));
    assert_eq!(read_at(SHARED), "second");
}

#[test]
fn yes_does_not_overwrite_a_file_of_the_user() {
    let fixture = Fixture::new(true);
    fixture.publish_update("first");
    fixture.publish_files("second", "", &[(SHARED, "second")]);
    for name in ["first", "second"] {
        fixture.installed(name, "1.0.0", Scope::User);
    }
    write_at(SHARED, "mine");

    let error = format!("{:#}", update_all().expect_err("a file conflict"));

    assert!(error.contains("shared.conf"), "{error}");
    assert!(error.contains("owned by no package"), "{error}");
    assert_first_is_untouched();
    assert_eq!(read_at(SHARED), "mine");

    // The same content is no loss.
    write_at(SHARED, "second");
    update_all().expect("nothing is overwritten");
    assert_eq!(version_of("second").as_deref(), Some("2.0.0"));
}

/// The same for an install, also in the user's scope, where packages are
/// otherwise installed while others are still downloaded.
#[test]
fn an_install_checks_all_files_before_the_first_package() {
    let fixture = Fixture::new(true);
    fixture.publish_update("first");
    fixture.publish_files("second", "", &[(SHARED, "second")]);
    write_at(SHARED, "mine");
    let install = || install(&["@core/first", "@core/second"]);

    let error = format!("{:#}", install().expect_err("a file conflict"));

    assert!(error.contains("owned by no package"), "{error}");
    assert_eq!(version_of("first"), None);
    let store = local::get_package_dir(Scope::User, REGISTRY, "core", "first")
        .expect("package directory");
    assert!(!store.exists(), "it was not even installed and taken back");
    assert_eq!(read_at(SHARED), "mine");

    fs::remove_file(place_of(SHARED)).expect("moved away");
    install().expect("nothing is in the way");
    assert_eq!(version_of("first").as_deref(), Some("2.0.0"));
    assert_eq!(read_at(SHARED), "second");
}

#[test]
fn a_file_may_move_between_packages_of_an_update() {
    let fixture = Fixture::new(true);
    fixture.publish_update("first");
    fixture.publish_files("second", "", &[(SHARED, "second")]);
    fixture.installed_with("first", &[(SHARED, "first")]);
    fixture.installed("second", "1.0.0", Scope::User);

    update_all().expect("the file moves");

    assert_eq!(version_of("first").as_deref(), Some("2.0.0"));
    assert_eq!(version_of("second").as_deref(), Some("2.0.0"));
    assert_eq!(read_at(SHARED), "second");
}

/// krb5 had libverto's library until libverto was a package of its own.
#[test]
fn a_file_may_move_from_an_installed_package_to_a_new_one() {
    let fixture = Fixture::new(true);
    fixture.publish_with_deps("owner", &["zoi:@core/piece"]);
    fixture.publish_files("piece", "", &[(SHARED, "piece")]);
    fixture.publish_with_deps("app", &["zoi:@core/piece"]);
    fixture.installed_with("owner", &[(SHARED, "owner")]);

    // Nothing says that the new build of the owner gives it up.
    let error = format!("{:#}", install(&["@core/app"]).expect_err("refused"));
    assert!(error.contains("owned by owner"), "{error}");
    assert_eq!(version_of("owner").as_deref(), Some("1.0.0"));
    assert_eq!(read_at(SHARED), "owner");

    Fixture::list_files("owner", &["${pkgstore}/share/data.txt"]);
    Fixture::list_files("piece", &[SHARED]);
    install(&["@core/app"]).expect("the owner is updated first");
    for name in ["owner", "piece", "app"] {
        assert_eq!(version_of(name).as_deref(), Some("2.0.0"), "{name}");
    }
    assert_eq!(read_at(SHARED), "piece");
}

/// The owner is not updated when its new build still has the file.
#[test]
fn an_owner_that_keeps_its_file_is_not_updated_for_an_install() {
    let fixture = Fixture::new(true);
    fixture.publish_files("owner", "", &[(SHARED, "new owner")]);
    fixture.publish_files("piece", "", &[(SHARED, "piece")]);
    fixture.installed_with("owner", &[(SHARED, "owner")]);
    Fixture::list_files("owner", &[SHARED]);
    Fixture::list_files("piece", &[SHARED]);

    let error =
        format!("{:#}", install(&["@core/piece"]).expect_err("refused"));

    assert!(error.contains("owned by owner"), "{error}");
    assert_eq!(version_of("owner").as_deref(), Some("1.0.0"));
    assert_eq!(read_at(SHARED), "owner");
}

/// Dependencies that are too old are updated in one transaction.
#[test]
fn a_file_may_move_between_dependencies_that_are_updated_first() {
    let fixture = Fixture::new(true);
    fixture.publish_files("aaa", "", &[(SHARED, "aaa")]);
    fixture.publish_update("bbb");
    fixture
        .publish_with_deps("app", &["zoi:@core/aaa@>=2", "zoi:@core/bbb@>=2"]);
    fixture.installed("aaa", "1.0.0", Scope::User);
    fixture.installed_with("bbb", &[(SHARED, "bbb")]);

    install(&["@core/app"]).expect("both are updated");

    for name in ["aaa", "bbb", "app"] {
        assert_eq!(version_of(name).as_deref(), Some("2.0.0"), "{name}");
    }
    assert_eq!(read_at(SHARED), "aaa");
}

/// Runs `zoi install -y --scope user --dry-run` for `source`.
fn plan_install(source: &str) -> anyhow::Result<cmd::install::Outcome> {
    cmd::install::run(
        &[source.to_string()],
        None,
        false,
        false,
        true,
        Some(InstallScope::User),
        false,
        false,
        false,
        false,
        false,
        None,
        true,
        None,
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

#[test]
fn a_dry_run_does_not_update_what_an_install_needs() {
    let fixture = Fixture::new(true);
    fixture.publish_files("aaa", "", &[(SHARED, "aaa")]);
    fixture.publish_update("bbb");
    fixture
        .publish_with_deps("app", &["zoi:@core/aaa@>=2", "zoi:@core/bbb@>=2"]);
    fixture.installed("aaa", "1.0.0", Scope::User);
    fixture.installed_with("bbb", &[(SHARED, "bbb")]);

    plan_install("@core/app").expect("a plan");

    for name in ["aaa", "bbb"] {
        assert_eq!(version_of(name).as_deref(), Some("1.0.0"), "{name}");
    }
    assert_eq!(version_of("app"), None);
    assert_eq!(read_at(SHARED), "bbb");
    let made = transaction::list_transactions().expect("transactions");
    assert_eq!(made.len(), 0, "{made:?}");
}

#[test]
fn a_file_may_move_to_the_package_that_replaces_its_owner() {
    let fixture = Fixture::new(true);
    let replaces = r#"replaces = { "@core/old" }"#;
    fixture.publish_files("new", replaces, &[(SHARED, "new")]);
    fixture.installed_with("old", &[(SHARED, "old")]);

    update_all().expect("the package is replaced");

    assert_eq!(version_of("old"), None);
    assert_eq!(version_of("new").as_deref(), Some("2.0.0"));
    assert_eq!(read_at(SHARED), "new");
}

#[test]
fn two_packages_of_an_update_may_not_install_different_files_at_one_path() {
    let fixture = Fixture::new(true);
    for name in ["first", "second"] {
        fixture.publish_files(name, "", &[(SHARED, name)]);
        fixture.installed(name, "1.0.0", Scope::User);
    }

    let error = format!("{:#}", update_all().expect_err("a file conflict"));

    assert!(error.contains("shared.conf"), "{error}");
    assert!(error.contains("owned by first, second"), "{error}");
    assert_first_is_untouched();
    assert_eq!(version_of("second").as_deref(), Some("1.0.0"));
    assert!(!place_of(SHARED).exists());

    // Who had it before does not matter if both still have it.
    fixture.publish_files("second", "", &[(SHARED, "first")]);
    update_all().expect("it is the same file");
    assert_eq!(read_at(SHARED), "first");
}

/// Two packages that share a file since the user agreed to it can still be
/// updated.
#[test]
fn a_file_two_packages_already_share_does_not_stop_their_updates() {
    let fixture = Fixture::new(true);
    for name in ["first", "second"] {
        fixture.publish_files(name, "", &[(SHARED, name)]);
        fixture.installed_with(name, &[(SHARED, "shared")]);
    }

    update_all().expect("nothing new");

    assert_eq!(version_of("first").as_deref(), Some("2.0.0"));
    assert_eq!(version_of("second").as_deref(), Some("2.0.0"));
}

#[test]
fn a_configuration_file_that_is_there_is_kept() {
    let fixture = Fixture::new(true);
    let backup = format!("backup = {{ \"{SHARED}\" }}");
    fixture.publish_files("first", &backup, &[(SHARED, "default")]);
    fixture.installed("first", "1.0.0", Scope::User);
    write_at(SHARED, "mine");

    update_all().expect("it is no conflict");

    assert_eq!(version_of("first").as_deref(), Some("2.0.0"));
    assert_eq!(read_at(SHARED), "mine");
}

#[test]
fn yes_does_not_accept_new_conflicts_between_updated_packages() {
    let fixture = Fixture::new(true);
    let conflicts = r#"conflicts = { "second" }"#;
    fixture.publish_files("first", conflicts, &[]);
    fixture.publish_update("second");
    for name in ["first", "second"] {
        fixture.installed(name, "1.0.0", Scope::User);
    }

    let error = format!("{:#}", update_all().expect_err("they conflict"));

    assert!(error.contains("conflict and are both"), "{error}");
    assert_first_is_untouched();
    assert_eq!(version_of("second").as_deref(), Some("1.0.0"));
}

/// The index only has the checksum of the newest version. It says nothing
/// about an older archive in the cache: neither that it is wrong, nor that it
/// is right.
#[test]
fn an_offline_downgrade_needs_the_checksum_of_that_version() {
    let fixture = Fixture::new(true);
    fixture.publish_update("dep");
    let archive = Fixture::cache_archive("dep", "1.0.0");
    fixture.installed("dep", "2.0.0", Scope::User);
    let downgrade =
        || cmd::downgrade::run("dep", Some("1.0.0"), None, true, None);
    let mut note = archive.clone().into_os_string();
    note.push(".hash");

    downgrade().expect_err("nothing vouches for it");
    assert_eq!(version_of("dep").as_deref(), Some("2.0.0"));

    // Noted when it was downloaded, but it was changed since.
    fs::write(&note, "0".repeat(128)).expect("note");
    downgrade().expect_err("it is another archive");
    assert_eq!(version_of("dep").as_deref(), Some("2.0.0"));

    fs::write(&note, checksum(&archive)).expect("note");
    downgrade().expect("it is the published archive");
    assert_eq!(version_of("dep").as_deref(), Some("1.0.0"));
}

/// The same with a registry that signs its archives, and what the errors say.
#[test]
fn an_older_archive_is_verified_by_its_own_signature() {
    let fixture = Fixture::new(true);
    fixture.publish_update("dep");
    let archive = Fixture::cache_archive("dep", "1.0.0");
    let file = archive
        .file_name()
        .and_then(|name| name.to_str())
        .expect("a file name");
    let url = format!("https://example.invalid/{file}");
    let node = zoi_install::resolver::InstallNode {
        recommended: Vec::new(),
        pkg: types::Package {
            name: "dep".to_string(),
            repo: "core".to_string(),
            ..Default::default()
        },
        version: "1.0.0".to_string(),
        revision: "1".to_string(),
        sub_package: None,
        repo_type: "official".to_string(),
        description: String::new(),
        reason: types::InstallReason::Direct,
        source: "dep".to_string(),
        registry_handle: REGISTRY.to_string(),
        chosen_options: Vec::new(),
        chosen_optionals: Vec::new(),
        dependencies: Vec::new(),
        git_sha: None
    };
    let details = zoi_install::plan::PrebuiltDetails {
        info: types::PrebuiltInfo {
            folder: std::path::PathBuf::new(),
            hash_url: Some(format!("{url}.hash")),
            pgp_url: Some(format!("{url}.sig")),
            final_url: url,
            size_url: None,
            files_url: None,
            mirror_urls: Vec::new()
        },
        download_size: 0,
        delta: None,
        installed_size: 0
    };
    let fetch = || {
        zoi_install::installer::download_and_cache_archive(
            &node, &details, None, false, false
        )
    };
    let refused = || format!("{:#}", fetch().expect_err("it is refused"));

    let error = refused();
    assert!(error.contains("checksum of version 1.0.0-1"), "{error}");
    assert!(error.contains("only has the checksum of"), "{error}");
    assert!(error.contains("no trusted keys"), "{error}");

    let key = fixture.trust_a_key();

    let error = refused();
    assert!(error.contains("Signature of"), "{error}");
    assert!(error.contains("version 1.0.0-1 of 'dep'"), "{error}");

    sign(&archive, &key);
    let (path, record) = fetch().expect("its signature vouches for it");
    assert_eq!(path.file_name(), archive.file_name());
    let trusted = config::read_user_config()
        .expect("config")
        .default_registry
        .and_then(|registry| registry.authorities);
    assert_eq!(Some(record.signers), trusted);

    write_archive(&archive, "dep", "1.0.1");
    let error = refused();
    assert!(error.contains("Signature verification failed"), "{error}");
}

/// A version kept in the store needs neither an archive nor a registry.
#[test]
fn a_downgrade_activates_the_version_in_the_store() {
    let fixture = Fixture::new(true);
    fixture.publish("dep", "2.0.0", "", &[]);
    let data = "${pkgstore}/share/data.txt";
    let mut old = fixture.installed("dep", "1.0.0", Scope::User);
    old.installed_files = vec![data.to_string()].into();
    local::write_manifest(&old).expect("write manifest");
    let dir = local::get_package_dir(Scope::User, REGISTRY, "core", "dep")
        .expect("package directory");
    let stored = dir.join("1.0.0-1/share/data.txt");
    fs::create_dir_all(stored.parent().expect("parent")).expect("mkdir");
    fs::write(&stored, "dep 1.0.0").expect("write");
    let current = fixture.installed("dep", "2.0.0", Scope::User);
    let reason = types::InstallReason::Dependency {
        parent: "#testreg@core/app@1.0.0".to_string()
    };
    local::update_manifest_reason(&current, reason.clone()).expect("reason");

    cmd::downgrade::run("dep", Some("1.0.0"), None, true, None)
        .expect("downgrade");

    let build = build_of("dep", Scope::User).expect("installed");
    assert_eq!(build.version, "1.0.0");
    assert_eq!(build.reason, reason);
    assert_eq!(fs::read_to_string(&stored).expect("kept"), "dep 1.0.0");
}

/// What the store does not have cannot come from it: the archive is used, or
/// the error says why it is needed.
#[test]
fn a_downgrade_needs_the_archive_for_files_outside_the_store() {
    let fixture = Fixture::new(true);
    fixture.publish("dep", "2.0.0", "", &[]);
    fixture.installed_with("dep", &[(SHARED, "dep")]);
    fixture.installed("dep", "2.0.0", Scope::User);
    fs::remove_file(place_of(SHARED)).expect("2.0.0 does not have it");
    let downgrade =
        || cmd::downgrade::run("dep", Some("1.0.0"), None, true, None);

    let error = format!("{:#}", downgrade().expect_err("no archive"));
    assert!(error.contains("outside the package store"), "{error}");
    assert!(error.contains("offline"), "{error}");
    assert_eq!(version_of("dep").as_deref(), Some("2.0.0"));

    let archive = Fixture::cache_archive("dep", "1.0.0");
    write_archive_of(&archive, "dep", "1.0.0", "", &[(SHARED, "dep")]);
    let mut note = archive.clone().into_os_string();
    note.push(".hash");
    fs::write(&note, checksum(&archive)).expect("note");
    downgrade().expect("from the archive");
    assert_eq!(version_of("dep").as_deref(), Some("1.0.0"));
    assert_eq!(read_at(SHARED), "dep");
}

/// The store keeps no copy of a file an update replaced elsewhere, but the
/// archive cache still has the archive with it.
#[test]
fn a_rollback_takes_files_outside_the_store_from_the_archive() {
    let fixture = Fixture::new(true);
    fixture.publish("dep", "2.0.0", "", &[]);
    fixture.installed_with("dep", &[(SHARED, "old")]);
    let mut current = fixture.installed("dep", "2.0.0", Scope::User);
    current.installed_files = vec![SHARED.to_string()].into();
    let reason = types::InstallReason::Dependency {
        parent: "#testreg@core/app@1.0.0".to_string()
    };
    current.reason = reason.clone();
    local::write_manifest(&current).expect("write manifest");
    write_at(SHARED, "new");

    cmd::rollback::run("dep", None, true, None).expect_err("no archive");
    assert_eq!(version_of("dep").as_deref(), Some("2.0.0"));
    assert_eq!(read_at(SHARED), "new");

    let archive = Fixture::cache_archive("dep", "1.0.0");
    write_archive_of(&archive, "dep", "1.0.0", "", &[(SHARED, "old")]);
    let mut note = archive.clone().into_os_string();
    note.push(".hash");
    fs::write(&note, checksum(&archive)).expect("note");
    cmd::rollback::run("dep", None, true, None).expect("from the archive");
    let build = build_of("dep", Scope::User).expect("installed");
    assert_eq!(build.version, "1.0.0");
    assert_eq!(build.reason, reason);
    assert_eq!(read_at(SHARED), "old");
}

/// A build from before the package had an epoch keeps its name.
#[test]
fn a_cached_version_from_before_the_epoch_can_be_downgraded_to() {
    let fixture = Fixture::new(false);
    fixture.publish("dep", "2.0.0", "epoch = 1,", &[]);
    Fixture::cache_archive("dep", "9.0.0");
    let mut current = fixture.installed("dep", "2.0.0", Scope::User);
    current.epoch = 1;
    local::write_manifest(&current).expect("write manifest");

    cmd::downgrade::run("dep", Some("9.0.0"), None, true, None)
        .expect("downgrade");

    let build = build_of("dep", Scope::User).expect("installed");
    assert_eq!(build.store_version(), "9.0.0-1");
}

#[test]
fn yes_does_not_install_a_package_that_conflicts_with_an_installed_one() {
    let fixture = Fixture::new(true);
    let conflicts = r#"conflicts = { "other" }"#;
    fixture.publish_files("first", conflicts, &[]);
    fixture.publish("other", "1.0.0", "", &[]);
    let other = fixture.installed("other", "1.0.0", Scope::User);

    let error = format!("{:#}", install(&["@core/first"]).expect_err("no"));

    assert!(error.contains("'first' conflicts with"), "{error}");
    assert!(error.contains("zoi uninstall other"), "{error}");
    assert!(error.contains("without --yes"), "{error}");
    assert_eq!(version_of("first"), None);

    // The installed package can be the one that says so.
    fixture.publish_update("second");
    let mut names_second = other;
    names_second.conflicts = Some(vec!["second".to_string()]);
    local::write_manifest(&names_second).expect("write manifest");
    let error = format!("{:#}", install(&["@core/second"]).expect_err("no"));
    assert!(error.contains("'second' conflicts with"), "{error}");
    assert_eq!(version_of("second"), None);

    // Two that are installed already, although they conflict, stay so.
    fixture.installed("second", "1.0.0", Scope::User);
    update_all().expect("nothing new");
    assert_eq!(version_of("second").as_deref(), Some("2.0.0"));
}

#[test]
fn a_package_may_conflict_with_the_one_it_replaces() {
    let fixture = Fixture::new(true);
    let fields = r#"conflicts = { "other" }, replaces = { "@core/other" }"#;
    fixture.publish_files("first", fields, &[]);
    fixture.publish("other", "1.0.0", "", &[]);
    fixture.installed("other", "1.0.0", Scope::User);

    install(&["@core/first"]).expect("it takes its place");

    assert_eq!(version_of("first").as_deref(), Some("2.0.0"));
}

#[test]
#[cfg(unix)]
fn a_file_conflict_stops_an_install_before_other_package_managers() {
    let mut fixture = Fixture::new(true);
    fixture.publish("first", "2.0.0", "", &["npm:left-pad"]);
    let archive = Fixture::cache_archive("first", "2.0.0");
    write_archive_of(&archive, "first", "2.0.0", "", &[(SHARED, "first")]);
    Fixture::publish_hash("first", &checksum(&archive));
    write_at(SHARED, "mine");
    let log = fake_npm(&mut fixture);

    let error = install(&["@core/first"]).expect_err("a file conflict");

    assert!(format!("{error:#}").contains("shared.conf"), "{error:#}");
    assert!(!log.exists(), "npm was asked before the check");

    fs::remove_file(place_of(SHARED)).expect("moved away");
    install(&["@core/first"]).expect("nothing is in the way");
    let asked = fs::read_to_string(&log).expect("npm was asked");
    assert!(asked.contains("left-pad"), "{asked}");
    assert_eq!(version_of("first").as_deref(), Some("2.0.0"));
}

/// Packages that need each other can be installed together.
#[test]
fn packages_that_need_each_other_are_installed() {
    let fixture = Fixture::new(true);
    fixture.publish_with_deps("first", &["zoi:@core/second"]);
    fixture.publish_with_deps("second", &["zoi:@core/first"]);

    install(&["@core/first"]).expect("install");

    for name in ["first", "second"] {
        assert_eq!(version_of(name).as_deref(), Some("2.0.0"), "{name}");
    }
}

/// An installed package that no update is there for may need the old version
/// of another one. That update is held back, with those that need it.
#[test]
fn an_update_an_installed_package_does_not_accept_is_held_back() {
    let fixture = Fixture::new(true);
    fixture.publish("app", "1.0.0", "", &["zoi:@core/lib@<2"]);
    fixture.publish_update("lib");
    fixture.publish_update("first");
    fixture.publish_with_deps("needy", &["zoi:@core/lib@>=2"]);
    for name in ["lib", "first", "needy"] {
        fixture.installed(name, "1.0.0", Scope::User);
    }
    let mut app = fixture.installed("app", "1.0.0", Scope::User);
    app.dependencies_v2 = Some(types::DependenciesV2 {
        runtime: vec!["zoi:@core/lib@<2".to_string()],
        ..Default::default()
    });
    local::write_manifest(&app).expect("write manifest");
    let held = held_back();
    let [(lib, why_lib), (needy, why_needy)] = held.as_slice() else {
        panic!("two are held back: {held:?}");
    };
    assert_eq!((lib.as_str(), needy.as_str()), ("lib", "needy"));
    assert_eq!(why_lib, "@core/app needs @core/lib@<2");
    assert_eq!(why_needy, why_lib, "it needs the new lib");

    update_all().expect("the others are updated");

    assert_eq!(version_of("first").as_deref(), Some("2.0.0"));
    for name in ["lib", "needy", "app"] {
        assert_eq!(version_of(name).as_deref(), Some("1.0.0"), "{name}");
    }
    assert_eq!(changed_packages(), ["first"]);

    // Asked for by name, or needed by a new package, it is refused.
    cmd::update::run(
        false,
        &["@core/lib".to_string()],
        true,
        false,
        false,
        false,
        false,
        false
    )
    .expect_err("app needs the old version");
    fixture.publish_with_deps("fresh", &["zoi:@core/lib@>=2"]);
    let error = install(&["@core/fresh"]).expect_err("lib cannot be updated");
    assert!(
        format!("{error:#}").contains("@core/app needs @core/lib@<2"),
        "{error:#}"
    );
    assert_eq!(version_of("lib").as_deref(), Some("1.0.0"));
    assert_eq!(version_of("fresh"), None);
}

/// A registry can require that its archives name their package, which those
/// of old builds do not.
#[test]
fn a_registry_can_refuse_archives_that_name_no_package() {
    let fixture = Fixture::new(true);
    fixture.publish_update("first");
    let repo_yaml = fixture
        .tmp
        .path()
        .join("db")
        .join(REGISTRY)
        .join("repo.yaml");
    let plain = fs::read_to_string(&repo_yaml).expect("repo.yaml");
    fs::write(
        &repo_yaml,
        format!("{plain}require_package_identity: true\n")
    )
    .expect("repo.yaml");

    install(&["@core/first"]).expect_err("it names no package");
    assert_eq!(version_of("first"), None);

    fs::write(&repo_yaml, plain).expect("repo.yaml");
    install(&["@core/first"]).expect("not required");
}

/// Runs `zoi uninstall -y --scope user` for `name`.
fn uninstall(name: &str) -> anyhow::Result<()> {
    cmd::uninstall::run(
        &[name.to_string()],
        Some(InstallScope::User),
        false,
        false,
        false,
        true,
        false,
        None,
        false,
        false,
        false
    )
}

/// A removal that fails after some files went puts the package back, with
/// the configuration it had saved.
#[test]
fn a_removal_that_fails_halfway_is_put_back() {
    let fixture = Fixture::new(true);
    let fields = "backup = { \"etc/a.conf\", \"etc/b.conf\" },";
    let names = ["a.conf", "b.conf"];
    let dests = names.map(|name| format!("${{pkgstore}}/etc/{name}"));
    let files: Vec<(&str, &str)> = dests
        .iter()
        .map(|dest| (dest.as_str(), "packaged"))
        .collect();
    fixture.publish_files("dep", fields, &files);
    let mut dep = fixture.installed("dep", "2.0.0", Scope::User);
    dep.installed_files = dests.to_vec().into();
    dep.backup = Some(names.map(|name| format!("etc/{name}")).to_vec());
    local::write_manifest(&dep).expect("write manifest");
    let dir = local::get_package_dir(Scope::User, REGISTRY, "core", "dep")
        .expect("package directory");
    let etc = dir.join("2.0.0-1/etc");
    fs::create_dir_all(&etc).expect("mkdir");
    for name in names {
        fs::write(etc.join(name), format!("my {name}")).expect("write");
    }
    // The second file cannot be saved, when the first one is gone already.
    fs::create_dir(dir.join("b.conf.zoisave")).expect("mkdir");

    uninstall("dep").expect_err("a file cannot be saved");

    assert_eq!(version_of("dep").as_deref(), Some("2.0.0"));
    for name in names {
        let content = fs::read_to_string(etc.join(name)).expect(name);
        assert_eq!(content, format!("my {name}"));
    }
    assert_eq!(transaction::interrupted().expect("logs").len(), 0);
}

/// Removing a version kept in the store changes nothing about the installed
/// one, whose version can differ in the revision only. There is nothing to
/// undo: that would install the old version again.
#[test]
fn removing_a_kept_version_leaves_the_installed_one() {
    let fixture = Fixture::new(true);
    fixture.installed("dep", "1.0.0", Scope::User);
    fixture.installed("dep", "2.0.0", Scope::User);
    let mut current = fixture.installed("dep", "2.0.0", Scope::User);
    current.revision = "2".to_string();
    local::write_manifest(&current).expect("write manifest");
    let dir = local::get_package_dir(Scope::User, REGISTRY, "core", "dep")
        .expect("package directory");

    for kept in ["1.0.0", "2.0.0-1"] {
        uninstall(&format!("dep@{kept}")).expect("uninstall");
        let build = build_of("dep", Scope::User).expect("installed");
        assert_eq!(build.store_version(), "2.0.0-2");
    }

    assert!(!dir.join("1.0.0-1").exists());
    assert!(!dir.join("2.0.0-1").exists());
    assert_eq!(transaction::list_transactions().expect("logs").len(), 0);
}

/// An offline update is resolved with a copy of the registries, so a sync
/// after it was prepared does not change what it installs.
#[test]
fn an_update_from_copied_registries_is_the_one_that_was_prepared() {
    /// Looks for the archives, as at the update's boot.
    fn check() -> anyhow::Result<()> {
        zoi_core::utils::invalidate_run_caches();
        cmd::update::set_download_only(true);
        let found = update_all();
        cmd::update::set_download_only(false);
        found
    }

    let mut fixture = Fixture::new(true);
    fixture.installed("first", "1.0.0", Scope::User);
    fixture.publish_update("first");
    let live = fixture.tmp.path().join("db");
    let kept = fixture.tmp.path().join("kept");
    zoi_sync::copy_registries(&live, &kept).expect("copied");
    // A newer one is synced, whose archive is not in the cache.
    fixture.publish("first", "3.0.0", "", &[]);
    assert!(check().is_err());

    fixture.ctx.set_env_var("ZOI_DB_DIR", &kept);
    let platform = zoi_core::utils::get_platform().expect("platform");
    let archive = zoi_core::cache::get_archive_cache_root()
        .expect("cache")
        .join(format!("first-2.0.0-1-{platform}.zpa"));
    let prepared = fs::read(&archive).expect("the archive");
    fs::write(&archive, "another build").expect("write");
    assert!(check().is_err(), "it is not the archive that was prepared");
    fs::write(&archive, prepared).expect("write");
    check().expect("the archive is there");
    assert_eq!(version_of("first").as_deref(), Some("1.0.0"));
    update_all().expect("updated");
    assert_eq!(version_of("first").as_deref(), Some("2.0.0"));
    // What is installed is not recorded in the copy. Only Linux installs from
    // one, at the next boot.
    #[cfg(unix)]
    assert!(kept.join("local.db").is_symlink());
}

/// Runs `zoi update -y` for the package `name`, in no particular scope.
fn update_one(name: &str) -> anyhow::Result<()> {
    let names = [format!("@core/{name}")];
    cmd::update::run(false, &names, true, false, false, false, false, false)
}

/// Pins `name` to 1.0.0 as root, for the packages of the system.
fn pin_as_root(name: &str) {
    let state = zoi_core::utils::get_system_state_dir();
    fs::create_dir_all(&state).expect("state directory");
    fs::write(
        state.join("pinned.json"),
        format!(
            r#"[{{"source": "{name}", "version": "1.0.0", "kind": "keep"}}]"#
        )
    )
    .expect("pin");
}

/// Root's pin holds the system's copy, also when the update names the package
/// but no scope. A user's own copy is not held by it.
#[test]
fn a_named_update_respects_the_pins_of_root() {
    let fixture = Fixture::new(true);
    fixture.publish_update("lib");
    pin_as_root("lib");

    fixture.installed("lib", "1.0.0", Scope::System);
    update_one("lib").expect("it is skipped");
    let system = build_of("lib", Scope::System).expect("installed");
    assert_eq!(system.version, "1.0.0");
    assert_eq!(transaction::list_transactions().expect("logs").len(), 0);

    uninstall_from_system("lib");
    fixture.installed("lib", "1.0.0", Scope::User);
    update_one("lib").expect("update");
    assert_eq!(version_of("lib").as_deref(), Some("2.0.0"));
}

/// Takes the system's copy of `name` out of the store.
fn uninstall_from_system(name: &str) {
    let dir = local::get_package_dir(Scope::System, REGISTRY, "core", name)
        .expect("package directory");
    fs::remove_dir_all(dir).expect("remove");
}

/// What a system package needs may be pinned by root as well.
#[test]
fn a_dependency_in_the_system_respects_the_pins_of_root() {
    let fixture = Fixture::new(true);
    fixture.publish_update("lib");
    fixture.publish_with_deps("app", &["zoi:@core/lib@>=2"]);
    pin_as_root("lib");
    let resolve = |scope: Scope| {
        zoi_install::resolver::resolve_dependency_graph(
            &["@core/app".to_string()],
            Some(scope),
            false,
            true,
            false,
            None,
            true,
            None
        )
    };
    resolve(Scope::User).expect("the user has no pin");
    let Err(error) = resolve(Scope::System) else {
        panic!("lib is pinned to another version");
    };
    assert!(format!("{error:#}").contains("lib"), "{error:#}");
}

/// A build installs what it needs before the update begins. When the update
/// stops there, that is removed again; and it is not even started when an
/// archive is missing.
#[test]
fn build_dependencies_go_when_an_update_cannot_be_prepared() {
    let fixture = Fixture::new(true);
    fixture.publish_update("tool");
    fixture.publish(
        "built",
        "2.0.0",
        "types = { \"source\" }, zpa = false",
        &[]
    );
    let recipe = fixture
        .tmp
        .path()
        .join("db")
        .join(REGISTRY)
        .join("core/built/built.pkg.lua");
    let mut content = fs::read_to_string(&recipe).expect("recipe");
    content.push_str(
        "dependencies({ build = { required = { \"zoi:@core/tool\" } } \
         })\nfunction prepare() error(\"it does not build\") end\n"
    );
    fs::write(&recipe, content).expect("recipe");
    fixture.installed("built", "1.0.0", Scope::User);

    // The first only says how many packages failed.
    let updates: [(fn() -> anyhow::Result<()>, &str); 2] = [
        (|| update_one("built"), "failed to update"),
        (update_all, "Build failed for package 'built'")
    ];
    for (update, reason) in updates {
        let error = update().expect_err("it does not build");
        let error = format!("{error:#}");
        assert!(error.contains(reason), "{error}");
        assert_eq!(version_of("tool"), None);
        assert_eq!(version_of("built").as_deref(), Some("1.0.0"));
    }

    fixture.publish("missing", "2.0.0", "", &[]);
    fixture.installed("missing", "1.0.0", Scope::User);
    let error = format!("{:#}", update_all().expect_err("no archive"));
    assert!(error.contains("missing"), "{error}");
    assert!(!error.contains("Build failed"), "{error}");
    assert_eq!(version_of("tool"), None);
}

/// An installed dependency that is too old is only updated once the install
/// that needs it passed its checks, and goes back when the install fails.
#[test]
fn a_dependency_is_not_updated_for_an_install_that_does_not_happen() {
    let fixture = Fixture::new(true);
    let needs = ["zoi:@core/lib@>=2"];
    fixture.publish_update("lib");
    fixture.publish("other", "1.0.0", "", &[]);
    fixture.installed("lib", "1.0.0", Scope::User);
    fixture.installed("other", "1.0.0", Scope::User);

    // It conflicts with a package that is installed.
    let conflicts = r#"conflicts = { "other" }"#;
    fixture.publish("clash", "2.0.0", conflicts, &needs);
    let archive = Fixture::cache_archive("clash", "2.0.0");
    Fixture::publish_hash("clash", &checksum(&archive));
    let error = format!("{:#}", install(&["@core/clash"]).expect_err("no"));
    assert!(error.contains("'clash' conflicts with"), "{error}");
    assert_eq!(version_of("lib").as_deref(), Some("1.0.0"));
    assert_eq!(transaction::list_transactions().expect("logs").len(), 0);

    // The user says no.
    fixture.publish_with_deps("app", &needs);
    let outcome = install_with(&["@core/app"], false, None).expect("asked");
    assert_eq!(outcome, cmd::install::Outcome::Declined);
    assert_eq!(version_of("lib").as_deref(), Some("1.0.0"));

    // Its archive is not the published one.
    Fixture::publish_hash("app", &"0".repeat(128));
    install(&["@core/app"]).expect_err("another checksum");
    assert_eq!(version_of("app"), None);
    assert_eq!(version_of("lib").as_deref(), Some("1.0.0"));

    fixture.publish_with_deps("app", &needs);
    install(&["@core/app"]).expect("install");
    assert_eq!(version_of("app").as_deref(), Some("2.0.0"));
    assert_eq!(version_of("lib").as_deref(), Some("2.0.0"));
}

/// What `app` conflicts with is the build of its dependency that will be
/// there: not the old one, but the new one, before anything is changed.
#[test]
fn an_install_is_checked_against_the_updates_it_needs() {
    let fixture = Fixture::new(true);
    let conflicts = |name: &str| format!("conflicts = {{ \"{name}\" }}");

    // The installed build conflicts with it, the new one does not.
    let mut old = fixture.installed("freed", "1.0.0", Scope::User);
    old.conflicts = Some(vec!["app-one".to_string()]);
    local::write_manifest(&old).expect("write manifest");
    fixture.publish_update("freed");
    fixture.publish_with_deps("app-one", &["zoi:@core/freed@>=2"]);
    install(&["@core/app-one"]).expect("nothing conflicts afterwards");
    assert_eq!(version_of("app-one").as_deref(), Some("2.0.0"));
    assert_eq!(version_of("freed").as_deref(), Some("2.0.0"));

    // The new build conflicts with it, the installed one does not.
    let before = transaction::list_transactions().expect("logs").len();
    fixture.installed("hostile", "1.0.0", Scope::User);
    fixture.publish_files("hostile", &conflicts("app-two"), &[]);
    fixture.publish_with_deps("app-two", &["zoi:@core/hostile@>=2"]);
    let error = install(&["@core/app-two"]).expect_err("they conflict");
    let error = format!("{error:#}");
    assert!(error.contains("Package conflict"), "{error}");
    assert!(error.contains("app-two"), "{error}");
    assert_eq!(version_of("app-two"), None);
    assert_eq!(version_of("hostile").as_deref(), Some("1.0.0"));
    let after = transaction::list_transactions().expect("logs").len();
    assert_eq!(after, before, "nothing was started");
}

/// The files in the way are those of the updated dependency, not of the
/// build it replaces.
#[test]
fn files_are_checked_against_the_updates_an_install_needs() {
    let fixture = Fixture::new(true);
    let path = "${usrhome}/shared.conf";

    // The installed build has a file that the new one leaves to the app.
    fixture.installed_with("gives", &[(path, "gives 1")]);
    fixture.publish_update("gives");
    fixture.publish("taker", "2.0.0", "", &["zoi:@core/gives@>=2"]);
    let archive = Fixture::cache_archive("taker", "2.0.0");
    write_archive_of(&archive, "taker", "2.0.0", "", &[(path, "taker 2")]);
    Fixture::publish_hash("taker", &checksum(&archive));
    install(&["@core/taker"]).expect("the file is free by then");
    assert_eq!(version_of("gives").as_deref(), Some("2.0.0"));
    assert_eq!(read_at(path), "taker 2");

    // Only the new build has the file the app installs.
    let before = transaction::list_transactions().expect("logs").len();
    let path = "${usrhome}/other.conf";
    fixture.installed("grows", "1.0.0", Scope::User);
    fixture.publish_files("grows", "", &[(path, "grows 2")]);
    fixture.publish("late", "2.0.0", "", &["zoi:@core/grows@>=2"]);
    let archive = Fixture::cache_archive("late", "2.0.0");
    write_archive_of(&archive, "late", "2.0.0", "", &[(path, "late 2")]);
    Fixture::publish_hash("late", &checksum(&archive));
    let error = install(&["@core/late"]).expect_err("both have it");
    let error = format!("{error:#}");
    assert!(error.contains("other.conf"), "{error}");
    // Not by the install itself, for which `grows` would have been updated.
    assert!(!error.contains("Installation failed"), "{error}");
    assert_eq!(version_of("late"), None);
    assert_eq!(version_of("grows").as_deref(), Some("1.0.0"));
    assert!(!place_of(path).exists());
    let after = transaction::list_transactions().expect("logs").len();
    assert_eq!(after, before, "nothing was started");
}

/// The updates an install needs take space too, which has to be there before
/// the first of them.
#[test]
fn space_is_checked_for_the_updates_an_install_needs() {
    let fixture = Fixture::new(true);
    let huge = format!("installed_size = {}", 1_u64 << 60);
    fixture.installed("heavy", "1.0.0", Scope::User);
    let files = [("${pkgstore}/share/data.txt", "heavy 2")];
    fixture.publish_files("heavy", &huge, &files);
    fixture.publish_with_deps("light", &["zoi:@core/heavy@>=2"]);
    let error = install(&["@core/light"]).expect_err("no such disk");
    let error = format!("{error:#}");
    assert!(error.contains("disk space"), "{error}");
    assert!(!error.contains("could not update"), "{error}");
    assert_eq!(version_of("heavy").as_deref(), Some("1.0.0"));
    assert_eq!(version_of("light"), None);
    assert_eq!(transaction::list_transactions().expect("logs").len(), 0);
}

/// Nothing is updated for an install when a package would then have a
/// dependency it does not accept: neither one that is installed, nor one of
/// the new builds, which are resolved apart from each other.
#[test]
fn requirements_are_checked_against_the_updates_an_install_needs() {
    let fixture = Fixture::new(true);
    fixture.publish_update("base");
    fixture.installed("base", "1.0.0", Scope::User);
    let mut user = fixture.installed("user", "1.0.0", Scope::User);
    user.dependencies_v2 = Some(types::DependenciesV2 {
        runtime: vec!["zoi:@core/base@<2".to_string()],
        ..Default::default()
    });
    local::write_manifest(&user).expect("write manifest");

    fixture.publish_with_deps("wants", &["zoi:@core/base@>=2"]);
    let error = install(&["@core/wants"]).expect_err("user needs base 1");
    let error = format!("{error:#}");
    assert!(error.contains("@core/user needs @core/base@<2"), "{error}");
    assert_eq!(version_of("base").as_deref(), Some("1.0.0"));

    // The new build of `engine` does not accept the `part` that is installed
    // with `machine`, which needs that build.
    fixture.publish_update("part");
    fixture.publish_with_deps("engine", &["zoi:@core/part@<2"]);
    fixture.installed("part", "1.0.0", Scope::User);
    fixture.installed("engine", "1.0.0", Scope::User);
    fixture.publish_with_deps(
        "machine",
        &["zoi:@core/engine@>=2", "zoi:@core/part@>=2"]
    );
    let error = install(&["@core/machine"]).expect_err("engine needs part 1");
    let error = format!("{error:#}");
    assert!(error.contains("@core/part"), "{error}");
    for name in ["part", "engine"] {
        assert_eq!(version_of(name).as_deref(), Some("1.0.0"), "{name}");
    }
    assert_eq!(version_of("machine"), None);
    assert_eq!(transaction::list_transactions().expect("logs").len(), 0);
}

/// An optional dependency that was chosen comes back with the package, or
/// the undo does not begin.
#[test]
fn undoing_a_removal_restores_the_optional_dependency_that_was_chosen() {
    let fixture = Fixture::new(true);
    fixture.publish("app", "2.0.0", "", &[]);
    let recipe = fixture
        .tmp
        .path()
        .join("db")
        .join(REGISTRY)
        .join("core/app/app.pkg.lua");
    let mut content = fs::read_to_string(&recipe).expect("recipe");
    content.push_str(
        "dependencies({ runtime = { optional = { \"zoi:@core/extra:more \
         tools\" } } })\n"
    );
    fs::write(&recipe, content).expect("recipe");
    let archive = Fixture::cache_archive("app", "2.0.0");
    Fixture::publish_hash("app", &checksum(&archive));

    let mut app = fixture.installed("app", "2.0.0", Scope::User);
    app.installed_dependencies =
        vec![format!("zoi:#{REGISTRY}@core/extra@2.0.0")];
    app.chosen_optionals = vec!["zoi:@core/extra:more tools".to_string()];
    // Not in the store any more, so it comes from its archive.
    let dir = local::get_package_dir(Scope::User, REGISTRY, "core", "app")
        .expect("package directory");
    fs::remove_dir_all(dir).expect("remove");
    let mut tx = transaction::begin().expect("begin");
    transaction::record_operation(
        &mut tx,
        types::TransactionOperation::Uninstall {
            manifest: Box::new(app)
        }
    )
    .expect("record");
    transaction::commit(&tx.id).expect("commit");

    transaction::rollback(&tx.id).expect_err("extra cannot come back");
    assert_eq!(version_of("app"), None, "nothing was changed");

    fixture.publish_update("extra");
    transaction::rollback(&tx.id).expect("undone");
    assert_eq!(version_of("app").as_deref(), Some("2.0.0"));
    let extra = build_of("extra", Scope::User).expect("installed too");
    assert!(
        matches!(extra.reason, types::InstallReason::Dependency { .. }),
        "{:?}",
        extra.reason
    );
}

/// A package of another registry that is installed does not count as the
/// one of the same name here: the provider that was asked for is taken.
#[test]
fn an_installed_provider_is_one_of_the_same_registry() {
    let fixture = Fixture::new(true);
    let provides = r#"provides = { "virtual" }"#;
    fixture.publish("alpha", "2.0.0", provides, &[]);
    fixture.publish("beta", "2.0.0", provides, &[]);
    fixture.publish("app", "2.0.0", "", &["zoi:virtual"]);
    let has_beta = || {
        let sources = ["@core/app", "@core/alpha"].map(ToString::to_string);
        let (graph, _) = zoi_install::resolver::resolve_dependency_graph(
            &sources,
            Some(Scope::User),
            false,
            true,
            false,
            None,
            true,
            None
        )
        .expect("resolved");
        assert!(graph.nodes.values().any(|node| node.pkg.name == "alpha"));
        graph.nodes.values().any(|node| node.pkg.name == "beta")
    };
    let mut beta = fixture.installed("beta", "1.0.0", Scope::User);
    assert!(has_beta(), "the installed provider goes first");
    let dir = local::get_package_dir(Scope::User, REGISTRY, "core", "beta")
        .expect("package directory");
    fs::remove_dir_all(dir).expect("remove");
    beta.registry_handle = "elsewhere".to_string();
    local::write_manifest(&beta).expect("write manifest");
    assert!(!has_beta(), "it is another registry's");
}

/// The error names what failed after the transaction, also when finishing the
/// upgrade fails as well.
#[test]
fn a_failed_finish_does_not_hide_other_problems() {
    let fixture = Fixture::new(false);
    let old = fixture.installed("tool", "1.0.0", Scope::User);
    let new = fixture.installed("tool", "2.0.0", Scope::User);
    // Hooks are skipped in a target without a shell.
    zoi_core::sysroot::clear_sysroot();
    let package = types::Package {
        name: "tool".to_string(),
        repo: "core".to_string(),
        version: Some("2.0.0".to_string()),
        hooks: Some(types::Hooks {
            post_upgrade: Some(types::PlatformOrStringVec::StringVec(vec![
                "exit 3".to_string(),
            ])),
            ..Default::default()
        }),
        ..Default::default()
    };
    let finish = |package: &types::Package, problems: &[&str]| {
        let problems = problems.iter().map(ToString::to_string).collect();
        let upgrades = [(old.clone(), new.clone())];
        cmd::update::finish_upgraded(&upgrades, package, true, problems)
    };

    let error = finish(&package, &["the icon cache hook failed"])
        .expect_err("both failed")
        .to_string();
    assert!(error.contains("the icon cache hook failed"), "{error}");
    assert!(error.contains("the upgrade of 'tool'"), "{error}");
    assert!(error.contains("2 step(s)"), "{error}");

    let quiet = types::Package {
        hooks: None,
        ..package
    };
    finish(&quiet, &["the icon cache hook failed"]).expect_err("one failed");
    finish(&quiet, &[]).expect("nothing failed");
}

/// Set for this program when it runs as the one under test.
#[cfg(target_os = "linux")]
const ON_A_TERMINAL: &str = "ZOI_TEST_ON_A_TERMINAL";

/// What is left in a terminal, 80 columns wide, after this program ran
/// `test` alone in it, and all that was written.
#[cfg(target_os = "linux")]
fn run_on_a_terminal(test: &str) -> (Vec<String>, String) {
    use std::io::Read as _;
    use std::process::{Command, Stdio};

    let size = nix::pty::Winsize {
        ws_row: 24,
        ws_col: 80,
        ws_xpixel: 0,
        ws_ypixel: 0
    };
    let pty = nix::pty::openpty(Some(&size), None).expect("a terminal");
    let output = || Stdio::from(pty.slave.try_clone().expect("its other end"));
    let mut child =
        Command::new(std::env::current_exe().expect("the test binary"))
            .args(["--exact", test, "--nocapture"])
            .env(ON_A_TERMINAL, "1")
            .env("TERM", "xterm-256color")
            .env_remove("NO_COLOR")
            .stdin(Stdio::null())
            .stdout(output())
            .stderr(output())
            .spawn()
            .expect("the program starts");
    drop(pty.slave);
    let mut terminal = fs::File::from(pty.master);
    let mut written = Vec::new();
    let mut buffer = [0; 4096];
    // It ends with an error once nobody has the other end.
    while let Ok(count @ 1..) = terminal.read(&mut buffer) {
        written.extend_from_slice(buffer.get(..count).unwrap_or_default());
    }
    let written_text = String::from_utf8_lossy(&written).into_owned();
    let status = child.wait().expect("it ends");
    assert!(status.success(), "{written_text}");
    let mut parser = vt100::Parser::new(
        std::num::NonZeroU16::new(200).expect("rows"),
        vt100::Parser::<()>::DEFAULT_COLS,
        0
    );
    parser.process(&written);
    let rows = parser
        .screen()
        .rows(0, 80)
        .map(|row| row.trim_end().to_string())
        .collect();
    (rows, written_text)
}

#[cfg(target_os = "linux")]
#[test]
fn an_install_on_a_terminal_leaves_whole_lines() {
    let names = ["one", "two", "three", "four", "five"];
    if std::env::var_os(ON_A_TERMINAL).is_some() {
        // The test's name is in the first line.
        println!();
        let fixture = Fixture::new(true);
        for name in names {
            fixture.publish_with_deps(name, &[]);
        }
        install(
            &names
                .map(|name| format!("@core/{name}"))
                .each_ref()
                .map(String::as_str)
        )
        .expect("the install");
        let done = transaction::get_last_transaction_id().expect("the logs");
        transaction::rollback(&done.expect("the install")).expect("undone");
        println!("the last line");
        return;
    }
    let (rows, written) =
        run_on_a_terminal("an_install_on_a_terminal_leaves_whole_lines");
    // There was a live line, and it is gone.
    // Only the live line turns wrapping off.
    assert!(written.contains("\x1b[?7l"), "{written}");
    assert!(written.contains("\x1b[J"), "{written}");
    let all = rows.join("\n");
    assert!(!all.contains("Installing ["), "{all}");
    assert!(!all.contains("Downloading ["), "{all}");
    let summary = rows
        .iter()
        .filter(|row| row.starts_with(":: Installed 5 packages in "))
        .count();
    assert_eq!(summary, 1, "{all}");
    // Undoing it says as little.
    assert!(
        all.contains(":: Undid the changes to 5 packages in "),
        "{all}"
    );
    assert!(!all.contains("Removing"), "{all}");
    assert!(!all.contains("Uninstalling"), "{all}");
    assert!(rows.iter().any(|row| row == "the last line"), "{all}");
}

/// Which of `names` are installed for the user.
fn still_there<'a>(names: &[&'a str]) -> Vec<&'a str> {
    names
        .iter()
        .copied()
        .filter(|name| version_of(name).is_some())
        .collect()
}

/// `app`, whose update no longer needs `lib`, which needs `base`.
fn app_that_drops_lib() -> Fixture {
    let fixture = Fixture::new(true);
    fixture.installed_needing("base", false, &[]);
    fixture.installed_needing("lib", false, &["base"]);
    fixture.installed_needing("app", true, &["lib"]);
    fixture.publish_update("app");
    fixture
}

/// What an update no longer needs goes with what only that needed. What
/// another package needs, the user asked for, or nothing needed before the
/// update stays, as with `zoi uninstall`.
#[test]
fn an_update_removes_the_dependencies_it_leaves() {
    let fixture = Fixture::new(true);
    let names = ["base", "lib", "shared", "mine", "orphan", "other", "app"];
    fixture.installed_needing("base", false, &[]);
    fixture.installed_needing("lib", false, &["base"]);
    fixture.installed_needing("shared", false, &[]);
    fixture.installed_needing("mine", true, &[]);
    fixture.installed_needing("orphan", false, &[]);
    fixture.installed_needing("other", true, &["shared"]);
    fixture.installed_needing("app", true, &["lib", "shared", "mine"]);
    fixture.publish_update("app");

    let plan = cmd::update::plan_all(None, true, false).expect("a plan");
    let removed: Vec<&str> = plan
        .get("removed")
        .and_then(serde_json::Value::as_array)
        .expect("a list")
        .iter()
        .filter_map(|package| package.get("name")?.as_str())
        .collect();
    assert_eq!(removed, ["lib", "base"], "{plan}");
    assert_eq!(still_there(&names), names, "a plan changes nothing");

    update_all().expect("update");

    assert_eq!(version_of("app").as_deref(), Some("2.0.0"));
    assert_eq!(
        still_there(&names),
        ["shared", "mine", "orphan", "other", "app"]
    );
}

#[test]
fn a_named_update_removes_the_dependencies_it_leaves() {
    let _fixture = app_that_drops_lib();

    update_one("app").expect("update");

    assert_eq!(version_of("app").as_deref(), Some("2.0.0"));
    assert_eq!(still_there(&["base", "lib", "app"]), ["app"]);
}

/// A dependency moves from one updated package to another one, or to a new
/// package that comes with the update.
#[test]
fn a_dependency_another_update_needs_now_stays() {
    let fixture = Fixture::new(true);
    fixture.installed_needing("lib", false, &[]);
    fixture.installed_needing("base", false, &[]);
    fixture.installed_needing("app", true, &["lib", "base"]);
    fixture.installed_needing("other", true, &[]);
    fixture.publish_update("app");
    fixture.publish_with_deps("new", &["zoi:@core/base"]);
    fixture.publish_with_deps("other", &["zoi:@core/lib", "zoi:@core/new"]);

    update_all().expect("update");

    let names = ["lib", "base", "app", "other", "new"];
    assert_eq!(still_there(&names), names);
    assert_eq!(version_of("other").as_deref(), Some("2.0.0"));
}

/// There is no point in updating what is removed: its new build is not even
/// needed.
#[test]
fn a_dependency_that_goes_is_not_updated_first() {
    let fixture = app_that_drops_lib();
    fixture.publish("lib", "2.0.0", "", &["zoi:@core/base"]);

    update_all().expect("the archive of lib 2.0.0 is not there");

    assert_eq!(still_there(&["base", "lib", "app"]), ["app"]);
}

/// `--keep-deps` and the `clean_requirements_on_remove` setting keep them,
/// as for `zoi uninstall`.
#[test]
fn an_update_can_keep_the_dependencies_it_leaves() {
    let names = ["base", "lib", "app"];
    {
        let _fixture = app_that_drops_lib();
        cmd::update::set_keep_deps(true);
        let result = update_all();
        cmd::update::set_keep_deps(false);
        result.expect("update");
        assert_eq!(version_of("app").as_deref(), Some("2.0.0"));
        assert_eq!(still_there(&names), names);
    }
    let _fixture = app_that_drops_lib();
    let mut config = config::read_user_config().expect("config");
    config.clean_requirements_on_remove = false;
    config::write_user_config(&config).expect("config");
    update_all().expect("update");
    assert_eq!(version_of("app").as_deref(), Some("2.0.0"));
    assert_eq!(still_there(&names), names);
}

/// The removals belong to the update: one undo brings everything back.
#[test]
fn undoing_an_update_brings_back_what_it_removed() {
    let _fixture = app_that_drops_lib();
    update_all().expect("update");
    assert_eq!(still_there(&["base", "lib"]).len(), 0);

    let id = transaction::get_last_transaction_id().expect("the logs");
    transaction::rollback(&id.expect("the update")).expect("undone");

    for name in ["base", "lib", "app"] {
        assert_eq!(version_of(name).as_deref(), Some("1.0.0"), "{name}");
    }
    for name in ["base", "lib"] {
        let build = build_of(name, Scope::User).expect("installed");
        assert!(
            matches!(build.reason, types::InstallReason::Dependency { .. }),
            "{name}: {:?}",
            build.reason
        );
    }
}

/// Nothing is removed when the updates cannot be installed, or are only
/// downloaded.
#[test]
fn an_update_that_does_not_happen_removes_nothing() {
    let names = ["base", "lib", "app"];
    let fixture = app_that_drops_lib();
    cmd::update::set_download_only(true);
    let result = update_all();
    cmd::update::set_download_only(false);
    result.expect("the archive is there");
    assert_eq!(still_there(&names), names);

    fixture.publish("app", "3.0.0", "", &[]);
    update_all().expect_err("there is no archive");
    assert_eq!(version_of("app").as_deref(), Some("1.0.0"));
    assert_eq!(still_there(&names), names);
}

/// A removal that fails halfway undoes the update with it.
#[test]
fn a_dependency_removed_in_part_undoes_the_update() {
    let fixture = Fixture::new(true);
    let fields = "backup = { \"etc/a.conf\", \"etc/b.conf\" },";
    let names = ["a.conf", "b.conf"];
    let dests = names.map(|name| format!("${{pkgstore}}/etc/{name}"));
    let files: Vec<(&str, &str)> = dests
        .iter()
        .map(|dest| (dest.as_str(), "packaged"))
        .collect();
    let mut lib = fixture.installed_needing("lib", false, &[]);
    fixture.publish("lib", "1.0.0", fields, &[]);
    let archive = Fixture::cache_archive("lib", "1.0.0");
    write_archive_of(&archive, "lib", "1.0.0", fields, &files);
    Fixture::publish_hash("lib", &checksum(&archive));
    lib.installed_files = dests.to_vec().into();
    lib.backup = Some(names.map(|name| format!("etc/{name}")).to_vec());
    local::write_manifest(&lib).expect("write manifest");
    let dir = local::get_package_dir(Scope::User, REGISTRY, "core", "lib")
        .expect("package directory");
    let etc = dir.join("1.0.0-1/etc");
    fs::create_dir_all(&etc).expect("mkdir");
    for name in names {
        fs::write(etc.join(name), format!("my {name}")).expect("write");
    }
    // The second file cannot be saved, when the first one is gone already.
    fs::create_dir(dir.join("b.conf.zoisave")).expect("mkdir");
    fixture.installed_needing("app", true, &["lib"]);
    fixture.publish_update("app");

    update_all().expect_err("a file cannot be saved");

    assert_eq!(version_of("app").as_deref(), Some("1.0.0"));
    assert_eq!(version_of("lib").as_deref(), Some("1.0.0"));
    for name in names {
        let content = fs::read_to_string(etc.join(name)).expect(name);
        assert_eq!(content, format!("my {name}"));
    }
    assert_eq!(transaction::interrupted().expect("logs").len(), 0);
}

/// An optional dependency that was chosen stays chosen, also when nobody is
/// there to be asked, and so it is still needed.
#[test]
fn an_update_keeps_the_optional_dependencies_that_were_chosen() {
    let fixture = Fixture::new(true);
    fixture.installed_needing("extra", false, &[]);
    fixture.installed_needing("app", true, &["extra"]);
    let mut app = build_of("app", Scope::User).expect("installed");
    app.chosen_optionals = vec!["zoi:@core/extra:more tools".to_string()];
    local::write_manifest(&app).expect("write manifest");
    fixture.publish_update("app");
    let recipe = fixture
        .tmp
        .path()
        .join("db")
        .join(REGISTRY)
        .join("core/app/app.pkg.lua");
    let mut content = fs::read_to_string(&recipe).expect("recipe");
    content.push_str(
        "dependencies({ runtime = { optional = { \"zoi:@core/extra:even more \
         tools\" } } })\n"
    );
    fs::write(&recipe, content).expect("recipe");

    update_all().expect("update");

    let app = build_of("app", Scope::User).expect("installed");
    assert_eq!(app.version, "2.0.0");
    assert_eq!(app.chosen_optionals, ["zoi:@core/extra:even more tools"]);
    assert_eq!(version_of("extra").as_deref(), Some("1.0.0"));
}

/// A new build tells the installed package what its recipe says about
/// protection, also when that is all that changed.
#[test]
fn an_update_brings_the_protection_of_the_recipe() {
    let fixture = Fixture::new(true);
    fixture.publish_files("first", "protected = true,", &[]);
    fixture.installed("first", "1.0.0", Scope::User);
    let is_protected = || {
        local::get_installed_packages()
            .expect("installed")
            .iter()
            .any(|manifest| manifest.name == "first" && manifest.protected)
    };
    assert!(!is_protected());
    update_all().expect("update");
    assert_eq!(version_of("first").as_deref(), Some("2.0.0"));
    assert!(is_protected());
}

/// How much room a package takes is recorded, and told of one of which it is
/// not on record.
#[test]
fn the_installed_size_is_known() {
    let fixture = Fixture::new(true);
    fixture.publish_files("first", "", &[("${pkgstore}/share/first", "12345")]);
    fixture.installed("first", "1.0.0", Scope::User);
    update_all().expect("update");
    let mut manifest = local::get_installed_packages()
        .expect("installed")
        .into_iter()
        .find(|manifest| manifest.name == "first")
        .expect("it is installed");
    let recorded = manifest.installed_size.expect("a size");
    assert!(recorded >= 5, "{recorded}");
    let told = |manifest: &zoi_core::types::InstallManifest| {
        zoi::cmd::package_json::installed(manifest)
            .get("installed_size")
            .and_then(serde_json::Value::as_u64)
    };
    assert_eq!(told(&manifest), Some(recorded));
    manifest.installed_size = None;
    assert!(told(&manifest).is_some_and(|size| size >= 5));
}
