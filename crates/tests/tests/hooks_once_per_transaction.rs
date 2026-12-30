//! Global hooks run once per transaction, after (or before) all of its
//! packages, with every path of the transaction they matched on standard
//! input; a command made of several transactions runs them once for all.

use std::collections::HashSet;
use std::fs;
use std::path::Path;

use zoi::pkg::hooks::global::{
    GlobalHook, HookAction, HookMatch, HookTargets, HookTrigger, HookWhen,
    hook_visible_path, match_hook, run_matching_hooks
};
use zoi::pkg::types;

mod common;

/// A builtin (so trusted) hook running `exec`, triggered by files under
/// `usr/share/zoi-hook-test` and the package `icon-theme`, for
/// `operations`.
fn icon_hook(exec: &str, when: HookWhen, operations: &[&str]) -> GlobalHook {
    GlobalHook {
        name: "test-icon-cache".to_string(),
        description: "test".to_string(),
        platforms: None,
        trigger: HookTrigger {
            paths: Vec::new(),
            dirs: vec!["${usrroot}/usr/share/zoi-hook-test".to_string()],
            operation: operations.iter().map(|o| (*o).to_string()).collect(),
            packages: vec!["icon-theme".to_string()]
        },
        action: HookAction {
            when,
            exec: exec.to_string(),
            network: false,
            shared_tmp: false
        },
        pure: false,
        is_builtin: true,
        from_verified_package: false
    }
}

/// What `operation` changed: `files` of `packages`.
fn targets(operation: &str, files: &[&str], packages: &[&str]) -> HookTargets {
    HookTargets {
        operation: operation.to_string(),
        files: files.iter().map(|f| (*f).to_string()).collect(),
        packages: packages.iter().map(|p| (*p).to_string()).collect()
    }
}

/// A hook command recording its standard input, path count and operations
/// in `$HOOK_OUT`, and one line per run in `$HOOK_RUNS`.
const RECORDING_HOOK: &str = if cfg!(windows) {
    "$input | Add-Content $env:HOOK_OUT; Add-Content $env:HOOK_OUT \
     \"count=$env:ZOI_HOOK_PATH_COUNT ops=$env:ZOI_HOOK_OPERATIONS \
     when=$env:ZOI_HOOK_WHEN\"; Add-Content $env:HOOK_RUNS run"
} else {
    "cat >> \"$HOOK_OUT\"; echo \"count=$ZOI_HOOK_PATH_COUNT \
     ops=$ZOI_HOOK_OPERATIONS when=$ZOI_HOOK_WHEN\" >> \"$HOOK_OUT\"; echo run \
     >> \"$HOOK_RUNS\""
};

/// What the hook wrote to `path`, with the line breaks of Unix.
fn written(path: &Path) -> String {
    fs::read_to_string(path)
        .expect("hook output")
        .replace("\r\n", "\n")
}

/// Points `$HOOK_OUT` and `$HOOK_RUNS` into `dir` and returns their paths.
fn record_into(
    ctx: &mut common::TestContextGuard,
    dir: &Path
) -> (std::path::PathBuf, std::path::PathBuf) {
    let out = dir.join("out");
    let runs = dir.join("runs");
    ctx.set_env_var("HOOK_OUT", &out);
    ctx.set_env_var("HOOK_RUNS", &runs);
    (out, runs)
}

/// How many times the recording hook ran.
fn runs(path: &Path) -> usize {
    fs::read_to_string(path).map_or(0, |runs| runs.lines().count())
}

#[test]
fn every_matched_path_of_the_transaction_is_merged_sorted_and_deduplicated() {
    let _ctx = common::TestContextGuard::acquire();
    let hook =
        icon_hook("true", HookWhen::PostTransaction, &["install", "upgrade"]);
    let matched = match_hook(
        &hook,
        &[
            targets(
                "install",
                &[
                    "${usrroot}/usr/share/zoi-hook-test/b/index.theme",
                    "${usrroot}/usr/bin/tool",
                    "${usrroot}/usr/share/zoi-hook-test/a/48/app.png"
                ],
                &["theme-b", "tool"]
            ),
            targets(
                "upgrade",
                &[
                    "${usrroot}/usr/share/zoi-hook-test/a/48/app.png",
                    "${usrroot}/usr/share/zoi-hook-test/c/index.theme"
                ],
                &["theme-a"]
            ),
            // Not one of the hook's operations.
            targets(
                "remove",
                &["${usrroot}/usr/share/zoi-hook-test/old/index.theme"],
                &["old-theme"]
            )
        ]
    )
    .expect("the hook is triggered");

    assert_eq!(
        matched.paths,
        [
            "/usr/share/zoi-hook-test/a/48/app.png",
            "/usr/share/zoi-hook-test/b/index.theme",
            "/usr/share/zoi-hook-test/c/index.theme"
        ]
    );
    assert_eq!(matched.operations, ["install", "upgrade"]);
    assert_eq!(
        matched.stdin(),
        "/usr/share/zoi-hook-test/a/48/app.png\n/usr/share/zoi-hook-test/b/\
         index.theme\n/usr/share/zoi-hook-test/c/index.theme\n"
    );
}

#[test]
fn a_package_name_match_runs_with_no_paths() {
    let _ctx = common::TestContextGuard::acquire();
    let hook = icon_hook("true", HookWhen::PostTransaction, &[]);
    let matched = match_hook(
        &hook,
        &[targets(
            "remove",
            &["${usrroot}/usr/bin/unrelated"],
            &["icon-theme"]
        )]
    )
    .expect("triggered by the package name");
    assert_eq!(
        matched,
        HookMatch {
            paths: Vec::new(),
            operations: vec!["remove".to_string()]
        }
    );
    assert_eq!(matched.stdin(), "");

    assert!(
        match_hook(
            &hook,
            &[targets(
                "install",
                &["${usrroot}/usr/bin/unrelated"],
                &["unrelated"]
            )]
        )
        .is_none()
    );
}

#[test]
fn paths_are_given_as_the_hook_sees_them() {
    let _ctx = common::TestContextGuard::acquire();
    assert_eq!(
        hook_visible_path("${usrroot}/usr/lib/libfoo.so", None),
        "/usr/lib/libfoo.so"
    );
    assert_eq!(
        hook_visible_path(
            "/mnt/target/etc/vconsole.conf",
            Some(Path::new("/mnt/target"))
        ),
        "/etc/vconsole.conf"
    );
    assert_eq!(hook_visible_path("/opt/x", None), "/opt/x");
    let home = zoi_core::utils::get_user_home().expect("home");
    assert_eq!(
        hook_visible_path("${usrhome}/.local/share/fonts/a.ttf", None),
        home.join(".local/share/fonts/a.ttf").to_string_lossy()
    );
}

#[test]
fn a_hook_triggered_by_many_packages_runs_once_with_all_their_paths() {
    let mut ctx = common::TestContextGuard::acquire();
    let dir = tempfile::tempdir().expect("tempdir");
    let (out, runs_file) = record_into(&mut ctx, dir.path());
    let hook = icon_hook(RECORDING_HOOK, HookWhen::PostTransaction, &[]);

    let mut ran = HashSet::new();
    run_matching_hooks(
        std::slice::from_ref(&hook),
        HookWhen::PostTransaction,
        &[
            targets(
                "install",
                &[
                    "${usrroot}/usr/share/zoi-hook-test/one/index.theme",
                    "${usrroot}/usr/share/zoi-hook-test/two/index.theme"
                ],
                &["one", "two"]
            ),
            targets(
                "upgrade",
                &["${usrroot}/usr/share/zoi-hook-test/three/index.theme"],
                &["three"]
            )
        ],
        types::Scope::User,
        &mut ran
    )
    .expect("hooks run");

    assert_eq!(runs(&runs_file), 1, "one run for the whole transaction");
    assert_eq!(
        written(&out),
        "/usr/share/zoi-hook-test/one/index.theme\n/usr/share/zoi-hook-test/\
         three/index.theme\n/usr/share/zoi-hook-test/two/index.theme\ncount=3 \
         ops=install upgrade when=PostTransaction\n"
    );

    // A command of several transactions skips hooks that already ran.
    run_matching_hooks(
        std::slice::from_ref(&hook),
        HookWhen::PostTransaction,
        &[targets(
            "install",
            &["${usrroot}/usr/share/zoi-hook-test/four/index.theme"],
            &["four"]
        )],
        types::Scope::User,
        &mut ran
    )
    .expect("hooks run");
    assert_eq!(runs(&runs_file), 1);
}

#[test]
fn hooks_only_run_at_their_own_time() {
    let mut ctx = common::TestContextGuard::acquire();
    let dir = tempfile::tempdir().expect("tempdir");
    let (_, runs_file) = record_into(&mut ctx, dir.path());
    let hook = icon_hook(RECORDING_HOOK, HookWhen::PreTransaction, &[]);
    let changed = [targets(
        "remove",
        &["${usrroot}/usr/share/zoi-hook-test/one/index.theme"],
        &["one"]
    )];
    run_matching_hooks(
        std::slice::from_ref(&hook),
        HookWhen::PostTransaction,
        &changed,
        types::Scope::User,
        &mut HashSet::new()
    )
    .expect("hooks run");
    assert_eq!(runs(&runs_file), 0);
    run_matching_hooks(
        std::slice::from_ref(&hook),
        HookWhen::PreTransaction,
        &changed,
        types::Scope::User,
        &mut HashSet::new()
    )
    .expect("hooks run");
    assert_eq!(runs(&runs_file), 1);
}

#[test]
fn a_hook_that_does_not_read_a_large_input_does_not_hang() {
    let mut ctx = common::TestContextGuard::acquire();
    let dir = tempfile::tempdir().expect("tempdir");
    let (_, runs_file) = record_into(&mut ctx, dir.path());
    // Far more than a pipe buffer holds.
    let files: Vec<String> = (0..20_000)
        .map(|i| format!("${{usrroot}}/usr/share/zoi-hook-test/t/{i:08}.png"))
        .collect();
    let exec = if cfg!(windows) {
        "Add-Content $env:HOOK_RUNS run"
    } else {
        "echo run >> \"$HOOK_RUNS\""
    };
    let hook = icon_hook(exec, HookWhen::PostTransaction, &[]);
    run_matching_hooks(
        std::slice::from_ref(&hook),
        HookWhen::PostTransaction,
        &[HookTargets {
            operation: "install".to_string(),
            files,
            packages: Vec::new()
        }],
        types::Scope::User,
        &mut HashSet::new()
    )
    .expect("hooks run");
    assert_eq!(runs(&runs_file), 1);
}

/// An installed-package manifest of `name` with `files`.
fn manifest(name: &str, files: &[&str]) -> types::InstallManifest {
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
        scope: types::Scope::User,
        bins: None,
        alternatives: None,
        conflicts: None,
        replaces: None,
        provides: None,
        detected_deps: None,
        backup: None,
        recommended: Vec::new(),
        protected: false,
        installed_dependencies: vec![],
        dependencies_v2: None,
        chosen_options: vec![],
        chosen_optionals: vec![],
        install_method: Some("test".to_string()),
        platform: zoi_core::utils::get_platform().unwrap_or_default(),
        service: None,
        installed_files: files.iter().map(|f| (*f).to_string()).collect(),
        file_digests: None,
        signature_verified: false,
        archive: None,
        attributes: None,
        installed_size: None,
        sandbox: None,
        completions: None
    }
}

/// Records a transaction installing `installs` and upgrading `upgrades`
/// (old, new) and returns its id.
fn transaction_of(
    installs: Vec<types::InstallManifest>,
    upgrades: Vec<(types::InstallManifest, types::InstallManifest)>
) -> String {
    let mut transaction = zoi_transaction::begin().expect("transaction");
    for manifest in installs {
        zoi_transaction::record_operation(
            &mut transaction,
            types::TransactionOperation::Install {
                manifest: Box::new(manifest)
            }
        )
        .expect("record");
    }
    for (old, new) in upgrades {
        zoi_transaction::record_operation(
            &mut transaction,
            types::TransactionOperation::Upgrade {
                old_manifest: Box::new(old),
                new_manifest: Box::new(new)
            }
        )
        .expect("record");
    }
    transaction.id
}

#[test]
fn a_transaction_gives_one_target_per_operation() {
    let _ctx = common::TestContextGuard::acquire();
    let id = transaction_of(
        vec![
            manifest("b", &["${usrroot}/usr/share/zoi-hook-test/b.png"]),
            manifest("a", &["${usrroot}/usr/share/zoi-hook-test/a.png"]),
        ],
        vec![(
            manifest("c", &["${usrroot}/usr/share/zoi-hook-test/c-old.png"]),
            manifest("c", &["${usrroot}/usr/share/zoi-hook-test/c-new.png"])
        )]
    );
    let targets =
        zoi::cmd::post_transaction::transaction_targets(&id).expect("targets");
    assert_eq!(
        targets,
        [
            HookTargets {
                operation: "install".to_string(),
                files: vec![
                    "${usrroot}/usr/share/zoi-hook-test/a.png".to_string(),
                    "${usrroot}/usr/share/zoi-hook-test/b.png".to_string(),
                ],
                packages: vec!["a".to_string(), "b".to_string()]
            },
            HookTargets {
                operation: "upgrade".to_string(),
                files: vec![
                    "${usrroot}/usr/share/zoi-hook-test/c-new.png".to_string(),
                    "${usrroot}/usr/share/zoi-hook-test/c-old.png".to_string(),
                ],
                packages: vec!["c".to_string()]
            }
        ]
    );
}

#[test]
fn a_batch_runs_the_hooks_of_several_transactions_once() {
    let mut ctx = common::TestContextGuard::acquire();
    // As root only root-owned locations are loaded (see
    // `hooks_privilege.rs`); the batching itself is the same.
    if zoi_core::utils::is_effective_root() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let (out, runs_file) = record_into(&mut ctx, dir.path());
    let hooks_dir =
        zoi::pkg::hooks::global::get_user_hooks_dir().expect("hooks dir");
    fs::write(
        hooks_dir.join("test-icon-cache.hook.yaml"),
        format!(
            "name: test-icon-cache\ndescription: test\ntrigger:\n  dirs: \
             [\"${{usrroot}}/usr/share/zoi-hook-test\"]\naction:\n  when: \
             PostTransaction\n  exec: {}\n",
            serde_json::to_string(RECORDING_HOOK).expect("quoted")
        )
    )
    .expect("hook");
    let trusted = serde_json::json!({
        "test-icon-cache": zoi_core::hash::calculate_string_hash(
            RECORDING_HOOK,
            zoi_core::hash::DEFAULT_ALGORITHM
        )
    });
    fs::write(
        zoi::pkg::hooks::global::get_trusted_hashes_path(false)
            .expect("trust db"),
        trusted.to_string()
    )
    .expect("trust db");

    let first = transaction_of(
        vec![manifest(
            "one",
            &["${usrroot}/usr/share/zoi-hook-test/one.png"]
        )],
        Vec::new()
    );
    let second = transaction_of(
        vec![manifest(
            "two",
            &["${usrroot}/usr/share/zoi-hook-test/two.png"]
        )],
        Vec::new()
    );

    let batch = zoi::cmd::post_transaction::Batch::open();
    // An inner batch (a command run by another) defers to the outer one.
    let inner = zoi::cmd::post_transaction::Batch::open();
    let problems = zoi::cmd::post_transaction::run(&first, types::Scope::User);
    assert!(problems.is_empty(), "{problems:?}");
    assert_eq!(inner.finish(), Vec::<String>::new());
    let problems = zoi::cmd::post_transaction::run(&second, types::Scope::User);
    assert!(problems.is_empty(), "{problems:?}");
    assert_eq!(runs(&runs_file), 0, "deferred while the batch is open");

    let problems = batch.finish();
    assert!(problems.is_empty(), "{problems:?}");
    assert_eq!(runs(&runs_file), 1, "once for both transactions");
    assert_eq!(
        written(&out),
        concat!(
            "/usr/share/zoi-hook-test/one.png\n",
            "/usr/share/zoi-hook-test/two.png\n",
            "count=2 ops=install when=PostTransaction\n"
        )
    );

    // Without a batch, each transaction runs its own hooks.
    let problems = zoi::cmd::post_transaction::run(&first, types::Scope::User);
    assert!(problems.is_empty(), "{problems:?}");
    assert_eq!(runs(&runs_file), 2);
}

/// A hook that fails is named, and the others run all the same.
#[test]
fn a_failed_hook_is_returned_and_does_not_stop_the_others() {
    let mut ctx = common::TestContextGuard::acquire();
    let dir = tempfile::tempdir().expect("tempdir");
    let (_, runs_file) = record_into(&mut ctx, dir.path());
    let mut fails = icon_hook("exit 3", HookWhen::PostTransaction, &[]);
    fails.name = "test-fails".to_string();
    let works = icon_hook(RECORDING_HOOK, HookWhen::PostTransaction, &[]);
    let failed = run_matching_hooks(
        &[fails, works],
        HookWhen::PostTransaction,
        &[targets(
            "install",
            &["${usrroot}/usr/share/zoi-hook-test/index.theme"],
            &["theme"]
        )],
        types::Scope::User,
        &mut HashSet::new()
    )
    .expect("hooks run");
    assert_eq!(failed.len(), 1, "{failed:?}");
    assert!(
        failed.iter().all(|f| f.contains("'test-fails'")),
        "{failed:?}"
    );
    assert_eq!(runs(&runs_file), 1);
}

/// What a hook of the system creates is for everybody, whatever root's umask.
#[test]
#[cfg(unix)]
fn a_hook_of_the_system_does_not_get_a_strict_umask() {
    use nix::sys::stat::{Mode, umask};

    let mut ctx = common::TestContextGuard::acquire();
    let dir = tempfile::tempdir().expect("tempdir");
    let (out, _) = record_into(&mut ctx, dir.path());
    let hook =
        icon_hook("umask > \"$HOOK_OUT\"", HookWhen::PostTransaction, &[]);
    let before = umask(Mode::from_bits_truncate(0o077));
    let ran = run_matching_hooks(
        std::slice::from_ref(&hook),
        HookWhen::PostTransaction,
        &[targets("install", &[], &["icon-theme"])],
        types::Scope::System,
        &mut HashSet::new()
    );
    umask(before);
    assert_eq!(ran.expect("hooks run"), Vec::<String>::new());
    assert_eq!(written(&out).trim(), "0022");
}
