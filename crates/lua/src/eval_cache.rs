//! Recipe evaluations kept across runs.
//!
//! Resolving an install evaluates the recipe of every package in the graph,
//! several times over, and every run starts again. An evaluation's result
//! only depends on the recipe's text, the platform and version it is
//! evaluated for, the Zoi that evaluates it, the shared modules it loaded and
//! the host values it read ([`crate::trace`]), so it is kept on disk with
//! those and reused while each of them is still the same. An evaluation that
//! made a volatile call (a fetch, a file check, `print`) is never kept.
//!
//! One file per recipe path, platform and version (and scope, for a recipe
//! that names it), under
//! `<cache>/recipe-evals/`, written by atomic rename: concurrent runs (a
//! sync's parallel indexing) never see half an entry, and the last writer
//! wins. Nothing is kept while a sysroot is active, so a system image
//! built with `--root` gets no cache files, nor for recipes in the
//! temporary directory.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};
use zoi_core::types;

use crate::trace::{EvalTrace, HostContext, host_value, same_modules};

/// Changed when the entry layout or the meaning of an evaluation changes
/// in a way the binary's identity would not reveal.
const FORMAT: u32 = 4;

/// One kept evaluation.
#[derive(Serialize, Deserialize)]
struct Entry {
    /// [`FORMAT`] when written.
    format: u32,
    /// The Zoi binary that evaluated it ([`binary_identity`]).
    binary: String,
    /// The recipe path, as given to the parser.
    path: String,
    /// The platform it was evaluated for.
    platform: String,
    /// The version it was evaluated for, if one was given.
    version: Option<String>,
    /// Digest of the recipe's text.
    digest: String,
    /// The host values the evaluation read, with their values then.
    inputs: BTreeMap<String, Option<String>>,
    /// The shared modules it loaded, with their digests then.
    modules: BTreeMap<String, Option<String>>,
    /// The evaluated package.
    package: types::Package
}

/// What identifies the running Zoi binary: its path, size and modification
/// time, so a rebuilt or upgraded Zoi does not reuse another's results.
/// `None` when it cannot be told.
fn binary_identity() -> Option<&'static str> {
    static IDENTITY: OnceLock<Option<String>> = OnceLock::new();
    IDENTITY
        .get_or_init(|| {
            let exe = std::env::current_exe().ok()?;
            let meta = std::fs::metadata(&exe).ok()?;
            let modified = meta
                .modified()
                .ok()?
                .duration_since(std::time::UNIX_EPOCH)
                .ok()?;
            Some(format!(
                "{}|{}|{}|{}|{}",
                env!("CARGO_PKG_VERSION"),
                exe.display(),
                meta.len(),
                modified.as_secs(),
                modified.subsec_nanos()
            ))
        })
        .as_deref()
}

/// The directory entries live in, or `None` when evaluations must not be
/// kept (a sysroot is active, or there is no cache directory).
fn cache_dir() -> Option<PathBuf> {
    if zoi_core::sysroot::get_sysroot().is_some() {
        return None;
    }
    zoi_core::cache::get_cache_root()
        .ok()
        .map(|root| root.join("recipe-evals"))
}

/// The file holding the entry for `path` (whose text is `code`) evaluated for
/// `platform`, `version` and `scope`.
///
/// A recipe that names the scope has an entry for each, or two scopes would
/// replace each other's every time. That only decides where an entry is, not
/// whether it holds: a scope that was read is among its inputs.
fn entry_file(
    dir: &Path,
    path: &str,
    platform: &str,
    version: Option<&str>,
    scope: Option<types::Scope>,
    code: &str
) -> PathBuf {
    let scope = scope.filter(|_| code.contains("scope"));
    let key = format!(
        "{FORMAT}\0{path}\0{platform}\0{}\0{scope:?}",
        version.map_or_else(|| "\u{1}".to_string(), |v| format!("={v}"))
    );
    let digest = zoi_core::hash::calculate_string_hash(
        &key,
        zoi_core::hash::DEFAULT_ALGORITHM
    );
    let name = digest.get(..40).unwrap_or(&digest);
    dir.join(format!("{name}.json"))
}

/// Whether `path` is a recipe whose evaluation may be kept: not one in the
/// temporary directory (an unpacked archive, a test's scratch recipe).
fn keepable(path: &str) -> bool {
    let temp = std::env::temp_dir();
    let temp = temp.canonicalize().unwrap_or(temp);
    let file = Path::new(path);
    let file = file.canonicalize().unwrap_or_else(|_| file.to_path_buf());
    !file.starts_with(&temp)
}

/// The kept evaluation of the recipe at `path` (whose text is `code`) for
/// `platform`, `version` and `scope`, if there is one and everything it
/// depends on is unchanged.
pub(crate) fn lookup(
    path: &str,
    platform: &str,
    version: Option<&str>,
    scope: Option<types::Scope>,
    code: &str
) -> Option<types::Package> {
    let dir = cache_dir()?;
    lookup_in(&dir, path, platform, version, scope, code)
}

/// [`lookup`] in the cache directory `dir`.
fn lookup_in(
    dir: &Path,
    path: &str,
    platform: &str,
    version: Option<&str>,
    scope: Option<types::Scope>,
    code: &str
) -> Option<types::Package> {
    let binary = binary_identity()?;
    let bytes =
        std::fs::read(entry_file(dir, path, platform, version, scope, code))
            .ok()?;
    let entry: Entry = serde_json::from_slice(&bytes).ok()?;
    let same = entry.format == FORMAT
        && entry.binary == binary
        && entry.path == path
        && entry.platform == platform
        && entry.version.as_deref() == version
        && entry.digest == zoi_core::hash::bytes_digest(code.as_bytes());
    if !same {
        return None;
    }
    let ctx = HostContext {
        file_path: Some(path),
        scope
    };
    let unchanged = entry.inputs.iter().all(|(key, value)| {
        host_value(key, &ctx).is_ok_and(|now| now == *value)
    }) && same_modules(Path::new(path), &entry.modules);
    unchanged.then_some(entry.package)
}

/// Keeps the evaluation of the recipe at `path` (text `code`) for
/// `platform`, `version` and `scope`, which read what `trace` records and gave
/// `package`. Nothing is kept for an evaluation that made a volatile call;
/// failing to write only means the next run evaluates again.
pub(crate) fn store(
    path: &str,
    platform: &str,
    version: Option<&str>,
    scope: Option<types::Scope>,
    code: &str,
    trace: &EvalTrace,
    package: &types::Package
) {
    if let Some(dir) = cache_dir()
        && keepable(path)
    {
        store_in(&dir, path, platform, version, scope, code, trace, package);
    }
}

/// [`store`] in the cache directory `dir`.
fn store_in(
    dir: &Path,
    path: &str,
    platform: &str,
    version: Option<&str>,
    scope: Option<types::Scope>,
    code: &str,
    trace: &EvalTrace,
    package: &types::Package
) {
    if !trace.is_reusable() {
        return;
    }
    let Some(binary) = binary_identity() else {
        return;
    };
    let entry = Entry {
        format: FORMAT,
        binary: binary.to_string(),
        path: path.to_string(),
        platform: platform.to_string(),
        version: version.map(str::to_string),
        digest: zoi_core::hash::bytes_digest(code.as_bytes()),
        inputs: trace.inputs.clone(),
        modules: trace.modules.clone(),
        package: package.clone()
    };
    let Ok(json) = serde_json::to_vec(&entry) else {
        return;
    };
    if std::fs::create_dir_all(dir).is_err() {
        return;
    }
    let Ok(mut file) = tempfile::NamedTempFile::new_in(dir) else {
        return;
    };
    if std::io::Write::write_all(&mut file, &json).is_ok() {
        let _ = zoi_core::atomic::persist(
            file.into_temp_path(),
            &entry_file(dir, path, platform, version, scope, code)
        );
    }
}

#[cfg(test)]
mod tests {
    use super::{lookup_in, store_in};
    use crate::trace::EvalTrace;

    /// A package named `name`.
    fn package(name: &str) -> zoi_core::types::Package {
        zoi_core::types::Package {
            name: name.to_string(),
            version: Some("1.0".to_string()),
            ..Default::default()
        }
    }

    #[test]
    fn a_kept_evaluation_is_reused_only_while_its_inputs_hold() {
        let dir = tempfile::tempdir().expect("temporary directory");
        let cache = dir.path().join("evals");
        let recipe = dir.path().join("x.pkg.lua");
        let recipe = recipe.to_string_lossy().to_string();
        let code = "metadata({ name = 'x' })";
        let mut trace = EvalTrace::default();
        trace
            .inputs
            .insert("ZOI.scope".to_string(), Some("user".to_string()));
        let user = Some(zoi_core::types::Scope::User);
        store_in(
            &cache,
            &recipe,
            "linux-amd64",
            None,
            user,
            code,
            &trace,
            &package("x")
        );

        let hit = lookup_in(&cache, &recipe, "linux-amd64", None, user, code);
        assert_eq!(hit.map(|p| p.name).as_deref(), Some("x"));
        // Another text, platform, version or scope is another evaluation.
        let edited = "metadata({ name = 'y' })";
        assert!(
            lookup_in(&cache, &recipe, "linux-amd64", None, user, edited)
                .is_none()
        );
        assert!(
            lookup_in(&cache, &recipe, "linux-arm64", None, user, code)
                .is_none()
        );
        assert!(
            lookup_in(&cache, &recipe, "linux-amd64", Some("2"), user, code)
                .is_none()
        );
        let system = Some(zoi_core::types::Scope::System);
        assert!(
            lookup_in(&cache, &recipe, "linux-amd64", None, system, code)
                .is_none()
        );
    }

    /// A recipe that reads the scope is resolved without one and with one in
    /// the same run.
    #[test]
    fn each_scope_a_recipe_reads_has_an_evaluation() {
        let dir = tempfile::tempdir().expect("temporary directory");
        let cache = dir.path().join("evals");
        let recipe = dir.path().join("x.pkg.lua").display().to_string();
        let code = "metadata({ name = 'x-' .. tostring(ZOI.scope) })";
        let user = Some(zoi_core::types::Scope::User);
        for (scope, value) in [(None, None), (user, Some("user"))] {
            let mut trace = EvalTrace::default();
            trace
                .inputs
                .insert("ZOI.scope".to_string(), value.map(str::to_string));
            let name = value.unwrap_or("none");
            store_in(
                &cache,
                &recipe,
                "linux-amd64",
                None,
                scope,
                code,
                &trace,
                &package(name)
            );
        }
        for (scope, name) in [(None, "none"), (user, "user")] {
            let hit =
                lookup_in(&cache, &recipe, "linux-amd64", None, scope, code);
            assert_eq!(hit.map(|p| p.name).as_deref(), Some(name));
        }
    }

    #[test]
    fn a_kept_evaluation_ends_with_the_modules_it_loaded() {
        let dir = tempfile::tempdir().expect("temporary directory");
        let cache = dir.path().join("evals");
        let recipe = dir.path().join("core/x/x.pkg.lua");
        std::fs::create_dir_all(recipe.parent().expect("parent"))
            .expect("package directory");
        std::fs::create_dir_all(dir.path().join("lua-utils"))
            .expect("module directory");
        std::fs::write(dir.path().join("repo.yaml"), "name: r\n")
            .expect("repo.yaml");
        let module = dir.path().join("lua-utils/m.lua");
        std::fs::write(&module, "return 1").expect("module");
        let mut trace = EvalTrace::default();
        trace.modules.insert(
            "m".to_string(),
            crate::trace::lua_util_digest(&recipe, "m")
        );
        trace.modules.insert("gone".to_string(), None);
        let path = recipe.to_string_lossy().to_string();
        let code = "metadata({ name = 'x' })";
        store_in(
            &cache,
            &path,
            "linux-amd64",
            None,
            None,
            code,
            &trace,
            &package("x")
        );
        let hit = || {
            lookup_in(&cache, &path, "linux-amd64", None, None, code).is_some()
        };
        assert!(hit());
        std::fs::write(&module, "return 2").expect("changed module");
        assert!(!hit());
        std::fs::write(&module, "return 1").expect("module as it was");
        assert!(hit());
        std::fs::write(dir.path().join("lua-utils/gone.lua"), "return 3")
            .expect("new module");
        assert!(!hit());
    }

    #[test]
    fn an_evaluation_that_made_a_volatile_call_is_not_kept() {
        let dir = tempfile::tempdir().expect("temporary directory");
        let cache = dir.path().join("evals");
        let recipe = dir.path().join("x.pkg.lua");
        let recipe = recipe.to_string_lossy().to_string();
        let code = "metadata({ name = 'x' })";
        let mut trace = EvalTrace::default();
        trace.volatile.insert("UTILS.FETCH.url".to_string());
        store_in(
            &cache,
            &recipe,
            "linux-amd64",
            None,
            None,
            code,
            &trace,
            &package("x")
        );
        assert!(
            lookup_in(&cache, &recipe, "linux-amd64", None, None, code)
                .is_none()
        );
    }
}
