//! `zoi package lint`: checks on built archives.

use std::collections::{BTreeMap, HashSet};

#[cfg(target_os = "linux")]
use zoi::pkg::lint::elf_findings;
use zoi::pkg::lint::{
    CHECKS, Level, elf_findings_with, lint, lint_recipe, prerelease_spelling
};
use zoi::pkg::types::{
    MappedFile, MappedSymlink, PoolFileEntry, PooledZpaManifest, Scope,
    ScopeMapping, StripMode, SubPackageMapping
};

mod common;

/// A file mapped to `dest` with `hash` and `mode`.
fn file(dest: &str, hash: &str, mode: u32) -> MappedFile {
    MappedFile {
        dest: dest.to_string(),
        hash: hash.to_string(),
        mode,
        mtime: None,
        owner: None,
        group: None,
        capabilities: None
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
fn a_version_before_a_release_is_older_when_written_as_suggested() {
    use std::cmp::Ordering;

    use zoi_core::version::vercmp;

    for (version, release, better) in [
        ("1.0.0-rc1", "1.0.0", "1.0.0~rc1"),
        ("1.0.0-RC.1", "1.0.0", "1.0.0~RC.1"),
        ("0.9rc5", "0.9", "0.9~rc5"),
        ("2.0_beta2", "2.0", "2.0~beta2"),
        ("6.04.pre3.r3.g05ac953c", "6.04", "6.04~pre3.r3.g05ac953c")
    ] {
        assert_eq!(vercmp(version, release), Ordering::Greater, "{version}");
        assert_eq!(prerelease_spelling(version).as_deref(), Some(better));
        assert_eq!(vercmp(better, release), Ordering::Less, "{better}");
    }
    for fine in [
        "1.0.0",
        "1.0.0~rc1",
        "1.0~beta-rc1",
        "9.9p2",
        "1.1.1w",
        "2.57r",
        "1.2-rcs3",
        "rc-1",
        "2026-12-07",
        "1.0+git20260101",
        ""
    ] {
        assert_eq!(prerelease_spelling(fine), None, "{fine}");
    }
}

#[test]
fn a_recipe_is_warned_about_its_versions() {
    let _ctx = common::TestContextGuard::acquire();
    let dir = tempfile::tempdir().expect("tempdir");
    let recipe = dir.path().join("tool.pkg.lua");
    std::fs::write(
        &recipe,
        r#"
metadata({
  name = "tool", repo = "community",
  versions = { stable = "1.0.0", beta = "1.1.0-beta2" },
  description = "test", license = "MIT",
  maintainer = { name = "x", email = "x@example.org" },
  types = { "pre-compiled" }
})
"#
    )
    .expect("recipe");
    let findings =
        lint_recipe(&recipe, &HashSet::<String>::new()).expect("lint");
    let [finding] = findings.as_slice() else {
        panic!("one finding: {findings:?}");
    };
    assert_eq!(finding.check, "version-prerelease");
    assert_eq!(finding.level, Level::Warning);
    assert!(finding.message.contains("1.1.0~beta2"), "{finding}");

    let waived = HashSet::from(["version-prerelease".to_string()]);
    assert_eq!(lint_recipe(&recipe, &waived).expect("lint"), Vec::new());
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

/// An x86-64 ELF file of type `e_type` with an empty section called `name`.
fn elf_with_section(e_type: u16, name: &str) -> Vec<u8> {
    /// A section header for `size` bytes at `offset`.
    fn section(name: u32, kind: u32, offset: u64, size: u64) -> Vec<u8> {
        let mut header = Vec::new();
        header.extend_from_slice(&name.to_le_bytes());
        header.extend_from_slice(&kind.to_le_bytes());
        header.extend_from_slice(&[0; 16]); // flags, address
        header.extend_from_slice(&offset.to_le_bytes());
        header.extend_from_slice(&size.to_le_bytes());
        header.extend_from_slice(&[0; 24]); // link, info, align, entry size
        header
    }

    let names = format!("\0{name}\0.shstrtab\0").into_bytes();
    let names_size = names.len() as u64;
    let mut elf = b"\x7fELF\x02\x01\x01".to_vec();
    elf.resize(16, 0);
    elf.extend_from_slice(&e_type.to_le_bytes());
    elf.extend_from_slice(&62u16.to_le_bytes()); // x86-64
    elf.extend_from_slice(&1u32.to_le_bytes());
    elf.extend_from_slice(&[0; 16]); // entry, program headers
    elf.extend_from_slice(&(64 + names_size).to_le_bytes());
    elf.extend_from_slice(&[0; 4]); // flags
    for field in [64u16, 56, 0, 64, 3, 2] {
        elf.extend_from_slice(&field.to_le_bytes());
    }
    elf.extend_from_slice(&names);
    elf.extend(section(0, 0, 0, 0));
    elf.extend(section(1, 1, 64, 0));
    let shstrtab = u32::try_from(name.len() + 2).expect("short name");
    elf.extend(section(shstrtab, 3, 64, names_size));
    elf
}

/// Symbol tables the build keeps on purpose are not reported.
#[test]
fn kept_symbol_tables_are_not_findings() {
    const OBJECT: u16 = 1;
    const LIBRARY: u16 = 3;
    let unstripped = |e_type, section: &str, strip| {
        elf_findings_with(&elf_with_section(e_type, section), false, strip)
            .iter()
            .any(|(check, _)| *check == "elf-unstripped")
    };
    assert!(unstripped(LIBRARY, ".symtab", StripMode::Full));
    assert!(!unstripped(LIBRARY, ".symtab", StripMode::Debug));
    // An object file (or kernel module) is useless without its symbols.
    assert!(!unstripped(OBJECT, ".symtab", StripMode::Full));
    for e_type in [OBJECT, LIBRARY] {
        assert!(unstripped(e_type, ".debug_info", StripMode::Debug));
    }
}

/// A sub-package installing `files` and `links` (link, target).
fn sub_with_links(files: &[&str], links: &[(&str, &str)]) -> SubPackageMapping {
    let files = files.iter().map(|path| file(path, "aa", 0o644)).collect();
    let mut sub = sub(files);
    for mapping in sub.scopes.values_mut() {
        mapping.symlinks = links
            .iter()
            .map(|(link, target)| MappedSymlink {
                link: (*link).to_string(),
                target: (*target).to_string()
            })
            .collect();
    }
    sub
}

/// The path and message of each `license-missing` finding.
fn missing_licenses(
    mappings: Vec<(&str, SubPackageMapping)>
) -> Vec<(Option<String>, String)> {
    let (manifest, pool) = archive(mappings, vec![("aa", b"text".to_vec())]);
    lint(&manifest, &pool, &HashSet::<String>::new())
        .into_iter()
        .filter(|finding| finding.check == "license-missing")
        .map(|finding| (finding.path, finding.message))
        .collect()
}

#[test]
fn a_license_that_is_a_dangling_link_is_told_from_none() {
    const TOOL: &str = "${usrroot}/usr/bin/tool";
    const DIR: &str = "${usrroot}/usr/share/licenses/tool";
    let copying = format!("{DIR}/COPYING");
    let text = format!("{DIR}/LICENSES/MIT.txt");
    let link = |target| [(copying.as_str(), target)];

    let none = missing_licenses(vec![("", sub_with_links(&[TOOL], &[]))]);
    assert_eq!(
        none,
        [(None, "installs no license file (zlicense)".to_string())]
    );

    // It is told of once, by its name and what it leads to, and also when
    // there is another license.
    let dangling = link("LICENSES/LGPL.txt");
    for files in [vec![TOOL], vec![TOOL, text.as_str()]] {
        let found =
            missing_licenses(vec![("", sub_with_links(&files, &dangling))]);
        let [(path, message)] = found.as_slice() else {
            panic!("one finding: {found:?}");
        };
        assert_eq!(path.as_ref(), Some(&copying));
        assert!(
            message.contains(
                "a link to LICENSES/LGPL.txt, which the package does not \
                 install"
            ),
            "{message}"
        );
    }

    // Links that lead to a file, or to the directory it is in, are licenses.
    for target in [
        "LICENSES/MIT.txt",
        "../tool/./LICENSES/MIT.txt",
        "/usr/share/licenses/tool/LICENSES/MIT.txt",
        "LICENSES"
    ] {
        let sub = sub_with_links(&[TOOL, &text], &link(target));
        assert_eq!(missing_licenses(vec![("", sub)]), [], "{target}");
    }
    let other = format!("{DIR}/LICENSE");
    let chain = [link("LICENSE"), [(other.as_str(), "LICENSES/MIT.txt")]];
    let sub = sub_with_links(&[TOOL, &text], &chain.concat());
    assert_eq!(missing_licenses(vec![("", sub)]), []);

    // Neither a circle nor a name that starts the same is one.
    for target in ["COPYING", "LICENSES/MIT"] {
        let sub = sub_with_links(&[TOOL, &text], &link(target));
        assert_eq!(missing_licenses(vec![("", sub)]).len(), 1, "{target}");
    }
}

#[test]
fn a_license_in_another_sub_package_is_named() {
    let found = missing_licenses(vec![
        (
            "libs",
            sub_with_links(
                &["${usrroot}/usr/lib/libtool.so"],
                &[("${usrroot}/usr/share/licenses/tool-libs", "tool")]
            )
        ),
        (
            "main",
            sub_with_links(&["${usrroot}/usr/share/licenses/tool/MIT"], &[])
        ),
        (
            "debug",
            sub_with_links(
                &["${usrroot}/usr/lib/debug/tool.debug"],
                &[("${usrroot}/usr/share/licenses/tool-debug", "gone")]
            )
        ),
    ]);
    let [(_, message)] = found.as_slice() else {
        panic!("one finding: {found:?}");
    };
    assert!(message.contains("which only :main installs"), "{message}");
}

/// An x86-64 library that looks for its libraries in `runpath`.
fn elf_with_runpath(runpath: &str) -> Vec<u8> {
    const HEADERS: u64 = 64 + 2 * 56;
    let names = format!("\0{runpath}\0").into_bytes();
    let names_size = names.len() as u64;
    let mut dynamic = Vec::new();
    // The strings, their size, the RUNPATH, the end.
    for (tag, value) in [(5u64, HEADERS), (10, names_size), (29, 1), (0, 0)] {
        dynamic.extend_from_slice(&tag.to_le_bytes());
        dynamic.extend_from_slice(&value.to_le_bytes());
    }
    let dynamic_size = dynamic.len() as u64;
    let size = HEADERS + names_size + dynamic_size;

    let mut elf = b"\x7fELF\x02\x01\x01".to_vec();
    elf.resize(16, 0);
    elf.extend_from_slice(&3u16.to_le_bytes()); // a library
    elf.extend_from_slice(&62u16.to_le_bytes()); // x86-64
    elf.extend_from_slice(&1u32.to_le_bytes());
    // Entry, program headers, section headers.
    for field in [0u64, 64, 0] {
        elf.extend_from_slice(&field.to_le_bytes());
    }
    elf.extend_from_slice(&[0; 4]); // flags
    for field in [64u16, 56, 2, 64, 0, 0] {
        elf.extend_from_slice(&field.to_le_bytes());
    }
    // What is loaded (all of it, at 0), and where the dynamic section is.
    for (kind, offset, length) in
        [(1u32, 0, size), (2, HEADERS + names_size, dynamic_size)]
    {
        elf.extend_from_slice(&kind.to_le_bytes());
        elf.extend_from_slice(&4u32.to_le_bytes());
        for field in [offset, offset, offset, length, length, 8] {
            elf.extend_from_slice(&field.to_le_bytes());
        }
    }
    elf.extend(names);
    elf.extend(dynamic);
    elf
}

/// Writes an archive that installs `data` as a library to `path`.
fn write_archive(path: &std::path::Path, data: Vec<u8>) {
    let hash = format!("sha512-{}", "a".repeat(128));
    let dests = [
        ("${usrroot}/usr/lib/libtool.so", 0o755),
        ("${usrroot}/usr/share/licenses/tool/LICENSE", 0o644)
    ];
    let files = dests.map(|(dest, mode)| file(dest, &hash, mode)).to_vec();
    let (manifest, pool) =
        archive(vec![("", sub(files))], vec![(hash.as_str(), data)]);
    let manifest = serde_json::to_vec(&manifest).expect("manifest");
    let out = std::fs::File::create(path).expect("create");
    let out = zstd::stream::write::Encoder::new(out, 1).expect("zstd");
    let mut tar = tar::Builder::new(out);
    let pool = pool
        .into_iter()
        .map(|(k, data)| (format!("pool/{k}"), data));
    for (name, data) in
        std::iter::once(("manifest.json".to_string(), manifest)).chain(pool)
    {
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        tar.append_data(&mut header, name, data.as_slice())
            .expect("append");
    }
    let out = tar.into_inner().expect("tar");
    out.finish().expect("finish");
}

/// The variable that names the archive for the process that is to end.
const LINT_ARCHIVE: &str = "ZOI_TEST_LINT_ARCHIVE";

/// The test `name` of this file, as the test program calls it: the files can
/// be in one program (`scripts/one-test-program.sh`).
fn full_name(name: &str) -> String {
    module_path!()
        .split_once("::")
        .map_or_else(|| name.to_string(), |(_, file)| format!("{file}::{name}"))
}

/// `zoi package lint` ends with status 1 when an RPATH leads into the build
/// tree, without `--strict`: a registry's CI goes by that.
#[test]
fn a_build_path_in_a_library_fails_the_command() {
    use clap::Parser;
    use zoi::cmd::package::lint::{LintCommand, run};

    if let Some(archive) = std::env::var_os(LINT_ARCHIVE) {
        let archive = archive.to_str().expect("UTF-8");
        let command = LintCommand::try_parse_from(["lint", archive]);
        run(&command.expect("arguments")).expect("lint");
        return;
    }

    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempfile::tempdir().expect("tempdir");
    ctx.set_env_var("HOME", tmp.path());
    let archive = tmp.path().join("tool.zpa");
    let status = |runpath: &str| {
        write_archive(&archive, elf_with_runpath(runpath));
        let output = std::process::Command::new(
            std::env::current_exe().expect("this program")
        )
        .args(["--exact", "--nocapture"])
        .arg(full_name("a_build_path_in_a_library_fails_the_command"))
        .env(LINT_ARCHIVE, &archive)
        .output()
        .expect("run");
        let text = String::from_utf8_lossy(&output.stdout).into_owned();
        (output.status.code(), text)
    };
    let (code, text) = status("/tmp/zoi-build-tool-linux-amd64/src/lib");
    assert!(text.contains("error[elf-rpath-build]"), "{text}");
    assert_eq!(code, Some(1), "{text}");

    let (code, text) = status("/usr/lib/tool");
    assert!(!text.contains("elf-rpath-build"), "{text}");
    assert!(text.contains("elf-no-relro"), "{text}");
    assert_eq!(code, Some(0), "{text}");
}
