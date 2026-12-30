//! Integration tests for general package resolution logic.

use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::sync::{Arc, Mutex};

use tempfile::tempdir;
use zoi::pkg::{config, types};
use zoi_resolver::resolve;

mod common;

#[test]
fn test_parse_source_string_basic() {
    let req = resolve::parse_source_string("hello").expect("unwrap failed");
    assert_eq!(req.name, "hello");
    assert_eq!(req.repo, None);
    assert_eq!(req.handle, None);
    assert_eq!(req.version_spec, None);
}

#[test]
fn test_parse_source_string_repo() {
    let req = resolve::parse_source_string("@community/hello")
        .expect("unwrap failed");
    assert_eq!(req.name, "hello");
    assert_eq!(req.repo, Some("community".to_string()));
    assert_eq!(req.handle, None);
}

#[test]
fn test_parse_source_string_nested_repo() {
    // The name is the last component; the rest is the nested repository, as
    // installed manifests and lockfiles record it.
    let req =
        resolve::parse_source_string("#zoidberg@core/python/six:dev@1.17.0")
            .expect("unwrap failed");
    assert_eq!(req.name, "six");
    assert_eq!(req.repo, Some("core/python".to_string()));
    assert_eq!(req.sub_package, Some("dev".to_string()));
    assert_eq!(req.version_spec, Some("1.17.0".to_string()));

    // A package named like a nested repository stays a package.
    let req =
        resolve::parse_source_string("@core/python").expect("unwrap failed");
    assert_eq!(req.name, "python");
    assert_eq!(req.repo, Some("core".to_string()));
}

#[test]
fn test_parse_source_string_handle() {
    let req = resolve::parse_source_string("#zoidberg@core/hello")
        .expect("unwrap failed");
    assert_eq!(req.name, "hello");
    assert_eq!(req.repo, Some("core".to_string()));
    assert_eq!(req.handle, Some("zoidberg".to_string()));
}

#[test]
fn test_parse_source_string_version() {
    let req =
        resolve::parse_source_string("hello@1.2.3").expect("unwrap failed");
    assert_eq!(req.name, "hello");
    assert_eq!(req.version_spec, Some("1.2.3".to_string()));
}

#[test]
fn test_parse_source_string_subpackage() {
    let req =
        resolve::parse_source_string("linux:headers").expect("unwrap failed");
    assert_eq!(req.name, "linux");
    assert_eq!(req.sub_package, Some("headers".to_string()));
}

#[test]
fn test_parse_source_string_complex() {
    let req = resolve::parse_source_string("#my-reg@extra/pkg:sub@v2.0.0")
        .expect("unwrap failed");
    assert_eq!(req.handle, Some("my-reg".to_string()));
    assert_eq!(req.repo, Some("extra".to_string()));
    assert_eq!(req.name, "pkg");
    assert_eq!(req.sub_package, Some("sub".to_string()));
    assert_eq!(req.version_spec, Some("v2.0.0".to_string()));
}

#[test]
fn test_parse_source_string_local_file_with_relative_prefix() {
    let req =
        resolve::parse_source_string("./athas.pkg.lua").expect("unwrap failed");
    assert_eq!(req.name, "athas");
    assert_eq!(req.repo, None);
    assert_eq!(req.handle, None);
    assert_eq!(req.version_spec, None);
}

#[test]
fn test_parse_source_string_local_file_with_version_and_subpackage() {
    let req = resolve::parse_source_string("athas.pkg.lua:dev@1.2.3")
        .expect("unwrap failed");
    assert_eq!(req.name, "athas");
    assert_eq!(req.sub_package, Some("dev".to_string()));
    assert_eq!(req.version_spec, Some("1.2.3".to_string()));
}

#[test]
fn test_parse_source_string_nested_local_file_with_version() {
    let req = resolve::parse_source_string("tests/assets/test.pkg.lua@1.0.0")
        .expect("unwrap failed");
    assert_eq!(req.name, "test");
    assert_eq!(req.sub_package, None);
    assert_eq!(req.version_spec, Some("1.0.0".to_string()));
}

#[test]
fn test_resolve_requested_version_spec_local_channel_stable() {
    let version = resolve::resolve_requested_version_spec(
        "tests/assets/test_channels.pkg.lua@stable",
        None,
        true,
        true
    )
    .expect("unwrap failed");
    assert_eq!(version, Some("1.0.0".to_string()));
}

#[test]
fn test_resolve_requested_version_spec_local_channel_alpha() {
    let version = resolve::resolve_requested_version_spec(
        "tests/assets/test_channels.pkg.lua@alpha",
        None,
        true,
        true
    )
    .expect("unwrap failed");
    assert_eq!(version, Some("1.1.0-alpha".to_string()));
}

#[test]
fn test_resolve_package_defaults_deterministically_without_stable() {
    let (_, version, _, _, _, _, _) = resolve::resolve_package_and_version(
        "tests/assets/test_no_stable.pkg.lua",
        None,
        true,
        true
    )
    .expect("package should resolve");
    assert_eq!(version, "1.0.0-alpha".to_string());
}

#[test]
fn test_resolve_requested_version_spec_registry_channel_and_exact() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir should be created");
    let root = tmp.path().to_path_buf();
    let home = root.join("home");
    fs::create_dir_all(&home).expect("home should be created");

    let db_dir = root.join("db");
    ctx.set_env_var("HOME", &home);
    ctx.set_env_var("ZOI_DB_DIR", &db_dir);
    common::TestContextGuard::set_sysroot(root.clone());

    let cfg = types::Config {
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
    };
    config::write_user_config(&cfg).expect("config should write");

    // The resolver only treats a directory as a synced registry when it
    // carries a `repo.yaml`/`packages.json` marker at its root.
    let reg_root = db_dir.join("testreg");
    fs::create_dir_all(&reg_root).expect("reg dir should be created");
    fs::write(
        reg_root.join("repo.yaml"),
        "name: testreg\nhandle: testreg\n"
    )
    .expect("repo.yaml should write");

    let pkg_dir = db_dir
        .join("testreg")
        .join("core")
        .join("registry-channels");
    fs::create_dir_all(&pkg_dir).expect("pkg dir should be created");
    fs::write(
        pkg_dir.join("registry-channels.pkg.lua"),
        r#"metadata({
  name = "registry-channels",
  repo = "core",
  versions = {
    stable = "4.0.0",
    alpha = "4.1.0-alpha",
  },
  description = "Registry channel test",
  maintainer = { name = "Zoi", email = "zoi@example.com" },
  types = { "source" },
})"#
    )
    .expect("pkg.lua should write");

    let stable = resolve::resolve_requested_version_spec(
        "registry-channels@stable",
        None,
        true,
        true
    )
    .expect("stable should resolve");
    assert_eq!(stable, Some("4.0.0".to_string()));

    let alpha = resolve::resolve_requested_version_spec(
        "registry-channels@alpha",
        None,
        true,
        true
    )
    .expect("alpha should resolve");
    assert_eq!(alpha, Some("4.1.0-alpha".to_string()));

    let exact = resolve::resolve_requested_version_spec(
        "registry-channels@4.0.0",
        None,
        true,
        true
    )
    .expect("exact should resolve");
    assert_eq!(exact, Some("4.0.0".to_string()));
}

/// What a [`serve`]d server answers: path to body.
type Files = Arc<Mutex<HashMap<String, String>>>;

/// Serves `files`, as they are at the time of a request, over HTTP on a
/// background thread; `404` with a text for anything else. Returns the base
/// URL.
fn serve(files: &Files) -> String {
    let files = Arc::clone(files);
    let listener =
        std::net::TcpListener::bind("127.0.0.1:0").expect("bind a port");
    let address = listener.local_addr().expect("address");
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut reader =
                BufReader::new(stream.try_clone().expect("clone stream"));
            let mut request = String::new();
            if reader.read_line(&mut request).is_err() {
                continue;
            }
            let mut header = String::new();
            while reader.read_line(&mut header).is_ok()
                && !header.trim().is_empty()
            {
                header.clear();
            }
            let path = request.split_whitespace().nth(1).unwrap_or_default();
            let found = files.lock().expect("files").get(path).cloned();
            let (status, body) = match found {
                Some(body) => ("200 OK", body),
                None => ("404 Not Found", "no such page".to_string())
            };
            let _ = write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: \
                 close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    format!("http://{address}")
}

/// A recipe of `name` in `repo` at `version`, with more `fields`.
fn recipe(repo: &str, name: &str, version: &str, fields: &str) -> String {
    format!(
        r#"metadata({{
  name = "{name}",
  repo = "{repo}",
  version = "{version}",
  description = "{name}",
  maintainer = {{ name = "t", email = "t@example.com" }},
  types = {{ "source" }},
  {fields}
}})
"#
    )
}

/// Sets up a home below `root` with a synced registry that has the
/// repositories `core` and `extra` and these recipes (repository, name and
/// content).
fn registry(
    ctx: &mut common::TestContextGuard,
    root: &Path,
    recipes: &[(&str, &str, String)]
) {
    ctx.set_env_var("HOME", root.join("home"));
    ctx.set_env_var("ZOI_DB_DIR", root.join("db"));
    common::TestContextGuard::set_sysroot(root.to_path_buf());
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
        repos: vec!["core".to_string(), "extra".to_string()],
        ..Default::default()
    })
    .expect("config");
    let registry = root.join("db/testreg");
    for (repo, name, content) in recipes {
        let dir = registry.join(repo).join(name);
        fs::create_dir_all(&dir).expect("package dir");
        fs::write(dir.join(format!("{name}.pkg.lua")), content)
            .expect("recipe");
    }
    fs::write(
        registry.join("repo.yaml"),
        "name: testreg\nhandle: testreg\n"
    )
    .expect("repo.yaml");
}

/// The hash an `alt` URL ends in is checked.
#[test]
fn an_alt_url_with_another_hash_is_refused() {
    use sha2::Digest as _;

    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    ctx.set_env_var("HOME", tmp.path());
    common::TestContextGuard::set_sysroot(tmp.path().to_path_buf());
    common::TestContextGuard::set_offline(false);
    let content = recipe("core", "real", "1.0", "");
    let files: Files = Arc::default();
    files
        .lock()
        .expect("files")
        .insert("/real.pkg.lua".to_string(), content.clone());
    let url = format!("{}/real.pkg.lua", serve(&files));
    let local = tmp.path().join("local.pkg.lua");
    let resolve_with = |hash: &str| {
        let alt = format!(r#"alt = "{url}#sha256-{hash}","#);
        fs::write(&local, recipe("core", "local", "1.0", &alt))
            .expect("recipe");
        zoi_core::utils::invalidate_run_caches();
        resolve::resolve_source(
            local.to_str().expect("utf-8"),
            None,
            true,
            true
        )
    };

    let error = resolve_with(&"0".repeat(64)).expect_err("wrong hash");
    assert!(error.to_string().contains("Integrity"), "{error}");

    let hash = hex::encode(sha2::Sha256::digest(content.as_bytes()));
    let resolved = resolve_with(&hash).expect("right hash");
    assert_eq!(fs::read_to_string(resolved.path).expect("read"), content);
}

/// A recipe from a URL is downloaded again in the next run; offline, the
/// last copy is used.
#[test]
fn a_recipe_from_a_url_is_not_cached_beyond_the_run() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    ctx.set_env_var("HOME", tmp.path());
    common::TestContextGuard::set_sysroot(tmp.path().to_path_buf());
    common::TestContextGuard::set_offline(false);
    let files: Files = Arc::default();
    let url = format!("{}/x.pkg.lua", serve(&files));
    let publish = |version: &str| {
        files
            .lock()
            .expect("files")
            .insert("/x.pkg.lua".to_string(), recipe("core", "x", version, ""));
    };
    let resolved = || {
        let path = resolve::resolve_source(&url, None, true, true)
            .expect("resolves")
            .path;
        fs::read_to_string(path).expect("read")
    };

    publish("1.0");
    assert!(resolved().contains("1.0"));
    publish("2.0");
    assert!(resolved().contains("1.0"), "one run sees one recipe");
    zoi_core::utils::invalidate_run_caches();
    assert!(resolved().contains("2.0"));

    publish("3.0");
    zoi_core::utils::invalidate_run_caches();
    common::TestContextGuard::set_offline(true);
    assert!(resolved().contains("2.0"));
}

/// The text of an error page is not a version.
#[test]
fn an_error_page_is_not_a_version() {
    let _ctx = common::TestContextGuard::acquire();
    common::TestContextGuard::set_offline(false);
    let url = format!("{}/version", serve(&Files::default()));
    let error = resolve::get_default_version(
        &types::Package {
            version: Some(url.clone()),
            ..Default::default()
        },
        None
    )
    .expect_err("404");
    assert!(error.to_string().contains("404"), "{error}");
    let error =
        resolve::resolve_version_from_url(&url, "stable").expect_err("404");
    assert!(error.to_string().contains("404"), "{error}");
}

/// A recipe that cannot be read is reported, and no provider of its name is
/// used instead.
#[test]
fn a_broken_recipe_is_reported_instead_of_a_provider() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    registry(
        &mut ctx,
        tmp.path(),
        &[
            ("core", "foo", "metadata({".to_string()),
            (
                "core",
                "other",
                recipe("core", "other", "1.0", r#"provides = { "foo" },"#)
            )
        ]
    );
    let error = resolve::resolve_source("foo", None, true, true)
        .expect_err("the recipe is broken");
    assert!(error.to_string().contains("foo.pkg.lua"), "{error}");
}

/// What a package provides is found whatever its capitals.
#[test]
fn a_provided_name_with_capitals_is_found() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    registry(
        &mut ctx,
        tmp.path(),
        &[(
            "core",
            "mesa",
            recipe("core", "mesa", "1.0", r#"provides = { "libGL.so" },"#)
        )]
    );
    let resolved = resolve::resolve_source("libGL.so", None, true, true)
        .expect("a provider");
    assert!(resolved.path.ends_with("mesa.pkg.lua"));
}

/// With `--yes`, a name in two repositories is an error naming both, not a
/// prompt.
#[test]
fn several_matches_with_yes_are_an_error_naming_them() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    registry(
        &mut ctx,
        tmp.path(),
        &[
            ("core", "foo", recipe("core", "foo", "1.0", "")),
            ("extra", "foo", recipe("extra", "foo", "1.0", ""))
        ]
    );
    let error = resolve::resolve_source("foo", None, false, true)
        .expect_err("two packages")
        .to_string();
    assert!(error.contains("@core/foo, @extra/foo"), "{error}");
    // Only a person can be asked to be exact, not a dependency.
    let resolved = resolve_dependency("foo", &[]);
    assert_eq!(resolved.moved_to.as_deref(), Some("@core/foo"));
    resolve::resolve_source("@extra/foo", None, true, true)
        .expect("the exact ID");
}

/// Resolves `source` as a dependency, in a transaction with `with`.
fn resolve_dependency(source: &str, with: &[&str]) -> resolve::ResolvedSource {
    let with: Vec<String> = with.iter().map(ToString::to_string).collect();
    resolve::resolve_source_for(
        source,
        resolve::Asked {
            dependency: true,
            with: &resolve::requested_packages(&with)
        },
        None,
        true,
        true
    )
    .expect("resolves")
}

/// Records the package `name` of `repo` as installed.
fn mark_installed(repo: &str, name: &str) {
    let manifest: types::InstallManifest =
        serde_json::from_value(serde_json::json!({
            "name": name,
            "version": "1.0",
            "revision": "1",
            "repo": repo,
            "registry_handle": "testreg",
            "package_type": "package",
            "reason": "Direct",
            "scope": "user",
            "installed_dependencies": []
        }))
        .expect("manifest");
    zoi::pkg::local::write_manifest(&manifest).expect("installed");
}

/// Among several providers of a name, the order is: installed, in the same
/// transaction, with that very name, the registry's order of repositories,
/// the package's name.
#[test]
fn providers_are_taken_in_a_fixed_order() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let provides = r#"provides = { "sql" },"#;
    let entry = |repo: &'static str, name: &'static str| {
        (repo, name, recipe(repo, name, "1.0", provides))
    };
    registry(
        &mut ctx,
        tmp.path(),
        &[
            entry("extra", "aaa"),
            entry("core", "beta"),
            entry("core", "gamma"),
            entry("extra", "delta")
        ]
    );
    // The registry lists `core` first, the user's configuration does not
    // matter.
    fs::write(
        tmp.path().join("db/testreg/repo.yaml"),
        "name: testreg\nhandle: testreg\ndescription: test\nrepos:\n  - { \
         name: core, type: official, active: true }\n  - { name: extra, type: \
         official, active: true }\n"
    )
    .expect("repo.yaml");

    // Typed or needed, it does not fail, and the result is an exact ID.
    let typed = resolve::resolve_source("sql", None, true, true)
        .expect("a virtual name is not ambiguous");
    assert_eq!(typed.moved_to.as_deref(), Some("@core/beta"));
    let choice = resolve_dependency("sql", &[]).choice.expect("a choice");
    assert_eq!(choice.chosen, "@core/beta");
    assert_eq!(choice.others, ["@core/gamma", "@extra/aaa", "@extra/delta"]);
    assert!(!choice.picked);

    let chosen = |with: &[&str]| resolve_dependency("sql", with).moved_to;
    assert_eq!(chosen(&["@extra/delta"]).as_deref(), Some("@extra/delta"));
    assert_eq!(chosen(&["@core/other"]).as_deref(), Some("@core/beta"));

    mark_installed("core", "gamma");
    assert_eq!(chosen(&["@extra/delta"]).as_deref(), Some("@core/gamma"));
}

/// A dependency on a plain name takes the package of that name, unless a
/// provider is installed or being installed.
#[test]
fn a_package_goes_before_the_providers_of_its_name() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    registry(
        &mut ctx,
        tmp.path(),
        &[
            ("extra", "sql", recipe("extra", "sql", "1.0", "")),
            (
                "core",
                "beta",
                recipe("core", "beta", "1.0", r#"provides = { "sql" },"#)
            )
        ]
    );
    let chosen = |source: &str, with: &[&str]| {
        let resolved = resolve_dependency(source, with);
        resolved
            .path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
    };
    assert_eq!(chosen("sql", &[]).as_deref(), Some("sql.pkg.lua"));
    let beta = Some("beta.pkg.lua");
    assert_eq!(chosen("sql", &["@core/beta"]).as_deref(), beta);
    mark_installed("core", "beta");
    assert_eq!(chosen("sql", &[]).as_deref(), beta);
    // An exact ID, a version and a typed name mean the package itself.
    assert_eq!(chosen("@extra/sql", &[]).as_deref(), Some("sql.pkg.lua"));
    assert_eq!(chosen("sql@>=1", &[]).as_deref(), Some("sql.pkg.lua"));
    let typed =
        resolve::resolve_source("sql", None, true, true).expect("the package");
    assert!(typed.path.ends_with("sql.pkg.lua"));
}

/// Names become directories: none may lead anywhere else.
#[test]
fn a_name_that_leaves_its_registry_is_refused() {
    for source in [
        "@main/../core/bash",
        "@../core/bash",
        "@main/./bash",
        "@main//bash",
        "@/main/bash",
        "@//bash",
        "@main/",
        "@main/..",
        "@main/.",
        "@main\\core/bash",
        "@main/ba\\sh",
        "@main/ba\0sh",
        "@main/ba\tsh",
        "@main/ba\nsh",
        "@main/bash:..",
        "@main/bash:.",
        "@main/bash:a\\b",
        "@main/bash@../../evil",
        "@main/bash@1\u{1b}[2J",
        "..",
        ".",
        "/etc/passwd",
        "../bash",
        "bash\0",
        "#..@main/bash",
        "#a/../b@main/bash",
        "#git@../x/bash",
        "#git@repo/../../bash",
        "#git@../x.pkg.lua"
    ] {
        let error = resolve::resolve_source(source, None, true, true)
            .expect_err(source);
        let message = format!("{error:#}");
        assert!(message.contains("Invalid package name"), "{message}");
        assert!(!message.contains(char::is_control), "{message:?}");
    }
    for source in [
        "@core/python/six",
        "gtk+",
        "#zoidberg@core/glibc:devel@>=2.44, <3",
        "#git:github.com/a/b@core/tool",
        "libGL.so",
        "a..b"
    ] {
        resolve::parse_source_string(source).expect(source);
    }
}
