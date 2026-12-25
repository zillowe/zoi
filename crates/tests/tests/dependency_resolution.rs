//! Integration tests for PubGrub-based dependency resolution.

use rustc_hash::FxHashMap;
use zoi::pkg::install::pubgrub;
use zoi::pkg::install::pubgrub::PkgName;

#[test]
fn test_semver_to_range_exact() {
    let range = pubgrub::semver_to_range("1.2.3");
    assert!(range.contains(
        &pubgrub::SemVersion::parse("1.2.3").expect("unwrap failed")
    ));
    assert!(!range.contains(
        &pubgrub::SemVersion::parse("1.2.4").expect("unwrap failed")
    ));
}

#[test]
fn test_semver_to_range_caret() {
    let range = pubgrub::semver_to_range("^1.2.3");
    assert!(range.contains(
        &pubgrub::SemVersion::parse("1.2.3").expect("unwrap failed")
    ));
    assert!(range.contains(
        &pubgrub::SemVersion::parse("1.9.9").expect("unwrap failed")
    ));
    assert!(!range.contains(
        &pubgrub::SemVersion::parse("2.0.0").expect("unwrap failed")
    ));
}

#[test]
fn test_semver_to_range_tilde() {
    let range = pubgrub::semver_to_range("~1.2.3");
    assert!(range.contains(
        &pubgrub::SemVersion::parse("1.2.3").expect("unwrap failed")
    ));
    assert!(range.contains(
        &pubgrub::SemVersion::parse("1.2.9").expect("unwrap failed")
    ));
    assert!(!range.contains(
        &pubgrub::SemVersion::parse("1.3.0").expect("unwrap failed")
    ));
}

#[test]
fn test_semver_to_range_comparison() {
    let range = pubgrub::semver_to_range(">=1.0.0, <2.0.0");
    assert!(range.contains(
        &pubgrub::SemVersion::parse("1.0.0").expect("unwrap failed")
    ));
    assert!(range.contains(
        &pubgrub::SemVersion::parse("1.5.0").expect("unwrap failed")
    ));
    assert!(!range.contains(
        &pubgrub::SemVersion::parse("2.0.0").expect("unwrap failed")
    ));
}

#[test]
fn test_get_versions_does_not_leak_across_distinct_explicit_sources() {
    let source_a = format!(
        "{}/tests/assets/source_a/shared.pkg.lua@1.0.0",
        std::env::var("CARGO_MANIFEST_DIR").expect("set by cargo")
    );
    let source_b = format!(
        "{}/tests/assets/source_b/shared.pkg.lua@2.0.0",
        std::env::var("CARGO_MANIFEST_DIR").expect("set by cargo")
    );

    let provider = pubgrub::ZoiDependencyProvider::new(
        FxHashMap::default(),
        vec![source_a.clone(), source_b],
        None,
        true,
        true,
        false,
        None,
        None
    )
    .expect("provider should be created");

    let versions = provider
        .get_versions(&PkgName {
            name: "shared".to_string(),
            sub_package: None,
            repo: String::new(),
            registry: "local".to_string(),
            explicit_source: Some(source_a)
        })
        .expect("versions should resolve");

    assert_eq!(versions.len(), 1);
    assert_eq!(
        versions.first().expect("Value should exist in test"),
        &pubgrub::SemVersion::parse("1.0.0").expect("unwrap failed")
    );
}

#[test]
fn git_snapshot_versions_parse_and_order() {
    // Zoidberg's VCS snapshots carry several `+` sections (glibc, gcc). They
    // used to fail to parse, making every package that depends on them
    // unsolvable.
    for v in [
        "2.44+r50+g1848099f063e",
        "16.2.1+r23+gd564253eb6c8",
        "7.1.4.arch1",
        "1:2.44+r50+g1848099f063e"
    ] {
        assert!(pubgrub::SemVersion::parse(v).is_ok(), "failed to parse {v}");
    }
    let parse =
        |v: &str| pubgrub::SemVersion::parse(v).expect("version parses");
    assert!(parse("2.44+r50+g1848099f063e") < parse("2.45"));
    assert!(parse("16.2.1+r23+gd564253eb6c8") > parse("16.2.0"));
    assert_eq!(
        parse("2.44+r50+g1848099f063e").to_string(),
        "2.44+r50+g1848099f063e"
    );
}

#[test]
fn distro_style_versions_parse_and_order() {
    let parse =
        |v: &str| pubgrub::SemVersion::parse(v).expect("version should parse");
    // tzdata, LVM2, openssh, libedit and kernel versions as Zoidberg pins
    // them; none is strict semver.
    for v in [
        "2026f",
        "2.03.44",
        "10.6p2",
        "20260512_3.1",
        "7.3.5.parlex.1"
    ] {
        assert_eq!(parse(v).to_string(), v, "display keeps the original");
    }
    assert!(parse("2026e") < parse("2026f"));
    assert!(parse("2026f") < parse("2027a"));
    assert!(parse("2.03.44") < parse("2.03.45"));
    assert_eq!(parse("2.03.44"), parse("2.3.44"));
    assert!(parse("10.6p1") < parse("10.6p2"));
    assert!(parse("10.6p2") < parse("10.7p1"));
    // Requirements are not versions.
    for req in ["^1.2.3", "~1.2", ">=1.0.0", "*"] {
        assert!(pubgrub::SemVersion::parse(req).is_err(), "{req}");
    }
}

/// The solver orders versions like `vercmp`, the ordering updates and
/// advisories use: a `~` pre-release is older, epochs come first in either
/// spelling, and a date prefix is not an epoch.
#[test]
fn solver_versions_order_like_vercmp() {
    let parse =
        |v: &str| pubgrub::SemVersion::parse(v).expect("version should parse");
    assert!(parse("1.0~rc1") < parse("1.0"));
    assert!(parse("1.0") < parse("1.0.1"));
    assert!(parse("1_2.0") > parse("9.9"));
    assert_eq!(parse("1_2.0"), parse("1:2.0"));
    assert_eq!(parse("20260512_3.1").epoch, 0);
    assert!(parse("20260512_3.1") < parse("20260601_3.1"));
    assert_eq!(parse("v1.2"), parse("1.2"));
    // Equal versions hash alike.
    let set: std::collections::HashSet<_> =
        ["1.02", "1.2"].iter().map(|v| parse(v)).collect();
    assert_eq!(set.len(), 1);
}

#[test]
fn requirements_compare_distribution_versions() {
    let ok = |req: &str| {
        pubgrub::requirement_range(req)
            .unwrap_or_else(|e| panic!("{req} should parse: {e}"))
    };
    let parse =
        |v: &str| pubgrub::SemVersion::parse(v).expect("version should parse");
    let cases = [
        (">=2.41.1.2", "2.41.1.10", true),
        (">=2.41.1.2", "2.41.1", false),
        ("<9.9p2", "9.9p1", true),
        ("<9.9p2", "9.9p2", false),
        (">= 1.0, < 2", "1.5", true),
        (">=1.0 <2", "2.0", false),
        ("<1.0", "1.0~rc1", true),
        ("!=1.2", "1.2", false),
        ("!=1.2", "1.3", true),
        ("<1.0 || >=2.0", "2.1", true),
        ("<1.0 || >=2.0", "1.5", false),
        ("1.2.*", "1.2.9", true),
        ("1.2.*", "1.3", false),
        ("^0.2.3", "0.2.9", true),
        ("^0.2.3", "0.3.0", false),
        ("~1", "1.9", true),
        ("~1", "2.0", false),
        ("*", "42", true),
        ("stable", "42", true),
        ("@1.2.3", "1.2.3", true)
    ];
    for (req, version, inside) in cases {
        assert_eq!(
            ok(req).contains(&parse(version)),
            inside,
            "{version} in {req}"
        );
    }
    // A requirement Zoi cannot read is an error, not "any version".
    for req in [
        ">=",
        ">=1.0 <",
        "1.0 ||",
        "^beta",
        ">=1.0, foo bar",
        "=>1.0",
        ""
    ] {
        assert!(pubgrub::requirement_range(req).is_err(), "{req}");
    }
    assert!(!pubgrub::version_in_range("1.0", Some(">=")));
}

/// The solver lists versions without their package's epoch: a requirement
/// that names one is read for it, and one that does not still means the
/// version alone.
#[test]
fn requirements_may_name_the_epoch_of_a_package() {
    let cases = [
        // Requirement, epoch and version of the package, whether it fits.
        (">=1_2.0", 1, "2.0", true),
        (">=1_2.0", 1, "1.9", false),
        (">=1_2.0", 0, "9.0", false),
        (">=1_2.0", 2, "0.1", true),
        ("<1_2.0", 0, "9.0", true),
        ("<1_2.0", 1, "1.9", true),
        ("<1_2.0", 2, "0.1", false),
        ("1_2.0", 1, "2.0", true),
        ("1_2.0", 2, "2.0", false),
        ("!=1_2.0", 2, "2.0", true),
        ("^1_2.0", 1, "2.5", true),
        ("^1_2.0", 1, "3.0", false),
        ("1_2.*", 1, "2.5", true),
        ("1_2.*", 2, "2.5", false),
        ("<3", 1, "2.0", true),
        ("<3", 1, "3.0", false),
        ("2.0", 1, "2.0", true),
        (">=2, <1_3", 1, "2.5", true)
    ];
    for (req, epoch, version, inside) in cases {
        assert_eq!(
            pubgrub::build_in_range(version, epoch, Some(req)),
            inside,
            "{epoch}_{version} in {req}"
        );
    }
}
