//! Sub-packages declaring their own `conflicts` and `backup`, and conflict
//! entries naming a sub-package (`name:sub`) or a repository
//! (`@repo/name`).

use std::fs;

use tempfile::tempdir;
use zoi::pkg::install::preflight::{conflict_entry_matches, get_conflicts};
use zoi::pkg::lua::parser;
use zoi::pkg::types::{self, Package};

mod common;

/// Parses a recipe whose metadata ends with `extra`.
fn parse(extra: &str) -> Package {
    let tmp = tempdir().expect("tempdir");
    let path = tmp.path().join("iptables.pkg.lua");
    fs::write(
        &path,
        format!(
            r#"metadata({{
    name = "iptables",
    repo = "core",
    version = "1.0.0",
    description = "split package",
    maintainer = {{ name = "test", email = "test@example.com" }},
    types = {{ "source" }},
    {extra}
}})
"#
        )
    )
    .expect("write pkg.lua");
    parser::parse_lua_package(
        path.to_str().expect("utf-8 path"),
        None,
        None,
        true
    )
    .expect("parse")
}

/// `pkg` narrowed to `sub`, as the installer sees it.
fn for_sub(pkg: &Package, sub: Option<&str>) -> Package {
    let mut narrowed = pkg.clone();
    narrowed.apply_sub_package(sub);
    narrowed
}

const SPLIT: &str = r#"
    sub_packages = { "main", "legacy", "tools" },
    main_subs = { "main" },
    conflicts = { "ebtables" },
    sub_conflicts = {
        main = { "iptables:legacy" },
        legacy = { "iptables:main" },
    },
    backup = { "${usrroot}/etc/iptables/iptables.rules" },
    sub_backup = { tools = {} },
"#;

fn manifest(name: &str, sub: Option<&str>) -> types::InstallManifest {
    types::InstallManifest {
        name: name.to_string(),
        version: "1.0.0".to_string(),
        epoch: 0,
        revision: "1".to_string(),
        sub_package: sub.map(str::to_string),
        repo: "core".to_string(),
        repo_type: "official".to_string(),
        registry_handle: "local".to_string(),
        package_type: types::PackageType::Package,
        description: String::new(),
        reason: types::InstallReason::Direct,
        scope: types::Scope::System,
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

#[test]
fn sub_conflicts_and_sub_backup_narrow_each_sub_package() {
    let pkg = parse(SPLIT);

    let main = for_sub(&pkg, Some("main"));
    assert_eq!(main.conflicts, Some(vec!["iptables:legacy".to_string()]));
    let legacy = for_sub(&pkg, Some("legacy"));
    assert_eq!(legacy.conflicts, Some(vec!["iptables:main".to_string()]));
    // Not listed in sub_conflicts: keeps the package-wide conflicts.
    let tools = for_sub(&pkg, Some("tools"));
    assert_eq!(tools.conflicts, Some(vec!["ebtables".to_string()]));

    // The configuration file belongs to main and legacy only.
    let rules = vec!["${usrroot}/etc/iptables/iptables.rules".to_string()];
    assert_eq!(main.backup, Some(rules.clone()));
    assert_eq!(legacy.backup, Some(rules));
    assert_eq!(tools.backup, Some(Vec::new()));

    // A bare request is the default sub-package.
    assert_eq!(for_sub(&pkg, None).conflicts, main.conflicts);
}

#[test]
fn conflict_entries_can_name_a_sub_package() {
    assert!(conflict_entry_matches(
        "iptables",
        "core",
        "iptables",
        Some("legacy")
    ));
    assert!(conflict_entry_matches("iptables", "core", "iptables", None));
    assert!(conflict_entry_matches(
        "iptables:main",
        "core",
        "iptables",
        Some("main")
    ));
    assert!(!conflict_entry_matches(
        "iptables:main",
        "core",
        "iptables",
        Some("legacy")
    ));
    // A package installed whole (before it was split) contains main.
    assert!(conflict_entry_matches(
        "iptables:main",
        "core",
        "iptables",
        None
    ));
    assert!(!conflict_entry_matches(
        "iptables:main",
        "core",
        "nftables",
        None
    ));
}

#[test]
fn conflict_entries_can_name_a_repository() {
    // A plain name matches that name in every repository.
    assert!(conflict_entry_matches("rust", "core", "rust", None));
    assert!(conflict_entry_matches("rust", "zillowe", "rust", None));
    // `@repo/name` only the one in that repository.
    assert!(conflict_entry_matches("@core/rust", "core", "rust", None));
    assert!(!conflict_entry_matches(
        "@core/rust",
        "zillowe",
        "rust",
        None
    ));
    assert!(!conflict_entry_matches(
        "@core/rust",
        "core",
        "rustup",
        None
    ));
    // Nested repositories split at the last `/`.
    assert!(conflict_entry_matches(
        "@core/perl/yaml-tiny",
        "core/perl",
        "yaml-tiny",
        None
    ));
    assert!(!conflict_entry_matches(
        "@core/perl/yaml-tiny",
        "core",
        "yaml-tiny",
        None
    ));
    // With a sub-package.
    assert!(conflict_entry_matches(
        "@core/iptables:main",
        "core",
        "iptables",
        Some("main")
    ));
    assert!(!conflict_entry_matches(
        "@core/iptables:main",
        "core",
        "iptables",
        Some("legacy")
    ));
    assert!(!conflict_entry_matches(
        "@core/iptables:main",
        "extra",
        "iptables",
        Some("main")
    ));
    // No repository: never matches.
    assert!(!conflict_entry_matches("@rust", "core", "rust", None));
}

#[test]
fn conflicts_are_checked_both_ways() {
    let pkg = parse(SPLIT);
    let legacy = for_sub(&pkg, Some("legacy"));

    // legacy's own entry names the installed main.
    let mut installed_main = manifest("iptables", Some("main"));
    installed_main.conflicts = Some(vec!["iptables:legacy".to_string()]);
    let found = get_conflicts(
        &legacy,
        Some("legacy"),
        std::slice::from_ref(&installed_main)
    )
    .expect("conflicts");
    assert!(
        found
            .iter()
            .any(|m| m.contains("installed package 'iptables:main'")),
        "{found:?}"
    );
    assert!(
        found
            .iter()
            .any(|m| m.contains("Installed package 'iptables:main'")),
        "the installed package's own entry is reported too: {found:?}"
    );

    // Only the installed package declares the conflict.
    let mut other = manifest("other", None);
    other.conflicts = Some(vec!["iptables:legacy".to_string()]);
    let plain = for_sub(&parse(""), None);
    let found = get_conflicts(&plain, None, std::slice::from_ref(&other))
        .expect("conflicts");
    assert!(
        found
            .iter()
            .any(|m| m.contains("Installed package 'other'")),
        "a whole install contains every sub-package: {found:?}"
    );
}

#[test]
fn repository_qualified_conflicts_skip_other_repositories() {
    let pkg = parse(r#"conflicts = { "@extra/nftables" },"#);

    // Its own entry: only extra's nftables.
    let mut extra_nftables = manifest("nftables", None);
    extra_nftables.repo = "extra".to_string();
    let found = get_conflicts(&pkg, None, &[extra_nftables]).expect("ok");
    assert!(
        found
            .iter()
            .any(|m| m.contains("installed package 'nftables'")),
        "{found:?}"
    );
    let core_nftables = manifest("nftables", None);
    let found = get_conflicts(&pkg, None, &[core_nftables]).expect("ok");
    assert!(found.is_empty(), "{found:?}");

    // An installed package's entry: only core's iptables.
    let mut names_core = manifest("other", None);
    names_core.conflicts = Some(vec!["@core/iptables".to_string()]);
    let found = get_conflicts(&pkg, None, &[names_core]).expect("ok");
    assert!(
        found
            .iter()
            .any(|m| m.contains("Installed package 'other'")),
        "{found:?}"
    );
    let mut names_extra = manifest("other", None);
    names_extra.conflicts = Some(vec!["@extra/iptables".to_string()]);
    let found = get_conflicts(&pkg, None, &[names_extra]).expect("ok");
    assert!(found.is_empty(), "{found:?}");
}

#[test]
fn reinstalling_the_same_sub_package_is_not_a_conflict() {
    let pkg = parse(SPLIT);
    let legacy = for_sub(&pkg, Some("legacy"));
    let mut installed = manifest("iptables", Some("legacy"));
    installed.conflicts = Some(vec!["iptables:main".to_string()]);

    let found =
        get_conflicts(&legacy, Some("legacy"), &[installed]).expect("ok");
    assert!(found.is_empty(), "{found:?}");
}

/// The commands of the running system are no conflict for an install into
/// another root.
#[cfg(unix)]
#[test]
fn host_commands_do_not_conflict_with_another_root() {
    let _ctx = common::TestContextGuard::acquire();
    let pkg = Package {
        name: "shell".to_string(),
        repo: "core".to_string(),
        conflicts: Some(vec!["sh".to_string()]),
        ..Default::default()
    };
    let found = get_conflicts(&pkg, None, &[]).expect("conflicts");
    assert_eq!(found.len(), 1, "{found:?}");

    let root = tempdir().expect("tempdir");
    common::TestContextGuard::set_sysroot(root.path().to_path_buf());
    let found = get_conflicts(&pkg, None, &[]).expect("conflicts");
    assert!(found.is_empty(), "{found:?}");
}
