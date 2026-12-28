//! Moved, renamed and retired packages: `replaces` entries with version
//! ranges, `sub_replaces`, and `obsolete.yaml`.

use std::collections::HashMap;
use std::fs;

use tempfile::tempdir;
use zoi::pkg::install::resolver::resolve_dependency_graph;
use zoi::pkg::{config, types};
use zoi_core::progress::Code;
use zoi_install::pubgrub::version_in_range;
use zoi_resolver::moved::{PackageMatcher, parse_obsolete, replaces_entries};

mod common;

#[test]
fn a_replaces_range_covers_the_versions_published_under_the_old_id() {
    let m = PackageMatcher::parse("@core/perl-error<=0.17031").expect("parses");
    let req = m.version_req.as_deref();
    assert!(version_in_range("0.17031", req));
    assert!(version_in_range("0.17029", req));
    assert!(
        !version_in_range("0.17032", req),
        "a later version under the old ID is a new package"
    );

    // Distribution-style versions Zoi orders.
    assert!(version_in_range("2026.11", Some("<=2026.11")));
    assert!(!version_in_range("2026.12", Some("<=2026.11")));
    assert!(version_in_range("10.6p2", Some(">=10.6")));
}

#[test]
fn an_entry_without_a_range_covers_every_version() {
    let m = PackageMatcher::parse("@core/perl-error").expect("parses");
    assert_eq!(m.version_req, None);
    assert!(version_in_range("0.1", m.version_req.as_deref()));
    assert!(version_in_range("99", m.version_req.as_deref()));
}

#[test]
fn an_entry_names_one_package_in_one_repository() {
    let m = PackageMatcher::parse("@core/perl-error<=0.17031").expect("parses");
    assert!(m.names("zoidberg", Some("core"), "perl-error", None));
    assert!(!m.names("zoidberg", Some("core/perl"), "perl-error", None));
    assert!(!m.names("zoidberg", Some("core"), "perl-mailtools", None));
}

#[test]
fn obsolete_entries_carry_a_reason_and_a_range() {
    let entries = parse_obsolete(
        "obsolete:\n  - package: \"@core/foo<=1.2\"\n    reason: gone\n"
    )
    .expect("parses");
    let e = entries.first().expect("one entry");
    assert!(e.matcher.names("zoidberg", Some("core"), "foo", None));
    assert!(version_in_range("1.2", e.matcher.version_req.as_deref()));
    assert!(!version_in_range("1.3", e.matcher.version_req.as_deref()));
    assert_eq!(e.date, None);
}

#[test]
fn sub_replaces_moves_a_package_to_that_sub_package() {
    let pkg = types::Package {
        name: "lvm2".to_string(),
        repo: "core".to_string(),
        sub_packages: Some(vec![
            "main".to_string(),
            "device-mapper".to_string(),
        ]),
        replaces: Some(vec!["@core/device-mapper".to_string()]),
        sub_replaces: Some(HashMap::from([(
            "device-mapper".to_string(),
            vec!["@core/device-mapper<=2.03".to_string()]
        )])),
        ..Default::default()
    };

    let entries = replaces_entries(&pkg);
    let entry = entries
        .iter()
        .find(|e| {
            e.matcher
                .names("zoidberg", Some("core"), "device-mapper", None)
        })
        .expect("an entry names it");
    assert_eq!(
        entry.new_sub(None),
        Some("device-mapper"),
        "`sub_replaces` comes before `replaces`"
    );
    let whole = entries.last().expect("the `replaces` entry");
    assert_eq!(whole.new_sub(None), None);
    assert_eq!(whole.new_sub(Some("debug")), Some("debug"));

    // The sub-package takes over the files of what it replaces; the others
    // keep the package-wide entries.
    assert_eq!(
        pkg.replaces_for(Some("device-mapper")),
        ["@core/device-mapper<=2.03"]
    );
    assert_eq!(pkg.replaces_for(None), ["@core/device-mapper"]);

    // The package itself was renamed as well: that counts for all of them.
    let mut renamed = pkg;
    let old_name = "@core/lvm<=2.03".to_string();
    renamed.replaces.get_or_insert_default().push(old_name);
    let of_mapper = ["@core/device-mapper<=2.03", "@core/lvm<=2.03"];
    assert_eq!(renamed.replaces_for(Some("device-mapper")), of_mapper);
    renamed.apply_sub_package(Some("device-mapper"));
    assert_eq!(renamed.replaces, Some(of_mapper.map(String::from).to_vec()));
    assert_eq!(renamed.replaces_for(Some("device-mapper")), of_mapper);
}

#[test]
fn an_old_id_resolves_to_the_sub_package_that_replaces_it() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let root = tmp.path().to_path_buf();
    let home = root.join("home");
    let db_dir = root.join("db");
    fs::create_dir_all(&home).expect("home");
    ctx.set_env_var("HOME", &home);
    ctx.set_env_var("ZOI_DB_DIR", &db_dir);
    common::TestContextGuard::set_sysroot(root.clone());
    config::write_user_config(&types::Config {
        default_registry: Some(types::Registry {
            handle: "testreg".to_string(),
            url: "https://example.invalid/testreg.git".to_string(),
            name: None,
            description: None,
            advisory_prefix: None,
            authorities: None,
            signing_keys: None
        }),
        repos: vec!["core".to_string()],
        ..Default::default()
    })
    .expect("config");
    let registry = db_dir.join("testreg");
    let add = |name: &str, fields: &str, rest: &str| {
        let dir = registry.join("core").join(name);
        fs::create_dir_all(&dir).expect("package dir");
        fs::write(
            dir.join(format!("{name}.pkg.lua")),
            format!(
                r#"metadata({{
  name = "{name}",
  repo = "core",
  version = "1.0.0",
  description = "{name}",
  maintainer = {{ name = "t", email = "t@example.com" }},
  types = {{ "source" }},
  {fields}
}})
{rest}
"#
            )
        )
        .expect("recipe");
    };
    add(
        "lvm2",
        r#"sub_packages = { "main", "device-mapper" },
  main_subs = { "main" },
  sub_replaces = { ["device-mapper"] = { "@core/device-mapper" } },"#,
        ""
    );
    // One recipe still names the old ID, the other the new one.
    add(
        "old-user",
        "",
        r#"dependencies({ runtime = { "zoi:@core/device-mapper" } })"#
    );
    add(
        "new-user",
        "",
        r#"dependencies({ runtime = { "zoi:@core/lvm2:device-mapper" } })"#
    );
    // What needs a package nobody has, and one that cannot be looked up.
    add(
        "broken",
        "",
        r#"dependencies({ runtime = { "zoi:@core/nowhere" } })"#
    );
    add(
        "unsynced",
        "",
        r#"dependencies({ runtime = { "zoi:#elsewhere@core/lvm2" } })"#
    );
    fs::write(
        registry.join("repo.yaml"),
        "name: testreg\nhandle: testreg\n"
    )
    .expect("repo.yaml");

    // zoios-installer leaves out what cannot be installed, and only that.
    let code = |source: &str| {
        let error = resolve_dependency_graph(
            &[source.to_string()],
            Some(types::Scope::User),
            false,
            true,
            false,
            None,
            true,
            None
        )
        .map(|_| ())
        .expect_err(source);
        (Code::of(&error), format!("{error:#}"))
    };
    for (source, expected) in [
        ("@core/nowhere", Some(Code::NotFound)),
        ("@core/lvm2:nowhere", Some(Code::NotFound)),
        ("@core/broken", Some(Code::Dependencies)),
        ("@core/unsynced", None)
    ] {
        let (code, error) = code(source);
        assert_eq!(code, expected, "{source}: {error}");
    }

    let lvm2_subs = |sources: &[&str]| -> Vec<Option<String>> {
        let sources: Vec<String> =
            sources.iter().map(ToString::to_string).collect();
        let (graph, _) = resolve_dependency_graph(
            &sources,
            Some(types::Scope::User),
            false,
            true,
            false,
            None,
            true,
            None
        )
        .expect("resolves");
        graph
            .nodes
            .values()
            .filter(|n| n.pkg.name == "lvm2")
            .map(|n| n.sub_package.clone())
            .collect()
    };
    let moved = vec![Some("device-mapper".to_string())];
    assert_eq!(lvm2_subs(&["@core/device-mapper"]), moved);
    assert_eq!(lvm2_subs(&["@core/old-user", "@core/new-user"]), moved);
}

/// The last sync's index tells which recipes replace others; without one
/// they are found by reading the recipes.
#[test]
fn replacing_recipes_come_from_the_index_when_there_is_one() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    ctx.set_env_var("HOME", tmp.path().join("home"));
    ctx.set_env_var("XDG_CACHE_HOME", tmp.path().join("cache"));
    ctx.set_env_var("ZOI_DB_DIR", tmp.path());
    let registry = tmp.path().join("testreg");
    for name in ["first", "second"] {
        let dir = registry.join("core").join(name);
        fs::create_dir_all(&dir).expect("package dir");
        fs::write(
            dir.join(format!("{name}.pkg.lua")),
            format!(
                r#"metadata({{
  name = "{name}",
  repo = "core",
  version = "1.0.0",
  description = "{name}",
  maintainer = {{ name = "t", email = "t@example.com" }},
  types = {{ "source" }},
  replaces = {{ "@core/old-{name}" }}
}})
"#
            )
        )
        .expect("recipe");
    }
    let replacing = || -> Vec<String> {
        let mut names: Vec<String> =
            zoi_resolver::moved::replacing_packages(&registry)
                .into_iter()
                .map(|(pkg, ..)| pkg.name)
                .collect();
        names.sort();
        names
    };
    assert_eq!(replacing(), ["first", "second"], "no database");

    let conn = zoi_db::open_connection("testreg").expect("open db");
    assert_eq!(replacing(), ["first", "second"], "nothing indexed");

    let entry =
        |path: &str, package: &types::Package| zoi_db::IndexCacheEntry {
            path: path.to_string(),
            fingerprint: String::new(),
            package_json: serde_json::to_string(package).expect("json"),
            files: None,
            sizes: None,
            hash: None,
            name: None,
            subs: Vec::new(),
            complete: true,
            fetched_at: 0
        };
    let plain = types::Package {
        name: "first".to_string(),
        description: "replaces nothing".to_string(),
        ..Default::default()
    };
    let replaces = types::Package {
        name: "second".to_string(),
        replaces: Some(vec!["@core/old-second".to_string()]),
        ..Default::default()
    };
    zoi_db::store_index_cache(
        &conn,
        &[
            entry("core/first/first.pkg.lua", &plain),
            entry("core/second/second.pkg.lua", &replaces),
            entry("../outside/outside.pkg.lua", &replaces)
        ]
    )
    .expect("store");
    assert_eq!(replacing(), ["second"]);
}
