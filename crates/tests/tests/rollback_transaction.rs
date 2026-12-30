//! Rolling back a failed install transaction removes exactly the packages it
//! installed, in any order, without touching packages installed before it.

use std::fs;
use std::path::Path;

use tempfile::tempdir;
use zoi::cmd;
use zoi::pkg::{local, resolve, transaction, types, uninstall};
use zoi_core::types::Scope;

mod common;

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

const SCOPE: types::Scope = types::Scope::User;

fn manifest(name: &str, deps: &[&str]) -> types::InstallManifest {
    types::InstallManifest {
        name: name.to_string(),
        version: "1.0.0".to_string(),
        epoch: 0,
        revision: "1".to_string(),
        sub_package: None,
        repo: "core".to_string(),
        repo_type: "official".to_string(),
        registry_handle: "local".to_string(),
        package_type: types::PackageType::Package,
        description: String::new(),
        reason: types::InstallReason::Direct,
        scope: SCOPE,
        bins: None,
        alternatives: None,
        conflicts: None,
        replaces: None,
        provides: None,
        detected_deps: None,
        backup: None,
        recommended: Vec::new(),
        protected: false,
        installed_dependencies: deps
            .iter()
            .map(|d| format!("zoi:#local@core/{d}@1.0.0"))
            .collect(),
        dependencies_v2: None,
        chosen_options: vec![],
        chosen_optionals: vec![],
        install_method: Some("test".to_string()),
        platform: zoi_core::utils::get_platform().unwrap_or_default(),
        service: None,
        installed_files: vec![].into(),
        file_digests: None,
        signature_verified: false,
        archive: None,
        attributes: None,
        installed_size: None,
        sandbox: None,
        completions: None
    }
}

fn package_dir(name: &str) -> std::path::PathBuf {
    local::get_package_dir(SCOPE, "local", "core", name).expect("package dir")
}

/// Installs `m` into the store, with the dependent links an install records.
fn install(m: &types::InstallManifest, root: &Path) {
    local::write_manifest(m).expect("write manifest");
    if m.package_type != types::PackageType::Collection {
        let source = root.join(format!("{}.pkg.lua", m.name));
        fs::write(
            &source,
            format!(
                r#"metadata({{
  name = "{}",
  repo = "core",
  version = "1.0.0",
  description = "test",
  maintainer = {{ name = "Zoi", email = "zoi@example.com" }},
  types = {{ "source" }},
}})
"#,
                m.name
            )
        )
        .expect("write source");
        local::persist_package_source(m, &source).expect("persist source");
    }
    let id = local::installed_manifest_source(m);
    for dep in &m.installed_dependencies {
        let name = dep
            .trim_start_matches("zoi:#local@core/")
            .trim_end_matches("@1.0.0");
        local::add_dependent(&package_dir(name), &id).expect("link");
    }
}

fn is_installed(name: &str) -> bool {
    let request = resolve::parse_source_string(name).expect("request");
    !local::find_installed_manifests_matching(&request, SCOPE)
        .expect("lookup")
        .is_empty()
}

#[test]
fn rollback_removes_the_transactions_packages_and_keeps_older_ones() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let root = tmp.path().to_path_buf();
    isolate(&mut ctx, &root);

    // Installed before the transaction.
    let pre = manifest("pre", &[]);
    install(&pre, &root);

    // Installed by the transaction, in dependency order: app needs lib,
    // and the collection needs all three (including the older `pre`).
    let lib = manifest("lib", &["pre"]);
    let app = manifest("app", &["lib"]);
    let mut coll = manifest("coll", &["app", "lib", "pre"]);
    coll.package_type = types::PackageType::Collection;

    let mut tx = transaction::begin().expect("begin");
    for m in [&lib, &app, &coll] {
        install(m, &root);
        transaction::record_operation(
            &mut tx,
            types::TransactionOperation::Install {
                manifest: Box::new(m.clone())
            }
        )
        .expect("record");
    }

    transaction::rollback(&tx.id).expect("rollback completes");

    for name in ["lib", "app", "coll"] {
        assert!(!is_installed(name), "{name} was not rolled back");
    }
    assert!(is_installed("pre"), "a package from before was removed");
    assert!(
        local::get_dependents(&package_dir("pre"))
            .expect("dependents")
            .is_empty(),
        "links from rolled-back packages remain on `pre`"
    );
}

#[test]
fn rolling_back_an_install_ignores_dependents_and_is_idempotent() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let root = tmp.path().to_path_buf();
    isolate(&mut ctx, &root);

    let lib = manifest("lib", &[]);
    let app = manifest("app", &["lib"]);
    install(&lib, &root);
    install(&app, &root);

    // Out of order on purpose: `app` still depends on `lib`. A normal
    // uninstall refuses this; a rollback removal must not.
    assert!(
        uninstall::run("lib", Some(SCOPE), true, true, false).is_err(),
        "a normal uninstall should still protect dependents"
    );
    uninstall::rollback_install(&lib, true).expect("rollback removal");
    assert!(!is_installed("lib"));

    // Already gone: running it again succeeds without doing anything.
    uninstall::rollback_install(&lib, true).expect("idempotent");
}

/// The intent recorded before installing a package.
fn pending_install(name: &str) -> types::PendingOperation {
    let dir =
        local::get_package_version_dir(SCOPE, "local", "core", name, "1.0.0-1")
            .expect("version dir");
    types::PendingOperation {
        action: "install".to_string(),
        label: format!("@core/{name} 1.0.0-1"),
        store_dir: dir.to_string_lossy().into_owned(),
        sub_package: None,
        previous: None,
        previous_whole: false,
        removed: None
    }
}

/// A transaction cut short (Zoi killed while extracting `app`) is found on
/// the next run, with the package that was half done; undoing it removes
/// what it installed and the half-extracted build.
#[test]
fn an_interrupted_transaction_is_found_and_undone() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let root = tmp.path().to_path_buf();
    isolate(&mut ctx, &root);

    let lib = manifest("lib", &[]);
    let mut tx = transaction::begin().expect("begin");
    // lib: intent, install, operation recorded (intent cleared).
    transaction::record_pending(&mut tx, pending_install("lib"))
        .expect("pending");
    install(&lib, &root);
    transaction::record_operation(
        &mut tx,
        types::TransactionOperation::Install {
            manifest: Box::new(lib.clone())
        }
    )
    .expect("record");
    assert_eq!(tx.pending, vec![], "a finished operation clears its intent");
    // app: intent, then half extracted, then the process dies.
    let app = pending_install("app");
    transaction::record_pending(&mut tx, app.clone()).expect("pending");
    fs::create_dir_all(&app.store_dir).expect("store dir");
    fs::write(Path::new(&app.store_dir).join("half"), "x").expect("half");
    drop(tx);

    let found = transaction::interrupted().expect("interrupted");
    let unfinished = found.first().expect("the transaction is unfinished");
    assert_eq!(found.len(), 1);
    assert_eq!(unfinished.operations.len(), 1);
    assert_eq!(unfinished.pending, vec![app.clone()]);

    transaction::rollback(&unfinished.id).expect("undo completes");
    assert!(!is_installed("lib"), "lib was rolled back");
    assert!(
        !Path::new(&app.store_dir).exists(),
        "half-extracted app removed"
    );
    assert_eq!(transaction::interrupted().expect("interrupted").len(), 0);
}

/// That an operation finished is not waited for. A power loss that takes the
/// end of the log leaves what began, and the disk tells which of that was done.
#[test]
fn operations_whose_end_was_lost_are_found_on_the_disk() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let root = tmp.path().to_path_buf();
    isolate(&mut ctx, &root);

    let gone = manifest("gone", &[]);
    let kept = manifest("kept", &[]);
    for m in [&gone, &kept] {
        install(m, &root);
    }
    let mut damaged = manifest("damaged", &[]);
    damaged.installed_files = vec!["${pkgstore}/missing".to_string()].into();
    install(&damaged, &root);

    let mut tx = transaction::begin().expect("begin");
    transaction::record_pending_removals(&mut tx, &[&gone, &kept, &damaged])
        .expect("pending");
    let labels: Vec<&str> =
        tx.pending.iter().map(|p| p.label.as_str()).collect();
    assert_eq!(labels, ["gone 1.0.0-1", "kept 1.0.0-1"]);
    assert!(tx.pending.iter().all(|p| !transaction::was_begun(p)));
    let added = manifest("added", &[]);
    transaction::record_pending(&mut tx, pending_install("added"))
        .expect("pending");
    let log = zoi::pkg::utils::get_user_state_dir()
        .expect("state directory")
        .join("transactions")
        .join(format!("{}.jsonl", tx.id));
    let on_disk = fs::read(&log).expect("log");

    fs::remove_dir_all(package_dir("gone")).expect("remove");
    install(&added, &root);
    for operation in [
        types::TransactionOperation::Uninstall {
            manifest: Box::new(gone)
        },
        types::TransactionOperation::Install {
            manifest: Box::new(added)
        }
    ] {
        transaction::record_operation(&mut tx, operation).expect("record");
    }
    assert_eq!(tx.pending.len(), 1);
    let names = |tx: &types::Transaction| -> Vec<String> {
        tx.operations
            .iter()
            .map(|operation| match operation {
                types::TransactionOperation::Install { manifest } => {
                    format!("+{}", manifest.name)
                }
                types::TransactionOperation::Uninstall { manifest } => {
                    format!("-{}", manifest.name)
                }
                types::TransactionOperation::Upgrade { .. } => String::new()
            })
            .collect()
    };
    assert_eq!(names(&tx), ["-gone", "+added"]);

    let mut torn = on_disk;
    torn.extend_from_slice(&[0; 100]);
    fs::write(&log, torn).expect("lose the end");
    let settled = transaction::settle(&tx.id)
        .expect("settled")
        .expect("the transaction");
    assert_eq!(settled.pending, vec![]);
    assert_eq!(names(&settled), ["-gone", "+added"]);
    let read = transaction::read_transaction(&tx.id).expect("read");
    assert_eq!(names(&read), names(&settled));
    assert!(is_installed("kept"));
}

/// Keeping an interrupted transaction's changes stops it being reported,
/// and a store directory with a manifest is never removed as half done.
#[test]
fn an_interrupted_transaction_can_be_kept() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let root = tmp.path().to_path_buf();
    isolate(&mut ctx, &root);

    let mut tx = transaction::begin().expect("begin");
    transaction::record_pending(&mut tx, pending_install("tool"))
        .expect("pending");
    assert_eq!(transaction::interrupted().expect("interrupted").len(), 1);
    transaction::commit(&tx.id).expect("commit");
    assert_eq!(transaction::interrupted().expect("interrupted").len(), 0);

    // Reinstalling an installed build: its directory has a manifest.
    let tool = manifest("tool", &[]);
    install(&tool, &root);
    let mut tx = transaction::begin().expect("begin");
    let again = types::PendingOperation {
        previous: Some("1.0.0-1".to_string()),
        ..pending_install("tool")
    };
    transaction::record_pending(&mut tx, again).expect("pending");
    transaction::rollback(&tx.id).expect("undo completes");
    assert!(is_installed("tool"), "an installed build is kept");
}

/// The lockfile is written at the end of a transaction, so one that was
/// killed did not write it: keeping its changes does.
#[test]
fn keeping_an_interrupted_transaction_records_its_packages() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let root = tmp.path().to_path_buf();
    isolate(&mut ctx, &root);
    ctx.set_current_dir(&root);

    let added = manifest("added", &[]);
    let removed = manifest("removed", &[]);
    install(&removed, &root);
    uninstall::record_installed(&removed).expect("record");
    let recorded = |m: &types::InstallManifest| {
        zoi_core::recorder::is_recorded(m).expect("lockfile")
    };
    assert!(recorded(&removed));

    // Both changes are made, but Zoi is killed before it records them.
    let mut tx = transaction::begin().expect("begin");
    install(&added, &root);
    fs::remove_dir_all(package_dir("removed")).expect("remove");
    for operation in [
        types::TransactionOperation::Install {
            manifest: Box::new(added.clone())
        },
        types::TransactionOperation::Uninstall {
            manifest: Box::new(removed.clone())
        }
    ] {
        transaction::record_operation(&mut tx, operation).expect("record");
    }
    assert!(!recorded(&added));

    zoi::cmd::transaction::commit(&tx.id).expect("commit");

    assert!(recorded(&added));
    assert!(!recorded(&removed));
    assert_eq!(transaction::interrupted().expect("interrupted").len(), 0);
}

/// The next command undoes an interrupted transaction by itself. Showing what
/// that would do changes nothing.
#[test]
fn the_next_command_undoes_an_interrupted_transaction() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let root = tmp.path().to_path_buf();
    isolate(&mut ctx, &root);
    ctx.set_current_dir(&root);

    let before = manifest("before", &[]);
    install(&before, &root);
    let mut tx = transaction::begin().expect("begin");
    // `lib` is installed, but Zoi was killed before it noted that.
    transaction::record_pending(&mut tx, pending_install("lib"))
        .expect("pending");
    install(&manifest("lib", &[]), &root);
    let interrupted = || transaction::interrupted().expect("logs").len();

    zoi::cmd::transaction::undo(Some(&tx.id), true, true).expect("a dry run");
    assert!(is_installed("lib"));
    assert_eq!(interrupted(), 1);

    zoi::cmd::transaction::recover_interrupted();
    assert!(!is_installed("lib"));
    assert!(is_installed("before"));
    assert_eq!(interrupted(), 0);
}

/// Interrupted in the steps after its packages, a transaction is finished: its
/// old builds can be nowhere to be found by then.
#[test]
fn the_next_command_finishes_a_transaction_whose_packages_are_in_place() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let root = tmp.path().to_path_buf();
    isolate(&mut ctx, &root);
    ctx.set_current_dir(&root);

    let lib = manifest("lib", &[]);
    install(&lib, &root);
    let mut tx = transaction::begin().expect("begin");
    transaction::record_operation(
        &mut tx,
        types::TransactionOperation::Install {
            manifest: Box::new(lib.clone())
        }
    )
    .expect("record");
    let interrupted = || transaction::interrupted().expect("logs").len();

    // In a batch the steps are still to come, so it is not finished.
    let batch = zoi::cmd::post_transaction::Batch::open();
    zoi::cmd::post_transaction::run(&tx.id, types::Scope::User);
    zoi::cmd::post_transaction::commit(&tx.id).expect("commit");
    assert_eq!(interrupted(), 1);
    assert!(transaction::read_transaction(&tx.id).expect("log").in_place);
    assert_eq!(batch.finish(), Vec::<String>::new());
    assert_eq!(interrupted(), 0);

    let mut tx = transaction::begin().expect("begin");
    transaction::record_operation(
        &mut tx,
        types::TransactionOperation::Install {
            manifest: Box::new(lib.clone())
        }
    )
    .expect("record");
    transaction::record_in_place(&tx.id).expect("in place");
    zoi::cmd::transaction::recover_interrupted();
    assert!(is_installed("lib"), "finished, not undone");
    assert!(zoi_core::recorder::is_recorded(&lib).expect("lockfile"));
    assert_eq!(interrupted(), 0);
}

/// What cannot come back is kept, or every later command would try again. A
/// removal that was begun is finished.
#[test]
fn the_next_command_keeps_a_transaction_that_cannot_be_undone() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let root = tmp.path().to_path_buf();
    isolate(&mut ctx, &root);
    ctx.set_current_dir(&root);

    let lib = manifest("lib", &[]);
    install(&lib, &root);
    let mut half = manifest("half", &[]);
    half.installed_files = ["a", "b"]
        .map(|file| format!("${{pkgstore}}/{file}"))
        .to_vec()
        .into();
    install(&half, &root);
    fs::write(package_dir("half").join("1.0.0-1/a"), "a").expect("write");

    let mut tx = transaction::begin().expect("begin");
    // The old build is nowhere: not in the store, and in no registry.
    let mut old = lib.clone();
    old.version = "0.9.0".to_string();
    transaction::record_operation(
        &mut tx,
        types::TransactionOperation::Upgrade {
            old_manifest: Box::new(old),
            new_manifest: Box::new(lib.clone())
        }
    )
    .expect("record");
    let pending = transaction::removal_pending(&half).expect("pending");
    transaction::record_pending(&mut tx, pending).expect("pending");

    zoi::cmd::transaction::recover_interrupted();

    assert!(is_installed("lib"));
    assert!(zoi_core::recorder::is_recorded(&lib).expect("lockfile"));
    assert!(!is_installed("half"), "the removal is finished");
    assert_eq!(transaction::interrupted().expect("logs").len(), 0);
    assert!(
        transaction::read_transaction(&tx.id).is_ok(),
        "in the history"
    );
}

/// The packages of a project are only found from its directory, so its
/// transaction is not touched elsewhere.
#[test]
fn a_transaction_of_another_project_is_left_alone() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let root = tmp.path().to_path_buf();
    isolate(&mut ctx, &root);
    let (here, there) = (root.join("here"), root.join("there"));
    fs::create_dir(&here).expect("mkdir");
    fs::create_dir(&there).expect("mkdir");

    ctx.set_current_dir(&there);
    let mut tool = manifest("tool", &[]);
    tool.scope = types::Scope::Project;
    let mut tx = transaction::begin().expect("begin");
    transaction::record_operation(
        &mut tx,
        types::TransactionOperation::Install {
            manifest: Box::new(tool)
        }
    )
    .expect("record");
    let interrupted = || transaction::interrupted().expect("logs").len();

    ctx.set_current_dir(&here);
    zoi::cmd::transaction::recover_interrupted();
    assert_eq!(interrupted(), 1);
    let error = transaction::rollback(&tx.id).expect_err("another project");
    assert!(error.to_string().contains("there"), "{error}");
    let error = zoi::cmd::transaction::commit(&tx.id).expect_err("nor kept");
    assert!(error.to_string().contains("there"), "{error}");
    assert_eq!(interrupted(), 1);

    ctx.set_current_dir(&there);
    transaction::rollback(&tx.id).expect("nothing is left of it");
    assert_eq!(interrupted(), 0);
}

/// A removal in a project that was killed before it was recorded leaves the
/// package in the project's `zoi.lock` until the transaction is kept.
#[test]
fn a_package_removed_from_a_project_leaves_its_record() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let root = tmp.path().to_path_buf();
    isolate(&mut ctx, &root);
    let project = root.join("project");
    fs::create_dir(&project).expect("mkdir");
    fs::write(project.join("zoi.lua"), "project({ name = \"test\" })\n")
        .expect("zoi.lua");
    ctx.set_current_dir(&project);

    let mut tool = manifest("tool", &[]);
    tool.scope = types::Scope::Project;
    install(&tool, &root);
    uninstall::record_installed(&tool).expect("record");
    let recorded = || zoi_core::recorder::is_recorded(&tool).expect("lockfile");
    assert!(recorded());

    let dir = local::get_package_dir(tool.scope, "local", "core", "tool")
        .expect("package dir");
    fs::remove_dir_all(dir).expect("remove");
    let mut tx = transaction::begin().expect("begin");
    transaction::record_operation(
        &mut tx,
        types::TransactionOperation::Uninstall {
            manifest: Box::new(tool.clone())
        }
    )
    .expect("record");

    zoi::cmd::transaction::commit(&tx.id).expect("commit");
    assert!(!recorded());
}

/// Keeping a transaction that was killed halfway through a removal finishes
/// the removal. One that had not begun is not made up for.
#[test]
fn keeping_an_interrupted_removal_finishes_it() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let root = tmp.path().to_path_buf();
    isolate(&mut ctx, &root);
    ctx.set_current_dir(&root);

    for (name, begun) in [("half", true), ("whole", false)] {
        let mut package = manifest(name, &[]);
        package.installed_files = ["a", "b"]
            .map(|file| format!("${{pkgstore}}/{file}"))
            .to_vec()
            .into();
        install(&package, &root);
        let dir = package_dir(name).join("1.0.0-1");
        for file in ["a", "b"] {
            fs::write(dir.join(file), file).expect("write");
        }
        let mut tx = transaction::begin().expect("begin");
        let pending = transaction::removal_pending(&package).expect("pending");
        transaction::record_pending(&mut tx, pending).expect("pending");
        if begun {
            fs::remove_file(dir.join("a")).expect("remove");
        }

        zoi::cmd::transaction::commit(&tx.id).expect("commit");

        assert_eq!(is_installed(name), !begun, "{name}");
        assert_eq!(transaction::interrupted().expect("logs").len(), 0);
    }
}

/// Zoi can be killed while it undoes a transaction, too: what it was putting
/// back only seems to be installed, so the undo may not count it as done.
#[test]
fn an_interrupted_undo_is_not_taken_for_a_finished_one() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let root = tmp.path().to_path_buf();
    isolate(&mut ctx, &root);
    ctx.set_current_dir(&root);

    // The transaction removed `app`. Undoing it, Zoi was killed after it
    // wrote the manifest and before the install was finished.
    let app = manifest("app", &[]);
    install(&app, &root);
    let mut tx = transaction::begin().expect("begin");
    transaction::record_operation(
        &mut tx,
        types::TransactionOperation::Uninstall {
            manifest: Box::new(app)
        }
    )
    .expect("record");
    let journals = local::get_store_base_dir(SCOPE)
        .expect("store")
        .join(".zoi-journal");
    fs::create_dir_all(&journals).expect("mkdir");
    let journal = journals.join("left.jsonl");
    let changes = serde_json::json!({ "Changes": { "store": {
        "version_dir": package_dir("app").join("1.0.0-1"),
        "staging": package_dir("app").join(".tmp-install-gone"),
        "latest": null,
        "fresh": true,
        "holder": null,
        "merged": null
    } } });
    fs::write(&journal, format!("{changes}\n")).expect("journal");

    // There is no archive of it, so it cannot come back here.
    transaction::rollback(&tx.id).expect_err("nothing to restore it from");

    assert!(!journal.exists(), "the half-done install was undone first");
    assert!(!is_installed("app"));
    assert_eq!(transaction::interrupted().expect("logs").len(), 1);
}

/// A journal that is in a project came with it, from anybody. It is not one
/// of Zoi's, whatever it says.
#[test]
fn a_journal_in_a_checkout_is_not_read() {
    use zoi_install::journal;

    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let root = tmp.path().to_path_buf();
    isolate(&mut ctx, &root);
    let project = root.join("project");
    let victim = root.join("victim");
    let journals = project.join(".zoi/pkgs/store/.zoi-journal");
    fs::create_dir_all(&journals).expect("mkdir");
    fs::create_dir_all(victim.join("documents")).expect("mkdir");
    fs::write(victim.join("key"), "secret").expect("write");
    let own = project.join("own");
    fs::write(&own, "").expect("write");
    ctx.set_current_dir(&project);

    let store = serde_json::json!({ "Changes": { "store": {
        "version_dir": victim, "staging": "/nowhere/s", "latest": null,
        "fresh": true, "holder": null, "merged": null
    } } });
    let files = serde_json::json!({ "Changes": {
        "created": [victim.join("key"), own]
    } });
    let planted = journals.join("x.jsonl");
    for changes in [store, files] {
        fs::write(&planted, format!("{changes}\n")).expect("journal");
        assert!(!journal::is_waiting(Scope::Project));
        journal::recover(Scope::Project).expect("nothing to do");
        drop(journal::Journal::open(Scope::Project).expect("open"));
        cmd::transaction::recover_interrupted();
        assert!(planted.exists() && own.exists());
        assert!(victim.join("documents").is_dir());
        assert!(victim.join("key").is_file());
    }
}

/// What installs or removes packages without being `zoi install` or the like
/// recovers first too. Whether it then finds the package does not matter.
#[test]
fn everything_that_changes_packages_recovers_first() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let root = tmp.path().to_path_buf();
    isolate(&mut ctx, &root);
    ctx.set_current_dir(&root);
    fs::write(
        root.join("zoi.lua"),
        "project({ name = \"p\" })\npackages({ \"@core/nowhere\" })\n"
    )
    .expect("zoi.lua");

    let nowhere = "@core/nowhere";
    let sources = [nowhere.to_string()];
    let dry_run = zoi::SourceInstallOptions {
        yes: true,
        dry_run: true,
        ..Default::default()
    };
    let real = zoi::SourceInstallOptions {
        dry_run: false,
        ..dry_run.clone()
    };
    let interrupt = || {
        let mut tx = transaction::begin().expect("begin");
        transaction::record_pending(&mut tx, pending_install("lib"))
            .expect("pending");
        install(&manifest("lib", &[]), &root);
        tx.id
    };
    let interrupted = || transaction::interrupted().expect("logs").len();

    let id = interrupt();
    let _ = zoi::install_sources(&sources, &dry_run);
    assert!(is_installed("lib"), "a dry run changes nothing");
    {
        let _held = zoi_core::lock::acquire_lock().expect("lock");
        let _ = zoi::install_sources(&sources, &real);
        assert!(is_installed("lib"), "it belongs to who holds the lock");
    }
    transaction::rollback(&id).expect("undone");

    let ways: [(&str, &dyn Fn() -> bool); 8] = [
        ("exec", &|| {
            cmd::exec::run(nowhere, None, &[], false).is_err()
        }),
        ("shell", &|| {
            let run = Some("true".to_string());
            cmd::shell::enter_ephemeral_shell(&sources, run, false, None)
                .is_err()
        }),
        ("dev", &|| {
            cmd::dev::run(Some("true".to_string()), None).is_err()
        }),
        ("install_sources", &|| {
            zoi::install_sources(&sources, &real).is_err()
        }),
        ("update_packages", &|| {
            zoi::update_packages(false, &sources, true).is_err()
        }),
        ("uninstall_package", &|| {
            zoi::uninstall_package(nowhere, None).is_err()
        }),
        ("install_package", &|| {
            let archive = root.join("nowhere.zpa");
            zoi::install_package(&archive, None, "local", true, None).is_err()
        }),
        ("build", &|| {
            let options = zoi::BuildOptions::default();
            zoi::build_with_options(&root.join("nowhere.pkg.lua"), &options)
                .is_err()
        })
    ];
    for (name, way) in ways {
        interrupt();
        assert_eq!(interrupted(), 1);
        assert!(way(), "{name}: there is no such package");
        assert_eq!(interrupted(), 0, "{name}");
        assert!(!is_installed("lib"), "{name}");
    }
}
