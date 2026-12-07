//! Build script for zoi-telemetry.
//!
//! Forwards opt-in telemetry configuration (`PostHog` + Sentry) from the build
//! environment / `.env` file into the compiled crate via `option_env!`.

use std::env;
use std::path::Path;

/// Telemetry-related variables embedded at compile time.
const TELEMETRY_ENV_VARS: &[&str] = &[
    "POSTHOG_API_KEY",
    "POSTHOG_API_HOST",
    "SENTRY_DSN",
    "SENTRY_ENVIRONMENT"
];

/// Forwards an environment variable to `rustc` if set and non-empty.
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
    for var in TELEMETRY_ENV_VARS {
        println!("cargo:rerun-if-env-changed={var}");
    }

    load_dotenv();

    for var in TELEMETRY_ENV_VARS {
        forward_env_var(var);
    }
}
