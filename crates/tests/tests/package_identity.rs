//! Package names, versions and sub-packages become parts of paths, so they
//! must be plain path components; and registry handles keep their case.

use zoi_core::types::Package;
use zoi_lua::parser::validate_package_identity;

/// A package with an acceptable identity.
fn package() -> Package {
    Package {
        name: "lib+c_x-1.2".to_string(),
        version: Some("1.0.0~rc1+git-2".to_string()),
        revision: "1".to_string(),
        sub_packages: Some(vec!["main".to_string(), "dev".to_string()]),
        main_subs: Some(vec!["main".to_string()]),
        ..Default::default()
    }
}

#[test]
fn plain_identities_are_accepted() {
    validate_package_identity(&package()).expect("plain identity");
    let from_url = Package {
        version: Some("https://example.org/version.txt".to_string()),
        ..package()
    };
    validate_package_identity(&from_url).expect("version read from a URL");
}

#[test]
fn identities_that_leave_their_directory_are_refused() {
    let long = "a".repeat(129);
    for bad in ["", "..", "../../evil", "a/b", "a\\b", ".hid", "-x", &long] {
        let bad = bad.to_string();
        let cases = [
            Package {
                name: bad.clone(),
                ..package()
            },
            Package {
                version: Some(bad.clone()),
                ..package()
            },
            Package {
                revision: bad.clone(),
                ..package()
            },
            Package {
                sub_packages: Some(vec![bad.clone()]),
                ..package()
            },
            Package {
                main_subs: Some(vec![bad.clone()]),
                ..package()
            }
        ];
        for (index, case) in cases.iter().enumerate() {
            assert!(
                validate_package_identity(case).is_err(),
                "case {index} should refuse {bad:?}"
            );
        }
    }
}

/// The repository becomes directories below its registry.
#[test]
fn a_repository_that_leaves_its_registry_is_refused() {
    let of = |repo: &str| Package {
        repo: repo.to_string(),
        ..package()
    };
    for good in ["", "core", "@core", "core/python"] {
        validate_package_identity(&of(good)).expect(good);
    }
    for bad in ["..", "../../evil", "/etc", "core/", "a//b", "a\\b", "a\0"] {
        assert!(validate_package_identity(&of(bad)).is_err(), "{bad:?}");
    }
}

#[test]
fn recipe_with_a_traversing_name_does_not_parse() {
    let dir = tempfile::tempdir().expect("tempdir");
    let recipe = dir.path().join("bad.pkg.lua");
    std::fs::write(
        &recipe,
        r#"metadata({ name = "../../evil", repo = "core", version = "1.0.0",
            description = "t", maintainer = { name = "t", email = "t" },
            types = { "source" } })"#
    )
    .expect("write recipe");
    let error = zoi_lua::parser::parse_lua_package(
        recipe.to_str().expect("utf-8 path"),
        None,
        None,
        true
    )
    .expect_err("a traversing name must be refused");
    assert!(format!("{error:#}").contains("is not allowed"), "{error:#}");
}

#[test]
fn registry_handles_keep_their_case() {
    let request = zoi_resolver::resolve::parse_source_string(
        "#ZT-Registry@community/zt-plain"
    )
    .expect("valid source");
    assert_eq!(request.handle.as_deref(), Some("ZT-Registry"));
    assert_eq!(request.repo.as_deref(), Some("community"));
    assert_eq!(request.name, "zt-plain");
}
