//! An install that needs a newer build of an installed package also updates
//! the installed packages that only work with the old one.

use common::registry::{
    Build, Registry, install, installed, plan_install, version_of
};

mod common;

/// A build that needs `deps`.
fn needing<'a>(deps: &'a [&'a str]) -> Build<'a> {
    Build {
        deps,
        ..Build::default()
    }
}

/// Checks the installed version of each package.
#[track_caller]
fn has(expected: &[(&str, Option<&str>)]) {
    for (name, version) in expected {
        assert_eq!(version_of(name).as_deref(), *version, "{name}");
    }
}

/// `app` 1.0 is installed with `lib` 1.0, the only one it accepts, and `lib`
/// 2.0 is released with `new`, which needs it.
fn with_app_in_the_way() -> Registry {
    let registry = Registry::new();
    registry.release("lib", "1.0", Build::default());
    registry.release("app", "1.0", needing(&["zoi:@main/lib@<2"]));
    registry.index();
    install(&["app"]).expect("install");
    registry.release("lib", "2.0", Build::default());
    registry.release("new", "1.0", needing(&["zoi:@main/lib@>=2"]));
    registry
}

#[test]
fn a_package_that_needs_the_old_build_is_updated_too() {
    let registry = with_app_in_the_way();
    registry.release("app", "2.0", needing(&["zoi:@main/lib@>=2"]));
    registry.index();
    let before = [("lib", Some("1.0")), ("app", Some("1.0")), ("new", None)];
    plan_install(&["new"]).expect("a plan");
    has(&before);
    install(&["new"]).expect("install");
    has(&[
        ("lib", Some("2.0")),
        ("app", Some("2.0")),
        ("new", Some("1.0"))
    ]);
}

#[test]
fn what_needs_the_updated_package_follows() {
    let registry = with_app_in_the_way();
    registry.release("tool", "1.0", needing(&["zoi:@main/app@<2"]));
    registry.index();
    install(&["tool"]).expect("install");
    registry.release("app", "2.0", needing(&["zoi:@main/lib@>=2"]));
    registry.release("tool", "2.0", needing(&["zoi:@main/app@>=2"]));
    registry.index();
    install(&["new"]).expect("install");
    has(&[
        ("lib", Some("2.0")),
        ("app", Some("2.0")),
        ("tool", Some("2.0")),
        ("new", Some("1.0"))
    ]);
}

#[test]
fn nothing_is_changed_when_an_update_does_not_help() {
    let registry = with_app_in_the_way();
    registry.index();
    let before = [("lib", Some("1.0")), ("app", Some("1.0")), ("new", None)];
    let refused = |why: &str| {
        let error = install(&["new"]).expect_err(why);
        let error = format!("{error:#}");
        assert!(error.contains("@main/app needs @main/lib@<2"), "{error}");
        has(&before);
    };
    refused("app has no newer build");
    registry.release("app", "1.5", needing(&["zoi:@main/lib@<2"]));
    registry.index();
    refused("the newer build does not accept it either");
}

#[test]
fn a_package_linked_against_the_old_library_is_updated_too() {
    let library = |provides| Build {
        provides,
        ..Build::default()
    };
    let linked = |requires| Build {
        deps: &["zoi:@main/lib"],
        requires,
        ..Build::default()
    };
    let (one, two) = (&["so:libx.so.1"], &["so:libx.so.2"]);
    let registry = Registry::new();
    registry.release("lib", "1.0", library(one));
    registry.release("app", "1.0", linked(one));
    registry.release("other", "1.0", Build::default());
    registry.index();
    install(&["app", "other"]).expect("install");
    registry.release("lib", "2.0", library(two));
    registry.release("app", "2.0", linked(two));
    registry.release("other", "2.0", Build::default());
    registry.release("new", "1.0", linked(two));
    registry.index();
    install(&["new"]).expect("install");
    has(&[
        ("lib", Some("2.0")),
        ("app", Some("2.0")),
        ("new", Some("1.0")),
        // Nothing else is touched.
        ("other", Some("1.0"))
    ]);
}

/// Runs `zoi install --force` for `app`; with `deps_only`, with
/// `--deps-only`.
fn force_app(deps_only: bool) {
    zoi::cmd::install::run(
        &["app".to_string()],
        None,
        true,
        false,
        true,
        Some(zoi::cli::InstallScope::User),
        false,
        false,
        false,
        deps_only,
        false,
        None,
        false,
        None,
        false,
        false,
        false,
        false,
        3,
        false,
        false,
        false,
        None
    )
    .expect("install");
}

#[test]
fn force_is_about_the_named_packages() {
    let registry = Registry::new();
    let (of_lib, of_app) =
        ("${usrroot}/usr/share/lib", "${usrroot}/usr/share/app");
    let lib = Build {
        files: &[(of_lib, "lib")],
        ..Build::default()
    };
    registry.release("lib", "1.0", lib);
    let app = Build {
        files: &[(of_app, "app")],
        ..needing(&["zoi:@main/lib"])
    };
    registry.release("app", "1.0", app);
    registry.index();
    install(&["app"]).expect("install");
    let path = |file: &str| {
        let version_dir = std::path::Path::new("");
        let scope = zoi_core::types::Scope::User;
        let path =
            zoi_core::utils::expand_placeholders(file, version_dir, scope);
        std::path::PathBuf::from(path.expect("a path"))
    };
    let (of_lib, of_app) = (path(of_lib), path(of_app));
    let lose_both = || {
        for file in [&of_lib, &of_app] {
            std::fs::remove_file(file).expect("it was installed");
        }
    };
    lose_both();
    force_app(false);
    assert!(of_app.is_file());
    assert!(!of_lib.exists(), "lib was not named");
    std::fs::write(&of_lib, "lib").expect("write");

    lose_both();
    force_app(true);
    assert!(of_lib.is_file());
    assert!(!of_app.exists(), "only what app needs was asked for");
    let lib = installed("lib").expect("lib");
    assert!(
        !matches!(lib.reason, zoi_core::types::InstallReason::Direct),
        "nobody named it"
    );
}
