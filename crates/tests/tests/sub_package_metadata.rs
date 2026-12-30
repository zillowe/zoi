//! Sub-packages declaring their own `bins` and `provides`.

use std::fs;

use tempfile::tempdir;
use zoi::pkg::lua::parser;
use zoi::pkg::types::Package;

/// Parses a recipe whose metadata ends with `extra`.
fn parse(extra: &str) -> Package {
    let tmp = tempdir().expect("tempdir");
    let path = tmp.path().join("split.pkg.lua");
    fs::write(
        &path,
        format!(
            r#"metadata({{
    name = "split",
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
    sub_packages = { "main", "daemon", "libs" },
    main_subs = { "main" },
    bins = { "split" },
    provides = { "split-tool" },
    sub_bins = { daemon = { "splitd" }, libs = {} },
    sub_provides = { libs = { "libsplit" } },
"#;

#[test]
fn sub_bins_and_sub_provides_are_parsed() {
    let pkg = parse(SPLIT);
    let sub_bins = pkg.sub_bins.as_ref().expect("sub_bins");
    assert_eq!(
        sub_bins.get("daemon").map(Vec::as_slice),
        Some(&["splitd".to_string()][..])
    );
    assert_eq!(sub_bins.get("libs").map(Vec::len), Some(0));
    assert!(
        pkg.sub_provides
            .as_ref()
            .is_some_and(|m| m.contains_key("libs"))
    );
}

#[test]
fn a_listed_sub_package_uses_its_own_lists() {
    let pkg = parse(SPLIT);

    let daemon = for_sub(&pkg, Some("daemon"));
    assert_eq!(daemon.bins, Some(vec!["splitd".to_string()]));
    // Not listed in sub_provides: keeps the package-wide provides.
    assert_eq!(daemon.provides, Some(vec!["split-tool".to_string()]));

    let libs = for_sub(&pkg, Some("libs"));
    assert_eq!(libs.bins, Some(Vec::new()), "an empty list links nothing");
    assert_eq!(libs.provides, Some(vec!["libsplit".to_string()]));
}

#[test]
fn unlisted_and_default_sub_packages_use_the_package_lists() {
    let pkg = parse(SPLIT);
    for sub in [Some("main"), None] {
        let narrowed = for_sub(&pkg, sub);
        assert_eq!(narrowed.bins, Some(vec!["split".to_string()]), "{sub:?}");
        assert_eq!(narrowed.provides, Some(vec!["split-tool".to_string()]));
    }
}

#[test]
fn a_bare_request_stands_for_the_first_main_sub_package() {
    let pkg = parse(
        r#"
    sub_packages = { "main", "daemon" },
    main_subs = { "daemon" },
    bins = { "split" },
    sub_bins = { daemon = { "splitd" } },
"#
    );
    assert_eq!(pkg.effective_sub_package(None), Some("daemon"));
    assert_eq!(for_sub(&pkg, None).bins, Some(vec!["splitd".to_string()]));
}

/// A `ZoiOS`-only library with a portable command line tool (tree-sitter):
/// `zoios` and `scopes` follow the sub-package. The package stays
/// `zoios = true`, so Zoi without `sub_zoios` treats all of it as before.
#[test]
fn sub_packages_have_their_own_zoios_and_scopes() {
    use zoi::pkg::types::Scope;

    let pkg = parse(
        r#"
    sub_packages = { "main", "cli", "other" },
    main_subs = { "main" },
    scopes = { "system" },
    zoios = true,
    sub_zoios = { cli = "any", other = false },
    sub_scopes = { cli = { "system", "user", "project" } },
"#
    );
    assert_eq!(pkg.zoios, Some(true));

    // A bare request stands for `main`, which has no entries of its own.
    for sub in [Some("main"), None] {
        let main = for_sub(&pkg, sub);
        assert_eq!(main.zoios, Some(true), "{sub:?}");
        assert_eq!(main.scopes, Some(vec![Scope::System]), "{sub:?}");
    }

    let cli = for_sub(&pkg, Some("cli"));
    assert_eq!(cli.zoios, None, "\"any\": every system");
    assert_eq!(
        cli.scopes,
        Some(vec![Scope::System, Scope::User, Scope::Project])
    );
    assert_eq!(for_sub(&pkg, Some("other")).zoios, Some(false));

    // Builds stage each sub-package for the scopes it allows.
    assert_eq!(pkg.scopes_for(Some("cli")).map(Vec::len), Some(3));
    assert_eq!(pkg.scopes_for(Some("main")), Some(&vec![Scope::System]));
}

/// `sub_zoios` takes only `true`, `false` and `"any"`.
#[test]
fn sub_zoios_rejects_other_words() {
    let tmp = tempdir().expect("tempdir");
    let path = tmp.path().join("bad.pkg.lua");
    fs::write(
        &path,
        r#"metadata({
    name = "bad",
    repo = "core",
    version = "1.0.0",
    description = "bad",
    maintainer = { name = "test", email = "test@example.com" },
    types = { "source" },
    sub_packages = { "main", "cli" },
    sub_zoios = { cli = "everywhere" },
})
"#
    )
    .expect("write pkg.lua");
    let err = parser::parse_lua_package(
        path.to_str().expect("utf-8 path"),
        None,
        None,
        true
    )
    .expect_err("an unknown word is an error");
    assert!(err.to_string().contains("sub_zoios"), "{err}");
}

#[test]
fn packages_without_sub_packages_are_unchanged() {
    let pkg = parse(r#"bins = { "plain" },"#);
    assert_eq!(pkg.effective_sub_package(None), None);
    assert_eq!(for_sub(&pkg, None).bins, Some(vec!["plain".to_string()]));
}

/// Writes the split recipe to a file and returns its path (a local source).
fn write_split(dir: &std::path::Path, extra: &str) -> String {
    let path = dir.join("split.pkg.lua");
    fs::write(
        &path,
        format!(
            r#"metadata({{
    name = "split",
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
    path.to_str().expect("utf-8 path").to_string()
}

#[test]
fn a_bare_request_is_the_same_solver_package_as_its_default_sub_package() {
    // `@core/zoi` and `@core/zoi:main` used to be two packages to the
    // solver, so both were installed and their identical files conflicted.
    use zoi::pkg::install::pubgrub::requested_sub_package;

    let tmp = tempdir().expect("tempdir");
    let split = write_split(tmp.path(), SPLIT);
    assert_eq!(
        requested_sub_package(&split, None, None, true).as_deref(),
        Some("main")
    );
    assert_eq!(
        requested_sub_package(&split, Some("daemon".into()), None, true)
            .as_deref(),
        Some("daemon"),
        "a named sub-package stays as named"
    );

    let other = tempdir().expect("tempdir");
    let plain = write_split(other.path(), "");
    assert_eq!(
        requested_sub_package(&plain, None, None, true),
        None,
        "a package without sub-packages has no sub-package"
    );
}

/// Installing a sub-package from an archive links only that sub-package's
/// programs: the archive's package file declares the whole package, and
/// `gcc:libgcc` used to warn about every one of gcc's programs.
#[test]
fn archive_installs_link_only_their_sub_packages_bins() {
    use zoi::pkg::install::pkg_install::narrow_bins_to_subs;

    let pkg = parse(SPLIT);
    let bins_for = |subs: &[Option<String>]| {
        let mut narrowed = pkg.clone();
        narrow_bins_to_subs(&mut narrowed, subs);
        narrowed.bins.unwrap_or_default()
    };

    // A library sub-package declared with `libs = {}` links nothing.
    assert_eq!(
        bins_for(&[Some("libs".to_string())]),
        [] as [std::string::String; 0]
    );
    assert_eq!(bins_for(&[Some("daemon".to_string())]), vec!["splitd"]);
    // A sub-package without its own `sub_bins` keeps the package's `bins`,
    // and so does the main archive (no sub-package requested).
    assert_eq!(bins_for(&[Some("main".to_string())]), vec!["split"]);
    assert_eq!(bins_for(&[None]), vec!["split"]);
    // Several sub-packages at once link the union, once each.
    assert_eq!(
        bins_for(&[
            Some("main".to_string()),
            Some("daemon".to_string()),
            Some("libs".to_string())
        ]),
        vec!["split", "splitd"]
    );
}

/// `sub_protected` is for one sub-package, and is not written when unset.
#[test]
fn a_recipe_protects_its_package_or_a_part_of_it() {
    let pkg = parse(
        r#"
    sub_packages = { "main", "dev" },
    main_subs = { "main" },
    sub_protected = { main = true },
"#
    );
    assert!(!pkg.protected);
    assert!(for_sub(&pkg, None).protected);
    assert!(for_sub(&pkg, Some("main")).protected);
    assert!(!for_sub(&pkg, Some("dev")).protected);

    let pkg = parse(
        r#"
    protected = true,
    sub_packages = { "main", "dev" },
    sub_protected = { dev = false },
"#
    );
    assert!(for_sub(&pkg, Some("main")).protected);
    assert!(!for_sub(&pkg, Some("dev")).protected);

    let json = serde_json::to_string(&parse("")).expect("json");
    assert!(!json.contains("protected"), "{json}");
}
