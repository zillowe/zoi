//! The compiler and linker flags native builds export: the defaults, a
//! registry's `build_flags` in its `repo.yaml` (carried in the `.zsa`), a
//! recipe's `build_flags`, and the user's environment, which wins.

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use tempfile::tempdir;

mod common;

/// The variables a build gets.
const VARIABLES: [&str; 4] = ["CFLAGS", "CXXFLAGS", "LDFLAGS", "RUSTFLAGS"];

/// The `BuildCommand` for a native build of `pkg_lua` into `out`.
fn build_args(
    pkg_lua: &Path,
    out: PathBuf,
    no_zsa: bool
) -> zoi::cmd::package::build::BuildCommand {
    zoi::cmd::package::build::BuildCommand {
        package_file: pkg_lua.to_path_buf(),
        verbose: false,
        r#type: None,
        platform: vec!["current".to_string()],
        sub: None,
        sign: None,
        sign_mode: zoi::cmd::package::build::SignModeArg::Embed,
        test: false,
        output_dir: Some(out),
        install_deps: false,
        version_override: None,
        method: "native".to_string(),
        image: None,
        fakeroot: false,
        pure: false,
        root_package: "@core/base:dev".to_string(),
        no_zsa,
        keep_zsa: false,
        offline_build: false,
        secret: Vec::new()
    }
}

/// A registry at `root` whose `repo.yaml` ends with `repo_extra`, holding
/// the recipe `core/flags/flags.pkg.lua` with the metadata `meta_extra`.
/// Its `build()` writes each variable its shell sees, and the matching
/// `BUILD_FLAGS` entry, to `<report>/<NAME>` and `<report>/lua-<NAME>`.
fn registry(
    root: &Path,
    repo_extra: &str,
    meta_extra: &str,
    report: &Path
) -> PathBuf {
    fs::write(
        root.join("repo.yaml"),
        format!("name: demo\ndescription: test\n{repo_extra}")
    )
    .expect("repo.yaml");
    let dir = root.join("core/flags");
    fs::create_dir_all(&dir).expect("recipe dir");
    let report =
        zoi_core::utils::with_forward_slashes(&report.to_string_lossy());
    let mut commands = String::new();
    for name in VARIABLES {
        let shell = common::shell_write(
            &common::shell_variable(name),
            &format!("{report}/{name}")
        );
        let lua = common::shell_write(
            &format!("']] .. (BUILD_FLAGS.{name} or 'unset') .. [['"),
            &format!("{report}/lua-{name}")
        );
        for command in [shell, lua] {
            writeln!(commands, "  cmd([[{command}]], {{ check = true }})")
                .expect("writing to a String cannot fail");
        }
    }
    let recipe = dir.join("flags.pkg.lua");
    fs::write(
        &recipe,
        format!(
            r#"
metadata({{
  name = "flags", repo = "core", version = "1.0.0",
  description = "test", license = "MIT", types = {{ "source" }},
  maintainer = {{ name = "x", email = "x@example.org" }},
  {meta_extra}
}})
function build()
{commands}  cmd("echo built > out", {{ check = true }})
end
function package() zcp("out", "${{pkgstore}}/share/out") end
"#
        )
    )
    .expect("recipe");
    recipe
}

/// What `build()` wrote for `name` to `report` (`lua-` prefixed for the
/// `BUILD_FLAGS` global).
fn reported(report: &Path, name: &str) -> String {
    fs::read_to_string(report.join(name))
        .unwrap_or_else(|e| panic!("{name} not reported: {e}"))
}

/// Builds `recipe` natively, with and without a `.zsa`, and returns the
/// reports of both.
fn build_both_ways(
    tmp: &Path,
    recipe: &Path,
    report: &Path
) -> Vec<Vec<(String, String)>> {
    [false, true]
        .into_iter()
        .map(|no_zsa| {
            let out = tmp.join(format!("out-{no_zsa}"));
            zoi::cmd::package::build::run(build_args(recipe, out, no_zsa))
                .expect("build");
            VARIABLES
                .iter()
                .map(|name| {
                    let shell = reported(report, name);
                    assert_eq!(
                        shell,
                        reported(report, &format!("lua-{name}")),
                        "BUILD_FLAGS.{name} differs from the shell's"
                    );
                    ((*name).to_string(), shell)
                })
                .collect()
        })
        .collect()
}

/// Clears the variables from the test's environment, so the defaults are
/// what a build gets.
fn clear_env(ctx: &mut common::TestContextGuard) {
    for name in VARIABLES {
        ctx.remove_env_var(name);
    }
}

#[test]
fn registry_flags_reach_the_build_from_the_bundle_too() {
    let mut ctx = common::TestContextGuard::acquire();
    clear_env(&mut ctx);
    let tmp = tempdir().expect("tempdir");
    ctx.set_env_var("HOME", tmp.path());
    let report = tmp.path().join("report");
    fs::create_dir_all(&report).expect("report dir");
    let root = tmp.path().join("registry");
    fs::create_dir_all(&root).expect("registry dir");
    let recipe = registry(
        &root,
        "build_flags:\n  cflags:\n    remove: [\"-pipe\"]\n    append: \
         -DZOI_REGISTRY\n  rustflags: \"\"\n",
        "",
        &report
    );

    let platform = zoi::utils::get_platform().expect("platform");
    let defaults = zoi::pkg::package::flags::defaults(&platform);
    for report in build_both_ways(tmp.path(), &recipe, &report) {
        for (name, value) in report {
            match name.as_str() {
                "CFLAGS" | "CXXFLAGS" => {
                    assert!(
                        value.contains("-DZOI_REGISTRY"),
                        "{name}: {value}"
                    );
                    assert!(
                        !value.split(' ').any(|f| f == "-pipe"),
                        "{name}: {value}"
                    );
                }
                "RUSTFLAGS" => assert_eq!(value, "unset"),
                _ => assert_eq!(
                    value,
                    defaults.get(name.as_str()).map_or("unset", String::as_str),
                    "{name}"
                )
            }
        }
    }
}

#[test]
fn recipes_opt_out_and_the_environment_wins() {
    let mut ctx = common::TestContextGuard::acquire();
    clear_env(&mut ctx);
    let tmp = tempdir().expect("tempdir");
    ctx.set_env_var("HOME", tmp.path());
    let report = tmp.path().join("report");
    fs::create_dir_all(&report).expect("report dir");
    let root = tmp.path().join("registry");
    fs::create_dir_all(&root).expect("registry dir");
    let recipe = registry(&root, "", "build_flags = false,", &report);

    for report in build_both_ways(tmp.path(), &recipe, &report) {
        for (name, value) in report {
            assert_eq!(value, "unset", "{name} with build_flags = false");
        }
    }

    // The user's own value wins over the defaults.
    let recipe = registry(&root, "", "", &report);
    ctx.set_env_var("CFLAGS", "-O1 -DUSER");
    for report in build_both_ways(tmp.path(), &recipe, &report) {
        let cflags = report
            .iter()
            .find(|(name, _)| name == "CFLAGS")
            .map(|(_, value)| value.as_str());
        assert_eq!(cflags, Some("-O1 -DUSER"));
    }
}
