//! Packages that only add files are installed without waiting for what they
//! depend on; all of them are there in the end, or none. Their archives are
//! read once.
#![cfg(target_os = "linux")]

use std::fs;
use std::path::Path;
use std::sync::Arc;

use tempfile::tempdir;
use zoi::Scope;
use zoi::pkg::local;

mod common;

/// Writes a recipe for `name` with `extra` at its end.
fn recipe(root: &Path, name: &str, extra: &str) {
    let dir = root.join(name);
    fs::create_dir_all(&dir).expect("mkdir");
    fs::write(
        dir.join(format!("{name}.pkg.lua")),
        format!(
            r#"metadata({{
    name = "{name}", repo = "core", version = "1.0.0",
    description = "test fixture", types = {{ "source" }},
    maintainer = {{ name = "test", email = "test" }}
}})
{extra}
"#
        )
    )
    .expect("recipe");
}

/// What the checks of a transaction read of an archive is used again, but
/// not when the archive changed, and not later.
#[test]
fn a_transaction_reads_an_archive_once() {
    use zoi_install::archive_trust::{keep_scans, read_manifest, scan_archive};

    let _ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let archive = tmp.path().join("app-1.0.0-1.zpa");
    let write = |content: &str, age: u64| {
        let files = [("${pkgstore}/bin/app", content)];
        common::write_zpa(&archive, "app", "-- recipe", &files);
        fs::File::options()
            .write(true)
            .open(&archive)
            .and_then(|file| {
                file.set_modified(
                    std::time::SystemTime::now()
                        - std::time::Duration::from_secs(age)
                )
            })
            .expect("a time");
    };
    let scan = || scan_archive(&archive).expect("an archive");
    let manifest = || {
        let manifest = read_manifest(&archive).expect("a manifest");
        manifest.pool.into_keys().next().expect("a file")
    };

    write("one", 100);
    assert!(!Arc::ptr_eq(&scan(), &scan()), "nothing is kept");

    let kept = keep_scans();
    let first = scan();
    assert!(Arc::ptr_eq(&first, &scan()));
    let one = manifest();
    write("two", 50);
    let second = scan();
    assert!(!Arc::ptr_eq(&first, &second));
    assert_ne!(manifest(), one);
    drop(kept);
    assert!(!Arc::ptr_eq(&second, &scan()));
}

/// `app` is installed while the hook of `base`, which it depends on, still
/// runs. When that fails, `app` is removed again; when not, `base` knows that
/// `app` needs it. A package with a hook of its own waits for both.
#[test]
fn a_package_without_hooks_does_not_wait() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let root = tmp.path().canonicalize().expect("path");
    ctx.set_current_dir(&root);
    fs::write(root.join("zoi.lua"), "project({ name = \"test\" })\n")
        .expect("zoi.lua");
    let at = |name: &str| root.join(name).display().to_string();
    let install = || {
        zoi::install_sources(
            &[at("last/last.pkg.lua")],
            &zoi::SourceInstallOptions {
                yes: true,
                scope_override: Some(Scope::Project),
                ..Default::default()
            }
        )
    };
    let installed = || {
        let mut names: Vec<String> = local::installed_in_scope(Scope::Project)
            .expect("the store is readable")
            .iter()
            .map(|manifest| manifest.name.clone())
            .collect();
        names.sort();
        names
    };

    // It ends when `app` is there, with an error if the test asks for one.
    let hook = format!(
        "for i in $(seq 200); do if ls '{}'/*-app/*/manifest.* >/dev/null \
         2>&1; then touch '{}'; break; fi; sleep 0.05; done; test ! -e '{}'",
        at(".zoi/pkgs/store"),
        at("app-was-first"),
        at("fail")
    );
    recipe(
        &root,
        "base",
        &format!("hooks({{ post_install = {{ [[{hook}]] }} }})")
    );
    recipe(
        &root,
        "app",
        "dependencies({ runtime = { \"zoi:../base/base.pkg.lua\" } })"
    );
    recipe(
        &root,
        "last",
        &format!(
            "dependencies({{ runtime = {{ \"zoi:../app/app.pkg.lua\" }} \
             }})\nhooks({{ pre_install = {{ [[touch '{}']] }} }})",
            at("last-started")
        )
    );

    fs::write(root.join("fail"), "").expect("fail");
    let error = install().expect_err("the hook of base fails");
    assert!(root.join("app-was-first").exists(), "{error:#}");
    assert!(!root.join("last-started").exists(), "it waits for base");
    assert_eq!(installed(), Vec::<String>::new(), "{error:#}");

    fs::remove_file(root.join("fail")).expect("no failure");
    fs::remove_file(root.join("app-was-first")).expect("again");
    install().expect("installs");
    assert!(root.join("app-was-first").exists());
    assert!(root.join("last-started").exists());
    assert_eq!(installed(), ["app", "base", "last"]);
    for (package, needed_by) in [("base", "app"), ("app", "last")] {
        let dir =
            local::get_package_dir(Scope::Project, "local", "core", package)
                .expect("directory");
        let dependents = local::get_dependents(&dir).expect("dependents");
        assert!(
            dependents
                .iter()
                .any(|id| id.contains(&format!("core/{needed_by}"))),
            "{package}: {dependents:?}"
        );
    }
}
