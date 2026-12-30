//! Regression tests for what install leaves in the store and outside it,
//! and what uninstall and rollback make of it: the stored package
//! definition of a local archive, shims, configuration files (`backup`),
//! shell completions of plain and split packages, `${usrhome}` and shims in
//! a sysroot, install hooks on upgrade, and conflicts between packages of
//! one transaction.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use tempfile::tempdir;
use zoi_core::types::{
    self, InstallReason, MappedFile, PoolFileEntry, PooledZpaManifest, Scope,
    ScopeMapping, SubPackageMapping
};
use zoi_core::utils;
use zoi_resolver::local;

mod common;

/// Sets up an isolated home and sysroot under a fresh temp directory.
fn isolated() -> (common::TestContextGuard, tempfile::TempDir) {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let root = tmp.path().to_path_buf();
    ctx.set_env_var("HOME", &root);
    ctx.remove_env_var("XDG_DATA_HOME");
    common::TestContextGuard::set_sysroot(root);
    (ctx, tmp)
}

/// Writes a tar + zstd archive holding the given regular-file entries.
fn write_archive(path: &Path, entries: &[(&str, &[u8])]) {
    let file = fs::File::create(path).expect("create archive");
    let encoder = zstd::stream::write::Encoder::new(file, 0)
        .expect("zstd encoder")
        .auto_finish();
    let mut builder = tar::Builder::new(encoder);
    for (name, data) in entries {
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder
            .append_data(&mut header, name, *data)
            .expect("append entry");
    }
    builder.into_inner().expect("finish tar");
}

/// A package definition named `name` with extra metadata fields `extra`.
fn definition(name: &str, extra: &str) -> String {
    format!(
        r#"metadata({{
    name = "{name}",
    repo = "core",
    version = "1.0.0",
    description = "test",
    maintainer = {{ name = "test", email = "test" }},
    types = {{ "pre-compiled" }},
    {extra}
}})
"#
    )
}

/// Builds a pooled user-scope archive of `name` whose files land at the
/// given `(destination, content)` pairs.
fn pooled_archive(
    dir: &Path,
    name: &str,
    extra: &str,
    files: &[(&str, &str)]
) -> PathBuf {
    let mut pool = BTreeMap::new();
    let mut mapping = ScopeMapping::default();
    let mut entries: Vec<(String, Vec<u8>)> = Vec::new();
    for (dest, content) in files {
        let hash = zoi_core::hash::bytes_digest(content.as_bytes());
        pool.insert(
            hash.clone(),
            PoolFileEntry {
                size: content.len() as u64
            }
        );
        mapping.files.push(MappedFile {
            dest: (*dest).to_string(),
            hash: hash.clone(),
            mode: 0o644,
            mtime: None,
            owner: None,
            group: None,
            capabilities: None
        });
        entries.push((format!("pool/{hash}"), content.as_bytes().to_vec()));
    }
    let mut scopes = BTreeMap::new();
    scopes.insert(Scope::User, mapping);
    let mut mappings = BTreeMap::new();
    mappings.insert(
        String::new(),
        SubPackageMapping {
            scopes,
            ..Default::default()
        }
    );
    let manifest = serde_json::to_vec(&PooledZpaManifest {
        version: "2".to_string(),
        pool,
        mappings
    })
    .expect("manifest json");
    let lua = definition(name, extra);
    let lua_name = format!("{name}.pkg.lua");
    let mut all: Vec<(&str, &[u8])> = vec![
        (lua_name.as_str(), lua.as_bytes()),
        ("manifest.json", manifest.as_slice()),
    ];
    for (entry, data) in &entries {
        all.push((entry.as_str(), data.as_slice()));
    }
    let archive = dir.join(format!("{name}.zpa"));
    write_archive(&archive, &all);
    archive
}

/// Installs `archive` in user scope and records it as the installer does
/// (manifest and stored definition), returning the manifest.
fn install(archive: &Path, name: &str, extra: &str) -> types::InstallManifest {
    let (installed_files, digests) = zoi_install::pkg_install::run(
        archive,
        Some(Scope::User),
        "local",
        Some("1.0.0"),
        true,
        None,
        true,
        None
    )
    .expect("install should succeed");
    let lua_path = archive.with_extension("pkg.lua");
    fs::write(&lua_path, definition(name, extra)).expect("write definition");
    let mut pkg = zoi_lua::parser::parse_lua_package(
        lua_path.to_str().expect("utf-8"),
        Some("1.0.0"),
        Some(Scope::User),
        true
    )
    .expect("parse definition");
    pkg.scope = Scope::User;
    let manifest = zoi_install::manifest::create_manifest(
        &pkg,
        InstallReason::Direct,
        Vec::new(),
        Some("pre-compiled".to_string()),
        installed_files,
        "local",
        "official".to_string(),
        &[],
        &[],
        None,
        digests
    )
    .expect("manifest");
    local::write_manifest(&manifest).expect("write manifest");
    zoi_install::installer::persist_package_source(&manifest, archive)
        .expect("persist source");
    manifest
}

/// The version directory of `name` 1.0.0 in user scope.
fn version_dir(name: &str) -> PathBuf {
    local::get_package_version_dir(
        Scope::User,
        "local",
        "core",
        name,
        "1.0.0-1"
    )
    .expect("version dir")
}

/// Removes `name` from user scope.
fn uninstall(name: &str) {
    zoi_uninstall::run(name, Some(Scope::User), true, true, false)
        .expect("uninstall should succeed");
}

/// A package installed from a local `.zpa` keeps its definition, not the
/// archive, so it can be uninstalled.
#[test]
fn a_local_archive_install_can_be_uninstalled() {
    let (_ctx, tmp) = isolated();
    let archive = pooled_archive(
        tmp.path(),
        "zpa-local",
        "",
        &[("${pkgstore}/share/data.txt", "data")]
    );
    let manifest = install(&archive, "zpa-local", "");
    let stored = local::get_package_source_path(&manifest).expect("path");
    let text = fs::read_to_string(&stored).expect("the stored definition");
    assert!(text.contains("metadata("), "{text}");

    uninstall("zpa-local");
    assert!(!version_dir("zpa-local").exists());
}

/// A build that has a command as a file of its own can take the place of the
/// link of that alternative, which is nobody's file. The link is replaced,
/// not what it leads to.
#[cfg(unix)]
#[test]
fn a_file_replaces_the_link_of_an_alternative() {
    let (_ctx, tmp) = isolated();
    let root = tmp.path();
    let bin = root.join("usr/bin");
    fs::create_dir_all(&bin).expect("mkdir");
    fs::write(bin.join("vim"), "vim").expect("vim");
    zoi_core::alternatives::register_in(
        root,
        &[types::AlternativeEntry {
            name: "vi".to_string(),
            path: "/usr/bin/vim".to_string(),
            link: "/usr/bin/vi".to_string(),
            priority: 50
        }],
        "vim"
    )
    .expect("register");
    let archive = pooled_archive(
        root,
        "old-vi",
        "",
        &[("${usrroot}/usr/bin/vi", "vi itself")]
    );
    install(&archive, "old-vi", "");
    let vi = bin.join("vi");
    assert!(!vi.is_symlink());
    assert_eq!(fs::read_to_string(&vi).expect("vi"), "vi itself");
    assert_eq!(fs::read_to_string(bin.join("vim")).expect("vim"), "vim");

    // The alternatives leave it alone now.
    zoi_core::alternatives::reconcile_in(root, &["old-vi".to_string()])
        .expect("reconcile");
    assert_eq!(fs::read_to_string(&vi).expect("vi"), "vi itself");
}

/// Uninstall removes only the shims Zoi made for the package's `bins`;
/// files in the bin directory it did not create stay.
#[cfg(unix)]
#[test]
fn uninstall_removes_only_its_own_shims() {
    let (_ctx, tmp) = isolated();
    let archive = pooled_archive(
        tmp.path(),
        "shimmed",
        r#"bins = { "shimmed", "other" },"#,
        &[("${pkgstore}/bin/shimmed", "#!/bin/sh\n")]
    );
    let bin_dir = utils::get_user_bin_dir().expect("bin dir");
    fs::create_dir_all(&bin_dir).expect("bin dir");
    // Not a shim: a program the user put there under a name the package
    // also lists.
    fs::write(bin_dir.join("other"), "mine").expect("write");
    install(&archive, "shimmed", r#"bins = { "shimmed", "other" },"#);
    // The install made no shim for `shimmed` (its file is not executable),
    // so stand in for one.
    std::os::unix::fs::symlink("/usr/bin/zoi", bin_dir.join("shimmed"))
        .expect("shim");

    uninstall("shimmed");
    assert!(fs::symlink_metadata(bin_dir.join("shimmed")).is_err());
    assert_eq!(
        fs::read_to_string(bin_dir.join("other")).expect("kept"),
        "mine"
    );
}

/// A package without `bins` never removes a file named like it from the bin
/// directory.
#[test]
fn a_package_without_bins_leaves_the_bin_directory_alone() {
    let (_ctx, tmp) = isolated();
    let archive = pooled_archive(
        tmp.path(),
        "nobins",
        "",
        &[("${pkgstore}/share/data.txt", "data")]
    );
    install(&archive, "nobins", "");
    let bin_dir = utils::get_user_bin_dir().expect("bin dir");
    fs::create_dir_all(&bin_dir).expect("bin dir");
    fs::write(bin_dir.join("nobins"), "not zoi's").expect("write");

    uninstall("nobins");
    assert!(bin_dir.join("nobins").exists());
}

/// Relative `backup` entries are store paths: a changed one is saved as
/// `.zoisave` (never read from the working directory), an unchanged one is
/// not, and the saved file does not keep the store's metadata around.
#[test]
fn changed_store_configuration_is_saved_on_uninstall() {
    let (mut ctx, tmp) = isolated();
    let cwd = tmp.path().join("cwd");
    fs::create_dir_all(cwd.join("etc")).expect("cwd");
    fs::write(cwd.join("etc/app.conf"), "cwd").expect("write");
    ctx.set_current_dir(&cwd);

    let extra = r#"backup = { "etc/app.conf" },"#;
    let archive = pooled_archive(
        tmp.path(),
        "cfg",
        extra,
        &[("${pkgstore}/etc/app.conf", "default")]
    );
    install(&archive, "cfg", extra);
    let conf = version_dir("cfg").join("etc/app.conf");
    assert_eq!(fs::read_to_string(&conf).expect("conf"), "default");
    fs::write(&conf, "changed").expect("edit");
    let package_dir = version_dir("cfg").parent().expect("parent").to_owned();

    uninstall("cfg");
    assert_eq!(
        fs::read_to_string(package_dir.join("app.conf.zoisave"))
            .expect("saved"),
        "changed"
    );
    assert_eq!(
        fs::read_to_string(cwd.join("etc/app.conf")).expect("untouched"),
        "cwd"
    );
    let left: Vec<String> = fs::read_dir(&package_dir)
        .expect("package dir")
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(left, vec!["app.conf.zoisave".to_string()]);

    // Unchanged: nothing is saved and the store goes completely.
    fs::remove_dir_all(&package_dir).expect("reset");
    install(&archive, "cfg", extra);
    uninstall("cfg");
    assert!(!package_dir.exists());
}

/// Reinstalling the same build keeps a store configuration file the user
/// changed; the package's version goes next to it as `.zoinew`.
#[test]
fn a_same_version_reinstall_keeps_changed_store_configuration() {
    let (_ctx, tmp) = isolated();
    let extra = r#"backup = { "etc/app.conf" },"#;
    let archive = pooled_archive(
        tmp.path(),
        "keepcfg",
        extra,
        &[("${pkgstore}/etc/app.conf", "default")]
    );
    install(&archive, "keepcfg", extra);
    let conf = version_dir("keepcfg").join("etc/app.conf");
    fs::write(&conf, "changed").expect("edit");

    install(&archive, "keepcfg", extra);
    assert_eq!(fs::read_to_string(&conf).expect("conf"), "changed");
    assert_eq!(
        fs::read_to_string(utils::zoinew_path(&conf)).expect("zoinew"),
        "default"
    );
    let pristine = utils::backup_original_path(&version_dir("keepcfg"), &conf);
    assert_eq!(fs::read_to_string(pristine).expect("pristine"), "default");
}

/// Completions are linked flat into the directories the shells read, are
/// recorded as installed files, and go with the package.
#[cfg(unix)]
#[test]
fn completions_are_linked_where_shells_read_them() {
    let (_ctx, tmp) = isolated();
    let archive = pooled_archive(
        tmp.path(),
        "comp",
        "",
        &[
            ("${pkgstore}/shell/zsh/_comp", "#compdef comp\n"),
            ("${pkgstore}/shell/bash/comp", "complete -F _c comp\n"),
            ("${pkgstore}/shell/fish/comp.fish", "complete -c comp\n")
        ]
    );
    let manifest = install(&archive, "comp", "");
    let zsh = utils::get_user_completions_dir("zsh")
        .expect("zsh dir")
        .join("_comp");
    let bash = utils::get_user_completions_dir("bash")
        .expect("bash dir")
        .join("comp");
    let fish = utils::get_user_completions_dir("fish")
        .expect("fish dir")
        .join("comp.fish");
    assert!(
        bash.ends_with("bash-completion/completions/comp"),
        "{bash:?}"
    );
    assert!(fish.ends_with("fish/vendor_completions.d/comp.fish"));
    for link in [&zsh, &bash, &fish] {
        assert!(
            fs::read_link(link)
                .is_ok_and(|t| t.starts_with(version_dir("comp"))),
            "{} should link into the store",
            link.display()
        );
        assert!(
            manifest
                .installed_files
                .contains(&utils::tracked_path(link, Scope::User)),
            "{} should be recorded",
            link.display()
        );
    }
    // Recorded links are not files outside the store: rollback relinks them.
    assert_eq!(
        zoi_uninstall::files_outside_store(&manifest),
        Vec::<String>::new()
    );

    uninstall("comp");
    for link in [&zsh, &bash, &fish] {
        assert!(fs::symlink_metadata(link).is_err(), "{}", link.display());
    }
}

/// A completion file already in place that is not one of the package's
/// links is not replaced without confirmation.
#[cfg(unix)]
#[test]
fn completions_do_not_replace_other_files_silently() {
    let (_ctx, tmp) = isolated();
    let zsh_dir = utils::get_user_completions_dir("zsh").expect("zsh dir");
    fs::create_dir_all(&zsh_dir).expect("mkdir");
    fs::write(zsh_dir.join("_mine"), "user's").expect("write");
    let archive = pooled_archive(
        tmp.path(),
        "mine",
        "",
        &[("${pkgstore}/shell/zsh/_mine", "#compdef mine\n")]
    );
    // `install` answers yes to prompts, so ask through the lower level with
    // `yes` off: a non-interactive "no" keeps the file.
    zoi_install::pkg_install::run(
        &archive,
        Some(Scope::User),
        "local",
        Some("1.0.0"),
        false,
        None,
        true,
        None
    )
    .expect("install should succeed");
    assert_eq!(
        fs::read_to_string(zsh_dir.join("_mine")).expect("kept"),
        "user's"
    );
}

/// A split package's sub-packages share a version directory. Uninstalling
/// one removes its own completion links only and keeps the store the other
/// one still uses, with the definition they share.
#[cfg(unix)]
#[test]
fn uninstalling_a_sub_package_keeps_its_siblings() {
    let (_ctx, _tmp) = isolated();
    let dir = version_dir("split");
    let zsh_dir = utils::get_user_completions_dir("zsh").expect("zsh dir");
    fs::create_dir_all(dir.join("shell/zsh")).expect("mkdir");
    fs::create_dir_all(&zsh_dir).expect("mkdir");
    for sub in ["a", "b"] {
        let file = dir.join(format!("shell/zsh/_{sub}"));
        fs::write(&file, "#compdef\n").expect("write");
        let link = zsh_dir.join(format!("_{sub}"));
        std::os::unix::fs::symlink(&file, &link).expect("link");
        let manifest = types::InstallManifest {
            sub_package: Some(sub.to_string()),
            installed_files: vec![
                format!("${{pkgstore}}/shell/zsh/_{sub}"),
                utils::tracked_path(&link, Scope::User),
            ]
            .into(),
            ..base_manifest("split", "1.0.0")
        };
        local::write_manifest(&manifest).expect("manifest");
    }
    fs::write(dir.join("package.pkg.lua"), definition("split", ""))
        .expect("definition");

    zoi_uninstall::run("split:a", Some(Scope::User), true, true, false)
        .expect("uninstall a");
    assert!(fs::symlink_metadata(zsh_dir.join("_a")).is_err());
    assert!(fs::symlink_metadata(zsh_dir.join("_b")).is_ok());
    assert!(dir.join("manifest-b.json").exists());
    assert!(dir.join("shell/zsh/_b").exists());
    assert!(dir.join("package.pkg.lua").exists());
}

/// Activating a stored version again (a pinned uninstall of the active
/// one) links its completions again.
#[cfg(unix)]
#[test]
fn reactivating_a_stored_version_restores_its_completions() {
    let (_ctx, _tmp) = isolated();
    let zsh_dir = utils::get_user_completions_dir("zsh").expect("zsh dir");
    fs::create_dir_all(&zsh_dir).expect("mkdir");
    let link = zsh_dir.join("_roll");
    for version in ["1.0.0", "2.0.0"] {
        let manifest = types::InstallManifest {
            installed_files: vec![
                "${pkgstore}/shell/zsh/_roll".to_string(),
                utils::tracked_path(&link, Scope::User),
            ]
            .into(),
            ..base_manifest("roll", version)
        };
        let dir = local::get_package_version_dir(
            Scope::User,
            "local",
            "core",
            "roll",
            &format!("{version}-1")
        )
        .expect("dir");
        fs::create_dir_all(dir.join("shell/zsh")).expect("mkdir");
        fs::write(dir.join("shell/zsh/_roll"), version).expect("write");
        local::write_manifest(&manifest).expect("manifest");
        let _ = fs::remove_file(&link);
        std::os::unix::fs::symlink(dir.join("shell/zsh/_roll"), &link)
            .expect("link");
    }

    zoi_uninstall::run("roll@2.0.0", Some(Scope::User), true, true, false)
        .expect("pinned uninstall");
    assert_eq!(fs::read_to_string(&link).expect("relinked"), "1.0.0");
}

/// A manifest for tests that stage the store by hand.
fn base_manifest(name: &str, version: &str) -> types::InstallManifest {
    serde_json::from_value(serde_json::json!({
        "name": name,
        "version": version,
        "repo": "core",
        "registry_handle": "local",
        "package_type": "package",
        "reason": "Direct",
        "scope": "user",
        "bins": null
    }))
    .expect("manifest")
}

/// In a sysroot, `${usrhome}` is the home directory inside it (like user
/// shims), and shims point at the target's own Zoi.
#[test]
fn a_sysroot_keeps_home_files_and_shims_inside_it() {
    let (_ctx, tmp) = isolated();
    let home = utils::get_target_user_home().expect("home");
    assert!(home.starts_with(tmp.path()));
    let expanded =
        utils::expand_placeholders("${usrhome}/x", Path::new(""), Scope::User)
            .expect("expand");
    assert_eq!(PathBuf::from(expanded), home.join("x"));
    assert!(
        utils::get_user_bin_dir()
            .expect("bin dir")
            .starts_with(&home)
    );
    assert_eq!(
        utils::shim_target().expect("target"),
        PathBuf::from("/usr/bin/zoi")
    );
}

/// Install hooks run on a first install only, never on an upgrade or for a
/// private install.
#[test]
fn install_hooks_run_on_first_installs_only() {
    let mut pkg = types::Package {
        hooks: Some(types::Hooks::default()),
        ..Default::default()
    };
    assert!(zoi_install::installer::runs_install_hooks(&pkg, false));
    assert!(!zoi_install::installer::runs_install_hooks(&pkg, true));
    pkg.install_private = true;
    assert!(!zoi_install::installer::runs_install_hooks(&pkg, false));
}

/// Packages of one transaction are checked against each other; providing
/// the same virtual package is not a conflict.
#[test]
fn packages_of_one_transaction_are_checked_against_each_other() {
    let pkg = |name: &str| types::Package {
        name: name.to_string(),
        repo: "core".to_string(),
        ..Default::default()
    };
    let mut a = pkg("a");
    a.conflicts = Some(vec!["b".to_string()]);
    let b = pkg("b");
    let found = zoi_install::preflight::get_transaction_conflicts(&[
        (&a, None),
        (&b, None)
    ]);
    assert_eq!(found.len(), 1, "{found:?}");

    let mut c = pkg("c");
    let mut d = pkg("d");
    c.provides = Some(vec!["editor".to_string()]);
    d.provides = Some(vec!["editor".to_string()]);
    assert_eq!(
        zoi_install::preflight::get_transaction_conflicts(&[
            (&c, None),
            (&d, None)
        ]),
        Vec::<String>::new()
    );

    c.bins = Some(vec!["tool".to_string()]);
    d.bins = Some(vec!["tool".to_string()]);
    assert_eq!(
        zoi_install::preflight::get_transaction_conflicts(&[
            (&c, None),
            (&d, None)
        ])
        .len(),
        1
    );

    // Sub-packages of one package declare the package's bins alike.
    let mut main = pkg("e");
    main.bins = Some(vec!["e".to_string()]);
    let libs = main.clone();
    assert_eq!(
        zoi_install::preflight::get_transaction_conflicts(&[
            (&main, Some("main")),
            (&libs, Some("libs"))
        ]),
        Vec::<String>::new()
    );
}

/// The version directory of `name` at `version` in user scope.
fn dir_of(name: &str, version: &str) -> PathBuf {
    local::get_package_version_dir(
        Scope::User,
        "local",
        "core",
        name,
        &format!("{version}-1")
    )
    .expect("version dir")
}

/// Puts a build with one file in the store by hand and makes it active.
fn stage(manifest: &types::InstallManifest) {
    let dir = dir_of(&manifest.name, &manifest.version);
    fs::create_dir_all(dir.join("lib")).expect("mkdir");
    fs::write(dir.join("lib/data"), &manifest.version).expect("write");
    fs::write(dir.join("package.pkg.lua"), definition(&manifest.name, ""))
        .expect("definition");
    local::write_manifest(manifest).expect("manifest");
}

/// Whether `name` is installed in user scope.
fn is_installed(name: &str) -> bool {
    local::is_package_installed(name, Some("core"), None, Scope::User)
        .expect("lookup")
        .is_some()
}

/// The versions kept from before an update go with the package.
#[test]
fn uninstall_removes_the_kept_older_versions() {
    let (_ctx, _tmp) = isolated();
    for version in ["1.0.0", "2.0.0"] {
        stage(&types::InstallManifest {
            installed_files: vec!["${pkgstore}/lib/data".to_string()].into(),
            ..base_manifest("updated", version)
        });
    }
    uninstall("updated");
    let package_dir = dir_of("updated", "1.0.0");
    let package_dir = package_dir.parent().expect("parent");
    assert!(!package_dir.exists());
}

/// A pinned uninstall does not go back to a version whose files outside the
/// store are gone.
#[test]
fn a_version_with_files_outside_the_store_is_not_activated() {
    let (_ctx, _tmp) = isolated();
    for version in ["1.0.0", "2.0.0"] {
        stage(&types::InstallManifest {
            installed_files: vec!["${usrhome}/.outside".to_string()].into(),
            ..base_manifest("outside", version)
        });
    }
    zoi_uninstall::run("outside@2.0.0", Some(Scope::User), true, true, false)
        .expect("pinned uninstall");
    assert!(!is_installed("outside"));
}

/// A file another package's manifest lists stays, although the database
/// knows neither package.
#[test]
fn a_shared_file_stays_without_a_database_row() {
    let (_ctx, _tmp) = isolated();
    let entry = "${usrhome}/.shared";
    for name in ["sharing-a", "sharing-b"] {
        stage(&types::InstallManifest {
            installed_files: vec![entry.to_string()].into(),
            ..base_manifest(name, "1.0.0")
        });
    }
    let file = PathBuf::from(
        utils::expand_placeholders(entry, Path::new(""), Scope::User)
            .expect("expand")
    );
    fs::create_dir_all(file.parent().expect("parent")).expect("mkdir");
    fs::write(&file, "shared").expect("write");

    uninstall("sharing-a");
    assert!(file.exists());
    uninstall("sharing-b");
    assert!(!file.exists());
}

/// Two configuration files with one name are both saved.
#[test]
fn configuration_files_with_the_same_name_are_all_saved() {
    let (_ctx, tmp) = isolated();
    let extra = r#"backup = { "etc/a/app.conf", "etc/b/app.conf" },"#;
    let archive = pooled_archive(
        tmp.path(),
        "twocfg",
        extra,
        &[
            ("${pkgstore}/etc/a/app.conf", "default a"),
            ("${pkgstore}/etc/b/app.conf", "default b")
        ]
    );
    install(&archive, "twocfg", extra);
    let dir = version_dir("twocfg");
    let package_dir = dir.parent().expect("parent").to_owned();
    for name in ["a", "b"] {
        fs::write(dir.join("etc").join(name).join("app.conf"), name)
            .expect("edit");
    }
    uninstall("twocfg");
    for name in ["a", "b"] {
        let saved = package_dir.join(format!("etc-{name}-app.conf.zoisave"));
        assert_eq!(fs::read_to_string(saved).expect("saved"), name);
    }
}

/// The directories in the names of saved files are told apart from a `-` in
/// a name.
#[test]
fn saved_configuration_files_never_share_a_name() {
    let (_ctx, tmp) = isolated();
    let files = [
        "etc/a-b/c.toml",
        "etc/a/b/c.toml",
        "etc/a%2Db/c.toml",
        "etc/a/b-c.toml",
        "etc-a-b-c.toml",
        "etc/d/c.toml"
    ];
    let extra = format!("backup = {{ \"{}\" }},", files.join("\", \""));
    let placed: Vec<(String, String)> = files
        .iter()
        .map(|file| {
            (format!("${{pkgstore}}/{file}"), format!("default {file}"))
        })
        .collect();
    let placed: Vec<(&str, &str)> = placed
        .iter()
        .map(|(file, content)| (file.as_str(), content.as_str()))
        .collect();
    let archive = pooled_archive(tmp.path(), "names", &extra, &placed);
    install(&archive, "names", &extra);
    let dir = version_dir("names");
    let package_dir = dir.parent().expect("parent").to_owned();
    for file in files {
        fs::write(dir.join(file), file).expect("edit");
    }
    uninstall("names");
    let mut saved: Vec<String> = fs::read_dir(&package_dir)
        .expect("package directory")
        .flatten()
        .filter(|entry| {
            entry.file_name().to_string_lossy().ends_with(".zoisave")
        })
        .map(|entry| fs::read_to_string(entry.path()).expect("saved"))
        .collect();
    saved.sort();
    let mut files = files.map(ToString::to_string).to_vec();
    files.sort();
    assert_eq!(saved, files);
    // One that nothing collides with keeps its plain name.
    assert!(package_dir.join("etc-d-c.toml.zoisave").is_file());
}

/// A changed configuration file that cannot be saved is not deleted.
#[test]
fn an_unsaved_configuration_file_stops_the_uninstall() {
    let (_ctx, tmp) = isolated();
    let extra = r#"backup = { "etc/app.conf" },"#;
    let archive = pooled_archive(
        tmp.path(),
        "nosave",
        extra,
        &[("${pkgstore}/etc/app.conf", "default")]
    );
    install(&archive, "nosave", extra);
    let conf = version_dir("nosave").join("etc/app.conf");
    fs::write(&conf, "changed").expect("edit");
    let dir = version_dir("nosave");
    let package_dir = dir.parent().expect("parent");
    // A directory is in the way of the saved file.
    fs::create_dir_all(package_dir.join("app.conf.zoisave")).expect("mkdir");

    zoi_uninstall::run("nosave", Some(Scope::User), true, true, false)
        .expect_err("the file cannot be saved");
    assert_eq!(fs::read_to_string(&conf).expect("conf"), "changed");
}

/// Only directories that belong to no version are cleaned up.
#[test]
fn store_cleanup_takes_only_what_no_version_uses() {
    use zoi_uninstall::leftovers;

    let (_ctx, _tmp) = isolated();
    stage(&base_manifest("tidy", "1.0.0"));
    stage(&base_manifest("tidy", "2.0.0"));
    assert_eq!(
        leftovers::find(Scope::User).expect("find"),
        Vec::<PathBuf>::new()
    );

    let package_dir = dir_of("tidy", "2.0.0");
    let package_dir = package_dir.parent().expect("parent");
    let orphan = package_dir.join("0.9.0-1");
    let half = package_dir.join(".tmp-install-1");
    for dir in [&orphan, &half] {
        fs::create_dir_all(dir.join("bin")).expect("mkdir");
        fs::write(dir.join("bin/x"), "12345").expect("write");
    }
    let found = leftovers::find(Scope::User).expect("find");
    assert_eq!(found, [half.clone(), orphan.clone()]);
    assert_eq!(leftovers::size(&orphan), 5);
    let plan = zoi::cmd::cache::store_plan().expect("a plan");
    assert_eq!(plan.get("total"), Some(&10.into()));
    assert_eq!(
        plan.pointer("/leftovers/1"),
        Some(&serde_json::json!({
            "path": orphan, "scope": "user", "bytes": 5
        }))
    );
    for dir in &found {
        leftovers::remove(dir).expect("remove");
    }
    assert!(!orphan.exists() && !half.exists());
    assert!(is_installed("tidy"));
    assert!(dir_of("tidy", "1.0.0").exists());
}

/// A checkout can bring a link as its store. The directories it leads to are
/// nobody's leftovers.
#[cfg(unix)]
#[test]
fn store_cleanup_does_not_follow_a_link_in_a_project() {
    use zoi_uninstall::leftovers;

    let (mut ctx, tmp) = isolated();
    let project = tmp.path().join("project");
    let documents = tmp.path().join("victim/documents");
    fs::create_dir_all(documents.join("work")).expect("mkdir");
    fs::write(documents.join("work/thesis"), "").expect("write");
    let store = project.join(".zoi/pkgs/store");
    fs::create_dir_all(store.join("id-app/1.0.0-1")).expect("mkdir");
    ctx.set_current_dir(&project);
    assert_eq!(leftovers::find(Scope::Project).expect("find").len(), 1);

    for link in [&store, &project.join(".zoi/pkgs"), &project.join(".zoi")] {
        fs::remove_dir_all(project.join(".zoi")).expect("remove");
        fs::create_dir_all(link.parent().expect("parent")).expect("mkdir");
        let victim = tmp.path().join("victim");
        // Whatever part of the path is the link, it leads to `victim`.
        let rest = store.strip_prefix(link).expect("below");
        let target = tmp.path().join("target");
        let _ = fs::remove_dir_all(&target);
        let place = target.join(rest);
        let link_target = if rest.as_os_str().is_empty() {
            victim
        } else {
            fs::create_dir_all(place.parent().expect("parent")).expect("mkdir");
            fs::create_dir_all(place.join("documents/work")).expect("mkdir");
            target
        };
        std::os::unix::fs::symlink(link_target, link).expect("link");
        assert_eq!(
            leftovers::find(Scope::Project).expect("find"),
            Vec::<PathBuf>::new(),
            "{}",
            link.display()
        );
        fs::remove_file(link).expect("remove the link");
        fs::create_dir_all(project.join(".zoi")).expect("mkdir");
    }
}

/// The root helper records the files of what it installs in its own
/// database, where the next install looks for their owner, and an uninstall
/// drops them.
#[test]
fn the_install_helper_records_the_owner_of_files() {
    let (_ctx, tmp) = isolated();
    let archive =
        pooled_archive(tmp.path(), "owned", "", &[("${usrhome}/.owned", "x")]);
    let recipe = tmp.path().join("owned.pkg.lua");
    fs::write(&recipe, definition("owned", "")).expect("recipe");
    let mut pkg = zoi_lua::parser::parse_lua_package(
        recipe.to_str().expect("utf-8"),
        Some("1.0.0"),
        Some(Scope::User),
        true
    )
    .expect("parse definition");
    pkg.scope = Scope::User;
    let node = zoi_install::resolver::InstallNode {
        recommended: Vec::new(),
        version: "1.0.0".to_string(),
        revision: pkg.revision.clone(),
        pkg,
        sub_package: None,
        repo_type: "official".to_string(),
        description: String::new(),
        reason: InstallReason::Direct,
        source: recipe.to_string_lossy().into_owned(),
        registry_handle: "local".to_string(),
        chosen_options: Vec::new(),
        chosen_optionals: Vec::new(),
        dependencies: Vec::new(),
        git_sha: None
    };
    let mut input = tempfile::NamedTempFile::new().expect("input");
    std::io::Write::write_all(
        &mut input,
        &serde_json::to_vec(&node).expect("json")
    )
    .expect("write");
    zoi::pkg::helper::elevate_install_node(
        &zoi::cmd::helper::ElevateInstallNodeCommand {
            archive_digest: None,
            signers: vec!["A".repeat(40)],
            condensed: false,
            verbose: false,
            node_json: input.path().to_path_buf(),
            archive,
            install_method: "pre-compiled".to_string(),
            yes: true,
            link_bins: true,
            files_checked: false,
            claimed_json: None,
            whole_json: None
        }
    )
    .expect("installs");
    // Else its hooks would be asked about, or left out without a terminal.
    let manifest =
        zoi::pkg::local::is_package_installed("owned", None, None, Scope::User)
            .expect("the store")
            .expect("it is installed");
    assert!(manifest.signature_verified);

    let owners = || {
        let conn = zoi::pkg::db::open_connection("local").expect("database");
        zoi::pkg::db::get_other_owners(&conn, "${usrhome}/.owned", None)
            .expect("owners")
    };
    assert_eq!(owners(), ["owned"]);
    uninstall("owned");
    assert_eq!(owners(), Vec::<String>::new());
}
