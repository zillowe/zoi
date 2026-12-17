//! Shared Lua modules (`REQUIRE`): loaded from the registry's `lua-utils`
//! or the one next to the recipe, run once, a stand-in that fails only when
//! used where the module is missing, the checks of `zoi package doctor`, and
//! bundles carrying the modules a recipe loads.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use tempfile::tempdir;
use zoi::pkg::lua::parser;
use zoi::pkg::package::doctor;
use zoi::pkg::types;

mod common;

/// A module that returns a table of helpers.
const GREET: &str = r#"
local M = {}
function M.hello(name)
    return "hello " .. name
end
return M
"#;

/// Writes a registry under `root` (with `repo.yaml` and
/// `lua-utils/greet.lua`) and the recipe `core/demo/demo.pkg.lua` whose
/// description is `description`, after the Lua in `before`. Returns the
/// recipe.
fn registry(root: &Path, before: &str, description: &str) -> PathBuf {
    fs::write(root.join("repo.yaml"), "name: test\nhandle: test\n")
        .expect("repo.yaml");
    fs::create_dir_all(root.join("lua-utils")).expect("lua-utils");
    fs::write(root.join("lua-utils/greet.lua"), GREET).expect("module");
    let dir = root.join("core/demo");
    fs::create_dir_all(&dir).expect("package dir");
    let recipe = dir.join("demo.pkg.lua");
    fs::write(&recipe, recipe_text(before, description)).expect("recipe");
    recipe
}

/// A recipe running `before`, with the description `description` (Lua).
fn recipe_text(before: &str, description: &str) -> String {
    format!(
        r#"{before}
metadata({{
    name = "demo",
    repo = "core",
    version = "1.0.0",
    description = {description},
    maintainer = {{ name = "test", email = "test@example.com" }},
    types = {{ "source" }},
}})

function package()
end

function test()
    return true
end
"#
    )
}

/// The description of the recipe at `recipe`.
fn description(recipe: &Path) -> String {
    parser::parse_lua_package(
        recipe.to_str().expect("utf-8 path"),
        None,
        None,
        true
    )
    .expect("parses")
    .description
}

#[test]
fn a_recipe_loads_a_module_from_its_registry_once() {
    let _ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let recipe = registry(
        tmp.path(),
        r#"local greet = REQUIRE("greet")
local again = REQUIRE("greet")"#,
        r#"greet.hello("world") .. " " .. tostring(greet == again)"#
    );
    assert_eq!(description(&recipe), "hello world true");
}

#[test]
fn a_module_next_to_the_recipe_comes_first() {
    let _ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let recipe = registry(
        tmp.path(),
        r#"local greet = REQUIRE("greet")"#,
        r#"greet.hello("world")"#
    );
    let local = recipe.with_file_name("lua-utils");
    fs::create_dir_all(&local).expect("local lua-utils");
    fs::write(
        local.join("greet.lua"),
        r#"return { hello = function(n) return "bundled " .. n end }"#
    )
    .expect("local module");
    assert_eq!(description(&recipe), "bundled world");
}

#[test]
fn a_missing_module_only_fails_when_used() {
    let _ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    // A recipe on its own, as an installed package keeps it.
    let recipe = tmp.path().join("demo.pkg.lua");
    fs::write(
        &recipe,
        recipe_text(
            r#"local greet = REQUIRE("greet")
local ok, err = pcall(function() return greet.hello("world") end)"#,
            r#"tostring(ok) .. ": " .. tostring(err)"#
        )
    )
    .expect("recipe");

    let text = description(&recipe);
    assert!(text.starts_with("false: "), "{text}");
    assert!(text.contains("lua-utils/greet.lua was not found"), "{text}");
}

#[test]
fn a_module_name_is_one_plain_file_name() {
    let _ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    for name in ["../greet", "greet.lua", "Greet", "", "a/b"] {
        let recipe = registry(
            tmp.path(),
            &format!("local m = REQUIRE({name:?})"),
            r#""x""#
        );
        let err = parser::parse_lua_package(
            recipe.to_str().expect("utf-8 path"),
            None,
            None,
            true
        )
        .expect_err("not a module name");
        assert!(
            format!("{err:#}").contains("is not a module name"),
            "{name}: {err:#}"
        );
    }
}

#[test]
fn doctor_reports_a_module_it_cannot_find() {
    let _ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let recipe = registry(
        tmp.path(),
        r#"local greet = REQUIRE("greet")
local gone = REQUIRE("gone")"#,
        r#""x""#
    );

    let report =
        doctor::run(&recipe, Some("linux-amd64"), None).expect("doctor");
    let missing: Vec<&String> = report
        .errors
        .iter()
        .filter(|e| e.starts_with("REQUIRE("))
        .collect();
    assert_eq!(missing.len(), 1, "{:?}", report.errors);
    assert!(
        missing
            .first()
            .is_some_and(|e| e.contains("lua-utils/gone.lua")),
        "{missing:?}"
    );
}

#[test]
fn a_bundle_carries_the_modules_its_recipe_loads() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let root = tmp.path().to_path_buf();
    ctx.set_current_dir(&root);
    ctx.set_env_var("HOME", &root);
    let recipe = registry(
        &root,
        r#"local greet = REQUIRE("greet")"#,
        r#"greet.hello("world")"#
    );
    let out = root.join("out");
    fs::create_dir_all(&out).expect("output dir");

    let bundle = zoi::pkg::package::bundle::run(
        &recipe,
        Some(&out),
        None,
        types::SignMode::Embed,
        None,
        None
    )
    .expect("bundles");

    let file = fs::File::open(&bundle).expect("open bundle");
    let mut archive =
        tar::Archive::new(zstd::Decoder::new(file).expect("zstd"));
    let mut carried = None;
    for entry in archive.entries().expect("entries") {
        let mut entry = entry.expect("entry");
        if entry.path().expect("path") == Path::new("lua-utils/greet.lua") {
            let mut text = String::new();
            entry.read_to_string(&mut text).expect("read module");
            carried = Some(text);
        }
    }
    assert_eq!(carried.as_deref(), Some(GREET));
}
