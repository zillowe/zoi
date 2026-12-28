//! Integration tests for package conflict detection and resolution.

use std::fs;
use std::path::Path;

use tempfile::tempdir;
use zoi::pkg::types::{Package, Scope};

mod common;

/// `package_files` records paths in placeholder form, such as
/// `${usrroot}/usr/bin/zoi`. `get_other_owners` is queried with real
/// filesystem paths during install, so the two forms have to agree or the
/// ownership check silently never matches and every shared file looks
/// unowned.
///
/// This pins the placeholder form the index is written in, because that is
/// the contract between install, uninstall and this lookup.
#[test]
fn test_placeholder_paths_are_indexed_and_matched_consistently() {
    let _ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("Failed to create temp dir");
    let root = tmp.path().to_path_buf();
    common::TestContextGuard::set_sysroot(root.clone());

    let registry = "conflict-test-registry";
    let conn = zoi_db::open_connection(registry).expect("Failed to open db");

    let owner = Package {
        name: "owner-pkg".to_string(),
        repo: "core".to_string(),
        version: Some("1.0.0".to_string()),
        description: "a package that owns a shared file".to_string(),
        ..Default::default()
    };
    let pkg_id = zoi_db::update_package(
        &conn,
        &owner,
        registry,
        Some(Scope::System),
        None,
        Some(&zoi::pkg::types::InstallReason::Direct)
    )
    .expect("Failed to insert package");

    // This is the exact form `pkg_install.rs` pushes into `installed_files`
    // for a file staged into the system root.
    let tracked = "${usrroot}/usr/share/iana-etc/protocols.iana";
    zoi_db::index_package_files(&conn, pkg_id, &[tracked.to_string()])
        .expect("Failed to index files");

    let owners = zoi_db::get_other_owners(&conn, tracked, None)
        .expect("Failed to query owners");
    assert_eq!(owners, vec!["owner-pkg".to_string()]);

    // Excluding the owning package's own id must report no competitor, which
    // is what lets a reinstall rewrite its own files without being treated as
    // a cross-package conflict.
    assert!(
        !zoi_db::has_other_owners(&conn, tracked, pkg_id)
            .expect("Failed to check owners")
    );

    // A path nobody indexed has no owners, so install treats it as a stray
    // file rather than a package overlap.
    let unrelated = "${usrroot}/etc/someone-elses-file";
    assert_eq!(
        zoi_db::get_other_owners(&conn, unrelated, None)
            .expect("Failed to query owners"),
        [] as [std::string::String; 0]
    );
}

/// A second package claiming the same path must be visible as a distinct
/// owner, which is the condition install reports as a conflict between two
/// packages rather than a stray file.
#[test]
fn test_shared_path_reports_the_other_owning_package() {
    let _ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("Failed to create temp dir");
    let root = tmp.path().to_path_buf();
    common::TestContextGuard::set_sysroot(root.clone());

    let registry = "conflict-shared-test-registry";
    let conn = zoi_db::open_connection(registry).expect("Failed to open db");

    let shared = "${usrroot}/etc/protocols";

    let first_pkg = Package {
        name: "first-pkg".to_string(),
        repo: "core".to_string(),
        version: Some("1.0.0".to_string()),
        description: "first claim".to_string(),
        ..Default::default()
    };
    let first = zoi_db::update_package(
        &conn,
        &first_pkg,
        registry,
        Some(Scope::System),
        None,
        Some(&zoi::pkg::types::InstallReason::Direct)
    )
    .expect("Failed to insert first package");
    zoi_db::index_package_files(&conn, first, &[shared.to_string()])
        .expect("Failed to index first");

    let second_pkg = Package {
        name: "second-pkg".to_string(),
        repo: "core".to_string(),
        version: Some("1.0.0".to_string()),
        description: "second claim".to_string(),
        ..Default::default()
    };
    let second = zoi_db::update_package(
        &conn,
        &second_pkg,
        registry,
        Some(Scope::System),
        None,
        Some(&zoi::pkg::types::InstallReason::Direct)
    )
    .expect("Failed to insert second package");

    // `second-pkg` is installing and does not yet own the path, so the only
    // competitor is `first-pkg`.
    let owners =
        zoi_db::get_other_owners(&conn, shared, Some(second)).expect("query");
    assert_eq!(owners, vec!["first-pkg".to_string()]);

    // Once both own it, uninstall must refuse to remove the file while any
    // other package still claims it.
    zoi_db::index_package_files(&conn, second, &[shared.to_string()])
        .expect("Failed to index second");
    assert!(
        zoi_db::has_other_owners(&conn, shared, first)
            .expect("has_other_owners")
    );
}

/// `${pkgstore}` expands to each package's own store directory, so two
/// packages recording `${pkgstore}/LICENSE.txt` do not share a file: uninstall
/// removes it, and install reports no conflict.
#[test]
fn test_package_store_paths_are_never_shared() {
    let _ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("Failed to create temp dir");
    common::TestContextGuard::set_sysroot(tmp.path().to_path_buf());

    let registry = "conflict-pkgstore-test-registry";
    let conn = zoi_db::open_connection(registry).expect("Failed to open db");
    let license = "${pkgstore}/LICENSE.txt";

    let mut ids = Vec::new();
    for name in ["store-a", "store-b"] {
        let pkg = Package {
            name: name.to_string(),
            repo: "main".to_string(),
            version: Some("1.0.0".to_string()),
            description: "store files".to_string(),
            ..Default::default()
        };
        let id = zoi_db::update_package(
            &conn,
            &pkg,
            registry,
            Some(Scope::User),
            None,
            Some(&zoi::pkg::types::InstallReason::Direct)
        )
        .expect("Failed to insert package");
        zoi_db::index_package_files(&conn, id, &[license.to_string()])
            .expect("Failed to index files");
        ids.push(id);
    }

    for id in ids {
        assert!(
            !zoi_db::has_other_owners(&conn, license, id)
                .expect("has_other_owners")
        );
        assert_eq!(
            zoi_db::get_other_owners(&conn, license, Some(id))
                .expect("get_other_owners"),
            Vec::<String>::new()
        );
    }
}

/// A link a package installs does not silently replace a file that is
/// already there; the same link is no conflict.
#[cfg(unix)]
#[test]
fn a_packaged_link_does_not_replace_a_file_unasked() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let root = tmp.path().join("root");
    ctx.set_env_var("HOME", tmp.path());
    ctx.set_env_var("ZOI_DB_DIR", tmp.path().join("db"));
    common::TestContextGuard::set_sysroot(root.clone());

    let platform = zoi_core::utils::get_platform().expect("platform");
    let recipe = tmp.path().join("vim.pkg.lua");
    fs::write(
        &recipe,
        r#"
metadata({
    name = "vim",
    repo = "core",
    version = "1.0.0",
    description = "test",
    maintainer = { name = "test", email = "test" },
    types = { "source" }
})

function prepare()
end

function package()
    zln("vim", "${usrroot}/usr/bin/vi")
end
"#
    )
    .expect("recipe");
    let out = tmp.path().join("out");
    fs::create_dir_all(&out).expect("mkdir");
    zoi_package::build::run(
        &recipe,
        Some("source"),
        std::slice::from_ref(&platform),
        None,
        zoi_core::types::SignMode::Embed,
        Some(&out),
        Some("1.0.0"),
        None,
        true,
        "native",
        None,
        false,
        false,
        false
    )
    .expect("build");
    let archive = out.join(format!("vim-1.0.0-1-{platform}.zpa"));
    let install = || {
        zoi_install::pkg_install::run(
            &archive,
            Some(Scope::System),
            "local",
            Some("1.0.0"),
            false,
            None,
            false,
            None
        )
    };

    let vi = root.join("usr/bin/vi");
    fs::create_dir_all(root.join("usr/bin")).expect("mkdir");
    fs::write(&vi, "the administrator's").expect("write");
    install().expect_err("nobody agreed to replace the file");
    assert_eq!(
        fs::read_to_string(&vi).expect("still there"),
        "the administrator's"
    );

    fs::remove_file(&vi).expect("remove");
    std::os::unix::fs::symlink("vim", &vi).expect("symlink");
    install().expect("the same link is no conflict");
}

/// Writes an archive of the package `tool` 1.0.0 with `entries`, a path and
/// its content each. `link` is a hard link to the last of them.
fn write_archive(path: &Path, entries: &[(&str, &[u8])], link: Option<&str>) {
    let file = fs::File::create(path).expect("create archive");
    let encoder = zstd::stream::write::Encoder::new(file, 0)
        .expect("zstd encoder")
        .auto_finish();
    let mut builder = tar::Builder::new(encoder);
    for (entry, content) in entries {
        let mut header = tar::Header::new_gnu();
        header.set_size(content.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder
            .append_data(&mut header, entry, *content)
            .expect("append file");
    }
    if let (Some(link), Some((target, _))) = (link, entries.last()) {
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Link);
        header.set_size(0);
        header.set_mode(0o644);
        builder
            .append_link(&mut header, link, target)
            .expect("append link");
    }
    builder.into_inner().expect("finish archive");
}

/// Nothing is downloaded any more to look for files in the way before the
/// archives are here. They are found then, whatever the archive looks like and
/// whether the transaction is checked as a whole or each package before it is
/// placed: the user is asked (nobody answers here), and `--yes` refuses.
#[test]
fn files_in_the_way_are_asked_about_before_they_are_overwritten() {
    const RECIPE: &str = r#"
metadata({
    name = "tool",
    repo = "core",
    version = "1.0.0",
    description = "test",
    maintainer = { name = "test", email = "test" },
    types = { "pre-compiled" }
})
"#;
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    ctx.set_env_var("HOME", tmp.path().join("home"));
    ctx.set_env_var("ZOI_DB_DIR", tmp.path().join("db"));
    common::TestContextGuard::set_sysroot(tmp.path().join("root"));
    let recipe = ("tool.pkg.lua", RECIPE.as_bytes());

    let new = b"the package's".as_slice();
    let hash = zoi_core::hash::bytes_digest(new);
    let mapping = zoi_core::types::ScopeMapping {
        files: vec![zoi_core::types::MappedFile {
            dest: "${usrhome}/.config/tool.conf".to_string(),
            hash: hash.clone(),
            mode: 0o644,
            mtime: None,
            owner: None,
            group: None,
            capabilities: None
        }],
        ..Default::default()
    };
    let manifest = serde_json::to_vec(&zoi_core::types::PooledZpaManifest {
        version: "2".to_string(),
        pool: [(
            hash.clone(),
            zoi_core::types::PoolFileEntry {
                size: new.len() as u64
            }
        )]
        .into(),
        mappings: [(
            String::new(),
            zoi_core::types::SubPackageMapping {
                scopes: [(Scope::User, mapping)].into(),
                ..Default::default()
            }
        )]
        .into()
    })
    .expect("manifest");
    let pooled = tmp.path().join("pooled.zpa");
    let object = format!("pool/{hash}");
    write_archive(
        &pooled,
        &[
            recipe,
            ("manifest.json", manifest.as_slice()),
            (object.as_str(), new)
        ],
        None
    );
    let old = tmp.path().join("old.zpa");
    write_archive(
        &old,
        &[recipe, ("data/usrhome/.config/tool.conf", new)],
        None
    );
    let linked = tmp.path().join("linked.zpa");
    write_archive(
        &linked,
        &[recipe, ("data/usrhome/.config/other.conf", new)],
        Some("data/usrhome/.config/tool.conf")
    );

    let node = zoi_install::resolver::InstallNode {
        pkg: Package {
            name: "tool".to_string(),
            repo: "core".to_string(),
            version: Some("1.0.0".to_string()),
            ..Default::default()
        },
        version: "1.0.0".to_string(),
        revision: "1".to_string(),
        sub_package: None,
        repo_type: "official".to_string(),
        description: String::new(),
        reason: zoi::pkg::types::InstallReason::Direct,
        source: "tool".to_string(),
        registry_handle: "local".to_string(),
        chosen_options: Vec::new(),
        chosen_optionals: Vec::new(),
        dependencies: Vec::new(),
        git_sha: None
    };
    let config = zoi_core::utils::get_target_user_home()
        .expect("home")
        .join(".config");
    fs::create_dir_all(&config).expect("mkdir");
    let conf = config.join("tool.conf");
    fs::write(&conf, "the user's").expect("write");

    for archive in [pooled, old, linked] {
        let prepared = zoi_install::installer::PreparedNode {
            archive_path: archive.clone(),
            install_method: "pre-compiled".to_string(),
            is_build: false,
            signature_verified: false
        };
        for (yes, expected) in
            [(false, "aborted by user"), (true, "--yes does not accept")]
        {
            let checked = zoi_install::file_conflicts::check_prepared(
                [(&node, &prepared)],
                yes
            );
            let placed = zoi_install::pkg_install::run(
                &archive,
                Some(Scope::User),
                "local",
                Some("1.0.0"),
                yes,
                None,
                false,
                None
            )
            .map(|_| ());
            for result in [checked, placed] {
                let error = format!(
                    "{:#}",
                    result.expect_err("the file would be overwritten")
                );
                assert!(
                    error.contains(expected),
                    "{} {error}",
                    archive.display()
                );
            }
            assert_eq!(
                fs::read_to_string(&conf).expect("still there"),
                "the user's",
                "{}",
                archive.display()
            );
        }
    }
}
