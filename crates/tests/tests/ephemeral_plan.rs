//! Ephemeral environments (`zoi shell -p`, `zoi exec`) only skip installing a
//! package that is already installed exactly as resolved.

use std::collections::HashMap;
use std::fs;

use tempfile::tempdir;
use zoi::cmd::ephemeral;
use zoi::cmd::shell::{
    EphemeralGuard, cleanup_ephemeral_installs, drop_already_installed,
    node_version_dir, nodes_by_priority
};
use zoi::pkg::install::plan::{InstallAction, PrebuiltDetails};
use zoi::pkg::install::resolver::InstallNode;
use zoi::pkg::{local, types};

mod common;

const HANDLE: &str = "zoidberg";
const REPO: &str = "core";
const NAME: &str = "tool";
const VERSION: &str = "1.0.0";

fn node(sub: Option<&str>, revision: &str) -> InstallNode {
    InstallNode {
        recommended: Vec::new(),
        pkg: types::Package {
            name: NAME.to_string(),
            repo: REPO.to_string(),
            version: Some(VERSION.to_string()),
            scope: types::Scope::User,
            ..Default::default()
        },
        version: VERSION.to_string(),
        revision: revision.to_string(),
        sub_package: sub.map(str::to_string),
        repo_type: "official".to_string(),
        description: "test".to_string(),
        reason: types::InstallReason::Direct,
        source: NAME.to_string(),
        registry_handle: HANDLE.to_string(),
        chosen_options: vec![],
        chosen_optionals: vec![],
        dependencies: vec![],
        git_sha: None
    }
}

fn manifest(
    sub: Option<&str>,
    revision: &str,
    scope: types::Scope
) -> types::InstallManifest {
    types::InstallManifest {
        name: NAME.to_string(),
        version: VERSION.to_string(),
        epoch: 0,
        revision: revision.to_string(),
        sub_package: sub.map(str::to_string),
        repo: REPO.to_string(),
        repo_type: "official".to_string(),
        registry_handle: HANDLE.to_string(),
        package_type: types::PackageType::Package,
        description: "test".to_string(),
        reason: types::InstallReason::Direct,
        scope,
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
        platform: String::new(),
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

/// Runs the filter for one resolved node and reports whether it is still
/// scheduled for installation.
fn still_planned(
    node: InstallNode,
    installed: &[types::InstallManifest]
) -> bool {
    let nodes = HashMap::from([("tool".to_string(), node)]);
    let mut plan =
        HashMap::from([("tool".to_string(), InstallAction::BuildAndInstall)]);
    drop_already_installed(&mut plan, &nodes, installed);
    plan.contains_key("tool")
}

/// Creates the user-scope version directory the node resolves to.
fn create_version_dir(ctx: &mut common::TestContextGuard) -> tempfile::TempDir {
    let tmp = tempdir().expect("tempdir");
    ctx.set_env_var("HOME", tmp.path());
    let dir = local::get_package_version_dir(
        types::Scope::User,
        HANDLE,
        REPO,
        NAME,
        // Store directories carry the full version (revision 1 here).
        &format!("{VERSION}-1")
    )
    .expect("version dir");
    fs::create_dir_all(dir).expect("create version dir");
    tmp
}

#[test]
fn exact_installed_package_is_not_reinstalled() {
    let mut ctx = common::TestContextGuard::acquire();
    let _home = create_version_dir(&mut ctx);
    let installed = [manifest(None, "1", types::Scope::User)];
    assert!(!still_planned(node(None, "1"), &installed));
}

#[test]
fn installed_older_revision_is_left_untouched() {
    // Reinstalling over a persistent installation from an ephemeral session
    // would replace its files without updating its records, so the
    // installed revision is used as-is.
    let mut ctx = common::TestContextGuard::acquire();
    let _home = create_version_dir(&mut ctx);
    let installed = [manifest(None, "1", types::Scope::User)];
    assert!(!still_planned(node(None, "2"), &installed));
}

#[test]
fn copy_in_another_scope_does_not_count() {
    let mut ctx = common::TestContextGuard::acquire();
    // The user-scope version directory exists (e.g. for another
    // sub-package), but this sub-package is only installed in project scope.
    let _home = create_version_dir(&mut ctx);
    let installed = [
        manifest(Some("main"), "1", types::Scope::User),
        manifest(Some("extra"), "1", types::Scope::Project)
    ];
    assert!(still_planned(node(Some("extra"), "1"), &installed));
}

#[test]
fn other_sub_package_does_not_count() {
    let mut ctx = common::TestContextGuard::acquire();
    let _home = create_version_dir(&mut ctx);
    let installed = [manifest(Some("main"), "1", types::Scope::User)];
    assert!(still_planned(node(Some("extra"), "1"), &installed));
    assert!(!still_planned(node(Some("main"), "1"), &installed));
}

/// Returns the user-scope version directory used by these tests.
fn version_dir() -> std::path::PathBuf {
    local::get_package_version_dir(
        types::Scope::User,
        HANDLE,
        REPO,
        NAME,
        // Store directories carry the full version (revision 1 here).
        &format!("{VERSION}-1")
    )
    .expect("version dir")
}

/// A manifest whose store file is `bin/<file>`.
fn manifest_with_file(
    sub: Option<&str>,
    scope: types::Scope,
    file: &str
) -> types::InstallManifest {
    let mut m = manifest(sub, "1", scope);
    m.installed_files = vec![format!("${{pkgstore}}/bin/{file}")].into();
    m
}

#[test]
fn cleanup_keeps_a_persistent_sub_package_sharing_the_directory() {
    let mut ctx = common::TestContextGuard::acquire();
    let _home = create_version_dir(&mut ctx);
    let bin = version_dir().join("bin");
    fs::create_dir_all(&bin).expect("bin dir");
    fs::write(bin.join("main-tool"), "main").expect("main file");
    fs::write(bin.join("extra-tool"), "extra").expect("extra file");

    // `main` is installed in user scope and `extra` only in project scope;
    // the session installed a user-scope `extra` into the shared directory.
    let before = [
        manifest_with_file(Some("main"), types::Scope::User, "main-tool"),
        manifest_with_file(Some("extra"), types::Scope::Project, "extra-tool")
    ];
    let session = vec![manifest_with_file(
        Some("extra"),
        types::Scope::User,
        "extra-tool"
    )];

    cleanup_ephemeral_installs(session, &before, false);

    assert!(
        !bin.join("extra-tool").exists(),
        "session file must be removed"
    );
    assert!(bin.join("main-tool").exists(), "persistent file must stay");
}

#[test]
fn cleanup_removes_an_unshared_session_install() {
    let mut ctx = common::TestContextGuard::acquire();
    let _home = create_version_dir(&mut ctx);
    let dir = version_dir();
    fs::write(dir.join("marker"), "x").expect("marker");

    let session = vec![manifest_with_file(None, types::Scope::User, "tool")];
    cleanup_ephemeral_installs(session, &[], false);

    assert!(!dir.exists(), "the session's version directory is removed");
}

#[test]
fn cleanup_leaves_a_persistent_install_untouched() {
    let mut ctx = common::TestContextGuard::acquire();
    let _home = create_version_dir(&mut ctx);
    let dir = version_dir();
    fs::write(dir.join("marker"), "x").expect("marker");

    let installed = manifest_with_file(None, types::Scope::User, "tool");
    cleanup_ephemeral_installs(
        vec![installed.clone()],
        std::slice::from_ref(&installed),
        false
    );

    assert!(dir.join("marker").exists());
}

#[cfg(unix)]
#[test]
fn cleanup_unlinks_session_symlinks_in_a_shared_directory() {
    use std::os::unix::fs::symlink;

    let mut ctx = common::TestContextGuard::acquire();
    let home = create_version_dir(&mut ctx);
    let bin = version_dir().join("bin");
    fs::create_dir_all(&bin).expect("bin dir");
    fs::write(bin.join("main-tool"), "main").expect("main file");

    let outside = home.path().join("outside-target");
    fs::write(&outside, "outside").expect("outside target");
    symlink(&outside, bin.join("outside-link")).expect("outside link");
    symlink(home.path().join("missing"), bin.join("dangling-link"))
        .expect("dangling link");

    let before = [manifest_with_file(
        Some("main"),
        types::Scope::User,
        "main-tool"
    )];
    let mut session_manifest =
        manifest_with_file(Some("extra"), types::Scope::User, "outside-link");
    session_manifest
        .installed_files
        .push("${pkgstore}/bin/dangling-link".to_string());

    cleanup_ephemeral_installs(vec![session_manifest], &before, false);

    assert!(fs::symlink_metadata(bin.join("outside-link")).is_err());
    assert!(fs::symlink_metadata(bin.join("dangling-link")).is_err());
    assert!(outside.exists(), "the link target must not be touched");
    assert!(bin.join("main-tool").exists(), "persistent file must stay");
}

/// The programs of a package kept at another revision than the registry's
/// are looked up where that revision is.
#[test]
fn a_kept_revision_runs_from_its_own_directory() {
    let mut ctx = common::TestContextGuard::acquire();
    let _home = create_version_dir(&mut ctx);
    let newer = node(None, "2");
    let nodes = HashMap::from([("tool".to_string(), newer)]);
    let mut plan =
        HashMap::from([("tool".to_string(), InstallAction::BuildAndInstall)]);
    let kept = drop_already_installed(
        &mut plan,
        &nodes,
        &[manifest(None, "1", types::Scope::User)]
    );
    let newer = nodes.get("tool").expect("node");
    assert_eq!(
        node_version_dir("tool", newer, &kept).expect("version dir"),
        version_dir()
    );
}

/// Which package provides a program both have does not depend on the order
/// of a hash map: requested ones first, as given, then dependencies.
#[test]
fn programs_are_looked_up_in_the_requested_order() {
    let named = |name: &str, reason: types::InstallReason| {
        let mut node = node(None, "1");
        node.pkg.name = name.to_string();
        node.reason = reason;
        (name.to_string(), node)
    };
    let dependency = || types::InstallReason::Dependency {
        parent: "zeta".to_string()
    };
    let nodes = HashMap::from([
        named("alpha", types::InstallReason::Direct),
        named("dep-b", dependency()),
        named("zeta", types::InstallReason::Direct),
        named("dep-a", dependency())
    ]);
    let order: Vec<_> =
        nodes_by_priority(&nodes, &["zeta".to_string(), "alpha".to_string()])
            .into_iter()
            .map(|(id, _)| id.as_str())
            .collect();
    assert_eq!(order, ["zeta", "alpha", "dep-a", "dep-b"]);
}

/// Two packages of one name are in the order their repositories were given
/// in.
#[test]
fn packages_of_one_name_keep_the_requested_order() {
    let in_repo = |repo: &str| {
        let mut node = node(None, "1");
        node.pkg.repo = repo.to_string();
        (repo.to_string(), node)
    };
    let nodes = HashMap::from([in_repo("community"), in_repo("core")]);
    let order = |sources: [&str; 2]| {
        let sources = sources.map(ToString::to_string);
        nodes_by_priority(&nodes, &sources)
            .into_iter()
            .map(|(id, _)| id.clone())
            .collect::<Vec<_>>()
    };
    let core_first = ["core", "community"];
    assert_eq!(order(["@core/tool", "@community/tool"]), core_first);
    assert_eq!(order(["tool", "@community/tool"]), core_first);
    assert_eq!(order(["#zoidberg@core/tool", "tool"]), core_first);
    let community_first = ["community", "core"];
    assert_eq!(order(["@community/tool", "@core/tool"]), community_first);
    assert_eq!(order(["@community/tool", "tool"]), community_first);
}

/// A guard for a session that installs `tool`, with the package's files in
/// place.
fn session() -> EphemeralGuard {
    let nodes = HashMap::from([("tool".to_string(), node(None, "1"))]);
    let mut plan =
        HashMap::from([("tool".to_string(), InstallAction::BuildAndInstall)]);
    EphemeralGuard::new(&nodes, &mut plan).expect("session")
}

/// The first of two sessions using a package leaves it to the other.
#[test]
fn a_package_another_session_uses_is_kept() {
    let mut ctx = common::TestContextGuard::acquire();
    let _home = create_version_dir(&mut ctx);
    let installed = || vec![manifest(None, "1", types::Scope::User)];

    let first = session();
    let second = session();
    first.finish(installed(), false);
    assert!(version_dir().exists(), "the second session still uses it");
    second.finish(installed(), false);
    assert!(!version_dir().exists(), "nothing uses it any more");
}

/// A session that fails does not take the package from a running one.
#[test]
fn a_failed_session_keeps_what_another_uses() {
    let mut ctx = common::TestContextGuard::acquire();
    let _home = create_version_dir(&mut ctx);

    let running = session();
    drop(session());
    assert!(version_dir().exists());
    drop(running);
    assert!(!version_dir().exists());
}

/// A package installed persistently while the session ran stays.
#[test]
fn a_package_installed_during_the_session_is_kept() {
    let mut ctx = common::TestContextGuard::acquire();
    let _home = create_version_dir(&mut ctx);

    let running = session();
    let installed = manifest(None, "1", types::Scope::User);
    local::write_manifest(&installed).expect("record the install");
    running.finish(vec![installed], false);
    assert!(version_dir().exists());
}

/// Installing a package from the registry's archive.
fn download() -> InstallAction {
    InstallAction::DownloadAndInstall(Box::new(PrebuiltDetails {
        info: types::PrebuiltInfo {
            folder: std::path::PathBuf::new(),
            final_url: "https://example.com/tool.zpa".to_string(),
            pgp_url: None,
            hash_url: None,
            size_url: None,
            files_url: None,
            mirror_urls: vec![]
        },
        download_size: 0,
        delta: None,
        installed_size: 0
    }))
}

/// A session with `node`, and whether it has to install it.
fn session_with(
    node: InstallNode,
    action: InstallAction
) -> (EphemeralGuard, bool) {
    let nodes = HashMap::from([("tool".to_string(), node)]);
    let mut plan = HashMap::from([("tool".to_string(), action)]);
    let guard = EphemeralGuard::new(&nodes, &mut plan).expect("session");
    (guard, plan.contains_key("tool"))
}

/// Puts the program of `tool` where installing it does.
fn install_tool() {
    let bin = version_dir().join("bin");
    fs::create_dir_all(&bin).expect("bin dir");
    fs::write(bin.join("tool"), "tool").expect("tool");
}

/// Runs a session that downloads and installs `tool`, up to its end.
fn finish_a_session() {
    let (guard, installs) = session_with(node(None, "1"), download());
    assert!(installs);
    install_tool();
    guard.finish(
        vec![manifest_with_file(None, types::Scope::User, "tool")],
        false
    );
}

/// The record of the only kept package.
fn kept_record() -> std::path::PathBuf {
    fs::read_dir(ephemeral::kept_dir().expect("kept packages"))
        .expect("kept packages")
        .map(|entry| entry.expect("entry").path())
        .find(|path| path.extension().is_some_and(|ext| ext == "json"))
        .expect("record")
}

/// A second run does not download the package again, however the first one
/// that used it ended, and `zoi cache clear` removes it.
#[test]
fn a_later_session_uses_the_package_again() {
    let mut ctx = common::TestContextGuard::acquire();
    let _home = create_version_dir(&mut ctx);
    let tool = version_dir().join("bin").join("tool");

    finish_a_session();
    assert!(!version_dir().exists(), "it is not in the store");

    let (guard, installs) = session_with(node(None, "1"), download());
    assert!(!installs);
    assert!(tool.exists(), "it is where installing it puts it");
    guard.finish(vec![], false);
    assert!(!tool.exists());

    let (failed, installs) = session_with(node(None, "1"), download());
    assert!(!installs);
    drop(failed);
    assert!(!tool.exists());

    // Another revision is another build.
    let (other, installs) = session_with(node(None, "2"), download());
    assert!(installs);
    drop(other);

    ephemeral::clear(true).expect("dry run");
    assert!(kept_record().exists());
    ephemeral::clear(false).expect("clear");
    assert_eq!(ephemeral::kept_dir(), None);
    let (_guard, installs) = session_with(node(None, "1"), download());
    assert!(installs);
}

/// What a session that failed was installing may be incomplete.
#[test]
fn a_failed_install_is_not_kept() {
    let mut ctx = common::TestContextGuard::acquire();
    let _home = create_version_dir(&mut ctx);

    let (guard, _) = session_with(node(None, "1"), download());
    install_tool();
    drop(guard);
    assert!(!version_dir().exists());
    assert_eq!(ephemeral::kept_dir(), None);
}

/// A package that was built again under the same version, one not used for
/// long and one whose move was interrupted are installed again.
#[test]
fn stale_packages_are_not_used_again() {
    let mut ctx = common::TestContextGuard::acquire();
    let _home = create_version_dir(&mut ctx);

    for change in ["hash", "age", "record"] {
        finish_a_session();
        let path = kept_record();
        let mut record: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).expect("record"))
                .expect("json");
        match change {
            "hash" => {
                *record
                    .pointer_mut("/parts/0/archive_hash")
                    .expect("archive hash") = "another".into();
            }
            "age" => {
                *record.pointer_mut("/last_used").expect("time") = 0.into();
            }
            _ => {}
        }
        fs::write(&path, record.to_string()).expect("record");
        if change == "record" {
            fs::remove_file(&path).expect("remove");
        }

        let (guard, installs) = session_with(node(None, "1"), download());
        assert!(installs, "{change}");
        drop(guard);
        let left = fs::read_dir(ephemeral::kept_dir().expect("kept packages"))
            .expect("kept packages")
            .count();
        assert_eq!(left, 0, "{change}");
    }
}

/// A package installed while signatures were not enforced is not used once
/// they are, but one that met the rules is.
#[test]
fn a_kept_package_must_meet_the_signature_rules() {
    let mut ctx = common::TestContextGuard::acquire();
    let _home = create_version_dir(&mut ctx);
    let rules = |enable: bool, authorities: Option<Vec<String>>| {
        let mut config = types::Config {
            // Not the official registry, which has keys built into a release.
            default_registry: Some(types::Registry {
                handle: HANDLE.to_string(),
                url: "https://example.com/registry.git".to_string(),
                authorities,
                ..Default::default()
            }),
            ..Default::default()
        };
        config.policy.signature_enforcement =
            Some(types::SignatureEnforcementPolicy {
                enable,
                trusted_keys: vec!["maintainer".to_string()],
                ..Default::default()
            });
        zoi::pkg::config::write_user_config(&config).expect("config");
    };
    let installs = || {
        let (guard, installs) = session_with(node(None, "1"), download());
        drop(guard);
        installs
    };

    rules(false, None);
    finish_a_session();
    assert!(!installs());
    rules(true, None);
    assert!(installs(), "nobody checked its signature");
    finish_a_session();
    assert!(!installs());
    rules(false, None);
    assert!(!installs());
    rules(false, Some(vec!["registry".to_string()]));
    assert!(installs(), "checked against other keys");
}

/// Packages built here, ones with hooks and ones with files outside their
/// directory are installed for each session.
#[test]
fn packages_that_a_move_would_break_are_not_kept() {
    let mut ctx = common::TestContextGuard::acquire();
    let _home = create_version_dir(&mut ctx);
    let mut with_hooks = node(None, "1");
    with_hooks.pkg.hooks = Some(types::Hooks::default());
    let plain = manifest_with_file(None, types::Scope::User, "tool");
    let mut with_config = plain.clone();
    with_config
        .installed_files
        .push("${usrhome}/.config/tool.conf".to_string());

    for (node, action, installed) in [
        (node(None, "1"), InstallAction::BuildAndInstall, &plain),
        (with_hooks, download(), &plain),
        (node(None, "1"), download(), &with_config)
    ] {
        let (guard, _) = session_with(node, action);
        install_tool();
        guard.finish(vec![installed.clone()], false);
        assert!(!version_dir().exists());
        assert_eq!(ephemeral::kept_dir(), None);
    }
}

/// The completions of a kept package are only linked during a session.
#[cfg(unix)]
#[test]
fn completions_of_a_kept_package_are_linked_again() {
    let mut ctx = common::TestContextGuard::acquire();
    let _home = create_version_dir(&mut ctx);
    let link = zoi_core::utils::get_completions_dir(types::Scope::User, "bash")
        .expect("completions dir")
        .join("tool");
    let target = version_dir().join("shell").join("bash").join("tool");

    let (guard, _) = session_with(node(None, "1"), download());
    install_tool();
    for dir in [link.parent(), target.parent()] {
        fs::create_dir_all(dir.expect("parent")).expect("dir");
    }
    fs::write(&target, "complete tool").expect("completion");
    std::os::unix::fs::symlink(&target, &link).expect("link");
    let mut installed = manifest_with_file(None, types::Scope::User, "tool");
    installed
        .installed_files
        .push(zoi_core::utils::tracked_path(&link, types::Scope::User));
    guard.finish(vec![installed], false);
    assert!(!link.is_symlink());

    let (guard, installs) = session_with(node(None, "1"), download());
    assert!(!installs);
    assert!(!link.is_symlink(), "`zoi exec` has no use for it");
    guard.link_completions();
    assert_eq!(fs::read_link(&link).expect("link"), target);
    guard.finish(vec![], false);
    assert!(!link.is_symlink());
}
