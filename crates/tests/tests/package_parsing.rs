//! Integration tests for Lua-based package specification parsing.

use zoi::pkg::lua::parser;

#[test]
fn test_parse_lua_package() {
    let pkg_path = "tests/assets/test.pkg.lua";
    let pkg = parser::parse_lua_package(pkg_path, None, None, true)
        .expect("unwrap failed");

    assert_eq!(pkg.name, "test-pkg");
    assert_eq!(pkg.repo, "core");
    assert_eq!(pkg.version, Some("1.0.0".to_string()));
    assert_eq!(pkg.description, "Test package");
    assert_eq!(pkg.maintainer.name, "Zoi");
    assert!(pkg.types.contains(&"source".to_string()));
}

/// A recipe with release channels and no `version` of its own has the one
/// being evaluated, or else its stable channel.
#[test]
fn a_recipe_with_only_channels_has_a_version() {
    let dir = tempfile::tempdir().expect("temp dir");
    let recipe = dir.path().join("chan.pkg.lua");
    std::fs::write(
        &recipe,
        r#"metadata({
	name = "chan",
	repo = "core",
	versions = { stable = "1.2.3", nightly = "nightly-2026-01-01" },
	description = "Channels only",
	maintainer = { name = "Zoi", email = "zoi@example.com" },
	types = { "source" },
})
"#
    )
    .expect("write recipe");
    let path = recipe.to_str().expect("utf-8 path");

    let plain = parser::parse_lua_package(path, None, None, true)
        .expect("parse without a version");
    assert_eq!(plain.version.as_deref(), Some("1.2.3"));

    let nightly =
        parser::parse_lua_package(path, Some("nightly-2026-01-01"), None, true)
            .expect("parse with a version");
    assert_eq!(nightly.version.as_deref(), Some("nightly-2026-01-01"));
}
