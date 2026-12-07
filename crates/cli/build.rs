//! Build script for zoi-cli.
//!
//! This script passes necessary environment variables, such as default registry
//! URLs and commit hashes, to the compiler so they can be embedded in the CLI
//! binary.

use std::env;
use std::path::Path;

/// Environment variables that should trigger a rebuild if changed.
const BUILD_ENV_VARS: &[&str] = &[
    "ZOI_COMMIT_HASH",
    "POSTHOG_API_KEY",
    "POSTHOG_API_HOST",
    "SENTRY_DSN",
    "SENTRY_ENVIRONMENT",
    "ZOI_ABOUT_PACKAGER_AUTHOR",
    "ZOI_ABOUT_PACKAGER_EMAIL",
    "ZOI_ABOUT_PACKAGER_HOMEPAGE",
    "ZOI_DEFAULT_REGISTRY"
];
/// The default Git registry URL used if none is specified in the environment.
const DEFAULT_REGISTRY: &str =
    "https://gitlab.com/zillowe/zillwen/zusty/zoidberg.git";
/// The range of indices used for built-in authority environment variables.
const AUTHORITIES_KEY_RANGE: std::ops::Range<usize> = 1..10;

/// Forwards an environment variable from the build environment to the `rustc`
/// compiler.
fn forward_env_var(var: &str) {
    if let Ok(val) = env::var(var) {
        println!("cargo:rustc-env={var}={val}");
    }
}

/// Loads the repository's `.env` (or `.env.local`) into this build script's
/// environment, without overriding variables already set (CI exports them).
///
/// Cargo runs build scripts in the crate's own directory, so a relative
/// `.env` was never found: the file sits at the workspace root, and local
/// builds came out without the registry's signing authorities. The crate's
/// directory and its ancestors up to the workspace root are searched
/// instead.
fn load_dotenv() {
    let Some(manifest_dir) = std::env::var_os("CARGO_MANIFEST_DIR") else {
        return;
    };
    for dir in Path::new(&manifest_dir).ancestors() {
        for name in [".env", ".env.local"] {
            let path = dir.join(name);
            if path.is_file() {
                println!("cargo:rerun-if-changed={}", path.display());
                if dotenvy::from_path(&path).is_err() {
                    println!(
                        "cargo:warning=failed to load env file: {}",
                        path.display()
                    );
                }
                return;
            }
        }
        // The workspace root: an .env further up belongs to something else.
        if dir.join("Cargo.lock").is_file() {
            return;
        }
    }
}

fn main() {
    for var in BUILD_ENV_VARS {
        println!("cargo:rerun-if-env-changed={var}");
    }
    for i in AUTHORITIES_KEY_RANGE {
        println!("cargo:rerun-if-env-changed=ZOI_AUTHORITIES_KEY_{i}");
    }

    load_dotenv();

    for var in BUILD_ENV_VARS
        .iter()
        .copied()
        .filter(|var| *var != "ZOI_DEFAULT_REGISTRY")
    {
        forward_env_var(var);
    }

    let zoi_registry = env::var("ZOI_DEFAULT_REGISTRY")
        .unwrap_or_else(|_| DEFAULT_REGISTRY.into());
    println!("cargo:rustc-env=ZOI_DEFAULT_REGISTRY={zoi_registry}");

    let mut authorities = Vec::new();
    for i in AUTHORITIES_KEY_RANGE {
        if let Ok(val) = env::var(format!("ZOI_AUTHORITIES_KEY_{i}"))
            && !val.is_empty()
        {
            authorities.push(val);
        }
    }
    println!(
        "cargo:rustc-env=ZOI_BUILTIN_AUTHORITIES={}",
        authorities.join(",")
    );
}
