//! What a recipe says to software centers: `title`, `long_description`,
//! `icon`, `screenshots` and `categories`.

use std::fs;
use std::path::PathBuf;

use tempfile::{TempDir, tempdir};
use zoi::pkg::lua::parser;
use zoi::pkg::types::{Package, PackageScreenshot};

/// Writes a recipe whose metadata ends with `extra`.
fn recipe(extra: &str) -> (TempDir, PathBuf) {
    let tmp = tempdir().expect("tempdir");
    let path = tmp.path().join("shown.pkg.lua");
    fs::write(
        &path,
        format!(
            r#"metadata({{
    name = "shown",
    repo = "core",
    version = "1.0.0",
    description = "shown package",
    license = "MIT",
    maintainer = {{ name = "test", email = "test@example.com" }},
    types = {{ "source" }},
    {extra}
}})
"#
        )
    )
    .expect("write pkg.lua");
    (tmp, path)
}

/// The recipe with `extra`, parsed.
fn parse(extra: &str) -> Package {
    let (_tmp, path) = recipe(extra);
    parser::parse_lua_package(
        path.to_str().expect("utf-8 path"),
        None,
        None,
        true
    )
    .expect("parse")
}

/// Every presentation field, a screenshot with a caption and one without.
const SHOWN: &str = r#"
    title = "Shown",
    long_description = "Shows **things**.",
    icon = "https://example.com/icon.png",
    screenshots = {
        { url = "https://example.com/a.png", caption = "The start" },
        "https://example.com/b.png",
    },
    categories = { "office", "utilities" },
"#;

#[test]
fn the_fields_are_parsed() {
    let pkg = parse(SHOWN);
    assert_eq!(pkg.title.as_deref(), Some("Shown"));
    assert_eq!(pkg.long_description.as_deref(), Some("Shows **things**."));
    assert_eq!(pkg.icon.as_deref(), Some("https://example.com/icon.png"));
    assert_eq!(
        pkg.screenshots,
        vec![
            PackageScreenshot {
                url: "https://example.com/a.png".to_string(),
                caption: "The start".to_string()
            },
            PackageScreenshot {
                url: "https://example.com/b.png".to_string(),
                caption: String::new()
            },
        ]
    );
    assert_eq!(pkg.categories, vec!["office", "utilities"]);
}

#[test]
fn a_recipe_without_them_serializes_as_before() {
    let json = serde_json::to_string(&parse("")).expect("json");
    for field in [
        "title",
        "long_description",
        "icon",
        "screenshots",
        "categories"
    ] {
        assert!(!json.contains(&format!("\"{field}\"")), "{field} in {json}");
    }
}

#[test]
fn doctor_warns_about_unknown_categories_and_insecure_pictures() {
    let warnings = |extra: &str| {
        let (_tmp, path) = recipe(extra);
        zoi_package::doctor::run(&path, None, None)
            .expect("doctor")
            .warnings
            .join("\n")
    };
    let bad = warnings(
        r#"icon = "http://example.com/i.png", categories = { "art" },"#
    );
    assert!(bad.contains("'art' is not a category"), "{bad}");
    assert!(bad.contains("metadata.icon"), "{bad}");
    let good = warnings(SHOWN);
    assert!(!good.contains("categor"), "{good}");
    assert!(!good.contains("https://"), "{good}");
}
