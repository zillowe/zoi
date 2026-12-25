//! Tests for project configuration deserialization and management.

use std::fs;
use std::path::Path;
use std::process::Command;

use tempfile::tempdir;
use zoi::pkg::repo_install::RepoWorkspace;
use zoi::project::{config, lua_config};

mod common;

#[test]
fn test_deserialize_project_config_basic() {
    let yaml = r"
name: my-test-project
config:
  local: true
pkgs:
  - eza
  - bat
";
    let cfg: config::ProjectConfig =
        serde_yaml::from_str(yaml).expect("unwrap failed");
    assert_eq!(cfg.name, "my-test-project");
    assert!(cfg.config.local);
    assert_eq!(cfg.pkgs.len(), 2);
    assert!(cfg.pkgs.contains(&"eza".to_string()));
}

#[test]
fn test_deserialize_project_config_versioned_pkgs() {
    let yaml = r#"
name: versioned-project
pkgs:
  - fzf: "0.44.1"
  - fd: "8.7.0"
"#;
    let cfg: config::ProjectConfig =
        serde_yaml::from_str(yaml).expect("unwrap failed");
    assert!(
        cfg.pkgs.contains(&"fzf@0.44.1".to_string())
            || cfg.pkgs.contains(&"fzf: 0.44.1".to_string())
    );
}

#[test]
fn test_load_unified_zoi_lua_declarations() {
    let temp = tempdir().expect("tempdir should be created");
    let path = temp.path().join("zoi.lua");
    fs::write(
        &path,
        r#"
project({ name = "unified" })
imports({
    base = { repo = "zillowe/base", rev = "main" },
})
packages({ "@core/hello" })
package({
    main = "./hello.pkg.lua",
    packages = { extra = "./extra.pkg.lua" },
})
tasks({ { cmd = "build", run = "cargo build" } })
"#
    )
    .expect("zoi.lua should be written");

    let config =
        lua_config::load_zoi_lua(&path, &std::collections::HashMap::new())
            .expect("zoi.lua should load");
    let exports = config
        .package_export
        .expect("package export should be parsed");
    let base_import = config
        .imports
        .get("base")
        .expect("base import should exist");
    let extra_export = exports
        .packages
        .get("extra")
        .expect("extra export should exist");

    assert_eq!(config.name, "unified");
    assert_eq!(base_import.repo, "zillowe/base");
    assert_eq!(base_import.rev.as_deref(), Some("main"));
    assert_eq!(exports.main.as_deref(), Some("./hello.pkg.lua"));
    assert_eq!(extra_export, "./extra.pkg.lua");
}

#[test]
fn test_repo_zoi_lua_accepts_package_only_manifest() {
    let temp = tempdir().expect("tempdir should be created");
    let path = temp.path().join("zoi.lua");
    fs::write(&path, "package('./hello.pkg.lua')\n")
        .expect("zoi.lua should be written");

    let (imports, exports) =
        lua_config::load_repo_zoi_lua(&path).expect("repo zoi.lua should load");
    let exports = exports.expect("package export should exist");

    assert_eq!(imports.len(), 0, "expected no imports, got {imports:?}");
    assert_eq!(exports.main.as_deref(), Some("./hello.pkg.lua"));
}

fn initialize_repository(path: &Path) {
    for (args, directory) in [
        (vec!["init"], path),
        (vec!["config", "user.email", "test@example.com"], path),
        (vec!["config", "user.name", "Test"], path),
        (vec!["config", "commit.gpgsign", "false"], path),
        (vec!["add", "."], path),
        (vec!["commit", "-m", "fixture"], path)
    ] {
        let status = Command::new("git")
            .args(args)
            .current_dir(directory)
            .status()
            .expect("git should run");
        assert!(status.success());
    }
}

#[test]
fn test_repo_workspace_clones_and_selects_package_export() {
    let temp = tempdir().expect("tempdir should be created");
    let repository = temp.path().join("repository");
    std::fs::create_dir_all(repository.join("packages/hello"))
        .expect("package directory should be created");
    fs::write(
        repository.join("zoi.lua"),
        "package({ main = './packages/hello', packages = { extra = \
         './extra.pkg.lua' } })"
    )
    .expect("zoi.lua should be written");
    fs::write(
        repository.join("packages/hello/hello.pkg.lua"),
        "metadata({ name = 'hello', repo = 'community', version = '1.0.0', \
         description = 'Hello', maintainer = { name = 'Test', email = \
         'test@example.com' }, types = { 'source' } })"
    )
    .expect("package definition should be written");
    fs::write(
        repository.join("extra.pkg.lua"),
        "metadata({ name = 'extra', repo = 'community', version = '1.0.0', \
         description = 'Extra', maintainer = { name = 'Test', email = \
         'test@example.com' }, types = { 'source' } })"
    )
    .expect("package definition should be written");
    initialize_repository(&repository);

    let spec = format!("{}#extra", common::file_url(&repository));
    let workspace =
        RepoWorkspace::prepare(&spec).expect("repository should clone");

    let source = workspace
        .sources()
        .first()
        .expect("selected source should exist");
    assert_eq!(workspace.sources().len(), 1);
    assert!(source.ends_with("extra.pkg.lua"));
    assert_eq!(workspace.revision().len(), 40);
}

#[test]
fn test_repo_workspace_resolves_imported_package() {
    let temp = tempdir().expect("tempdir should be created");
    let imported = temp.path().join("imported");
    std::fs::create_dir_all(&imported)
        .expect("import directory should be created");
    fs::write(
        imported.join("zoi.lua"),
        "package({ main = './hello.pkg.lua', packages = { hello = \
         './hello.pkg.lua' } })"
    )
    .expect("imported zoi.lua should be written");
    fs::write(
        imported.join("hello.pkg.lua"),
        "metadata({ name = 'imported-hello', repo = 'community', version = \
         '1.0.0', description = 'Hello', maintainer = { name = 'Test', email \
         = 'test@example.com' }, types = { 'source' } })"
    )
    .expect("imported package should be written");
    initialize_repository(&imported);

    let repository = temp.path().join("repository");
    std::fs::create_dir_all(&repository).expect("repository should be created");
    fs::write(
        repository.join("zoi.lua"),
        format!(
            "imports({{ base = {{ repo = '{}' }} }}) package('base:hello')",
            common::file_url(&imported)
        )
    )
    .expect("zoi.lua should be written");
    initialize_repository(&repository);

    let workspace = RepoWorkspace::prepare(&common::file_url(&repository))
        .expect("repository and import should clone");

    let source = workspace
        .sources()
        .first()
        .expect("imported source should exist");
    assert!(source.ends_with("hello.pkg.lua"));
    assert!(source.contains("zoi-repo-import-"));
}

#[test]
fn test_project_imports_materialize_under_zoi_directory() {
    let temp = tempdir().expect("tempdir should be created");
    let imported = temp.path().join("imported");
    std::fs::create_dir_all(&imported)
        .expect("import directory should be created");
    fs::write(
        imported.join("zoi.lua"),
        "package({ main = './hello.pkg.lua', packages = { hello = \
         './hello.pkg.lua' } })"
    )
    .expect("imported zoi.lua should be written");
    fs::write(
        imported.join("hello.pkg.lua"),
        "metadata({ name = 'project-import', repo = 'community', version = \
         '1.0.0', description = 'Hello', maintainer = { name = 'Test', email \
         = 'test@example.com' }, types = { 'source' } })"
    )
    .expect("imported package should be written");
    initialize_repository(&imported);

    let project = temp.path().join("project");
    std::fs::create_dir_all(&project).expect("project should be created");
    let manifest = project.join("zoi.lua");
    fs::write(
        &manifest,
        format!(
            "project({{ name = 'test' }})\nimports({{ base = {{ repo = '{}' \
             }} }})\npackages({{ 'base:hello' }})\n",
            common::file_url(&imported)
        )
    )
    .expect("project zoi.lua should be written");

    let mut config =
        lua_config::load_zoi_lua(&manifest, &std::collections::HashMap::new())
            .expect("project config should load");
    let imports = zoi::project::imports::resolve(&mut config, &project)
        .expect("project import should resolve");

    let import = imports.get("base").expect("base import should exist");
    let package = config.pkgs.first().expect("package should exist");
    assert_eq!(import.resolved_revision.len(), 40);
    assert!(package.ends_with("hello.pkg.lua"));
    let package = zoi_core::utils::with_forward_slashes(package);
    assert!(package.contains(".zoi/imports/base"));
}

fn write_package_definition(path: &Path, name: &str) {
    fs::write(
        path,
        format!(
            "metadata({{ name = '{name}', repo = 'community', version = \
             '1.0.0', description = 'Hello', maintainer = {{ name = 'Test', \
             email = 'test@example.com' }}, types = {{ 'source' }} }})"
        )
    )
    .expect("package definition should be written");
}

#[test]
fn test_project_imports_resolve_nested_imports() {
    let temp = tempdir().expect("tempdir should be created");
    let leaf = temp.path().join("leaf");
    std::fs::create_dir_all(&leaf).expect("leaf directory should be created");
    fs::write(
        leaf.join("zoi.lua"),
        "package({ main = './hello.pkg.lua', packages = { hello = \
         './hello.pkg.lua' } })"
    )
    .expect("leaf zoi.lua should be written");
    write_package_definition(&leaf.join("hello.pkg.lua"), "nested-hello");
    initialize_repository(&leaf);

    let parent = temp.path().join("parent");
    std::fs::create_dir_all(&parent)
        .expect("parent directory should be created");
    fs::write(
        parent.join("zoi.lua"),
        format!(
            "imports({{ leaf = {{ repo = '{}' }} }})\npackage({{ main = \
             'leaf:hello' }})",
            common::file_url(&leaf)
        )
    )
    .expect("parent zoi.lua should be written");
    write_package_definition(&parent.join("unused.pkg.lua"), "parent-unused");
    initialize_repository(&parent);

    let project = temp.path().join("project");
    std::fs::create_dir_all(&project).expect("project should be created");
    let manifest = project.join("zoi.lua");
    fs::write(
        &manifest,
        format!(
            "project({{ name = 'nested' }})\nimports({{ base = {{ repo = '{}' \
             }} }})\npackages({{ 'base:main' }})\n",
            common::file_url(&parent)
        )
    )
    .expect("project zoi.lua should be written");

    let mut config =
        lua_config::load_zoi_lua(&manifest, &std::collections::HashMap::new())
            .expect("project config should load");
    let imports = zoi::project::imports::resolve(&mut config, &project)
        .expect("nested import should resolve");

    let nested = imports
        .get("base/leaf")
        .expect("nested import should be locked");
    assert_eq!(nested.resolved_revision.len(), 40);
    assert!(nested.manifest_hash.starts_with("sha512-"));
    assert!(
        nested
            .exports
            .get("hello")
            .is_some_and(|path| path.ends_with("hello.pkg.lua"))
    );

    let parent_import =
        imports.get("base").expect("parent import should exist");
    let main = parent_import
        .exports
        .get("main")
        .expect("parent main export should exist");
    assert!(main.ends_with("hello.pkg.lua"));
    assert!(main.contains("imports/base/.zoi/imports/leaf"));
    assert!(
        project
            .join(".zoi/imports/base/.zoi/imports/leaf/hello.pkg.lua")
            .is_file()
    );

    let package = config.pkgs.first().expect("package should exist");
    assert!(package.ends_with("hello.pkg.lua"));
    let package = zoi_core::utils::with_forward_slashes(package);
    assert!(package.contains("imports/base/.zoi/imports/leaf"));
}

#[test]
fn test_project_imports_reject_cycles() {
    let temp = tempdir().expect("tempdir should be created");
    let first = temp.path().join("first");
    let second = temp.path().join("second");
    std::fs::create_dir_all(&first).expect("first directory should be created");
    std::fs::create_dir_all(&second)
        .expect("second directory should be created");
    write_package_definition(&first.join("hello.pkg.lua"), "first-hello");
    write_package_definition(&second.join("hello.pkg.lua"), "second-hello");

    // `first` imports `second` and `second` imports `first`, so resolving the
    // top-level import must detect the cycle before cloning forever.
    fs::write(
        first.join("zoi.lua"),
        format!(
            "imports({{ second = {{ repo = '{}' }} \
             }})\npackage('./hello.pkg.lua')",
            common::file_url(&second)
        )
    )
    .expect("first zoi.lua should be written");
    initialize_repository(&first);
    fs::write(
        second.join("zoi.lua"),
        format!(
            "imports({{ first = {{ repo = '{}' }} \
             }})\npackage('./hello.pkg.lua')",
            common::file_url(&first)
        )
    )
    .expect("second zoi.lua should be written");
    initialize_repository(&second);

    let project = temp.path().join("project");
    std::fs::create_dir_all(&project).expect("project should be created");
    let manifest = project.join("zoi.lua");
    fs::write(
        &manifest,
        format!(
            "project({{ name = 'cycle' }})\nimports({{ first = {{ repo = '{}' \
             }} }})\n",
            common::file_url(&first)
        )
    )
    .expect("project zoi.lua should be written");

    let mut config =
        lua_config::load_zoi_lua(&manifest, &std::collections::HashMap::new())
            .expect("project config should load");
    let error = zoi::project::imports::resolve(&mut config, &project)
        .expect_err("cyclic imports should be rejected");

    assert!(
        error.to_string().contains("Import cycle detected"),
        "unexpected error: {error}"
    );
}

/// Runs git in `dir`.
#[cfg(unix)]
fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .args(["-c", "tag.gpgsign=false"])
        .args(args)
        .current_dir(dir)
        .status()
        .expect("git should run");
    assert!(status.success(), "git {args:?}");
}

/// Resolves the imports of a `zoi.lua` that declares `imports` in `project`.
#[cfg(unix)]
fn resolve_imports(
    project: &Path,
    imports: &str
) -> anyhow::Result<
    std::collections::BTreeMap<String, zoi::pkg::types::LockImportV2>
> {
    let manifest = project.join("zoi.lua");
    fs::write(
        &manifest,
        format!("project({{ name = 't' }})\nimports({{ {imports} }})\n")
    )?;
    let mut config =
        lua_config::load_zoi_lua(&manifest, &std::collections::HashMap::new())?;
    zoi::project::imports::resolve(&mut config, project)
}

/// `rev` names a branch, a tag or a commit.
#[cfg(unix)]
#[test]
fn test_project_imports_check_out_branches_tags_and_commits() {
    let temp = tempdir().expect("tempdir should be created");
    let repository = temp.path().join("repository");
    fs::create_dir_all(&repository).expect("repository");
    fs::write(repository.join("zoi.lua"), "package('./a.pkg.lua')\n")
        .expect("zoi.lua");
    write_package_definition(&repository.join("a.pkg.lua"), "a");
    initialize_repository(&repository);
    git(&repository, &["tag", "v1.0"]);
    git(&repository, &["checkout", "-b", "develop"]);
    fs::write(repository.join("on-develop"), "").expect("file");
    git(&repository, &["add", "."]);
    git(&repository, &["commit", "-m", "develop"]);
    git(&repository, &["checkout", "-"]);

    let project = temp.path().join("project");
    fs::create_dir_all(&project).expect("project");
    let on_develop = project.join(".zoi/imports/base/on-develop");
    let import = |rev: &str| {
        let resolved = resolve_imports(
            &project,
            &format!(
                "base = {{ repo = '{}', rev = '{rev}' }}",
                repository.display()
            )
        )
        .expect("import should resolve");
        resolved
            .get("base")
            .expect("import should be locked")
            .resolved_revision
            .clone()
    };
    let commit = import("develop");
    assert!(on_develop.exists());
    import("v1.0");
    assert!(!on_develop.exists());
    assert_eq!(import(&commit), commit);
    assert!(on_develop.exists());

    // A failed import leaves the clone that is there.
    resolve_imports(
        &project,
        &format!(
            "base = {{ repo = '{}' }}",
            temp.path().join("missing").display()
        )
    )
    .expect_err("there is no such repository");
    assert!(on_develop.exists());
}

/// An imported repository that has `.zoi/imports` as a link cannot make Zoi
/// replace a directory elsewhere.
#[cfg(unix)]
#[test]
fn test_project_imports_do_not_follow_a_committed_link() {
    let temp = tempdir().expect("tempdir should be created");
    let other = temp.path().join("other");
    fs::create_dir_all(&other).expect("other");
    fs::write(other.join("zoi.lua"), "package('./a.pkg.lua')\n")
        .expect("zoi.lua");
    write_package_definition(&other.join("a.pkg.lua"), "a");
    initialize_repository(&other);

    let repository = temp.path().join("repository");
    fs::create_dir_all(repository.join(".zoi")).expect("repository");
    fs::write(
        repository.join("zoi.lua"),
        format!(
            "imports({{ src = {{ repo = '{}' }} }})\npackage('./a.pkg.lua')\n",
            other.display()
        )
    )
    .expect("zoi.lua");
    write_package_definition(&repository.join("a.pkg.lua"), "a");
    std::os::unix::fs::symlink("../../../..", repository.join(".zoi/imports"))
        .expect("link");
    initialize_repository(&repository);

    let project = temp.path().join("project");
    fs::create_dir_all(project.join("src")).expect("project");
    fs::write(project.join("src/main.c"), "precious").expect("source");
    let error = resolve_imports(
        &project,
        &format!("base = {{ repo = '{}' }}", repository.display())
    )
    .expect_err("the link must be refused");
    assert!(error.to_string().contains("it is a link"), "{error}");
    assert!(project.join("src/main.c").exists());
}

/// The names of a cloned repository's imports are not used as paths, and
/// two repositories may use the same one.
#[cfg(unix)]
#[test]
fn test_repo_workspace_import_names_are_not_paths() {
    let temp = tempdir().expect("tempdir should be created");
    let precious = temp.path().join("precious");
    fs::create_dir_all(&precious).expect("precious");
    fs::write(precious.join("file"), "").expect("file");
    let add = |name: &str, manifest: &str| {
        let path = temp.path().join(name);
        fs::create_dir_all(&path).expect("repository");
        fs::write(path.join("zoi.lua"), manifest).expect("zoi.lua");
        write_package_definition(&path.join("a.pkg.lua"), "a");
        initialize_repository(&path);
        path
    };
    let leaf = add("leaf", "package('./a.pkg.lua')");
    let middle = add(
        "middle",
        &format!(
            "imports({{ common = {{ repo = '{}' }} }}) package('common:main')",
            leaf.display()
        )
    );
    let top = add(
        "top",
        &format!(
            "imports({{ common = {{ repo = '{}' }} }}) package('common:main')",
            middle.display()
        )
    );
    RepoWorkspace::prepare(&common::file_url(&top))
        .expect("the same name twice is fine");

    let evil = add(
        "evil",
        &format!(
            "imports({{ ['{}'] = {{ repo = '{}' }} }}) package('{}:main')",
            precious.display(),
            leaf.display(),
            precious.display()
        )
    );
    RepoWorkspace::prepare(&common::file_url(&evil))
        .expect("the name is only a name");
    assert!(precious.join("file").exists());
}

/// Someone else's `zoi.lua` cannot read the user's environment.
#[test]
fn test_repo_zoi_lua_has_an_empty_env() {
    let temp = tempdir().expect("tempdir should be created");
    let path = temp.path().join("zoi.lua");
    fs::write(
        &path,
        "if next(ENV) ~= nil then error('ENV is not empty') \
         end\npackage('./hello.pkg.lua')\n"
    )
    .expect("zoi.lua should be written");
    lua_config::load_repo_zoi_lua(&path).expect("ENV must be empty");
}

/// `zoi.lua` cannot load other files with Luau's `require`.
#[test]
fn test_zoi_lua_has_no_require() {
    let temp = tempdir().expect("tempdir should be created");
    fs::write(temp.path().join("other.luau"), "return {}").expect("module");
    let path = temp.path().join("zoi.lua");
    fs::write(&path, "require('./other')\nproject({ name = 'x' })\n")
        .expect("zoi.lua should be written");
    lua_config::load_zoi_lua(&path, &std::collections::HashMap::new())
        .expect_err("require must not be there");
}

/// The check for duplicate keys reads Lua as Lua does and leaves calls
/// without a literal table alone.
#[test]
fn test_zoi_lua_duplicate_check_accepts_valid_files() {
    let temp = tempdir().expect("tempdir should be created");
    let path = temp.path().join("zoi.lua");
    for body in [
        "local t = { a = { repo = 'x/y' } }\nimports(t)",
        "local p = './a.pkg.lua'\npackage(p)",
        "tasks({ { cmd = 'a', run = [=[ if [[ -f x ]]; then package ( ; fi \
         ]=] } })",
        "local s = `package ( {1}`"
    ] {
        fs::write(&path, format!("project({{ name = 'x' }})\n{body}\n"))
            .expect("zoi.lua should be written");
        lua_config::load_zoi_lua(&path, &std::collections::HashMap::new())
            .unwrap_or_else(|e| panic!("{body}: {e}"));
    }
}

/// The forms a repository can be given in.
#[test]
fn test_import_repository_forms() {
    use zoi::project::imports::repository_url;

    let url = |spec: &str| repository_url(spec).expect("supported form");
    assert_eq!(url("a/b"), "https://github.com/a/b.git");
    assert_eq!(url("gl:a/b"), "https://gitlab.com/a/b.git");
    assert_eq!(url("ssh://git@host/x.git"), "ssh://git@host/x.git");
    for spec in ["./base", "../base"] {
        let error = repository_url(spec).expect_err("relative path");
        assert!(error.to_string().contains("relative path"), "{error}");
    }
}

/// A dry run uses the clones that are there as they are, and leaves out what
/// needs a missing one.
#[cfg(unix)]
#[test]
fn test_present_imports_are_not_refreshed() {
    let temp = tempdir().expect("tempdir should be created");
    let repository = temp.path().join("repository");
    fs::create_dir_all(&repository).expect("repository");
    fs::write(repository.join("zoi.lua"), "package('./a.pkg.lua')\n")
        .expect("zoi.lua");
    write_package_definition(&repository.join("a.pkg.lua"), "a");
    initialize_repository(&repository);
    let project = temp.path().join("project");
    fs::create_dir_all(&project).expect("project");
    let manifest = project.join("zoi.lua");
    fs::write(
        &manifest,
        format!(
            "project({{ name = 't' }})\nimports({{ base = {{ repo = '{}' }} \
             }})\npackages({{ 'base:main', '@core/tool:cli' }})\n",
            repository.display()
        )
    )
    .expect("zoi.lua");
    let load = || {
        lua_config::load_zoi_lua(&manifest, &std::collections::HashMap::new())
            .expect("zoi.lua should load")
    };

    let mut config = load();
    let missing = zoi::project::imports::resolve_present(&mut config, &project)
        .expect("a missing import is no error");
    assert_eq!(missing, ["base"]);
    assert_eq!(config.pkgs, ["@core/tool:cli"]);
    assert!(!project.join(".zoi").exists());

    let locked =
        zoi::project::imports::resolve(&mut load(), &project).expect("resolve");
    fs::write(repository.join("new"), "").expect("file");
    git(&repository, &["add", "."]);
    git(&repository, &["commit", "-m", "new"]);
    let mut config = load();
    let missing = zoi::project::imports::resolve_present(&mut config, &project)
        .expect("the clone is there");
    assert!(missing.is_empty(), "{missing:?}");
    assert_eq!(config.pkgs.len(), 2);
    assert!(!project.join(".zoi/imports/base/new").exists());

    // The same for a lockfile.
    let mut lock = zoi::pkg::types::ZoiLockV2 {
        imports: locked,
        ..Default::default()
    };
    let package = |source: &str| zoi::project::lockfile::FrozenLockPackage {
        source: source.to_string(),
        revision: "1".to_string(),
        direct: true,
        chosen_options: Vec::new(),
        chosen_optionals: Vec::new(),
        dependencies: None,
        resolved_dependencies: Vec::new(),
        git_sha: None
    };
    let mut packages = vec![
        package(".zoi/imports/base/a.pkg.lua"),
        package("@core/tool"),
    ];
    let mut retain = |lock: &zoi::pkg::types::ZoiLockV2| {
        let missing = zoi::project::imports::retain_present_locked(
            lock,
            &project,
            &mut packages
        )
        .expect("retain");
        (missing, packages.len())
    };
    assert_eq!(retain(&lock), (Vec::new(), 2));
    for import in lock.imports.values_mut() {
        import.resolved_revision = "0".repeat(40);
    }
    assert_eq!(retain(&lock), (vec!["base".to_string()], 1));
}

/// An import is cloned without its history, except when only the history
/// tells which commit is meant.
#[cfg(unix)]
#[test]
fn test_project_imports_are_cloned_without_history() {
    let temp = tempdir().expect("tempdir should be created");
    let repository = temp.path().join("repository");
    fs::create_dir_all(&repository).expect("repository");
    fs::write(repository.join("zoi.lua"), "package('./a.pkg.lua')\n")
        .expect("zoi.lua");
    write_package_definition(&repository.join("a.pkg.lua"), "a");
    initialize_repository(&repository);
    fs::write(repository.join("second"), "").expect("file");
    git(&repository, &["add", "."]);
    git(&repository, &["commit", "-m", "second"]);
    git(&repository, &["tag", "v2"]);

    let project = temp.path().join("project");
    fs::create_dir_all(&project).expect("project");
    let import = |rev: &str| {
        let resolved = resolve_imports(
            &project,
            &format!(
                "base = {{ repo = '{}'{rev} }}",
                common::file_url(&repository)
            )
        )
        .expect("import should resolve");
        let output = Command::new("git")
            .args(["rev-list", "--count", "HEAD"])
            .current_dir(project.join(".zoi/imports/base"))
            .output()
            .expect("git should run");
        let commits =
            String::from_utf8_lossy(&output.stdout).trim().to_string();
        let import = resolved.get("base").expect("import should be locked");
        (import.resolved_revision.clone(), commits)
    };
    let (commit, commits) = import("");
    assert_eq!(commits, "1");
    let latest = (commit.clone(), "1".to_string());
    assert_eq!(import(", rev = 'v2'"), latest);
    assert_eq!(import(&format!(", rev = '{commit}'")), latest);
    let short = commit.get(..12).expect("a hash");
    let whole = (commit.clone(), "2".to_string());
    assert_eq!(import(&format!(", rev = '{short}'")), whole);
}
