//! Moved, renamed and retired packages: `replaces` entries with version
//! ranges, and `obsolete.yaml`.

use zoi_install::pubgrub::version_in_range;
use zoi_resolver::moved::{PackageMatcher, parse_obsolete};

#[test]
fn a_replaces_range_covers_the_versions_published_under_the_old_id() {
    let m = PackageMatcher::parse("@core/perl-error<=0.17031").expect("parses");
    let req = m.version_req.as_deref();
    assert!(version_in_range("0.17031", req));
    assert!(version_in_range("0.17029", req));
    assert!(
        !version_in_range("0.17032", req),
        "a later version under the old ID is a new package"
    );

    // Distribution-style versions Zoi orders.
    assert!(version_in_range("2026.11", Some("<=2026.11")));
    assert!(!version_in_range("2026.12", Some("<=2026.11")));
    assert!(version_in_range("10.6p2", Some(">=10.6")));
}

#[test]
fn an_entry_without_a_range_covers_every_version() {
    let m = PackageMatcher::parse("@core/perl-error").expect("parses");
    assert_eq!(m.version_req, None);
    assert!(version_in_range("0.1", m.version_req.as_deref()));
    assert!(version_in_range("99", m.version_req.as_deref()));
}

#[test]
fn an_entry_names_one_package_in_one_repository() {
    let m = PackageMatcher::parse("@core/perl-error<=0.17031").expect("parses");
    assert!(m.names("zoidberg", Some("core"), "perl-error", None));
    assert!(!m.names("zoidberg", Some("core/perl"), "perl-error", None));
    assert!(!m.names("zoidberg", Some("core"), "perl-mailtools", None));
}

#[test]
fn obsolete_entries_carry_a_reason_and_a_range() {
    let entries = parse_obsolete(
        "obsolete:\n  - package: \"@core/foo<=1.2\"\n    reason: gone\n",
    )
    .expect("parses");
    let e = entries.first().expect("one entry");
    assert!(e.matcher.names("zoidberg", Some("core"), "foo", None));
    assert!(version_in_range("1.2", e.matcher.version_req.as_deref()));
    assert!(!version_in_range("1.3", e.matcher.version_req.as_deref()));
    assert_eq!(e.date, None);
}
