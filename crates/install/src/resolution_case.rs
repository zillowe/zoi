//! Saving a resolution, so that it can be made again elsewhere: in a test, or
//! by whoever a problem is reported to.
//!
//! With [`FILE_VARIABLE`] set, a resolution that fails is saved, or the last
//! one if none does. The file has all that decides the result: what was asked
//! for, the part of the registries it can be about (see
//! [`zoi_db::Excerpt`]), those of the installed packages, the pins, and the
//! answers this system gave ([`answer`]). It says nothing about the user, and
//! nothing about other installed packages.
//!
//! [`replay`] makes it again from the file alone.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, Mutex, PoisonError};

use anyhow::{Context as _, Result, anyhow, bail};
use colored::Colorize as _;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use zoi_core::pin::PinnedPackage;
use zoi_core::types::{self, InstallManifest, Scope};
use zoi_resolver::{local, resolve};

use crate::older::{Policy, Reinstall};
use crate::pubgrub::{SolverOptions, set_solver_options, solver_options};
use crate::resolver::{DependencyGraph, Inputs, InstallNode, resolve_now};

/// The environment variable with the file to save a resolution to.
pub const FILE_VARIABLE: &str = "ZOI_SAVE_RESOLUTION";

/// The format of a case.
const SCHEMA: &str = "zoi.resolution.v1";

/// The file in a case that has everything but the registries.
const CASE_FILE: &str = "case.json";

/// The directory in a case with the registries, as `ZOI_DB_DIR`.
const REGISTRIES: &str = "db";

/// Files next to a recipe that are larger are not something it reads.
const MAX_RECIPE_FILE: u64 = 256 * 1024;

/// What a resolution came to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// It was resolved.
    Resolved {
        /// The packages with their full versions
        /// (`#handle@repo/name:sub 1.0-1`), sorted.
        packages: Vec<String>,
        /// The dependencies other package managers provide, sorted.
        external: Vec<String>
    },
    /// It failed, with this error.
    Failed(String)
}

/// What a resolution is decided by, but for the registries.
#[derive(Debug, Serialize, Deserialize)]
struct Case {
    /// The format, [`SCHEMA`].
    schema: String,
    /// The version of Zoi that saved it.
    zoi: String,
    /// The platform it is for.
    platform: String,
    /// Whether the system was a `ZoiOS`.
    zoios: bool,
    /// What was asked for.
    sources: Vec<String>,
    /// The scope installed into, if not each package's own.
    scope: Option<Scope>,
    /// Whether every optional dependency was included.
    all_optional: bool,
    /// The build type whose build dependencies were meant.
    build_type: Option<String>,
    /// What was installed again.
    reinstall: Reinstall,
    /// The choices of the command line.
    options: SolverOptions,
    /// The settings that matter.
    config: types::Config,
    /// The versions a project requires.
    project: Option<Value>,
    /// The pins.
    pins: Vec<PinnedPackage>,
    /// The installed packages it can be about, without their files.
    installed: Vec<InstallManifest>,
    /// What this system answered (see [`answer`]).
    answers: BTreeMap<String, Value>,
    /// What it came to.
    outcome: Outcome
}

/// Where the answers of [`answer`] come from.
#[derive(Default)]
enum Answers {
    /// This system.
    #[default]
    System,
    /// This system, and they are noted here.
    Noted(BTreeMap<String, Value>),
    /// A case.
    Given(BTreeMap<String, Value>)
}

/// The answers of this process.
static ANSWERS: LazyLock<Mutex<Answers>> = LazyLock::new(Mutex::default);

/// Whether [`ANSWERS`] is anything but this system: asked without the lock.
static IN_USE: AtomicBool = AtomicBool::new(false);

/// Whether a failed resolution was saved: one that follows does not replace
/// it.
static SAVED_FAILURE: AtomicBool = AtomicBool::new(false);

/// Uses `answers` from now on, and returns what was used before.
fn use_answers(answers: Answers) -> Answers {
    IN_USE.store(!matches!(answers, Answers::System), Ordering::SeqCst);
    std::mem::replace(
        &mut *ANSWERS.lock().unwrap_or_else(PoisonError::into_inner),
        answers
    )
}

/// The answer to the question `key` about this system or a server, which
/// `ask` finds out. It is part of a case; when that is made again, a question
/// nobody asked then has the default answer.
pub(crate) fn answer<T: Serialize + DeserializeOwned + Default>(
    key: impl FnOnce() -> String,
    ask: impl FnOnce() -> T
) -> T {
    if !IN_USE.load(Ordering::SeqCst) {
        return ask();
    }
    let key = key();
    if let Answers::Given(given) =
        &*ANSWERS.lock().unwrap_or_else(PoisonError::into_inner)
    {
        return given
            .get(&key)
            .and_then(|value| serde_json::from_value(value.clone()).ok())
            .unwrap_or_default();
    }
    // Without the lock: this can take long, and ask something itself.
    let found = ask();
    if let Answers::Noted(noted) =
        &mut *ANSWERS.lock().unwrap_or_else(PoisonError::into_inner)
        && let Ok(value) = serde_json::to_value(&found)
    {
        noted.insert(key, value);
    }
    found
}

/// The file to save a resolution to, if one is wanted and none that failed
/// was saved.
pub(crate) fn wanted() -> Option<PathBuf> {
    if IN_USE.load(Ordering::SeqCst) || SAVED_FAILURE.load(Ordering::SeqCst) {
        return None;
    }
    std::env::var_os(FILE_VARIABLE)
        .filter(|file| !file.is_empty())
        .map(PathBuf::from)
}

/// How a case names `node`.
fn label(node: &InstallNode) -> String {
    let id = zoi_core::progress::package_name(
        &node.registry_handle,
        &node.pkg.repo,
        &node.pkg.name,
        node.sub_package.as_deref()
    );
    let version = zoi_core::version::file_version(
        node.pkg.epoch,
        &node.version,
        &node.revision
    );
    format!("{id} {version}")
}

/// What `result` came to.
fn outcome_of(result: &Result<(DependencyGraph, Vec<String>)>) -> Outcome {
    match result {
        Ok((graph, external)) => {
            let mut packages: Vec<String> =
                graph.nodes.values().map(label).collect();
            packages.sort();
            let mut external = external.clone();
            external.sort();
            Outcome::Resolved { packages, external }
        }
        Err(e) => Outcome::Failed(format!("{e:#}"))
    }
}

/// Whether `policy` has only the newest build of `node` used, as a question of
/// [`answer`].
fn newest_only(node: &InstallNode) -> String {
    format!("newest-only {}", label(node))
}

/// Resolves `inputs` like [`resolve_now`], and saves that to `file`. A case
/// that cannot be saved is a warning.
///
/// # Errors
///
/// Returns the error of the resolution.
pub(crate) fn resolve_and_save(
    file: &Path,
    inputs: &Inputs<'_>,
    policy: &Policy<'_>
) -> Result<(DependencyGraph, Vec<String>)> {
    use_answers(Answers::Noted(BTreeMap::new()));
    let tells = |node: &InstallNode| {
        answer(
            || newest_only(node),
            || policy.newest_only.is_some_and(|tells| tells(node))
        )
    };
    let result = resolve_now(
        inputs,
        &Policy {
            newest_only: Some(&tells),
            ..*policy
        }
    );
    let Answers::Noted(answers) = use_answers(Answers::System) else {
        return result;
    };
    match save(file, inputs, policy, answers, outcome_of(&result)) {
        Ok(()) => {
            SAVED_FAILURE.store(result.is_err(), Ordering::SeqCst);
            eprintln!(
                "{} Saved this resolution to {}.",
                "::".bold().blue(),
                file.display()
            );
        }
        Err(e) => eprintln!(
            "{} This resolution was not saved: {e:#}",
            "Warning:".yellow().bold()
        )
    }
    result
}

/// Whether `source` is something else than a package of a registry.
fn is_elsewhere(source: &str) -> bool {
    source.contains("://")
        || source.starts_with(['.', '/', '~'])
        || source.contains(".pkg.lua")
        || Path::new(source).exists()
}

/// Writes the case of `inputs` and `policy` to `file`.
///
/// # Errors
///
/// Returns an error if it is about more than packages of registries, or
/// something cannot be read or written.
fn save(
    file: &Path,
    inputs: &Inputs<'_>,
    policy: &Policy<'_>,
    answers: BTreeMap<String, Value>,
    outcome: Outcome
) -> Result<()> {
    if let Some(source) = inputs.sources.iter().find(|s| is_elsewhere(s)) {
        bail!("{source} is not from a registry");
    }
    let dir = tempfile::tempdir()?;
    let config = zoi_core::config::read_config()?;
    let mut wanted: HashSet<String> = inputs
        .sources
        .iter()
        .flat_map(|s| zoi_db::words(s))
        .collect();
    let options = solver_options();
    for entry in options.choose.iter().chain(&options.with) {
        wanted.extend(zoi_db::words(entry));
    }

    let registries: Vec<&types::Registry> = config
        .default_registry
        .iter()
        .chain(&config.added_registries)
        .collect();
    let mut excerpts = Vec::new();
    for registry in &registries {
        if zoi_db::get_db_path(&registry.handle)?.is_file() {
            excerpts.push((
                registry.handle.as_str(),
                zoi_db::Excerpt::open(
                    &registry.handle,
                    inputs.build_type.is_some()
                )?
            ));
        }
    }
    let mut grown = true;
    while grown {
        grown = false;
        for (_, excerpt) in &mut excerpts {
            grown |= excerpt.grow(&mut wanted);
        }
    }
    let mut names: BTreeSet<String> = BTreeSet::new();
    for (handle, excerpt) in &excerpts {
        names.extend(excerpt.names());
        let root = dir.path().join(REGISTRIES);
        fs::create_dir_all(&root)?;
        let recipes = excerpt.write(&root.join(format!("{handle}.db")))?;
        copy_registry(
            &resolve::registry_dir(handle)?,
            &root.join(handle),
            &recipes
        )?;
    }

    let is_about = |name: &str| names.contains(&name.to_lowercase());
    let project = inputs
        .project_config
        .clone()
        .or_else(|| zoi_project::config::load().ok())
        .map(|mut project| {
            project.pkgs_v2.retain(|key, _| {
                zoi_db::words(key).iter().any(|word| is_about(word))
            });
            serde_json::to_value(project.pkgs_v2)
        })
        .transpose()?;
    let mut pins = zoi_core::pin::get_pinned_packages()?;
    if inputs.scope == Some(Scope::System) {
        pins.extend(zoi_core::pin::get_system_pinned_packages()?);
    }
    pins.retain(|pin| names.iter().any(|name| pin.is_for(name)));

    let case = Case {
        schema: SCHEMA.to_string(),
        zoi: env!("CARGO_PKG_VERSION").to_string(),
        platform: zoi_core::utils::get_platform()?,
        zoios: zoi_core::utils::is_zoios(),
        sources: inputs.sources.to_vec(),
        scope: inputs.scope,
        all_optional: inputs.all_optional,
        build_type: inputs.build_type.map(str::to_string),
        reinstall: policy.reinstall,
        options,
        config: reduced_config(&config),
        project,
        pins,
        installed: local::get_installed_packages()?
            .into_iter()
            .filter(|manifest| is_about(&manifest.name))
            .map(reduced_manifest)
            .collect(),
        answers,
        outcome
    };
    let mut case = serde_json::to_value(case)?;
    remove_personal(&mut case);
    fs::write(
        dir.path().join(CASE_FILE),
        serde_json::to_string_pretty(&case)?
    )?;
    pack(dir.path(), file)
}

/// The settings of `config` a resolution looks at. Of the registries only the
/// handles: their addresses can be secret.
fn reduced_config(config: &types::Config) -> types::Config {
    let handle_of = |registry: &types::Registry| types::Registry {
        handle: registry.handle.clone(),
        url: format!("https://{}.invalid", registry.handle),
        ..Default::default()
    };
    types::Config {
        repos: config.repos.clone(),
        default_registry: config.default_registry.as_ref().map(handle_of),
        added_registries: config
            .added_registries
            .iter()
            .map(handle_of)
            .collect(),
        native_package_manager: config.native_package_manager.clone(),
        package_managers: config.package_managers.clone(),
        max_resolution_depth: config.max_resolution_depth,
        strict_auto_deps: crate::pubgrub::strict_auto_deps(),
        ..Default::default()
    }
}

/// `manifest` without what a resolution does not look at.
fn reduced_manifest(manifest: InstallManifest) -> InstallManifest {
    InstallManifest {
        description: String::new(),
        bins: None,
        alternatives: None,
        backup: None,
        service: None,
        installed_files: Vec::new().into(),
        file_digests: None,
        sandbox: None,
        completions: None,
        ..manifest
    }
}

/// Takes the home directory and credentials in addresses out of the texts in
/// `value`.
fn remove_personal(value: &mut Value) {
    static CREDENTIALS: LazyLock<Option<regex::Regex>> =
        LazyLock::new(|| regex::Regex::new(r"://[^/@\s]+@").ok());
    match value {
        Value::String(text) => {
            if let Some(home) = zoi_core::utils::get_user_home()
                && home.parent().is_some()
            {
                *text = text.replace(&*home.to_string_lossy(), "~");
            }
            if let Some(credentials) = &*CREDENTIALS {
                *text = credentials.replace_all(text, "://").into_owned();
            }
        }
        Value::Array(values) => values.iter_mut().for_each(remove_personal),
        Value::Object(fields) => {
            fields.values_mut().for_each(remove_personal);
        }
        _ => {}
    }
}

/// Copies what a resolution reads of the registry in `from` to `to`: its
/// description, what recipes share, and `recipes` with the small files next to
/// them.
///
/// # Errors
///
/// Returns an error if a file cannot be read or written.
fn copy_registry(from: &Path, to: &Path, recipes: &[String]) -> Result<()> {
    fs::create_dir_all(to)?;
    let copy_files = |dir: &Path, all: bool| -> Result<()> {
        let source = from.join(dir);
        let Ok(entries) = fs::read_dir(&source) else {
            return Ok(());
        };
        for entry in entries {
            let entry = entry?;
            let meta = entry.metadata()?;
            let name = entry.file_name();
            let is_yaml =
                Path::new(&name).extension().is_some_and(|e| e == "yaml");
            if !meta.is_file()
                || meta.len() > MAX_RECIPE_FILE
                || !(all || is_yaml)
            {
                continue;
            }
            let target = to.join(dir);
            fs::create_dir_all(&target)?;
            fs::copy(entry.path(), target.join(name))?;
        }
        Ok(())
    };
    copy_files(Path::new(""), false)?;
    copy_files(Path::new("lua-utils"), true)?;
    for recipe in recipes {
        // From the index, which was downloaded.
        zoi_core::utils::safe_join(from, Path::new(recipe))?;
        if let Some(dir) = Path::new(recipe).parent() {
            copy_files(dir, true)?;
        }
    }
    Ok(())
}

/// Packs the files in `dir` into `file`.
///
/// # Errors
///
/// Returns an error if a file cannot be read or written.
fn pack(dir: &Path, file: &Path) -> Result<()> {
    let output = fs::File::create(file)
        .with_context(|| format!("could not write {}", file.display()))?;
    let mut archive = tar::Builder::new(zstd::Encoder::new(output, 12)?);
    // Not who owns the files here.
    archive.mode(tar::HeaderMode::Deterministic);
    archive.append_dir_all("", dir)?;
    archive.into_inner()?.finish()?;
    Ok(())
}

/// Unpacks the case in `file` into the directory `dir` and returns what its
/// [`CASE_FILE`] says.
///
/// # Errors
///
/// Returns an error if the file is not a case this Zoi can read.
fn unpack(file: &Path, dir: &Path) -> Result<Case> {
    let input = fs::File::open(file)
        .with_context(|| format!("could not read {}", file.display()))?;
    tar::Archive::new(zstd::Decoder::new(input)?)
        .unpack(dir)
        .with_context(|| format!("{} is damaged", file.display()))?;
    let text = fs::read_to_string(dir.join(CASE_FILE))
        .with_context(|| format!("{} is no saved case", file.display()))?;
    let case: Value = serde_json::from_str(&text)?;
    let schema = case.get("schema").and_then(Value::as_str);
    if schema != Some(SCHEMA) {
        bail!(
            "this Zoi reads {SCHEMA}, not {}",
            schema.unwrap_or("something without a name")
        );
    }
    Ok(serde_json::from_value(case)?)
}

/// Has the case in `file` say that it came to `outcome`.
///
/// # Errors
///
/// Returns an error if the file cannot be read or written.
pub fn set_outcome(file: &Path, outcome: Outcome) -> Result<()> {
    let dir = tempfile::tempdir()?;
    let case = Case {
        outcome,
        ..unpack(file, dir.path())?
    };
    fs::write(
        dir.path().join(CASE_FILE),
        serde_json::to_string_pretty(&case)?
    )?;
    pack(dir.path(), file)
}

/// A resolution that was made again.
#[derive(Debug)]
pub struct Replayed {
    /// The version of Zoi that saved it.
    pub zoi: String,
    /// The platform it is for.
    pub platform: String,
    /// What it came to there.
    pub saved: Outcome,
    /// What it comes to here.
    pub now: Outcome
}

/// Makes the resolution saved in `file` again, in the empty directory `dir`.
/// This process is for that alone from then on: `dir` is its current
/// directory and its root, and it is offline.
///
/// # Errors
///
/// Returns an error if the file is not a case this Zoi can read.
pub fn replay(file: &Path, dir: &Path) -> Result<Replayed> {
    let case = unpack(file, dir)?;
    let etc = dir.join("etc");
    fs::create_dir_all(&etc)?;
    let system = if case.zoios { "zoios" } else { "linux" };
    fs::write(etc.join("os-release"), format!("ID={system}\n"))?;
    std::env::set_current_dir(dir)?;
    zoi_core::sysroot::set_sysroot(dir.to_path_buf());
    zoi_core::utils::set_db_dir_override(Some(dir.join(REGISTRIES)));
    zoi_core::offline::set_offline(true);
    zoi_db::close_cached_connections();
    zoi_core::utils::invalidate_run_caches();
    zoi_core::config::write_user_config(&case.config)?;
    zoi_core::pin::write_pinned_packages(&case.pins)?;
    for manifest in &case.installed {
        local::write_manifest(manifest)?;
    }
    zoi_core::utils::invalidate_run_caches();
    set_solver_options(case.options);

    let project = case
        .project
        .map(|pkgs| {
            serde_json::from_value(serde_json::json!({
                "name": "case",
                "pkgs_v2": pkgs,
            }))
        })
        .transpose()
        .map_err(|e| anyhow!("the project in it cannot be read: {e}"))?;
    let tells =
        |node: &InstallNode| answer(|| newest_only(node), bool::default);
    let before = use_answers(Answers::Given(case.answers));
    let result = resolve_now(
        &Inputs {
            sources: &case.sources,
            scope: case.scope,
            yes: true,
            all_optional: case.all_optional,
            build_type: case.build_type.as_deref(),
            quiet: true,
            project_config: project
        },
        &Policy {
            reinstall: case.reinstall,
            newest_only: Some(&tells),
            silent: true
        }
    );
    use_answers(before);
    let mut now = serde_json::to_value(outcome_of(&result))?;
    remove_personal(&mut now);
    Ok(Replayed {
        zoi: case.zoi,
        platform: case.platform,
        saved: case.outcome,
        now: serde_json::from_value(now)?
    })
}
