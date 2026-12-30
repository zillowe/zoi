//! An install that needs a newer build of an installed package also updates
//! the installed packages that only work with the old one.

use crate::common::registry::{
    Build, Registry, install, plan_install, version_of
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
