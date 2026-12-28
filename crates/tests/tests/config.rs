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

    let data_dir = zoi_core::utils::get_system_data_dir();
    std::fs::create_dir_all(&data_dir).expect("unwrap failed");
    let remote_policy_yaml = r"
denied_packages:
  - evil-pkg
allow_deny_lists_unoverridable: true
";
    std::fs::write(data_dir.join("policy.cache.yaml"), remote_policy_yaml)
        .expect("unwrap failed");

    // Only while the system's configuration asks for one.
    let cfg = config::read_config().expect("config without remote policy");
    assert!(!cfg.policy.allow_deny_lists_unoverridable);
    write_system_config(&root, "remote_policy: {url: https://example.org/p}\n");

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

/// Writes `yaml` as the system's configuration, inside the sysroot `root`.
fn write_system_config(root: &std::path::Path, yaml: &str) {
    common::TestContextGuard::set_sysroot(root.to_path_buf());
    let dir = zoi_core::utils::get_system_config_dir();
    std::fs::create_dir_all(&dir).expect("system config dir");
    std::fs::write(dir.join("config.yaml"), yaml).expect("system config");
}

/// Changing one of the user's settings writes only that one: the defaults of
/// the others would override what the system's configuration says.
#[test]
fn a_user_change_does_not_override_the_system() {
    let _ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    write_system_config(
        tmp.path(),
        "offline_mode: true\nkernel_retention: 7\ndefault_registry:\n  \
         handle: corp\n  url: https://example.com/corp.git\n"
    );
    let path =
        zoi_core::config_settings::path(false).expect("user config path");
    std::fs::create_dir_all(path.parent().expect("parent")).expect("dir");
    std::fs::write(&path, "from_a_newer_zoi: 1\ndefault_registry:\n")
        .expect("user config");

    config::add_cache_mirror("https://example.com/m").expect("mirror");

    let cfg = config::read_config().expect("config");
    assert_eq!(cfg.cache_mirrors, vec!["https://example.com/m"]);
    assert!(cfg.offline_mode);
    assert_eq!(cfg.kernel_retention, 7);
    assert_eq!(cfg.default_registry.expect("registry").handle, "corp");
    let text = std::fs::read_to_string(&path).expect("read");
    assert!(text.contains("from_a_newer_zoi: 1"), "{text}");
    assert!(!text.contains("offline_mode"), "{text}");

    config::remove_cache_mirror("https://example.com/m").expect("remove");
    let text = std::fs::read_to_string(&path).expect("read");
    assert!(!text.contains("cache_mirrors"), "{text}");
}

/// A target root that does not say how much to do at once follows the
/// machine that builds it, and one that does keeps its own value.
#[test]
fn a_target_root_follows_the_jobs_of_the_host() {
    let _ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let host =
        zoi_core::utils::get_host_user_config_dir().expect("host config dir");
    std::fs::create_dir_all(&host).expect("dir");
    std::fs::write(
        host.join("config.yaml"),
        "jobs: 1\ndownload_jobs: 2\noffline_mode: true\n"
    )
    .expect("host config");

    common::TestContextGuard::set_sysroot(tmp.path().join("empty"));
    let cfg = config::read_config().expect("config");
    assert_eq!((cfg.jobs, cfg.download_jobs), (Some(1), Some(2)));
    assert!(!cfg.offline_mode, "only these two come from the host");

    write_system_config(&tmp.path().join("own"), "download_jobs: 5\n");
    let cfg = config::read_config().expect("config");
    assert_eq!((cfg.jobs, cfg.download_jobs), (Some(1), Some(5)));
}

/// A mistake in the system's configuration must not drop its policy.
#[test]
fn a_broken_system_config_is_an_error() {
    let _ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let policy = "policy:\n  denied_packages: [bad]\n";
    write_system_config(tmp.path(), &format!("jobs: four\n{policy}"));
    let err = config::read_config().expect_err("must not be ignored");
    assert!(format!("{err:#}").contains("config.yaml"), "{err:#}");
    assert!(zoi_core::pgp::post_quantum_required().is_err());

    // Nothing but comments, and settings without a value, are fine.
    write_system_config(tmp.path(), "# nothing yet\n");
    config::read_config().expect("an empty file");
    write_system_config(tmp.path(), &format!("repos:\njobs:\n{policy}"));
    let cfg = config::read_config().expect("empty settings");
    assert_eq!(cfg.policy.denied_packages, Some(vec!["bad".to_string()]));

    write_system_config(
        tmp.path(),
        "remote_policy: {url: https://example.org/p}\n"
    );
    let data = zoi_core::utils::get_system_data_dir();
    std::fs::create_dir_all(&data).expect("data dir");
    std::fs::write(data.join("policy.cache.yaml"), "denied_packages: 3\n")
        .expect("remote policy");
    assert!(config::read_config().is_err(), "nor the remote policy's");
}

#[test]
fn mirrors_keep_the_order_they_are_listed_in() {
    let _ctx = common::TestContextGuard::acquire();
    config::add_cache_mirror("https://z.example.com").expect("first");
    config::add_cache_mirror("https://a.example.com").expect("second");
    assert_eq!(
        config::read_config().expect("config").cache_mirrors,
        vec!["https://z.example.com", "https://a.example.com"]
    );
}

#[test]
fn a_git_repository_name_cannot_leave_its_directory() {
    let _ctx = common::TestContextGuard::acquire();
    let data = zoi_core::utils::get_user_data_dir().expect("data dir");
    let keep = data.join("pkgs/store");
    std::fs::create_dir_all(data.join("pkgs/git")).expect("git dir");
    std::fs::create_dir_all(&keep).expect("store");
    assert!(config::remove_git_repo("..").is_err());
    assert!(keep.is_dir());
}
