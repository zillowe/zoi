//! While the newest build of a package is not published, Zoi installs its
//! last published one, from the registry's index.

use zoi_core::progress::Code;

use crate::common::registry::{
    Build, Registry, install, installed, plan_install, resolve, update,
    version_of
};

mod common;

/// A registry with `abc` 1.19 published and 1.20 still being built.
fn waiting() -> Registry {
    let registry = Registry::new();
    registry.release("abc", "1.19", Build::default());
    registry.index();
    registry.push("abc", "1.20", Build::default());
    registry.index();
    registry
}

/// The error of `result`, with everything it says.
fn told(result: anyhow::Result<()>) -> (Option<Code>, String) {
    let error = result.expect_err("an error");
    (Code::of(&error), format!("{error:#}"))
}

#[test]
fn the_index_has_the_last_published_build_until_the_newest_is_there() {
    let registry = waiting();
    assert_eq!(registry.previous("abc").as_deref(), Some("1.19-1"));
    // Still the last published one.
    registry.push("abc", "1.21", Build::default());
    registry.index();
    assert_eq!(registry.previous("abc").as_deref(), Some("1.19-1"));
    registry.publish("abc", "1.21", Build::default());
    registry.index();
    assert_eq!(registry.previous("abc"), None);
    // A new package has none.
    registry.push("new", "1.0", Build::default());
    registry.index();
    assert_eq!(registry.previous("new"), None);
}

#[test]
fn the_last_published_build_is_installed_with_its_own_recipe() {
    let _registry = waiting();
    let graph = resolve(&["abc"]);
    let older = graph.older.first().expect("an older build");
    assert_eq!(older.being_built(), "abc 1.20 is still being built");
    assert_eq!(older.build, "1.19-1");

    plan_install(&["abc"]).expect("a plan");
    assert_eq!(version_of("abc"), None);
    install(&["abc"]).expect("install");
    let manifest = installed("abc").expect("installed");
    assert_eq!(manifest.version, "1.19");
    assert_eq!(manifest.description, "abc 1.19");
}

#[test]
fn an_update_waits_until_a_newer_build_is_published() {
    let registry = waiting();
    install(&["abc"]).expect("install");
    update(&["abc"]).expect("nothing to do");
    update(&[]).expect("nothing to do");
    assert_eq!(version_of("abc").as_deref(), Some("1.19"));

    let plan = zoi::cmd::update::plan_all(None, true, false).expect("a plan");
    assert_eq!(
        plan.pointer("/held_back/0/reason")
            .and_then(serde_json::Value::as_str),
        Some("abc 1.20 is still being built")
    );

    registry.publish("abc", "1.20", Build::default());
    registry.serve_at("later");
    registry.index();
    update(&[]).expect("update");
    assert_eq!(version_of("abc").as_deref(), Some("1.20"));
}

#[test]
fn an_update_takes_a_later_published_build_than_the_installed_one() {
    let registry = Registry::new();
    registry.release("abc", "1.18", Build::default());
    registry.release("other", "1.0", Build::default());
    registry.index();
    install(&["abc", "other"]).expect("install");
    registry.release("abc", "1.19", Build::default());
    registry.index();
    registry.push("abc", "1.20", Build::default());
    registry.push("other", "1.1", Build::default());
    registry.index();
    update(&[]).expect("update");
    assert_eq!(version_of("abc").as_deref(), Some("1.19"));
    assert_eq!(version_of("other").as_deref(), Some("1.0"));
}

#[test]
fn an_installed_later_build_is_kept() {
    let registry = Registry::new();
    registry.release("abc", "1.18", Build::default());
    registry.index();
    registry.release("abc", "1.19", Build::default());
    registry.index();
    install(&["abc"]).expect("install");
    // Taken back, so 1.18 is what is published.
    registry.prune("abc", "1.19");
    registry.push("abc", "1.18", Build::default());
    registry.index();
    registry.push("abc", "1.20", Build::default());
    registry.push(
        "app",
        "1.0",
        Build {
            deps: &["abc"],
            ..Default::default()
        }
    );
    registry.publish("app", "1.0", Build::default());
    registry.index();
    update(&["abc"]).expect("nothing to do");
    update(&[]).expect("nothing to do");
    install(&["app"]).expect("install");
    assert_eq!(version_of("abc").as_deref(), Some("1.19"));
    assert_eq!(version_of("app").as_deref(), Some("1.0"));
}

#[test]
fn a_version_that_is_asked_for_stays_exact() {
    let _registry = waiting();
    for source in ["abc@1.20", "abc@>=1.20"] {
        let (code, message) = told(install(&[source]));
        assert_eq!(code, Some(Code::NotPublished), "{source}: {message}");
        assert_eq!(version_of("abc"), None);
    }
}

#[test]
fn a_package_without_an_older_build_is_not_published_yet() {
    let registry = waiting();
    registry.push("new", "1.0", Build::default());
    registry.index();
    let (code, message) = told(install(&["new"]));
    assert_eq!(code, Some(Code::NotPublished), "{message}");
    assert!(!message.contains("last published"), "{message}");
}

#[test]
fn an_older_build_the_registry_removed_is_not_installed() {
    let registry = waiting();
    registry.prune("abc", "1.19");
    let (code, message) = told(install(&["abc"]));
    assert_eq!(code, Some(Code::NotPublished), "{message}");
    assert!(message.contains("no longer has abc 1.19"), "{message}");
}

#[test]
fn an_older_build_brings_the_older_library_it_needs() {
    let registry = Registry::new();
    let library = |provides| Build {
        provides,
        ..Default::default()
    };
    let app = |requires| Build {
        deps: &["lib"],
        requires,
        ..Default::default()
    };
    let (one, two) = (&["so:libx.so.1"], &["so:libx.so.2"]);
    registry.release("lib", "1.0", library(one));
    registry.release("app", "1.0", app(one));
    registry.index();
    registry.push("lib", "2.0", library(two));
    registry.push("app", "2.0", app(two));
    registry.index();
    let versions = |graph: zoi::pkg::install::resolver::DependencyGraph| {
        let mut versions: Vec<String> = graph
            .nodes
            .values()
            .map(|node| format!("{} {}", node.pkg.name, node.version))
            .collect();
        versions.sort();
        versions
    };
    assert_eq!(versions(resolve(&["app"])), ["app 1.0", "lib 1.0"]);

    // The library is there first: the older app does not work with it.
    registry.publish("lib", "2.0", library(two));
    registry.serve_at("later");
    registry.index();
    let (code, message) = told(install(&["app"]));
    assert_eq!(code, Some(Code::NotPublished), "{message}");
    assert!(message.contains("libx.so.1"), "{message}");
    assert_eq!(version_of("lib"), None);
}

#[test]
fn an_index_without_older_builds_works_as_before() {
    let registry = waiting();
    let path = registry
        .path()
        .join("index")
        .join(format!("{}.jsonl", registry.platform));
    let text = std::fs::read_to_string(&path).expect("index");
    let without: Vec<String> = text
        .lines()
        .map(|line| {
            let mut entry: serde_json::Value =
                serde_json::from_str(line).expect("a line");
            if let Some(entry) = entry.as_object_mut() {
                entry.remove("previous");
            }
            entry.to_string()
        })
        .collect();
    std::fs::write(&path, without.join("\n") + "\n").expect("index");
    registry.sync();
    let (code, message) = told(install(&["abc"]));
    assert_eq!(code, Some(Code::NotPublished), "{message}");
}

#[test]
fn a_download_takes_the_last_published_build() {
    use zoi::cmd::download::{DownloadType, run_one};

    let registry = waiting();
    let out = tempfile::tempdir().expect("tempdir");
    run_one("abc", DownloadType::Archive, Some(out.path().to_path_buf()))
        .expect("download");
    let name = registry.archive("abc", "1.19");
    let name = name.file_name().expect("name");
    assert!(out.path().join(name).is_file(), "{}", name.display());
}
