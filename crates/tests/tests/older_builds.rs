//! While the newest build of a package is not published, Zoi installs its
//! last published one, from the registry's index. An older version that is
//! asked for comes from its list of those it still keeps.

use common::registry::{
    Build, Registry, install, installed, plan_install, resolve, update,
    version_of
};
use zoi_core::progress::Code;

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
    registry.edit_index(|entry| {
        if let Some(entry) = entry.as_object_mut() {
            entry.remove("previous");
        }
    });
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

/// A registry with `abc` 1.18, 1.19 and 1.20 published, one after the other.
fn three_versions() -> Registry {
    let registry = Registry::new();
    for version in ["1.18", "1.19", "1.20"] {
        registry.release("abc", version, Build::default());
        registry.index();
    }
    registry
}

/// How many of the files `asked` for have names that end with `end`.
fn ending(asked: &[String], end: &str) -> usize {
    asked.iter().filter(|name| name.ends_with(end)).count()
}

/// How often the list of older versions was `asked` for.
fn lists(asked: &[String]) -> usize {
    ending(asked, ".versions.json.zst")
}

/// The versions the list of the registry has of `abc`.
fn listed() -> Vec<String> {
    zoi_install::versions::of(
        "idx",
        "main",
        "abc",
        zoi_install::versions::Fetch::IfNeeded
    )
    .unwrap_or_default()
    .into_iter()
    .map(|package| package.build.version)
    .collect()
}

#[test]
fn an_older_version_that_is_asked_for_is_installed() {
    let _registry = three_versions();
    assert_eq!(listed(), ["1.19-1", "1.18-1"]);
    for (source, version) in [
        ("abc@1.18", "1.18"),
        ("abc@1.19-1", "1.19"),
        ("abc@<1.19", "1.18"),
        ("abc@1.20", "1.20")
    ] {
        let graph = resolve(&[source]);
        let versions: Vec<&str> =
            graph.nodes.values().map(|n| n.version.as_str()).collect();
        assert_eq!(versions, [version], "{source}");
        assert!(graph.older.is_empty(), "{source}");
    }
    install(&["abc@1.18"]).expect("install");
    let manifest = installed("abc").expect("installed");
    assert_eq!(manifest.version, "1.18");
    assert_eq!(manifest.description, "abc 1.18");
    update(&[]).expect("update");
    assert_eq!(version_of("abc").as_deref(), Some("1.20"));
}

#[test]
fn a_version_that_is_not_there_names_those_that_are() {
    let registry = three_versions();
    let (_, message) = told(install(&["abc@1.17-1"]));
    assert!(message.contains("1.20, 1.19, 1.18"), "{message}");
    let (_, message) = told(install(&["abc@1.17"]));
    assert!(message.contains("1.19"), "{message}");
    assert_eq!(version_of("abc"), None);

    // The registry removes 1.18 when it publishes 1.21.
    registry.prune("abc", "1.18");
    registry.release("abc", "1.21", Build::default());
    registry.index();
    assert_eq!(listed(), ["1.20-1", "1.19-1"]);
}

#[test]
fn a_first_list_comes_from_the_history_of_the_index() {
    let registry = Registry::new();
    for version in ["1.18", "1.19", "1.20"] {
        registry.release("abc", version, Build::default());
        registry.index();
        registry.commit_index();
    }
    // As an index has it that was made before there were such lists.
    let dir = registry.path().join("index");
    for entry in std::fs::read_dir(&dir).expect("index").flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.contains(".versions.") {
            std::fs::remove_file(entry.path()).expect("remove");
        }
    }
    let path = dir.join(format!("{}.jsonl", registry.platform));
    let text = std::fs::read_to_string(&path).expect("index");
    let (header, rest) = text.split_once('\n').expect("a header");
    let mut header: serde_json::Value =
        serde_json::from_str(header).expect("a header");
    header
        .as_object_mut()
        .and_then(|header| header.remove("versions"))
        .expect("a list");
    std::fs::write(&path, format!("{header}\n{rest}")).expect("index");
    registry.index();
    assert_eq!(listed(), ["1.19-1", "1.18-1"]);
}

#[test]
fn the_list_is_fetched_once_and_only_when_it_is_needed() {
    let registry = Registry::new();
    let out = registry.published();
    let options = || zoi_sync::index::IndexOptions {
        versions_url: Some(registry.url("{file}")),
        versions_out: Some(out.clone()),
        ..Default::default()
    };
    for version in ["1.18", "1.19", "1.20"] {
        registry.release("once", version, Build::default());
        registry.index_with(options());
    }
    registry.sync();
    install(&["once"]).expect("install");
    update(&[]).expect("update");
    assert_eq!(lists(&registry.take_asked()), 0);
    plan_install(&["once@1.19"]).expect("a plan");
    plan_install(&["once@1.18"]).expect("a plan");
    assert_eq!(lists(&registry.take_asked()), 1);
}

#[test]
fn an_older_version_brings_the_older_library_it_needs() {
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
    registry.release("lib", "2.0", library(two));
    registry.release("app", "2.0", app(two));
    registry.index();
    install(&["app@1.0"]).expect("install");
    assert_eq!(version_of("app").as_deref(), Some("1.0"));
    assert_eq!(version_of("lib").as_deref(), Some("1.0"));

    // The later library is installed: nothing that needs it is broken.
    update(&[]).expect("update");
    assert_eq!(version_of("lib").as_deref(), Some("2.0"));
    let (_, message) = told(install(&["app@1.0"]));
    assert!(message.contains("app 1.0 cannot be installed"), "{message}");
    assert_eq!(version_of("app").as_deref(), Some("2.0"));
}

#[test]
fn a_downgrade_takes_a_build_the_registry_still_has() {
    let _registry = three_versions();
    install(&["abc"]).expect("install");
    let downgrade = |version| {
        zoi::cmd::downgrade::run("@main/abc", version, None, true, None)
    };
    let (_, message) = told(downgrade(None));
    assert!(message.contains("to download: 1.19-1, 1.18-1"), "{message}");
    downgrade(Some("1.18")).expect("downgrade");
    assert_eq!(version_of("abc").as_deref(), Some("1.18"));
}

#[test]
fn deltas_are_chained_from_a_cached_build() {
    let registry = Registry::new();
    registry.release("abc", "1.18", Build::default());
    registry.index();
    install(&["abc"]).expect("install");
    for (from, to) in [("1.18", "1.19"), ("1.19", "1.20")] {
        registry.push("abc", to, Build::default());
        registry.publish("abc", to, Build::default());
        registry.delta("abc", from, to);
        registry.index();
    }
    update(&[]).expect("update");
    assert_eq!(version_of("abc").as_deref(), Some("1.20"));
    let asked = registry.take_asked();
    assert_eq!(ending(&asked, ".zbundle"), 2, "{asked:?}");
    assert_eq!(ending(&asked, ".zpa"), 0, "{asked:?}");
    assert_eq!(lists(&asked), 0, "{asked:?}");
}

#[test]
fn a_delta_that_is_hardly_smaller_is_not_downloaded() {
    let registry = with_delta(|registry| {
        let archive = registry.archive("abc", "1.20");
        let size = std::fs::metadata(&archive).expect("archive").len();
        let path = archive.with_extension("zbundle.size");
        let text = std::fs::read_to_string(&path).expect("size");
        let (_, needs) = text.split_once('\n').expect("more lines");
        std::fs::write(&path, format!("{}\n{needs}", size * 9 / 10))
            .expect("write");
    });
    update_takes(&registry, 0, 1);
}

#[test]
fn the_build_after_the_last_published_one_comes_as_a_delta() {
    let registry = waiting();
    install(&["abc"]).expect("install");
    registry.publish("abc", "1.20", Build::default());
    registry.delta("abc", "1.19", "1.20");
    registry.serve_at("later");
    registry.index();
    update(&[]).expect("update");
    assert_eq!(version_of("abc").as_deref(), Some("1.20"));
    let asked = registry.take_asked();
    assert_eq!(ending(&asked, ".zbundle"), 1, "{asked:?}");
    assert_eq!(ending(&asked, ".zpa"), 0, "{asked:?}");
}

/// Where `abc` has a file outside the store.
const TOOL: &str = "${usrhome}/bin/abc-tool";

/// Where 1.19 of `abc` has a file that 1.20 has not.
const EXTRA: &str = "${usrhome}/share/abc-extra";

/// Three versions of `abc` with files outside the store, and `dep`, which
/// needs `abc`.
fn with_files_and_a_dependent() -> Registry {
    let registry = Registry::new();
    for version in ["1.18", "1.19", "1.20"] {
        let mut files = vec![(TOOL, version)];
        if version == "1.19" {
            files.push((EXTRA, version));
        }
        let build = Build {
            files: &files,
            ..Build::default()
        };
        registry.release("abc", version, build);
        registry.index();
    }
    let needing = Build {
        deps: &["abc"],
        ..Build::default()
    };
    registry.release("dep", "1.0", needing);
    registry.index();
    registry
}

/// The registry and version of each installed record of `abc`.
fn records() -> Vec<(String, String)> {
    let mut found: Vec<_> =
        zoi_resolver::local::get_installed_manifests_in_scope(
            zoi_core::types::Scope::User
        )
        .expect("installed packages")
        .into_iter()
        .filter(|manifest| manifest.name == "abc")
        .map(|manifest| (manifest.registry_handle, manifest.version))
        .collect();
    found.sort();
    found
}

/// The one record of `abc`, from `registry` at `version`.
fn only(registry: &str, version: &str) -> Vec<(String, String)> {
    vec![(registry.to_string(), version.to_string())]
}

/// What the file `dest` of a package has, if it is there.
fn text_of(dest: &str) -> Option<String> {
    let place = zoi_core::utils::expand_placeholders(
        dest,
        std::path::Path::new(""),
        zoi_core::types::Scope::User
    )
    .expect("a destination");
    std::fs::read_to_string(place).ok()
}

/// The packages that need the installed `abc`.
fn dependents() -> Vec<String> {
    let abc = installed("abc").expect("abc");
    let dir = zoi_resolver::local::get_package_dir(
        abc.scope,
        &abc.registry_handle,
        &abc.repo,
        &abc.name
    )
    .expect("its directory");
    zoi_resolver::local::get_dependents(&dir).expect("dependents")
}

/// A copy of the archive of `abc` at `version`, as somebody downloaded it.
fn downloaded(registry: &Registry, version: &str) -> String {
    let archive = registry.archive("abc", version);
    let file = registry
        .path()
        .with_file_name(archive.file_name().expect("name"));
    std::fs::copy(archive, &file).expect("copy");
    file.to_string_lossy().into_owned()
}

#[test]
fn asking_for_an_older_version_replaces_the_installed_one() {
    let registry = with_files_and_a_dependent();
    install(&["dep"]).expect("install");
    assert_eq!(records(), only("idx", "1.20"));
    install(&["abc@1.19"]).expect("downgrade");
    assert_eq!(records(), only("idx", "1.19"));
    assert_eq!(text_of(TOOL).as_deref(), Some("1.19"));
    assert_eq!(text_of(EXTRA).as_deref(), Some("1.19"));
    assert_eq!(dependents().len(), 1);

    // One that fits what was asked for stays, as without a version.
    registry.take_asked();
    install(&["abc@<1.20"]).expect("nothing to do");
    install(&["abc"]).expect("nothing to do");
    assert_eq!(records(), only("idx", "1.19"));
    assert_eq!(ending(&registry.take_asked(), ".zpa"), 0);

    install(&["abc@1.20"]).expect("upgrade");
    assert_eq!(records(), only("idx", "1.20"));
    assert_eq!(text_of(TOOL).as_deref(), Some("1.20"));
    assert_eq!(text_of(EXTRA), None);
}

/// The kernel of a file installed over that of the registry left two records.
#[test]
fn a_build_from_a_file_takes_the_place_of_the_registry_s() {
    let registry = with_files_and_a_dependent();
    install(&["dep"]).expect("install");
    let needing = dependents();
    assert_eq!(needing.len(), 1);

    let file = downloaded(&registry, "1.19");
    install(&[&file]).expect("downgrade");
    assert_eq!(records(), only("local", "1.19"));
    assert_eq!(text_of(TOOL).as_deref(), Some("1.19"));
    assert_eq!(text_of(EXTRA).as_deref(), Some("1.19"));
    assert_eq!(dependents(), needing);

    zoi::cmd::transaction::undo(None, false, true).expect("undo");
    assert_eq!(records(), only("idx", "1.20"));
    assert_eq!(text_of(TOOL).as_deref(), Some("1.20"));
    assert_eq!(text_of(EXTRA), None);
    assert_eq!(dependents(), needing);

    // And back to the registry's without an undo.
    install(&[&file]).expect("downgrade");
    install(&["abc@1.20"]).expect("upgrade");
    assert_eq!(records(), only("idx", "1.20"));
    assert_eq!(text_of(TOOL).as_deref(), Some("1.20"));
    assert_eq!(text_of(EXTRA), None);
    assert_eq!(dependents(), needing);
}

/// A registry where 1.19 of `abc` is installed, and 1.20 published with its
/// delta after `edit` changed it.
fn with_delta(edit: impl Fn(&Registry)) -> Registry {
    let registry = Registry::new();
    registry.release("abc", "1.19", Build::default());
    registry.index();
    install(&["abc"]).expect("install");
    registry.release("abc", "1.20", Build::default());
    registry.delta("abc", "1.19", "1.20");
    edit(&registry);
    registry.index();
    registry
}

/// Updates, which must ask the registry for `deltas` and `archives`.
#[track_caller]
fn update_takes(registry: &Registry, deltas: usize, archives: usize) {
    update(&[]).expect("update");
    assert_eq!(version_of("abc").as_deref(), Some("1.20"));
    let asked = registry.take_asked();
    let taken = (ending(&asked, ".zbundle"), ending(&asked, ".zpa"));
    assert_eq!(taken, (deltas, archives), "{asked:?}");
}

#[test]
fn the_archive_takes_the_place_of_a_delta_that_fails() {
    for signed_off in [false, true] {
        let registry = with_delta(|registry| {
            registry.damage("abc", "1.20", "zbundle", signed_off);
        });
        update_takes(&registry, 1, 1);
    }
    let registry = with_delta(|_| {});
    let path = registry.archive("abc", "1.20").with_extension("zbundle");
    std::fs::remove_file(path).expect("remove");
    update_takes(&registry, 1, 1);
}

#[test]
fn a_delta_that_cannot_be_applied_is_not_downloaded() {
    // It takes more memory than any PC has, or another zstd.
    for (key, value) in [("memory", 1_u64 << 60), ("zstd", 99999)] {
        if key == "memory" && zoi_core::memory::budget().is_none() {
            // Only known on Linux: elsewhere it is tried.
            continue;
        }
        let registry = with_delta(|_| {});
        registry.edit_index(|entry| {
            let deltas = entry
                .pointer_mut("/archives//deltas")
                .and_then(serde_json::Value::as_array_mut);
            for delta in deltas.into_iter().flatten() {
                if let Some(delta) = delta.as_object_mut() {
                    delta.insert(key.to_string(), value.into());
                }
            }
        });
        update_takes(&registry, 0, 1);
    }
}

/// Runs `zoi uninstall -y --scope user name`.
fn uninstall(name: &str) -> anyhow::Result<()> {
    zoi::cmd::uninstall::run(
        &[name.to_string()],
        Some(zoi::cli::InstallScope::User),
        false,
        false,
        false,
        true,
        false,
        None,
        false,
        false,
        false
    )
}

/// The version `zoi show --json` gives for `source`.
fn shown(source: &str) -> anyhow::Result<String> {
    let report = zoi::cmd::show::report(source, None)?;
    let version = report.pointer("/package/version").expect("a version");
    Ok(version.as_str().expect("text").to_string())
}

#[test]
fn a_version_there_is_none_of_is_an_error_with_another_installed() {
    let _registry = three_versions();
    install(&["abc@1.19"]).expect("install");
    for source in [
        "abc@999",
        "abc@999-1",
        "abc@1.17",
        "abc@>=2",
        "abc@nightly",
        "abc@@nightly"
    ] {
        for (command, result) in [
            ("install", install(&[source])),
            ("dry run", plan_install(&[source])),
            ("show", shown(source).map(|_| ()))
        ] {
            let (code, message) = told(result);
            assert_eq!(code, Some(Code::NotFound), "{command}: {message}");
            for offered in ["1.20", "1.19", "1.18"] {
                assert!(message.contains(offered), "{command}: {message}");
            }
        }
        // It says why itself, and goes on with the other packages.
        update(&[source]).expect_err(source);
        let (code, _) = told(uninstall(source));
        assert_eq!(code, Some(Code::NotInstalled), "{source}");
        assert_eq!(version_of("abc").as_deref(), Some("1.19"), "{source}");
    }
}

#[test]
fn offline_a_version_nobody_knows_is_not_said_to_be_missing_here() {
    let registry = Registry::new();
    registry.release("abc", "1.18", Build::default());
    registry.index();
    common::TestContextGuard::set_offline(true);
    let (code, message) = told(install(&["abc@999"]));
    assert_eq!(code, Some(Code::NotFound), "{message}");
    assert!(message.contains("No such version: abc 999"), "{message}");
    assert!(message.contains("1.18"), "{message}");
    assert!(message.contains("offline"), "{message}");
}

#[test]
fn another_version_that_is_asked_for_is_a_change() {
    let _registry = three_versions();
    install(&["abc@1.19"]).expect("install");
    for (source, version) in [
        ("abc@<1.19", "1.18"),
        ("abc@latest", "1.18"),
        ("abc@1.20", "1.20"),
        ("abc@>=1.18, <1.20", "1.19")
    ] {
        install(&[source]).expect("install");
        assert_eq!(version_of("abc").as_deref(), Some(version), "{source}");
    }
    for (source, version) in [
        ("abc@<1.20", "1.19-1"),
        ("abc@1.18-1", "1.18-1"),
        ("abc@>1", "1.20-1"),
        ("abc@stable", "1.20-1")
    ] {
        assert_eq!(shown(source).expect("shown"), version, "{source}");
    }
}

#[test]
fn the_default_channels_are_the_newest_version() {
    for source in ["abc@stable", "abc@latest", "abc@@stable"] {
        let _registry = three_versions();
        install(&[source]).expect("install");
        assert_eq!(version_of("abc").as_deref(), Some("1.20"), "{source}");
        assert_eq!(shown(source).expect("shown"), "1.20-1", "{source}");
    }
}

#[test]
fn an_update_goes_to_the_version_asked_for() {
    let _registry = three_versions();
    install(&["abc@1.18"]).expect("install");
    update(&["abc@<1.20"]).expect("update");
    assert_eq!(version_of("abc").as_deref(), Some("1.19"));
    // It never goes back.
    update(&["abc@1.18"]).expect("nothing to do");
    assert_eq!(version_of("abc").as_deref(), Some("1.19"));
    update(&["abc@1.20"]).expect("update");
    assert_eq!(version_of("abc").as_deref(), Some("1.20"));
    uninstall("abc@>=1.20").expect("uninstall");
}
