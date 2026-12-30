//! Dependencies detected from built files (`so:` and `pkgconfig:`
//! capabilities): what a build records, how the solver resolves them
//! through the packages that provide them, what `zoi package lint` says
//! about them, and the installed packages a new build would break.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use rustc_hash::FxHashMap;
use tempfile::{TempDir, tempdir};
use zoi::pkg::install::resolver::{DependencyGraph, resolve_dependency_graph};
use zoi::pkg::{config, db, local, types};
use zoi_core::autodeps::{DepFilter, DetectedDeps};
use zoi_install::abi_check::PlannedBreak;
use zoi_install::pubgrub::{PkgName, SemVersion, ZoiDependencyProvider};
use zoi_package::autodeps::{Scan, finalize, scan};

mod common;

/// Runs `cc` with `args` in `dir`; `false` when there is no compiler or
/// it fails.
fn cc(dir: &Path, args: &[&str]) -> bool {
    std::process::Command::new("cc")
        .current_dir(dir)
        .args(args)
        .status()
        .is_ok_and(|s| s.success())
}

/// Builds `libzad.so.1` (exporting `zad` under `ZAD_1`) and `zadtool`,
/// which links it, in `dir`. `None` without a C compiler that makes ELF
/// files.
fn build_library_and_program(dir: &Path) -> Option<(PathBuf, PathBuf)> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    fs::write(dir.join("zad.c"), "int zad(void) { return 7; }\n").ok()?;
    fs::write(dir.join("zad.map"), "ZAD_1 { global: zad; local: *; };\n")
        .ok()?;
    fs::write(
        dir.join("tool.c"),
        "int zad(void);\nint main(void) { return zad() - 7; }\n"
    )
    .ok()?;
    if !cc(
        dir,
        &[
            "-shared",
            "-fPIC",
            "-Wl,-soname,libzad.so.1",
            "-Wl,--version-script=zad.map",
            "-o",
            "libzad.so.1",
            "zad.c"
        ]
    ) {
        return None;
    }
    zoi_core::utils::symlink_file(
        Path::new("libzad.so.1"),
        &dir.join("libzad.so")
    )
    .ok()?;
    if !cc(dir, &["-o", "zadtool", "tool.c", "-L.", "-lzad"]) {
        return None;
    }
    Some((dir.join("libzad.so.1"), dir.join("zadtool")))
}

/// A staging directory holding `files` (staged path, source file).
fn staging(files: &[(&str, &Path)]) -> TempDir {
    let dir = tempdir().expect("staging");
    for (rel, src) in files {
        let dest = dir.path().join(rel);
        fs::create_dir_all(dest.parent().expect("parent")).expect("dirs");
        fs::copy(src, &dest).expect("copy");
    }
    dir
}

#[test]
fn needed_libraries_are_read_from_a_program() {
    let tmp = tempdir().expect("tempdir");
    let Some((lib, tool)) = build_library_and_program(tmp.path()) else {
        eprintln!("skipping: no C compiler");
        return;
    };
    let needed = zoi_core::elf_versions::needed_libraries(
        &fs::read(&tool).expect("read tool")
    );
    assert!(needed.iter().any(|n| n == "libzad.so.1"), "{needed:?}");
    assert!(
        zoi_core::elf_versions::needed_libraries(
            &fs::read(&lib).expect("read lib")
        )
        .iter()
        .all(|n| n != "libzad.so.1"),
        "a library does not load itself"
    );
    assert_eq!(
        zoi_core::elf_versions::needed_libraries(b"#!/bin/sh\n"),
        Vec::<String>::new()
    );
}

#[test]
fn a_build_records_what_each_sub_package_provides_and_needs() {
    let tmp = tempdir().expect("tempdir");
    let Some((lib, tool)) = build_library_and_program(tmp.path()) else {
        eprintln!("skipping: no C compiler");
        return;
    };
    let pc = tmp.path().join("zad.pc");
    fs::write(
        &pc,
        "prefix=/usr\nName: zad\nVersion: 1.4\nRequires: zlib >= 1.2\n"
    )
    .expect("pc");

    let libs = staging(&[
        ("pkgstore/lib/libzad.so.1", &lib),
        ("pkgstore/lib/pkgconfig/zad.pc", &pc)
    ]);
    let cli = staging(&[("pkgstore/bin/zadtool", &tool)]);
    let libs_scan = scan(libs.path(), true).expect("scan libs");
    let cli_scan = scan(cli.path(), true).expect("scan cli");
    let none = DepFilter::default();

    let libs_deps = finalize(&libs_scan, &none, &none);
    for provide in [
        "so:libzad.so.1",
        "so:libzad.so.1(ZAD_1)",
        "pkgconfig:zad = 1.4"
    ] {
        assert!(
            libs_deps.provides.iter().any(|p| p == provide),
            "{provide} in {:?}",
            libs_deps.provides
        );
    }
    assert!(
        libs_deps.requires.contains_key("pkgconfig:zlib >= 1.2"),
        "{:?}",
        libs_deps.requires
    );

    // The program's sub-package needs the library from its sibling, with
    // the symbol version it was linked against, and names the program.
    let cli_deps = finalize(&cli_scan, &none, &none);
    assert_eq!(
        cli_deps.requires.get("so:libzad.so.1").map(Vec::as_slice),
        Some(["pkgstore/bin/zadtool".to_string()].as_slice())
    );
    assert!(cli_deps.requires.contains_key("so:libzad.so.1(ZAD_1)"));
    assert_eq!(cli_deps.provides, Vec::<String>::new());

    // Shipped together, the library is not needed from anyone else.
    let mut both = Scan::default();
    both.merge(libs_scan);
    both.merge(cli_scan);
    let together = finalize(&both, &none, &none);
    assert!(!together.requires.keys().any(|k| k.contains("libzad")));

    // Filters leave detected entries out.
    let no_libc = DepFilter::new(&["libc.so.*".to_string()]).expect("glob");
    let no_pc = DepFilter::new(&["^pkgconfig:".to_string()]).expect("regex");
    let filtered = finalize(&both, &no_pc, &no_libc);
    assert!(
        !filtered
            .requires
            .keys()
            .any(|k| k.starts_with("so:libc.so"))
    );
    assert!(
        !filtered
            .provides
            .iter()
            .any(|p| p.starts_with("pkgconfig:"))
    );
}

/// A library without a soname goes by its file name, which is what a program
/// linked with it loads, but only where the loader finds it.
#[test]
fn a_library_without_a_soname_is_provided_by_its_file_name() {
    if !cfg!(target_os = "linux") {
        return;
    }
    let tmp = tempdir().expect("tempdir");
    let dir = tmp.path();
    fs::write(dir.join("bare.c"), "int bare(void) { return 7; }\n")
        .expect("library source");
    fs::write(
        dir.join("tool.c"),
        "int bare(void);\nint main(void) { return bare() - 7; }\n"
    )
    .expect("program source");
    let lib = dir.join("libbare.so");
    let by_path = lib.to_string_lossy().into_owned();
    if !cc(dir, &["-shared", "-fPIC", "-o", "libbare.so", "bare.c"])
        || !cc(dir, &["-o", "tool", "tool.c", "-L.", "-lbare"])
        || !cc(dir, &["-o", "tool-by-path", "tool.c", &by_path])
    {
        eprintln!("skipping: no C compiler");
        return;
    }
    let none = DepFilter::default();
    let provides = |rel: &str, file: &Path| {
        let staged = staging(&[(rel, file)]);
        let found = scan(staged.path(), true).expect("scan");
        finalize(&found, &none, &none).provides
    };
    assert_eq!(
        provides("usrroot/usr/lib/libbare.so", &lib),
        ["so:libbare.so"]
    );
    assert_eq!(provides("pkgstore/lib/libbare.so", &lib), ["so:libbare.so"]);
    for (rel, file) in [
        // A plugin, a file not named like a library, and a program.
        ("usrroot/usr/lib/app/libbare.so", lib.clone()),
        ("usrroot/usr/lib/bare", lib.clone()),
        ("usrroot/usr/lib/tool.so", dir.join("tool"))
    ] {
        assert_eq!(provides(rel, &file), Vec::<String>::new(), "{rel}");
    }

    let cli = staging(&[("usrroot/usr/bin/tool", &dir.join("tool"))]);
    let found = scan(cli.path(), true).expect("scan");
    assert!(found.requires.contains_key("so:libbare.so"), "{found:?}");
    // Linked by its path, which is not in a library directory here.
    let cli = staging(&[("usrroot/usr/bin/tool", &dir.join("tool-by-path"))]);
    let found = scan(cli.path(), true).expect("scan");
    assert!(
        found.requires.contains_key(&format!("so:{by_path}")),
        "{found:?}"
    );
}

/// A throwaway registry `autoreg` with the repository `core`.
struct Registry {
    /// Keeps the directory alive.
    _tmp: TempDir,
    /// Where the registry's recipes go.
    core: PathBuf
}

/// Creates the registry and makes it the default one.
fn registry(ctx: &mut common::TestContextGuard) -> Registry {
    let tmp = tempdir().expect("tempdir");
    let root = tmp.path().to_path_buf();
    let home = root.join("home");
    let db_dir = root.join("db");
    fs::create_dir_all(&home).expect("home");
    ctx.set_env_var("HOME", &home);
    ctx.set_env_var("ZOI_DB_DIR", &db_dir);
    common::TestContextGuard::set_sysroot(root.clone());
    let cfg = types::Config {
        default_registry: Some(types::Registry {
            handle: "autoreg".to_string(),
            url: "https://example.invalid/autoreg.git".to_string(),
            ..Default::default()
        }),
        repos: vec!["core".to_string()],
        ..Default::default()
    };
    config::write_user_config(&cfg).expect("config");
    let reg_root = db_dir.join("autoreg");
    fs::create_dir_all(&reg_root).expect("registry dir");
    fs::write(
        reg_root.join("repo.yaml"),
        "name: autoreg\nhandle: autoreg\n"
    )
    .expect("repo.yaml");
    Registry {
        _tmp: tmp,
        core: reg_root.join("core")
    }
}

/// Detected dependencies with `provides` and `requires` (each needed by
/// `bin/<name>`).
fn detected(provides: &[&str], requires: &[&str]) -> DetectedDeps {
    DetectedDeps {
        provides: provides.iter().map(ToString::to_string).collect(),
        requires: requires
            .iter()
            .map(|r| (r.to_string(), vec!["pkgstore/bin/tool".to_string()]))
            .collect()
    }
}

impl Registry {
    /// Adds the package `name` 1.0.0 (a recipe, and its row in the synced
    /// index with `deps` as what its archive was detected to have).
    fn add(&self, name: &str, deps: DetectedDeps) {
        self.add_to("core", name, deps);
    }

    /// [`Self::add`] to the repository `repo`.
    fn add_to(&self, repo: &str, name: &str, deps: DetectedDeps) {
        let dir = self.core.with_file_name(repo).join(name);
        fs::create_dir_all(&dir).expect("package dir");
        fs::write(
            dir.join(format!("{name}.pkg.lua")),
            format!(
                r#"metadata({{
  name = "{name}",
  repo = "{repo}",
  version = "1.0.0",
  description = "{name}",
  maintainer = {{ name = "t", email = "t@example.com" }},
  types = {{ "source" }},
}})
"#
            )
        )
        .expect("recipe");
        let pkg = types::Package {
            name: name.to_string(),
            repo: repo.to_string(),
            version: Some("1.0.0".to_string()),
            description: name.to_string(),
            detected_deps: Some(deps),
            ..Default::default()
        };
        let conn = db::open_connection("autoreg").expect("db");
        db::update_package(&conn, &pkg, "autoreg", None, None, None)
            .expect("row");
        db::close_cached_connections();
    }
}

impl Registry {
    /// Adds `pkg` to the repository `core` as a sync does: its recipe, its
    /// row, its entry in the index of recipes and, when `published`, the
    /// hash of its archive.
    fn publish(&self, pkg: &types::Package, published: bool) {
        self.add(&pkg.name, pkg.detected_deps.clone().unwrap_or_default());
        let pkg = types::Package {
            repo: "core".to_string(),
            version: Some("1.0.0".to_string()),
            ..pkg.clone()
        };
        let conn = db::open_connection("autoreg").expect("db");
        let id = db::update_package(&conn, &pkg, "autoreg", None, None, None)
            .expect("row");
        if published {
            db::set_package_hash(&conn, id, "00ff").expect("hash");
        }
        let mut entries: Vec<db::IndexCacheEntry> = db::load_index_cache(&conn)
            .expect("index")
            .into_values()
            .collect();
        entries.push(db::IndexCacheEntry {
            path: format!("core/{0}/{0}.pkg.lua", pkg.name),
            fingerprint: String::new(),
            package_json: serde_json::to_string(&pkg).expect("json"),
            files: None,
            sizes: None,
            hash: None,
            name: None,
            subs: Vec::new(),
            complete: true,
            fetched_at: 0
        });
        db::store_index_cache(&conn, &entries).expect("store");
        db::close_cached_connections();
    }

    /// Adds `toolkit`, which has `libzoitk.so` (a library its build did not
    /// record), and `app`, which needs it and declares `runtime`.
    fn unrecorded_toolkit(&self, runtime: types::ComplexDependencyGroup) {
        self.publish(
            &types::Package {
                name: "toolkit".to_string(),
                provides: Some(vec!["libzoitk.so".to_string()]),
                detected_deps: Some(detected(&["so:libzoiother.so.1"], &[])),
                ..Default::default()
            },
            true
        );
        self.publish(
            &types::Package {
                name: "app".to_string(),
                dependencies: Some(types::Dependencies {
                    runtime: Some(types::DependencyGroup::Complex(runtime)),
                    build: None,
                    test: None
                }),
                detected_deps: Some(detected(&[], &["so:libzoitk.so"])),
                ..Default::default()
            },
            true
        );
    }
}

/// What the solver warns about for `name` 1.0.0 of the repository `core`, or
/// the error it stops with.
fn warnings(name: &str) -> Result<Vec<String>, String> {
    let provider = ZoiDependencyProvider::new(
        FxHashMap::default(),
        Vec::new(),
        Some(types::Scope::User),
        true,
        true,
        false,
        None,
        None
    )
    .expect("provider");
    let package = PkgName {
        name: name.to_string(),
        sub_package: None,
        repo: "core".to_string(),
        registry: "autoreg".to_string(),
        explicit_source: None
    };
    let version = SemVersion::parse("1.0.0").expect("version");
    provider
        .dependencies_of(&package, &version)
        .map_err(|e| e.to_string())?;
    Ok(provider
        .take_unknown_provider_warnings()
        .into_iter()
        .map(|(_, message)| message)
        .collect())
}

/// Resolves `sources` into the user scope.
fn resolve(sources: &[&str]) -> anyhow::Result<DependencyGraph> {
    let sources: Vec<String> =
        sources.iter().map(ToString::to_string).collect();
    resolve_dependency_graph(
        &sources,
        Some(types::Scope::User),
        false,
        true,
        false,
        None,
        true,
        None
    )
    .map(|(graph, _)| graph)
}

/// The resolved packages' names, sorted.
fn names(graph: &DependencyGraph) -> Vec<String> {
    let mut out: Vec<String> =
        graph.nodes.values().map(|n| n.pkg.name.clone()).collect();
    out.sort();
    out
}

#[test]
fn the_index_records_what_each_package_provides() {
    let mut ctx = common::TestContextGuard::acquire();
    let reg = registry(&mut ctx);
    reg.add(
        "libq",
        detected(
            &["so:libq.so.1", "so:libq.so.1(Q_1)", "pkgconfig:q = 2.1"],
            &[]
        )
    );
    let rows = db::find_capability_providers("autoreg", "so:libq.so.1(Q_1)")
        .expect("q");
    assert_eq!(rows.len(), 1);
    let rows = db::find_capability_providers("autoreg", "pkgconfig:q")
        .expect("pkgconfig");
    assert_eq!(
        rows.first().and_then(|r| r.capability_version.as_deref()),
        Some("2.1")
    );
    let deps =
        db::get_detected_deps("autoreg", "core", "libq", None, Some("1.0.0"))
            .expect("query")
            .expect("recorded");
    assert_eq!(deps.provides.len(), 3);
}

#[test]
fn a_detected_requirement_pulls_in_its_provider() {
    let mut ctx = common::TestContextGuard::acquire();
    let reg = registry(&mut ctx);
    reg.add(
        "libq",
        detected(&["so:libzoiq.so.1", "so:libzoiq.so.1(Q_1)"], &[])
    );
    reg.add(
        "app",
        detected(&[], &["so:libzoiq.so.1", "so:libzoiq.so.1(Q_1)"])
    );

    let graph = resolve(&["app"]).expect("resolves");
    assert_eq!(names(&graph), ["app", "libq"]);
    // The edge is marked as detected, with the library it is for.
    assert!(
        graph.auto.values().any(|cap| cap == "so:libzoiq.so.1"),
        "{:?}",
        graph.auto
    );
    let app = graph
        .nodes
        .values()
        .find(|n| n.pkg.name == "app")
        .expect("app");
    assert!(app.pkg.detected_deps.is_some(), "kept for the manifest");
}

/// Among several packages with a library, a requested one is taken, else the
/// first in the registry's order of repositories, not the alphabet's.
#[test]
fn the_provider_of_a_library_follows_the_registrys_order() {
    let mut ctx = common::TestContextGuard::acquire();
    let reg = registry(&mut ctx);
    fs::write(
        reg.core.with_file_name("repo.yaml"),
        "name: autoreg\nhandle: autoreg\ndescription: test\nrepos:\n  - { \
         name: main, type: official, active: true }\n  - { name: core, type: \
         official, active: true }\n"
    )
    .expect("repo.yaml");
    let library = || detected(&["so:libzoiq.so.1"], &[]);
    reg.add_to("core", "a-lib", library());
    reg.add_to("main", "b-lib", library());
    reg.add_to("main", "c-lib", library());
    reg.add("app", detected(&[], &["so:libzoiq.so.1"]));

    let solve = |sources: &[&str]| names(&resolve(sources).expect("resolves"));
    assert_eq!(solve(&["app"]), ["app", "b-lib"]);
    assert_eq!(solve(&["app", "@main/c-lib"]), ["app", "c-lib"]);
}

/// Of the sub-packages with a library, the one the transaction has is taken,
/// else `main`: the others may conflict with it.
#[test]
fn the_provider_of_a_library_is_the_sub_package_in_use() {
    let mut ctx = common::TestContextGuard::acquire();
    let reg = registry(&mut ctx);
    let dir = reg.core.join("fw");
    fs::create_dir_all(&dir).expect("package dir");
    fs::write(
        dir.join("fw.pkg.lua"),
        r#"metadata({
  name = "fw",
  repo = "core",
  version = "1.0.0",
  description = "fw",
  maintainer = { name = "t", email = "t@example.com" },
  types = { "source" },
  sub_packages = { "main", "legacy" },
  main_subs = { "main" },
})
"#
    )
    .expect("recipe");
    let conn = db::open_connection("autoreg").expect("db");
    for part in ["legacy", "main"] {
        let pkg = types::Package {
            name: "fw".to_string(),
            repo: "core".to_string(),
            version: Some("1.0.0".to_string()),
            description: "fw".to_string(),
            sub_packages: Some(vec!["main".to_string(), "legacy".to_string()]),
            main_subs: Some(vec!["main".to_string()]),
            detected_deps: Some(detected(&["so:libzoifw.so.1"], &[])),
            ..Default::default()
        };
        db::update_package(&conn, &pkg, "autoreg", None, Some(part), None)
            .expect("row");
    }
    drop(conn);
    db::close_cached_connections();
    reg.add("app", detected(&[], &["so:libzoifw.so.1"]));

    let parts = |sources: &[&str]| {
        let graph = resolve(sources).expect("resolves");
        let mut parts: Vec<String> = graph
            .nodes
            .values()
            .filter(|n| n.pkg.name == "fw")
            .filter_map(|n| n.sub_package.clone())
            .collect();
        parts.sort();
        parts
    };
    assert_eq!(parts(&["app"]), ["main"]);
    assert_eq!(parts(&["app", "fw"]), ["main"]);
    assert_eq!(parts(&["app", "fw:legacy"]), ["legacy"]);
}

#[test]
fn a_package_built_before_detection_is_found_by_its_files() {
    let mut ctx = common::TestContextGuard::acquire();
    let reg = registry(&mut ctx);
    // Its row records no capabilities, only its file list.
    reg.add("oldlib", DetectedDeps::default());
    let conn = db::open_connection("autoreg").expect("db");
    let id = db::get_package_id(&conn, "oldlib", None, "core", "autoreg")
        .expect("row");
    db::index_package_files(
        &conn,
        id,
        &[
            "${pkgstore}/lib/libzoi_old.so.2".to_string(),
            "${pkgstore}/lib/pkgconfig/zoiold.pc".to_string()
        ]
    )
    .expect("files");
    db::close_cached_connections();
    reg.add(
        "app",
        detected(
            &[],
            &[
                "so:libzoi_old.so.2",
                "so:libzoi_old.so.2(OLD_2)",
                "pkgconfig:zoiold"
            ]
        )
    );

    let graph = resolve(&["app"]).expect("found by its files");
    assert_eq!(names(&graph), ["app", "oldlib"]);
    // `_` is not a wildcard: another name does not match.
    assert_eq!(
        db::find_library_file_providers("autoreg", "libzoiXold.so.2")
            .expect("query")
            .len(),
        0
    );
}

#[test]
fn an_unknown_provider_is_a_warning_by_default() {
    let mut ctx = common::TestContextGuard::acquire();
    let reg = registry(&mut ctx);
    reg.add("app", detected(&[], &["so:libzoinowhere.so.3"]));
    ctx.set_env_var("ZOI_STRICT_AUTO_DEPS", "0");

    let graph = resolve(&["app"]).expect("installs with its declared deps");
    assert_eq!(names(&graph), ["app"]);
    let message = warnings("app").expect("only a warning").join("");
    assert!(
        message.contains("libzoinowhere.so.3, which no known package"),
        "{message}"
    );
}

/// A library a declared package has, although no build recorded it, is no
/// reason to warn, nor to install a package that is optional.
#[test]
fn a_declared_provider_without_a_record_is_silent() {
    let toolkit = || vec!["zoi:@core/toolkit: the graphical parts".to_string()];
    let optional = types::ComplexDependencyGroup {
        optional: toolkit(),
        ..Default::default()
    };
    let required = types::ComplexDependencyGroup {
        required: toolkit(),
        ..Default::default()
    };
    for (runtime, expected) in
        [(optional, vec!["app"]), (required, vec!["app", "toolkit"])]
    {
        let mut ctx = common::TestContextGuard::acquire();
        let reg = registry(&mut ctx);
        reg.unrecorded_toolkit(runtime);
        // Strict mode is about what is missing, and nothing is.
        for strict in ["0", "1"] {
            ctx.set_env_var("ZOI_STRICT_AUTO_DEPS", strict);
            assert_eq!(warnings("app"), Ok(Vec::new()), "strict: {strict}");
            let graph = resolve(&["app"]).expect("resolves");
            assert_eq!(names(&graph), expected, "strict: {strict}");
        }
    }
}

/// `zoi doctor` knows it as well: only what no declared package has is a gap.
#[test]
fn a_library_of_an_optional_package_is_not_missing() {
    use zoi_install::unmet::{Problem, unmet};

    let optional = types::ComplexDependencyGroup {
        optional: vec!["zoi:@core/toolkit: the graphical parts".to_string()],
        ..Default::default()
    };
    for (runtime, is_missing) in [
        (optional, false),
        (types::ComplexDependencyGroup::default(), true)
    ] {
        let mut ctx = common::TestContextGuard::acquire();
        let reg = registry(&mut ctx);
        reg.unrecorded_toolkit(runtime);
        let app = manifest("app", detected(&[], &["so:libzoitk.so"]));
        let found = unmet(&[app], &BTreeSet::new());
        assert_eq!(found.len(), usize::from(is_missing), "{found:?}");
        assert!(
            found
                .iter()
                .all(|one| matches!(one.problem, Problem::Library(_))),
            "{found:?}"
        );
    }
}

/// A package that has the library but that the recipe does not declare is
/// named, and not installed either.
#[test]
fn an_undeclared_provider_without_a_record_is_named() {
    let mut ctx = common::TestContextGuard::acquire();
    let reg = registry(&mut ctx);
    reg.unrecorded_toolkit(types::ComplexDependencyGroup::default());
    ctx.set_env_var("ZOI_STRICT_AUTO_DEPS", "0");
    let found = warnings("app").expect("only a warning");
    assert_eq!(found.len(), 1, "{found:?}");
    let message = found.join("");
    assert!(message.contains("libzoitk.so; @core/toolkit has it"));
    assert!(!message.contains("no known package"), "{message}");
    assert_eq!(names(&resolve(&["app"]).expect("resolves")), ["app"]);

    ctx.set_env_var("ZOI_STRICT_AUTO_DEPS", "1");
    let message = warnings("app").expect_err("not declared");
    assert!(message.contains("@core/toolkit has it"), "{message}");
}

/// The file list of a package that recorded what it provides tells who has a
/// library, and does not make it a dependency.
#[test]
fn a_file_list_names_the_provider_without_a_record() {
    let mut ctx = common::TestContextGuard::acquire();
    let reg = registry(&mut ctx);
    ctx.set_env_var("ZOI_STRICT_AUTO_DEPS", "0");
    reg.add("toolkit", detected(&["so:libzoiother.so.1"], &[]));
    reg.add("app", detected(&[], &["so:libzoitk.so"]));
    reg.add("other", detected(&[], &["so:libzoiplugin.so"]));
    let conn = db::open_connection("autoreg").expect("db");
    let id = db::get_package_id(&conn, "toolkit", None, "core", "autoreg")
        .expect("row");
    db::index_package_files(
        &conn,
        id,
        &[
            "${usrroot}/usr/lib/libzoitk.so".to_string(),
            "${usrroot}/usr/lib/toolkit/libzoitk.so".to_string(),
            "${usrroot}/usr/lib/toolkit/libzoiplugin.so".to_string()
        ]
    )
    .expect("files");
    db::close_cached_connections();

    let message = warnings("app").expect("only a warning").join("");
    assert!(message.contains("@core/toolkit has it"), "{message}");
    assert_eq!(names(&resolve(&["app"]).expect("resolves")), ["app"]);
    // Nobody else's program finds a library in a directory of its own.
    let message = warnings("other").expect("only a warning").join("");
    assert!(message.contains("no known package provides"), "{message}");
}

/// A recipe names its libraries without a version. That says enough for an
/// archive that recorded nothing, not for one that recorded other versions,
/// and nothing at all without an archive.
#[test]
fn a_versioned_library_needs_more_than_its_plain_name() {
    let unknown = |recorded: Option<DetectedDeps>, published: bool| {
        let mut ctx = common::TestContextGuard::acquire();
        let reg = registry(&mut ctx);
        ctx.set_env_var("ZOI_STRICT_AUTO_DEPS", "0");
        reg.publish(
            &types::Package {
                name: "libv".to_string(),
                provides: Some(vec!["libzoiv.so".to_string()]),
                detected_deps: recorded,
                ..Default::default()
            },
            published
        );
        reg.add("app", detected(&[], &["so:libzoiv.so.1"]));
        let message = warnings("app").expect("only a warning").join("");
        message.contains("no known package provides")
    };
    assert!(!unknown(None, true));
    assert!(unknown(Some(detected(&["so:libzoiv.so.2"], &[])), true));
    assert!(unknown(None, false));
}

#[test]
fn strict_mode_makes_an_unknown_provider_an_error() {
    let mut ctx = common::TestContextGuard::acquire();
    let reg = registry(&mut ctx);
    reg.add("app", detected(&[], &["so:libzoinowhere.so.3"]));
    ctx.set_env_var("ZOI_STRICT_AUTO_DEPS", "1");

    let err = resolve(&["app"]).expect_err("nothing provides it");
    let message = format!("{err:#}");
    assert!(message.contains("libzoinowhere.so.3"), "{message}");
    assert!(message.contains("bin/tool"), "{message}");
}

#[test]
fn a_missing_symbol_version_is_not_provided() {
    let mut ctx = common::TestContextGuard::acquire();
    let reg = registry(&mut ctx);
    // An error even without strict mode: the provider is known.
    ctx.set_env_var("ZOI_STRICT_AUTO_DEPS", "0");
    reg.add(
        "libq",
        detected(&["so:libzoiq.so.1", "so:libzoiq.so.1(Q_1)"], &[])
    );
    reg.add(
        "app",
        detected(&[], &["so:libzoiq.so.1", "so:libzoiq.so.1(Q_2)"])
    );
    let message = format!("{:#}", resolve(&["app"]).expect_err("needs Q_2"));
    assert!(message.contains("Q_2"), "{message}");
}

/// Two packages that need the same library, one of them a newer symbol
/// version, each get a provider that has what they need.
#[test]
fn a_newer_symbol_version_is_not_met_by_an_older_library() {
    let mut ctx = common::TestContextGuard::acquire();
    let reg = registry(&mut ctx);
    let old = ["so:libzoiq.so.1", "so:libzoiq.so.1(Q_1)"];
    let new = [
        "so:libzoiq.so.1",
        "so:libzoiq.so.1(Q_1)",
        "so:libzoiq.so.1(Q_2)"
    ];
    reg.add("a-old", detected(&old, &[]));
    reg.add("b-new", detected(&new, &[]));
    reg.add("c-new", detected(&new, &[]));
    reg.add("modest", detected(&[], &old));
    reg.add("modern", detected(&[], &new));

    for request in [["modern", "modest"], ["modest", "modern"]] {
        let graph = resolve(&request).expect("resolves");
        let needs = graph
            .adj
            .iter()
            .find(|(id, _)| id.starts_with("modern"))
            .map(|(_, needs)| needs.clone())
            .expect("modern is in the graph");
        assert!(
            needs.iter().any(|id| id.contains("-new")),
            "{request:?}: {needs:?}"
        );
    }
}

#[test]
fn an_installed_provider_meets_a_requirement_the_registry_cannot() {
    let mut ctx = common::TestContextGuard::acquire();
    let reg = registry(&mut ctx);
    reg.add("app", detected(&[], &["so:libzoilocal.so.1"]));
    let mut manifest =
        manifest("locallib", detected(&["so:libzoilocal.so.1"], &[]));
    manifest.registry_handle = "local".to_string();
    local::write_manifest(&manifest).expect("manifest");

    let graph = resolve(&["app"]).expect("met by the installed package");
    assert_eq!(names(&graph), ["app"]);
}

#[test]
fn a_package_needing_its_own_library_needs_nothing_else() {
    let mut ctx = common::TestContextGuard::acquire();
    let reg = registry(&mut ctx);
    reg.add(
        "selfish",
        detected(&["so:libzoiself.so.1"], &["so:libzoiself.so.1"])
    );
    let graph = resolve(&["selfish"]).expect("resolves");
    assert_eq!(names(&graph), ["selfish"]);
}

/// An installed manifest of `name` 1.0.0 in `core` with `deps`.
fn manifest(name: &str, deps: DetectedDeps) -> types::InstallManifest {
    types::InstallManifest {
        name: name.to_string(),
        version: "1.0.0".to_string(),
        epoch: 0,
        revision: "1".to_string(),
        sub_package: None,
        repo: "core".to_string(),
        repo_type: "official".to_string(),
        registry_handle: "autoreg".to_string(),
        package_type: types::PackageType::Package,
        description: String::new(),
        reason: types::InstallReason::Direct,
        scope: types::Scope::User,
        bins: None,
        alternatives: None,
        conflicts: None,
        replaces: None,
        provides: None,
        detected_deps: Some(deps),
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

/// A plan node installing `name` 2.0.0 with `deps`.
fn node(name: &str, deps: DetectedDeps) -> zoi_install::resolver::InstallNode {
    zoi_install::resolver::InstallNode {
        recommended: Vec::new(),
        pkg: types::Package {
            name: name.to_string(),
            repo: "core".to_string(),
            version: Some("2.0.0".to_string()),
            detected_deps: Some(deps),
            ..Default::default()
        },
        version: "2.0.0".to_string(),
        revision: "1".to_string(),
        sub_package: None,
        repo_type: "official".to_string(),
        description: String::new(),
        reason: types::InstallReason::Direct,
        source: String::new(),
        registry_handle: "autoreg".to_string(),
        chosen_options: vec![],
        chosen_optionals: vec![],
        dependencies: vec![],
        git_sha: None
    }
}

#[test]
fn a_plan_dropping_a_needed_library_names_who_breaks() {
    let installed = vec![
        manifest(
            "libq",
            detected(&["so:libq.so.1", "so:libq.so.1(Q_1)"], &[])
        ),
        manifest("app", detected(&[], &["so:libq.so.1", "so:libq.so.1(Q_1)"])),
        manifest("other", detected(&[], &["so:libc.so.6"])),
    ];
    let nodes = HashMap::from([(
        "libq@2.0.0".to_string(),
        node(
            "libq",
            detected(&["so:libq.so.2", "so:libq.so.2(Q_2)"], &[])
        )
    )]);
    let breaks =
        zoi_install::abi_check::planned_breaks_with(&nodes, &installed, |_| {
            false
        });
    assert_eq!(breaks.len(), 1);
    let planned = breaks.first().expect("one");
    assert_eq!(planned.package, "@core/libq");
    assert_eq!(
        planned.dependents,
        [("@core/app 1.0.0-1".to_string(), "so:libq.so.1".to_string())]
    );
    let text = zoi_install::abi_check::describe(&breaks);
    assert!(text.contains("libq.so.1 is no longer provided (now libq.so.2)"));
    assert!(text.contains("zoi pin @core/libq 1.0.0-1"), "{text}");

    // Rebuilt in the same plan against the new library, app is fine.
    let mut rebuilt = nodes.clone();
    rebuilt.insert(
        "app@2.0.0".to_string(),
        node("app", detected(&[], &["so:libq.so.2"]))
    );
    assert_eq!(
        zoi_install::abi_check::planned_breaks_with(
            &rebuilt,
            &installed,
            |_| false
        ),
        Vec::<PlannedBreak>::new()
    );
    // A library the host has still serves it.
    assert_eq!(
        zoi_install::abi_check::planned_breaks_with(
            &nodes,
            &installed,
            |name| name == "libq.so.1"
        ),
        Vec::<PlannedBreak>::new()
    );
}

#[test]
fn lint_reports_undeclared_unused_and_unresolved_dependencies() {
    use zoi_package::lint::{DeclaredDep, Provider, dependency_findings};
    let manifest = types::PooledZpaManifest {
        version: "2".to_string(),
        pool: BTreeMap::new(),
        mappings: BTreeMap::from([(
            String::new(),
            types::SubPackageMapping {
                detected_deps: Some(detected(
                    &[],
                    &["so:libssl.so.3", "so:libgone.so.1"]
                )),
                ..Default::default()
            }
        )])
    };
    let declared = BTreeMap::from([(
        String::new(),
        vec![DeclaredDep {
            label: "zoi:@core/zlib".to_string(),
            name: "zlib".to_string(),
            sub_package: None,
            provides: Some(vec!["so:libz.so.1".to_string()])
        }]
    )]);
    let findings = dependency_findings(
        &manifest,
        Some(&declared),
        |req| {
            if req.key == "so:libssl.so.3" {
                vec![Provider {
                    label: "@core/openssl".to_string(),
                    name: "openssl".to_string(),
                    sub_package: None
                }]
            } else {
                Vec::new()
            }
        },
        &HashSet::<String>::new()
    );
    let checks: Vec<&str> = findings.iter().map(|f| f.check).collect();
    assert_eq!(
        checks,
        ["deps-unresolved", "deps-unused", "deps-undeclared"],
        "{findings:#?}"
    );
}

#[test]
fn strict_mode_reads_the_configuration() {
    let mut ctx = common::TestContextGuard::acquire();
    let _reg = registry(&mut ctx);
    ctx.set_env_var("ZOI_STRICT_AUTO_DEPS", "0");
    assert!(!zoi_install::pubgrub::strict_auto_deps());
    let cfg = types::Config {
        strict_auto_deps: true,
        ..config::read_config().expect("config")
    };
    config::write_user_config(&cfg).expect("write");
    assert!(zoi_install::pubgrub::strict_auto_deps());
}

#[test]
fn a_local_archive_says_what_it_provides() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    ctx.set_env_var("HOME", tmp.path());
    let build = tmp.path().join("cc");
    fs::create_dir_all(&build).expect("cc dir");
    let Some((lib, _)) = build_library_and_program(&build) else {
        eprintln!("skipping: no C compiler");
        return;
    };
    let dir = tmp.path().join("zadlib");
    fs::create_dir_all(&dir).expect("recipe dir");
    fs::copy(&lib, dir.join("libzad.so.1")).expect("library");
    fs::write(
        dir.join("zadlib.pkg.lua"),
        r#"metadata({
  name = "zadlib",
  repo = "core",
  version = "1.0.0",
  description = "zadlib",
  license = "MIT",
  maintainer = { name = "t", email = "t@example.com" },
  types = { "source" },
})
function package()
  zcp("libzad.so.1", "${pkgstore}/lib/libzad.so.1")
end
"#
    )
    .expect("recipe");
    let out = tmp.path().join("out");
    zoi::cmd::package::build::run(zoi::cmd::package::build::BuildCommand {
        package_file: dir.join("zadlib.pkg.lua"),
        verbose: false,
        r#type: None,
        platform: vec!["current".to_string()],
        sub: None,
        sign: None,
        sign_mode: zoi::cmd::package::build::SignModeArg::Embed,
        test: false,
        output_dir: Some(out.clone()),
        install_deps: false,
        version_override: None,
        method: "native".to_string(),
        image: None,
        fakeroot: false,
        pure: false,
        root_package: "@core/base:dev".to_string(),
        no_zsa: false,
        keep_zsa: false,
        offline_build: false,
        secret: Vec::new()
    })
    .expect("build");
    let platform = zoi_core::utils::get_platform().expect("platform");
    let archive = out.join(format!("zadlib-1.0.0-1-{platform}.zpa"));
    let deps = zoi_install::installer::archive_detected_deps(&archive, None)
        .expect("recorded in the manifest");
    assert!(
        deps.provides.iter().any(|p| p == "so:libzad.so.1"),
        "{deps:?}"
    );
    assert!(
        fs::read_to_string(format!("{}.deps", archive.display()))
            .expect(".deps sidecar")
            .contains("so:libzad.so.1")
    );
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[test]
fn the_hosts_c_library_is_found() {
    assert!(zoi_install::compat::host_has_library("libc.so.6"));
    assert!(!zoi_install::compat::host_has_library("libzoinowhere.so.9"));
    assert!(!zoi_install::compat::host_has_library("../libc.so.6"));
}

/// An installed library without what a new package was linked against is too
/// old for it, although the package declares no version.
#[test]
fn an_installed_provider_without_a_needed_symbol_version_is_too_old() {
    let mut ctx = common::TestContextGuard::acquire();
    let reg = registry(&mut ctx);
    let old = ["so:libzoiq.so.1", "so:libzoiq.so.1(Q_1)"];
    let new = [
        "so:libzoiq.so.1",
        "so:libzoiq.so.1(Q_1)",
        "so:libzoiq.so.1(Q_2)"
    ];
    reg.add("libq", detected(&new, &[]));
    reg.add("app", detected(&[], &new));
    let graph = resolve(&["app"]).expect("resolves");
    let id = graph
        .nodes
        .iter()
        .find(|(_, node)| node.pkg.name == "libq")
        .map(|(id, _)| id.clone())
        .expect("libq is in the graph");
    let outdated = |detected: DetectedDeps| {
        let kept = [(id.clone(), manifest("libq", detected))];
        zoi_install::resolver::outdated_dependencies(&graph, &kept)
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
    };

    let found = outdated(detected(&old, &[]));
    assert_eq!(found.len(), 1, "{found:?}");
    let message = found.join("");
    assert!(message.contains("libzoiq.so.1 (Q_1, Q_2)"), "{message}");
    assert_eq!(outdated(detected(&new, &[])), Vec::<String>::new());
}
