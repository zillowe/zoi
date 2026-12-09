//! Integration tests for Zoi configuration and policy handling.

mod common;

use tempfile::tempdir;
use zoi::pkg::config;
use zoi::pkg::types::{Config, Policy};

#[test]
fn test_config_default_values() {
    let cfg = Config::default();
    assert!(cfg.rollback_enabled);
    assert!(!cfg.telemetry_enabled);
    assert_eq!(cfg.jobs, None);
    assert!(!cfg.policy.jobs_unoverridable);
    assert_eq!(cfg.max_delta_steps, 3);
    assert!(!cfg.policy.max_delta_steps_unoverridable);
}

#[test]
fn test_max_delta_steps_default_when_missing() {
    let cfg: Config = serde_yaml::from_str(
        r"
rollback_enabled: true
"
    )
    .expect("config should deserialize");
    assert_eq!(cfg.max_delta_steps, 3);

    let cfg: Config = serde_yaml::from_str(
        r"
max_delta_steps: 5
"
    )
    .expect("config should deserialize");
    assert_eq!(cfg.max_delta_steps, 5);

    let policy: Policy = serde_yaml::from_str(
        r"
max_delta_steps_unoverridable: true
"
    )
    .expect("policy should deserialize");
    assert!(policy.max_delta_steps_unoverridable);
}

#[test]
fn test_get_builtin_authorities() {
    let auths = config::get_builtin_authorities();
    assert!(
        auths.is_empty()
            || !auths
                .first()
                .expect("Value should exist in test")
                .is_empty()
    );
}

#[test]
fn test_jobs_policy_field_deserializes() {
    let policy: Policy = serde_yaml::from_str(
        r"
jobs_unoverridable: true
"
    )
    .expect("policy should deserialize");

    assert!(policy.jobs_unoverridable);
}

#[test]
fn test_cache_mirror_config_roundtrip_and_candidates() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir should be created");
    ctx.set_env_var("HOME", tmp.path());

    let first = "https://cache-1.example.com/zoi";
    let second = "https://cache-2.example.com/mirror";

    config::add_cache_mirror(first).expect("first mirror should be added");
    config::add_cache_mirror(second).expect("second mirror should be added");

    let cfg = config::read_config().expect("config should read");
    assert_eq!(
        cfg.cache_mirrors,
        vec![first.to_string(), second.to_string()]
    );

    let candidates = zoi::pkg::cache::mirror_candidate_urls(
        "https://upstream.example.com/pkgs/foo.zpa"
    );
    assert_eq!(
        candidates,
        vec![
            "https://upstream.example.com/pkgs/foo.zpa".to_string(),
            "https://cache-1.example.com/zoi/foo.zpa".to_string(),
            "https://cache-2.example.com/mirror/foo.zpa".to_string(),
        ]
    );

    config::remove_cache_mirror(first).expect("first mirror should be removed");
    let cfg = config::read_config().expect("config should read after removal");
    assert_eq!(cfg.cache_mirrors, vec![second.to_string()]);
}

#[test]
fn test_remote_policy_merging() {
    let _ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir should be created");
    let root = tmp.path().to_path_buf();
    common::TestContextGuard::set_sysroot(root.clone());

    let cache_dir = root.join("var").join("cache").join("zoi");
    std::fs::create_dir_all(&cache_dir).expect("unwrap failed");
    let remote_policy_yaml = r"
denied_packages:
  - evil-pkg
allow_deny_lists_unoverridable: true
";
    std::fs::write(cache_dir.join("policy.cache.yaml"), remote_policy_yaml)
        .expect("unwrap failed");

    let cfg =
        config::read_config().expect("config should read with remote policy");

    assert!(cfg.policy.allow_deny_lists_unoverridable);
    assert_eq!(
        cfg.policy.denied_packages.expect("unwrap failed"),
        vec!["evil-pkg".to_string()]
    );
}

#[test]
fn git_urls_match_without_suffix_or_case() {
    assert!(config::same_git_url(
        "https://gitlab.com/zillowe/zillwen/zusty/zoidberg",
        "https://gitlab.com/zillowe/zillwen/zusty/zoidberg.git"
    ));
    assert!(config::same_git_url(
        "https://Example.com/r.git/",
        "https://example.com/r"
    ));
    assert!(!config::same_git_url(
        "https://example.com/r",
        "https://example.com/other"
    ));
}

/// An official registry entry saved by an older Zoi, with fewer trusted keys
/// and its URL without `.git`, still trusts every key built into this Zoi,
/// and keeps the ones it saved.
#[test]
fn official_registry_gains_built_in_keys_missing_from_its_saved_list() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir should be created");
    ctx.set_env_var("HOME", tmp.path());
    ctx.set_env_var("XDG_CONFIG_HOME", tmp.path().join(".config"));

    let saved = "0123456789ABCDEF0123456789ABCDEF01234567".to_string();
    let url = config::get_default_registry();
    let cfg = Config {
        default_registry: Some(zoi::pkg::types::Registry {
            handle: "zoidberg".to_string(),
            url: url.trim_end_matches(".git").to_string(),
            authorities: Some(vec![saved.clone()]),
            ..Default::default()
        }),
        ..Default::default()
    };
    config::write_user_config(&cfg).expect("config should write");

    let read = config::read_config().expect("config should read");
    let authorities = read
        .default_registry
        .and_then(|r| r.authorities)
        .expect("authorities are kept");
    assert!(authorities.contains(&saved));
    for key in config::get_builtin_authorities() {
        assert!(authorities.contains(&key), "built-in key {key} is trusted");
    }
}
