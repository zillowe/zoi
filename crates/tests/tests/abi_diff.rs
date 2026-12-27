//! Tests for `zoi package abi-diff`: finding the libraries a new build of a
//! package no longer provides, or that lost symbol versions.

use std::collections::BTreeMap;

use zoi::pkg::abi::{AbiBreak, Library, compare};

/// A library table as `libraries` reads it from an archive, with symbol
/// versions and no symbols.
fn libs(entries: &[(&str, &[&str])]) -> BTreeMap<String, Library> {
    entries
        .iter()
        .map(|(soname, versions)| {
            (
                (*soname).to_string(),
                Library {
                    versions: versions
                        .iter()
                        .map(|v| (*v).to_string())
                        .collect(),
                    ..Library::default()
                }
            )
        })
        .collect()
}

/// One library `soname` exporting `symbols` and defining `versions`.
fn lib(
    soname: &str,
    versions: &[&str],
    symbols: &[&str]
) -> BTreeMap<String, Library> {
    BTreeMap::from([(
        soname.to_string(),
        Library {
            versions: versions.iter().map(|v| (*v).to_string()).collect(),
            symbols: symbols.iter().map(|s| (*s).to_string()).collect(),
            ..Library::default()
        }
    )])
}

#[test]
fn a_renamed_symbol_version_is_a_break() {
    // libassuan 3.0.2: same soname, LIBASSUAN_1.0 renamed to LIBASSUAN_2.0.
    let breaks = compare(
        &libs(&[("libassuan.so.9", &["LIBASSUAN_1.0"])]),
        &libs(&[("libassuan.so.9", &["LIBASSUAN_2.0"])])
    );
    assert_eq!(
        breaks,
        vec![AbiBreak::VersionsRemoved {
            soname: "libassuan.so.9".to_string(),
            versions: vec!["LIBASSUAN_1.0".to_string()]
        }]
    );
    assert_eq!(
        breaks.first().map(ToString::to_string).as_deref(),
        Some("libassuan.so.9 no longer defines symbol version LIBASSUAN_1.0")
    );
}

#[test]
fn a_new_soname_is_a_break_naming_its_replacement() {
    // llhttp 9.5: libllhttp.so.9.3 became libllhttp.so.9.5.
    let breaks = compare(
        &libs(&[("libllhttp.so.9.3", &[])]),
        &libs(&[("libllhttp.so.9.5", &[]), ("libother.so.1", &[])])
    );
    assert_eq!(
        breaks,
        vec![AbiBreak::Removed {
            soname: "libllhttp.so.9.3".to_string(),
            instead: vec!["libllhttp.so.9.5".to_string()]
        }]
    );
    assert_eq!(
        breaks.first().map(ToString::to_string).as_deref(),
        Some("libllhttp.so.9.3 is no longer provided (now libllhttp.so.9.5)")
    );
}

#[test]
fn additions_are_not_breaks() {
    let old = libs(&[("libfoo.so.1", &["FOO_1.0"])]);
    let new = libs(&[
        ("libfoo.so.1", &["FOO_1.0", "FOO_1.1"]),
        ("libbar.so.2", &["BAR_2.0"])
    ]);
    assert_eq!(compare(&old, &new), [] as [zoi::pkg::abi::AbiBreak; 0]);
    assert_eq!(compare(&old, &old), [] as [zoi::pkg::abi::AbiBreak; 0]);
}

#[test]
fn a_removed_symbol_is_a_break() {
    let breaks = compare(
        &lib("libfoo.so.1", &[], &["foo_open", "foo_close"]),
        &lib("libfoo.so.1", &[], &["foo_open", "foo_open2"])
    );
    assert_eq!(
        breaks,
        vec![AbiBreak::SymbolsRemoved {
            soname: "libfoo.so.1".to_string(),
            symbols: vec!["foo_close".to_string()]
        }]
    );
    assert_eq!(
        breaks.first().map(ToString::to_string).as_deref(),
        Some("libfoo.so.1 no longer exports 1 symbol: foo_close")
    );
}

/// LTO inlines every use of a C++ template in boost, mpdecimal and projectM,
/// and the library's weak copy goes. Programs have their own.
#[test]
fn a_lost_copy_of_an_inline_function_is_no_break() {
    use zoi::pkg::abi::inline_copies_removed;

    let mut old = lib("libfoo.so.1", &[], &["_ZN3foo3runEv", "_Z3maxIiET_S0_"]);
    for library in old.values_mut() {
        library.inline_copies.insert("_Z3maxIiET_S0_".to_string());
    }
    let new = lib("libfoo.so.1", &[], &["_ZN3foo3runEv"]);
    assert_eq!(compare(&old, &new), [] as [AbiBreak; 0]);
    assert_eq!(
        inline_copies_removed(&old, &new),
        [("libfoo.so.1".to_string(), 1)]
    );
    // What only the library has still counts.
    let new = lib("libfoo.so.1", &[], &["_Z3maxIiET_S0_"]);
    assert_eq!(
        compare(&old, &new),
        [AbiBreak::SymbolsRemoved {
            soname: "libfoo.so.1".to_string(),
            symbols: vec!["_ZN3foo3runEv".to_string()]
        }]
    );
}

/// Read from a real library: a C++ inline function is a copy, a weak C
/// function and an ordinary C++ one are not.
#[cfg(target_os = "linux")]
#[test]
fn inline_copies_are_read_from_real_files() {
    use zoi_core::elf_versions::{exported_inline_copies, exported_symbols};

    let tmp = tempfile::tempdir().expect("tempdir");
    let src = tmp.path().join("copies.cc");
    let lib = tmp.path().join("libcopies.so.1");
    std::fs::write(
        &src,
        "inline int twice(int x) { return 2 * x; }\nint (*use())(int) { \
         return twice; }\nextern \"C\" __attribute__((weak)) int plain() { \
         return 1; }\n"
    )
    .expect("source");
    let built = std::process::Command::new("c++")
        .args(["-shared", "-fPIC", "-Wl,-soname,libcopies.so.1", "-o"])
        .arg(&lib)
        .arg(&src)
        .status();
    if !built.is_ok_and(|status| status.success()) {
        eprintln!("skipping: no C++ compiler");
        return;
    }
    let data = std::fs::read(&lib).expect("library");
    let copies: Vec<String> =
        exported_inline_copies(&data).into_iter().collect();
    assert_eq!(copies, ["_Z5twicei"]);
    let symbols = exported_symbols(&data);
    for name in ["_Z5twicei", "_Z3usev", "plain"] {
        assert!(symbols.contains(name), "{name}");
    }
}

/// The symbols of a dropped version are reported as the version, once.
#[test]
fn symbols_of_a_dropped_version_are_not_listed_again() {
    let breaks = compare(
        &lib(
            "libassuan.so.9",
            &["LIBASSUAN_1.0"],
            &["assuan_new@LIBASSUAN_1.0"]
        ),
        &lib(
            "libassuan.so.9",
            &["LIBASSUAN_2.0"],
            &["assuan_new@LIBASSUAN_2.0"]
        )
    );
    assert_eq!(
        breaks,
        vec![AbiBreak::VersionsRemoved {
            soname: "libassuan.so.9".to_string(),
            versions: vec!["LIBASSUAN_1.0".to_string()]
        }]
    );
}

/// The shared object name is read from a real library, and programs have
/// none.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[test]
fn soname_is_read_from_real_files() {
    use zoi_core::elf_versions::soname;

    let libc = [
        "/lib64/libc.so.6",
        "/usr/lib/libc.so.6",
        "/lib/x86_64-linux-gnu/libc.so.6"
    ]
    .iter()
    .find(|p| std::path::Path::new(p).exists());
    if let Some(libc) = libc {
        let data = std::fs::read(libc).expect("read libc");
        assert_eq!(soname(&data).as_deref(), Some("libc.so.6"));
        let symbols = zoi_core::elf_versions::exported_symbols(&data);
        assert!(
            symbols.iter().any(|s| s.starts_with("malloc@GLIBC_2.")),
            "libc exports a versioned malloc"
        );
    }
    let exe = std::env::current_exe().expect("test binary");
    assert_eq!(soname(&std::fs::read(exe).expect("read binary")), None);
    assert_eq!(soname(b"#!/bin/sh\n"), None);
}

/// Builds `libztone.so.1`, exporting `one` under `ONE_1`, with `cc`, and
/// sets its RUNPATH as `zoi package build` does. `None` without `cc`.
fn build_one_symbol_library(dir: &std::path::Path) -> Option<Vec<u8>> {
    let src = dir.join("one.c");
    let map = dir.join("one.map");
    let lib = dir.join("libztone.so.1");
    std::fs::write(&src, "int one(void) { return 1; }\n").ok()?;
    std::fs::write(&map, "ONE_1 { global: one; local: *; };\n").ok()?;
    let status = std::process::Command::new("cc")
        .args(["-shared", "-fPIC", "-Wl,-soname,libztone.so.1"])
        .arg(format!("-Wl,--version-script={}", map.display()))
        .arg("-o")
        .arg(&lib)
        .arg(&src)
        .status()
        .ok()?;
    if !status.success() {
        return None;
    }
    zoi::pkg::package::relocate::set_runpath(&lib, "$ORIGIN/../lib").ok()?;
    std::fs::read(&lib).ok()
}

#[test]
fn a_relocated_single_symbol_library_is_still_read() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let Some(mut data) = build_one_symbol_library(tmp.path()) else {
        eprintln!("skipping: no C compiler");
        return;
    };
    // The relocated dynamic string table can sit over the ELF header, whose
    // bytes need not be UTF-8: an unused identification byte stands in for
    // one (an `e_shoff` such as 0x5f8 did in the report).
    if let Some(pad) = data.get_mut(10) {
        *pad = 0xf8;
    }
    assert_eq!(
        zoi_core::elf_versions::soname(&data).as_deref(),
        Some("libztone.so.1")
    );
    assert!(
        zoi_core::elf_versions::exported_symbols(&data).contains("one@ONE_1")
    );
    assert!(zoi_core::elf_versions::defined_versions(&data).contains("ONE_1"));
}
