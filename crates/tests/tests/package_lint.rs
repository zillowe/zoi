//! `zoi package lint`: checks on built archives.

use std::collections::{BTreeMap, HashSet};

use zoi::pkg::lint::{CHECKS, Level, elf_findings, lint};
use zoi::pkg::types::{
    MappedFile, PoolFileEntry, PooledZpaManifest, Scope, ScopeMapping,
    SubPackageMapping
};

/// A file mapped to `dest` with `hash` and `mode`.
fn file(dest: &str, hash: &str, mode: u32) -> MappedFile {
    MappedFile {
        dest: dest.to_string(),
        hash: hash.to_string(),
        mode,
        mtime: None,
        owner: None,
        group: None
    }
}

/// A sub-package installing `files` in system scope.
fn sub(files: Vec<MappedFile>) -> SubPackageMapping {
    SubPackageMapping {
        scopes: BTreeMap::from([(
            Scope::System,
            ScopeMapping {
                files,
                symlinks: vec![],
                dirs: vec![]
            }
        )]),
        needs_versions: BTreeMap::new(),
        detected_deps: None
    }
}

/// An archive manifest with `mappings` and their pool `data`.
fn archive(
    mappings: Vec<(&str, SubPackageMapping)>,
    data: Vec<(&str, Vec<u8>)>
) -> (PooledZpaManifest, BTreeMap<String, Vec<u8>>) {
    let pool: BTreeMap<String, Vec<u8>> = data
        .into_iter()
        .map(|(hash, bytes)| (hash.to_string(), bytes))
        .collect();
    let manifest = PooledZpaManifest {
        version: "1".to_string(),
        pool: pool
            .iter()
            .map(|(hash, bytes)| {
                (
                    hash.clone(),
                    PoolFileEntry {
                        size: bytes.len() as u64
                    }
                )
            })
            .collect(),
        mappings: mappings
            .into_iter()
            .map(|(name, mapping)| (name.to_string(), mapping))
            .collect()
    };
    (manifest, pool)
}

/// The keywords found, with their sub-package and path.
fn found(
    findings: &[zoi::pkg::lint::Finding]
) -> Vec<(&'static str, String, Option<String>)> {
    findings
        .iter()
        .map(|f| (f.check, f.sub_package.clone(), f.path.clone()))
        .collect()
}

#[test]
fn every_check_is_listed_once_with_a_level() {
    let keywords: HashSet<&str> = CHECKS.iter().map(|c| c.keyword).collect();
    assert_eq!(keywords.len(), CHECKS.len(), "keywords are unique");
    assert!(
        CHECKS
            .iter()
            .any(|c| c.keyword == "elf-execstack" && c.level == Level::Error)
    );
}

/// A real ELF file: this test program is a position-independent executable
/// with its symbol table, and no executable stack.
#[cfg(target_os = "linux")]
#[test]
fn elf_checks_read_real_files() {
    let exe = std::fs::read(std::env::current_exe().expect("test binary"))
        .expect("read test binary");
    let checks: Vec<&str> =
        elf_findings(&exe, false).iter().map(|(c, _)| *c).collect();
    assert!(checks.contains(&"elf-unstripped"), "{checks:?}");
    assert!(!checks.contains(&"elf-execstack"), "{checks:?}");
    assert!(!checks.contains(&"elf-no-pie"), "{checks:?}");
    assert!(!checks.contains(&"elf-rpath-build"), "{checks:?}");
    // Split debug files are not checked; other files are not ELF.
    assert_eq!(elf_findings(&exe, true), Vec::new());
    assert_eq!(elf_findings(b"#!/bin/sh\necho hi\n", false), Vec::new());
}

#[test]
fn archive_checks_find_packaging_faults() {
    let text = b"text".to_vec();
    let (manifest, pool) = archive(
        vec![
            (
                "main",
                sub(vec![
                    file("${usrroot}/usr/bin/tool", "aa", 0o755),
                    file("${usrroot}/usr/share/tool/open", "aa", 0o666),
                    file("${usrroot}/usr/bin/helper", "aa", 0o4755),
                    file("${usrroot}/usr/lib/libtool.la", "aa", 0o644),
                    file("${usrroot}/usr/lib/libtool.a", "aa", 0o644),
                ])
            ),
            (
                "static",
                sub(vec![
                    file("${usrroot}/usr/lib/libtool.a", "aa", 0o644),
                    file(
                        "${usrroot}/usr/share/licenses/tool/LICENSE",
                        "aa",
                        0o644
                    ),
                ])
            ),
            ("empty", sub(vec![])),
            ("debug", sub(vec![])),
        ],
        vec![("aa", text)]
    );
    let findings = lint(&manifest, &pool, &HashSet::<String>::new());
    let got = found(&findings);
    let main = |check: &'static str, path: &str| {
        (check, "main".to_string(), Some(path.to_string()))
    };
    assert!(got.contains(&main(
        "perm-world-writable",
        "${usrroot}/usr/share/tool/open"
    )));
    assert!(got.contains(&main("perm-setuid", "${usrroot}/usr/bin/helper")));
    assert!(
        got.contains(&main("libtool-archive", "${usrroot}/usr/lib/libtool.la"))
    );
    assert!(got.contains(&main("static-lib", "${usrroot}/usr/lib/libtool.a")));
    assert!(got.contains(&("license-missing", "main".to_string(), None)));
    assert!(got.contains(&("empty-package", "empty".to_string(), None)));
    // A static sub-package may ship static libraries; it has a license;
    // :debug is not checked for being empty or unlicensed.
    assert!(!got.iter().any(|(_, sub, _)| sub == "static"), "{got:?}");
    assert!(!got.iter().any(|(_, sub, _)| sub == "debug"), "{got:?}");
    // Errors come first.
    assert_eq!(
        findings.first().map(|f| f.level),
        Some(Level::Error),
        "{findings:?}"
    );

    // Waived checks are left out.
    let ignore: HashSet<String> = ["perm-setuid", "license-missing"]
        .iter()
        .map(ToString::to_string)
        .collect();
    let waived = found(&lint(&manifest, &pool, &ignore));
    assert!(!waived.iter().any(|(check, _, _)| *check == "perm-setuid"));
    assert!(
        !waived
            .iter()
            .any(|(check, _, _)| *check == "license-missing")
    );
    assert!(
        waived
            .iter()
            .any(|(check, _, _)| *check == "perm-world-writable")
    );
}

/// A split archive mapping the same files under its sub-package and the
/// unnamed default reports them once.
#[test]
fn findings_of_a_duplicated_mapping_are_reported_once() {
    let files = || vec![file("${usrroot}/usr/share/tool/open", "aa", 0o666)];
    let (manifest, pool) = archive(
        vec![("", sub(files())), ("main", sub(files()))],
        vec![("aa", b"text".to_vec())]
    );
    let findings = lint(&manifest, &pool, &HashSet::<String>::new());
    let writable: Vec<_> = findings
        .iter()
        .filter(|f| f.check == "perm-world-writable")
        .collect();
    assert_eq!(writable.len(), 1, "{findings:?}");
    assert_eq!(
        writable.first().map(|f| f.sub_package.as_str()),
        Some("main")
    );
}
