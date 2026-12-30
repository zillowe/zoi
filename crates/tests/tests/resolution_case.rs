//! A saved resolution comes to the same where it is made again.

use std::fs;
use std::path::{Path, PathBuf};

use zoi::pkg::install::resolution_case::{self, Outcome};
use zoi::pkg::install::resolver;
use zoi_core::types::Scope;

use crate::common::TestContextGuard;
use crate::common::registry::{Build, Registry, install};

mod common;

/// Resolves `sources` for the user and saves that to `file`. Returns whether
/// it worked.
fn save(sources: &[&str], file: &Path) -> bool {
    let sources: Vec<String> =
        sources.iter().map(ToString::to_string).collect();
    // SAFETY: The registry of the test holds the lock on the environment.
    unsafe { std::env::set_var(resolution_case::FILE_VARIABLE, file) };
    let resolved = resolver::resolve_dependency_graph(
        &sources,
        Some(Scope::User),
        false,
        true,
        false,
        None,
        true,
        None
    );
    // SAFETY: As above.
    unsafe { std::env::remove_var(resolution_case::FILE_VARIABLE) };
    resolved.is_ok()
}

/// Makes the resolution in `file` again, away from the registry, and checks
/// that it comes to the same. Returns to what it came.
fn replay(file: &Path) -> Outcome {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut ctx = TestContextGuard::acquire();
    ctx.set_current_dir(dir.path());
    let replayed = resolution_case::replay(file, dir.path());
    zoi_core::utils::set_db_dir_override(None);
    zoi::pkg::install::pubgrub::set_solver_options(
        zoi::pkg::install::pubgrub::SolverOptions::default()
    );
    let replayed = replayed.expect("a case");
    assert_eq!(replayed.now, replayed.saved, "{}", file.display());
    replayed.now
}

/// The packages `outcome` has, without their registry.
fn packages(outcome: &Outcome) -> Vec<&str> {
    match outcome {
        Outcome::Resolved { packages, .. } => packages
            .iter()
            .filter_map(|package| package.split_once('/').map(|(_, p)| p))
            .collect(),
        Outcome::Failed(error) => panic!("it failed: {error}")
    }
}

#[test]
fn a_saved_resolution_can_be_made_again() {
    let files = tempfile::tempdir().expect("tempdir");
    let file = |name: &str| files.path().join(name);
    {
        let registry = Registry::for_root(false);
        let lib = Build {
            provides: &["so:libzoicase.so.1"],
            ..Build::default()
        };
        registry.release("lib", "1.0", lib);
        registry.release(
            "app",
            "1.0",
            Build {
                requires: &["so:libzoicase.so.1", "so:libhere.so.1"],
                ..Build::default()
            }
        );
        registry.release(
            "strict",
            "1.0",
            Build {
                deps: &["zoi:@main/lib>=2"],
                ..Build::default()
            }
        );
        registry.release("private-thing", "1.0", Build::default());
        registry.release("abc", "1.19", Build::default());
        registry.index();
        install(&["private-thing"]).expect("install");
        registry.push("abc", "1.20", Build::default());
        registry.index();

        assert!(save(&["@main/app"], &file("app")));
        assert!(save(&["@main/abc"], &file("abc")));
        assert!(!save(&["@main/strict"], &file("strict")));
        // The first that failed is what is looked for.
        assert!(save(&["@main/app"], &file("later")));
        assert!(!file("later").exists());

        let dir = tempfile::tempdir().expect("tempdir");
        let input = fs::File::open(file("strict")).expect("a case");
        tar::Archive::new(zstd::Decoder::new(input).expect("zstd"))
            .unpack(dir.path())
            .expect("a case");
        let home = registry.path();
        let home = home.parent().expect("home").to_string_lossy().into_owned();
        for entry in walkdir::WalkDir::new(dir.path()) {
            let entry = entry.expect("a file");
            if !entry.file_type().is_file() {
                continue;
            }
            let content = fs::read(entry.path()).expect("read");
            let content = String::from_utf8_lossy(&content);
            for secret in ["private-thing", home.as_str()] {
                let around = content.find(secret).map(|at| {
                    let from = content.floor_char_boundary(at - at.min(200));
                    let to = content.floor_char_boundary(at + 200);
                    content.get(from..to).unwrap_or_default()
                });
                assert_eq!(around, None, "{}", entry.path().display());
            }
        }
    }

    assert_eq!(packages(&replay(&file("app"))), ["app 1.0-1", "lib 1.0-1"]);
    assert_eq!(packages(&replay(&file("abc"))), ["abc 1.19-1"]);
    let Outcome::Failed(error) = replay(&file("strict")) else {
        panic!("there is no lib 2");
    };
    assert!(error.contains("lib"), "{error}");

    // What a test keeps once the problem is solved.
    let solved = Outcome::Resolved {
        packages: Vec::new(),
        external: Vec::new()
    };
    resolution_case::set_outcome(&file("strict"), solved.clone())
        .expect("changed");
    let dir = tempfile::tempdir().expect("tempdir");
    let mut ctx = TestContextGuard::acquire();
    ctx.set_current_dir(dir.path());
    let replayed = resolution_case::replay(&file("strict"), dir.path());
    zoi_core::utils::set_db_dir_override(None);
    let replayed = replayed.expect("a case");
    assert_eq!(replayed.saved, solved);
    assert_ne!(replayed.now, solved);
}

/// The cases in `assets/resolutions`, of problems that were reported, come to
/// what they have to come to. Add one with
/// `zoi helper replay-resolution --update`, once it does.
#[test]
fn reported_cases_stay_solved() {
    let dir =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/assets/resolutions");
    let mut files: Vec<PathBuf> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "zst"))
        .collect();
    files.sort();
    for file in files {
        replay(&file);
    }
}
