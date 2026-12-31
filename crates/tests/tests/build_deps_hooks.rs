//! Global hooks and the other steps after a transaction for what is installed
//! only to build a package: on the user's system, and in the environment of a
//! pure build.
#![cfg(target_os = "linux")]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use tempfile::tempdir;
use zoi::cmd::post_transaction::{Batch, after_build_dependencies};
use zoi::pkg::hooks::global::{HookTargets, run_pure_hooks};
use zoi::pkg::install::build_deps::set_steps;
use zoi::pkg::types::{InstallManifest, Scope};
use zoi::pkg::{local, sysroot};

mod common;

/// The packages each run of the steps was for, and whether `app` was built
/// by then.
static STEPS: Mutex<Vec<(Vec<String>, bool)>> = Mutex::new(Vec::new());

/// Stands in for the steps after a transaction, in the directory of the
/// test.
fn record(targets: Vec<HookTargets>, _: Scope) {
    let mut names: Vec<String> = targets
        .into_iter()
        .flat_map(|t| {
            assert_eq!(t.operation, "install");
            t.packages
        })
        .collect();
    names.sort();
    STEPS
        .lock()
        .expect("steps")
        .push((names, Path::new("app-built").exists()));
}

/// Writes the recipe `name` with the dependencies `deps`, whose build runs
/// `build`, and returns its path.
fn recipe(root: &Path, name: &str, deps: &str, build: &str) -> PathBuf {
    let dir = root.join(name);
    fs::create_dir_all(&dir).expect("mkdir");
    let path = dir.join(format!("{name}.pkg.lua"));
    fs::write(
        &path,
        format!(
            r#"metadata({{
    name = "{name}", repo = "core", version = "1.0.0",
    description = "test fixture", types = {{ "source" }},
    maintainer = {{ name = "test", email = "test" }}
}})
dependencies({{ {deps} }})
function build() cmd([[{build}]]) end
function package() end
"#
        )
    )
    .expect("recipe");
    path
}

/// The build dependencies `names`, for [`recipe`].
fn builds_with(root: &Path, names: &[&str]) -> String {
    let names: Vec<String> = names
        .iter()
        .map(|name| format!("\"zoi:{}/{name}/{name}.pkg.lua\"", root.display()))
        .collect();
    format!("build = {{ {} }}", names.join(", "))
}

/// The steps run once for all build dependencies of a package, before it is
/// built; also when one of them cannot be installed, for the others, which
/// stay. What a build dependency needs to be built comes before it.
#[test]
fn the_steps_run_once_before_the_build() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let root = tmp.path().canonicalize().expect("path");
    ctx.set_current_dir(&root);
    fs::write(root.join("zoi.lua"), "project({ name = \"test\" })\n")
        .expect("zoi.lua");
    set_steps(record);
    let install = |recipe: &Path| {
        zoi::install_sources(
            &[recipe.to_string_lossy().into_owned()],
            &zoi::SourceInstallOptions {
                yes: true,
                scope_override: Some(Scope::Project),
                ..Default::default()
            }
        )
    };
    let steps = || std::mem::take(&mut *STEPS.lock().expect("steps"));
    let names = |names: &[&str]| -> Vec<String> {
        names.iter().map(ToString::to_string).collect()
    };

    recipe(&root, "deep", "", "true");
    recipe(&root, "lib", "", "true");
    recipe(&root, "one", &builds_with(&root, &["deep"]), "true");
    recipe(
        &root,
        "two",
        &format!("runtime = {{ \"zoi:{}/lib/lib.pkg.lua\" }}", root.display()),
        "true"
    );
    let built = format!("touch '{}'", root.join("app-built").display());
    let app =
        recipe(&root, "app", &builds_with(&root, &["one", "two"]), &built);
    install(&app).expect("install");
    assert!(root.join("app-built").exists());
    assert_eq!(
        steps(),
        [
            (names(&["deep"]), false),
            (names(&["lib", "one", "two"]), false)
        ]
    );

    recipe(&root, "good", "", "true");
    let other = recipe(
        &root,
        "other",
        &builds_with(&root, &["good", "missing"]),
        "true"
    );
    install(&other).expect_err("a build dependency is missing");
    assert_eq!(steps(), [(names(&["good"]), true)]);
}

/// Puts a `bwrap` on `PATH` that writes what it is called with to the
/// returned file instead of running it, and fails for a hook that says
/// `fails`.
fn fake_bwrap(ctx: &mut common::TestContextGuard, dir: &Path) -> PathBuf {
    let log = dir.join("log");
    let bin = dir.join("bin");
    fs::create_dir_all(&bin).expect("mkdir");
    // Hooks need a shell in the root they run in.
    let shell = dir.join("root/usr/bin/bash");
    fs::create_dir_all(shell.parent().expect("parent")).expect("mkdir");
    fs::write(shell, "").expect("shell");
    let program = bin.join("bwrap");
    fs::write(
        &program,
        format!(
            "#!/bin/sh\necho \"$*\" >> '{0}'\ncat >> '{0}'\necho \"cc is \
             $(readlink '{1}')\" >> '{0}'\ncase \"$*\" in *fails*) exit 3 ;; \
             esac\n",
            log.display(),
            dir.join("root/usr/bin/cc").display()
        )
    )
    .expect("bwrap");
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755))
        .expect("chmod");
    let path = std::env::var("PATH").unwrap_or_default();
    ctx.set_env_var("PATH", format!("{}:{path}", bin.display()));
    ctx.set_env_var("HOME", dir.join("home"));
    log
}

/// What installing `files` of the package `name` changed.
fn installed(name: &str, files: &[&str]) -> HookTargets {
    HookTargets {
        operation: "install".to_string(),
        files: files.iter().map(|f| format!("${{usrroot}}{f}")).collect(),
        packages: vec![name.to_string()]
    }
}

/// Installs a package with a verified signature into the root, whose hook
/// `icons` runs `run-icons` when icon themes change.
fn install_icon_hook() {
    let manifest: InstallManifest = serde_json::from_str(
        r#"{ "name": "icon-tools", "version": "1.0.0", "revision": "1",
            "repo": "core", "repo_type": "official", "registry_handle": "test",
            "package_type": "package", "description": "test",
            "reason": "Direct", "scope": "system", "installed_files": [],
            "signature_verified": true }"#
    )
    .expect("manifest");
    local::write_manifest(&manifest).expect("manifest");
    let hooks = local::get_package_version_dir(
        Scope::System,
        "test",
        "core",
        "icon-tools",
        &manifest.store_version()
    )
    .expect("store")
    .join("hooks");
    fs::create_dir_all(&hooks).expect("mkdir");
    fs::write(
        hooks.join("icons.hook.yaml"),
        "name: icons\ndescription: test\ntrigger:\n  dirs: \
         [\"/usr/share/icons\"]\naction:\n  when: PostTransaction\n  exec: \
         run-icons\n"
    )
    .expect("hook");
}

/// In a pure build, the hooks marked for it that are triggered run once,
/// without a question and without the host's devices; others do not, nor do
/// those of the machine. One that fails stops nothing.
#[test]
fn a_pure_environment_runs_the_hooks_marked_for_it() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let log = fake_bwrap(&mut ctx, tmp.path());
    let root = tmp.path().join("root");
    common::TestContextGuard::set_sysroot(root.clone());

    let hook = |name: &str, pure: &str, path: &str| {
        format!(
            "name: {name}\ndescription: test\n{pure}trigger:\n  paths: \
             [\"{path}\"]\naction:\n  when: PostTransaction\n  exec: \
             run-{name}\n"
        )
    };
    let schemas = "/usr/share/schemas/*.xml";
    // Not verified, as a package that was just built: still not asked about.
    let manifest: InstallManifest = serde_json::from_str(
        r#"{ "name": "glib2", "version": "1.0.0", "revision": "1",
            "repo": "core", "repo_type": "official", "registry_handle": "test",
            "package_type": "package", "description": "test",
            "reason": "Direct", "scope": "system", "installed_files": [] }"#
    )
    .expect("manifest");
    local::write_manifest(&manifest).expect("manifest");
    let hooks = local::get_package_version_dir(
        Scope::System,
        "test",
        "core",
        "glib2",
        &manifest.store_version()
    )
    .expect("store")
    .join("hooks");
    fs::create_dir_all(&hooks).expect("mkdir");
    for (name, pure, path) in [
        ("a-fails", "pure: true\n", schemas),
        ("compile", "pure: true\n", schemas),
        ("unmarked", "", schemas),
        ("not-triggered", "pure: true\n", "/usr/share/mime/*.xml")
    ] {
        fs::write(
            hooks.join(format!("{name}.hook.yaml")),
            hook(name, pure, path)
        )
        .expect("hook");
    }
    let configured =
        zoi::pkg::hooks::global::get_system_hooks_dir().expect("dir");
    fs::create_dir_all(&configured).expect("mkdir");
    fs::write(
        configured.join("machine.hook.yaml"),
        hook("machine", "pure: true\n", schemas)
    )
    .expect("hook");

    run_pure_hooks(&[
        installed("one", &["/usr/share/schemas/one.xml"]),
        installed(
            "two",
            &["/usr/share/schemas/two.xml", "/usr/lib/two/libtwo.so"]
        )
    ])
    .expect("a failing hook is no error");
    let text = fs::read_to_string(&log).expect("log");
    let runs = |what: &str| text.matches(what).count();
    assert_eq!(runs("run-a-fails"), 1, "{text}");
    assert_eq!(runs("run-compile"), 1, "{text}");
    for other in ["run-unmarked", "run-not-triggered", "run-machine"] {
        assert_eq!(runs(other), 0, "{other}: {text}");
    }
    assert!(!text.contains("--dev-bind"), "{text}");
    assert!(
        text.contains("/usr/share/schemas/one.xml\n/usr/share/schemas/two.xml"),
        "{text}"
    );
}

/// A command that is an alternative is there for the build and for the hooks
/// before it in a pure build, which has no transaction.
#[test]
fn a_pure_environment_has_the_alternatives() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let log = fake_bwrap(&mut ctx, tmp.path());
    ctx.set_current_dir(tmp.path());
    let root = tmp.path().join("root");
    common::TestContextGuard::set_sysroot(root.clone());
    let recipe = recipe(tmp.path(), "gcc", "", "true");
    let text = fs::read_to_string(&recipe)
        .expect("recipe")
        .replace(
            "types =",
            r#"alternatives = { { name = "cc", path = "${usrroot}/usr/bin/gcc",
                link = "${usrroot}/usr/bin/cc", priority = 100 } }, types ="#
        )
        .replace(
            "function package() end",
            r#"function package()
  cmd([[mkdir -p usr/share/icons/a && touch gcc usr/share/icons/a/index.theme]])
  zcp("gcc", "${usrroot}/usr/bin/gcc")
  zcp("usr/share/icons/a/index.theme",
    "${usrroot}/usr/share/icons/a/index.theme")
end"#
        );
    fs::write(&recipe, text).expect("recipe");
    let dep = format!("zoi:{}", recipe.display());
    let dep = zoi_deps::parse_dependency_string(&dep).expect("dependency");

    sysroot::set_host_managers_denied(true);
    let result = zoi_install::build_deps::with_steps(|| {
        zoi_install::dep_install::install_zoi_dependencies(
            &[dep],
            "build",
            Scope::System,
            true,
            false
        )
    });
    sysroot::set_host_managers_denied(false);
    result.expect("install");

    let cc = fs::read_link(root.join("usr/bin/cc")).expect("cc");
    assert_eq!(cc, Path::new("/etc/alternatives/cc"));
    let text = fs::read_to_string(&log).unwrap_or_default();
    assert!(!text.contains("cc is \n"), "{text}");
}

/// The hooks after a transaction find the commands that are alternatives.
#[test]
fn hooks_run_after_the_alternatives_are_set() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let log = fake_bwrap(&mut ctx, tmp.path());
    common::TestContextGuard::set_sysroot(tmp.path().join("root"));
    let manifest: InstallManifest = serde_json::from_str(
        r#"{ "name": "gcc", "version": "1.0.0", "revision": "1",
            "repo": "core", "repo_type": "official", "registry_handle": "test",
            "package_type": "package", "description": "test",
            "reason": "Direct", "scope": "system", "installed_files": [],
            "alternatives": [{ "name": "cc", "path": "/usr/bin/gcc",
                "link": "/usr/bin/cc", "priority": 100 }] }"#
    )
    .expect("manifest");
    local::write_manifest(&manifest).expect("manifest");

    install_icon_hook();

    let batch = Batch::open();
    let gcc = installed("gcc", &["/usr/share/icons/a/index.theme"]);
    assert_eq!(batch.add(Scope::User, gcc), Vec::<String>::new());
    assert_eq!(batch.finish(), Vec::<String>::new());

    let text = fs::read_to_string(&log).expect("log");
    assert!(text.contains("cc is /etc/alternatives/cc\n"), "{text}");
    assert!(!text.contains("cc is \n"), "{text}");
}

/// Into another root, whose packages are built with the host's programs, the
/// hooks for build dependencies wait for those of the transaction.
#[test]
fn in_another_root_the_hooks_wait_for_the_transaction() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    let log = fake_bwrap(&mut ctx, tmp.path());
    common::TestContextGuard::set_sysroot(tmp.path().join("root"));
    install_icon_hook();
    let batch = Batch::open();

    after_build_dependencies(
        vec![installed("tool", &["/usr/share/icons/a/index.theme"])],
        Scope::User
    );
    assert!(!log.exists(), "too early");
    let theme = installed("theme", &["/usr/share/icons/b/index.theme"]);
    assert_eq!(batch.add(Scope::User, theme), Vec::<String>::new());
    assert_eq!(batch.finish(), Vec::<String>::new());

    let text = fs::read_to_string(&log).expect("log");
    assert_eq!(text.matches("run-icons").count(), 1, "{text}");
    for theme in ["a", "b"] {
        let path = format!("/usr/share/icons/{theme}/index.theme\n");
        assert!(text.contains(&path), "{text}");
    }
    sysroot::clear_sysroot();
}
