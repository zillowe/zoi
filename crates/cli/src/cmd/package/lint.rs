//! Implementation of the `package lint` command.
//!
//! Checks built `.zpa` archives for packaging faults: ELF hardening, build
//! paths in RPATH/RUNPATH, debug information outside `:debug`, permissions,
//! libtool archives, static libraries, licenses and empty sub-packages.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow};
use colored::Colorize;

use crate::pkg::lint::{
    CHECKS, DeclaredDep, Finding, Level, Provider, dependency_findings,
    lint_archive, lint_recipe
};
use crate::pkg::types;

/// The exit status when an archive has errors (or warnings, with `--strict`).
const EXIT_FINDINGS: i32 = 1;

/// Arguments for the `zoi package lint` command.
#[derive(clap::Parser, Debug)]
pub struct LintCommand {
    /// Built `.zpa` archives to check
    #[arg(required_unless_present_any = ["list", "recipe"])]
    pub archives: Vec<PathBuf>,

    /// The package's recipe, whose `lint_ignore` waives checks and whose
    /// versions and `sources` are checked too
    #[arg(long)]
    pub recipe: Option<PathBuf>,

    /// Checks to leave out, comma-separated (see --list)
    #[arg(long, value_delimiter = ',')]
    pub ignore: Vec<String>,

    /// Fail on warnings too, not only on errors
    #[arg(long)]
    pub strict: bool,

    /// Print the findings as JSON
    #[arg(long)]
    pub json: bool,

    /// List every check with its level and exit
    #[arg(long)]
    pub list: bool
}

/// Prints every check, its level and what it finds.
fn list_checks() {
    for check in CHECKS {
        let level = match check.level {
            Level::Error => check.level.to_string().red(),
            Level::Warning => check.level.to_string().yellow(),
            Level::Info => check.level.to_string().blue()
        };
        println!("{:<22} {level:<8} {}", check.keyword, check.description);
    }
}

/// The recipe `--recipe` names, evaluated.
///
/// # Errors
///
/// Returns an error if it cannot be evaluated.
fn recipe_package(cmd: &LintCommand) -> Result<Option<types::Package>> {
    let Some(recipe) = &cmd.recipe else {
        return Ok(None);
    };
    let path = recipe
        .to_str()
        .ok_or_else(|| anyhow!("The recipe path is not UTF-8"))?;
    Ok(Some(crate::pkg::lua::parser::parse_lua_package(
        path, None, None, true
    )?))
}

/// The checks to leave out: `--ignore` and the recipe's `lint_ignore`.
fn waived(
    cmd: &LintCommand,
    recipe: Option<&types::Package>
) -> HashSet<String> {
    let mut ignore: HashSet<String> = cmd
        .ignore
        .iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    if let Some(pkg) = recipe {
        ignore.extend(pkg.lint_ignore.clone().unwrap_or_default());
    }
    for keyword in &ignore {
        if !CHECKS.iter().any(|check| check.keyword == keyword) {
            eprintln!(
                "{} Unknown check '{keyword}' (see zoi package lint --list)",
                "Warning:".yellow()
            );
        }
    }
    ignore
}

/// The handles of the configured registries.
fn registry_handles() -> Vec<String> {
    crate::pkg::config::read_config()
        .map(|config| {
            config
                .default_registry
                .iter()
                .chain(&config.added_registries)
                .map(|r| r.handle.clone())
                .filter(|h| !h.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

/// The recipe's runtime dependencies for each sub-package of `manifest`,
/// with what their archives provide as far as the synced registries know.
fn declared_deps(
    pkg: &types::Package,
    manifest: &types::PooledZpaManifest
) -> BTreeMap<String, Vec<DeclaredDep>> {
    let mut out = BTreeMap::new();
    let Some(dependencies) = &pkg.dependencies else {
        return out;
    };
    for sub in manifest.mappings.keys() {
        let sub_opt = Some(sub.as_str()).filter(|s| !s.is_empty());
        let runtime =
            dependencies.resolve(&[], &[], sub_opt, true, None).runtime;
        let mut deps = Vec::new();
        for dep in runtime
            .iter()
            .flat_map(|d| crate::pkg::dependencies::dependency_terms(d))
        {
            let Ok(parsed) =
                crate::pkg::dependencies::parse_dependency_string(&dep)
            else {
                continue;
            };
            if parsed.manager != "zoi" {
                continue;
            }
            let Ok(request) =
                crate::pkg::resolve::parse_source_string(parsed.package)
            else {
                continue;
            };
            let provides = crate::pkg::resolve::resolve_source(
                parsed.package,
                None,
                true,
                true
            )
            .ok()
            .and_then(|resolved| {
                crate::pkg::db::get_detected_deps(
                    resolved.registry_handle.as_deref()?,
                    resolved.repo_name.as_deref()?,
                    &request.name,
                    request.sub_package.as_deref(),
                    None
                )
                .ok()
                .flatten()
            })
            .map(|detected| detected.provides);
            deps.push(DeclaredDep {
                label: dep.clone(),
                name: request.name.clone(),
                sub_package: request.sub_package.clone(),
                provides
            });
        }
        out.insert(sub.clone(), deps);
    }
    out
}

/// The capabilities the archives at `archives` provide (keys, with symbol
/// versions): another sub-package of the same build may provide what one
/// needs before any of them is published.
fn built_capabilities(archives: &[PathBuf]) -> HashSet<String> {
    let mut caps = HashSet::new();
    for archive in archives {
        let Ok(manifest) = crate::pkg::delta::read_manifest(archive) else {
            continue;
        };
        for provide in manifest
            .mappings
            .values()
            .filter_map(|m| m.detected_deps.as_ref())
            .flat_map(|d| d.provides.iter())
        {
            if let Some(cap) = zoi_core::autodeps::Capability::parse(provide) {
                caps.insert(match &cap.symbol_version {
                    Some(version) => format!("{}({version})", cap.key()),
                    None => cap.key()
                });
            }
        }
    }
    caps
}

/// The packages that meet `req`: the archives being checked (`built`, as
/// the recipe `name`), and those of the synced registries `handles`. The
/// registries' published file lists are loaded (`lists`) only when a
/// library or pkg-config file is looked for and their databases do not
/// have it.
fn providers(
    handles: &[String],
    lists: &crate::pkg::sync::index::LazyFileLists,
    built: &HashSet<String>,
    name: &str,
    req: &zoi_core::autodeps::Requirement
) -> Vec<Provider> {
    let mut out: Vec<Provider> = Vec::new();
    if req.constraints.is_empty()
        && req.capabilities().iter().all(|cap| built.contains(cap))
    {
        out.push(Provider {
            label: "this build".to_string(),
            name: name.to_string(),
            sub_package: None
        });
    }
    for handle in handles {
        let mut rows =
            crate::pkg::db::find_capability_providers(handle, &req.key)
                .unwrap_or_default();
        // Packages built before builds recorded what they provide, by the
        // library file they ship.
        if rows.is_empty() {
            rows = file_providers(handle, &req.key);
            if rows.is_empty() && lists.load(handle) {
                rows = file_providers(handle, &req.key);
            }
        }
        for row in rows {
            if !req.version_satisfied(row.capability_version.as_deref()) {
                continue;
            }
            let label = match &row.sub_package {
                Some(sub) => format!("@{}/{}:{sub}", row.repo, row.name),
                None => format!("@{}/{}", row.repo, row.name)
            };
            if !out.iter().any(|p| p.label == label) {
                out.push(Provider {
                    label,
                    name: row.name,
                    sub_package: row.sub_package
                });
            }
        }
    }
    // A split package's own row stands for its default sub-package, which
    // is listed too.
    let split: HashSet<String> = out
        .iter()
        .filter(|p| p.sub_package.is_some())
        .map(|p| p.name.clone())
        .collect();
    out.retain(|p| p.sub_package.is_some() || !split.contains(&p.name));
    out
}

/// The packages of registry `handle` that ship the library or pkg-config
/// file the capability `key` names (`so:libz.so.1`, `pkgconfig:zlib`).
fn file_providers(
    handle: &str,
    key: &str
) -> Vec<crate::pkg::db::CapabilityProvider> {
    if let Some(name) = key.strip_prefix(zoi_core::autodeps::SO_PREFIX) {
        crate::pkg::db::find_library_file_providers(handle, name)
            .unwrap_or_default()
    } else if let Some(name) =
        key.strip_prefix(zoi_core::autodeps::PKGCONFIG_PREFIX)
    {
        crate::pkg::db::find_pkgconfig_file_providers(handle, name)
            .unwrap_or_default()
    } else {
        Vec::new()
    }
}

/// The dependency findings of the archive at `archive` (see
/// [`dependency_findings`]): none when no registry is synced to compare
/// against.
///
/// # Errors
///
/// Returns an error if the archive cannot be read.
fn dependency_report(
    archive: &Path,
    built: &HashSet<String>,
    recipe: Option<&types::Package>,
    ignore: &HashSet<String>
) -> Result<Vec<Finding>> {
    let handles = registry_handles();
    if handles.is_empty() {
        return Ok(Vec::new());
    }
    // Packages built before builds recorded what they provide are found by
    // their files: the published file lists are loaded the first time a
    // search needs them.
    let lists = crate::pkg::sync::index::LazyFileLists::default();
    let manifest = crate::pkg::delta::read_manifest(archive)?;
    let declared = recipe.map(|pkg| declared_deps(pkg, &manifest));
    let name = recipe.map(|pkg| pkg.name.as_str()).unwrap_or_default();
    Ok(dependency_findings(
        &manifest,
        declared.as_ref(),
        |req| providers(&handles, &lists, built, name, req),
        ignore
    ))
}

/// Prints `findings` of the archive `name` for people.
fn print_findings(name: &str, findings: &[Finding]) {
    if findings.is_empty() {
        println!("{} {name}: no findings", "::".bold().green());
        return;
    }
    println!("{} {name}:", "::".bold().blue());
    for finding in findings {
        let line = finding.to_string();
        let line = match finding.level {
            Level::Error => line.red(),
            Level::Warning => line.yellow(),
            Level::Info => line.normal()
        };
        println!("  {line}");
    }
}

/// Runs the `package lint` command: checks each archive (see [`check`]), and
/// exits with status 1 when one fails.
///
/// # Errors
///
/// Returns an error if an archive or the recipe cannot be read.
pub fn run(cmd: &LintCommand) -> Result<()> {
    if !check(cmd)? {
        std::process::exit(EXIT_FINDINGS);
    }
    Ok(())
}

/// Checks each archive and prints what it found. Returns whether they pass:
/// whether there are no errors (with `--strict`, no warnings either).
///
/// # Errors
///
/// Returns an error if an archive or the recipe cannot be read.
pub fn check(cmd: &LintCommand) -> Result<bool> {
    if cmd.list {
        list_checks();
        return Ok(true);
    }
    let recipe = recipe_package(cmd)?;
    let ignore = waived(cmd, recipe.as_ref());
    let strip = recipe
        .as_ref()
        .and_then(|pkg| pkg.debug.as_ref())
        .map(|debug| debug.strip)
        .unwrap_or_default();
    let built = built_capabilities(&cmd.archives);
    let mut failing = false;
    let mut report = serde_json::Map::new();
    if let Some(recipe) = &cmd.recipe {
        let findings = lint_recipe(recipe, &ignore)?;
        failing |= findings.iter().any(|finding| {
            finding.level == Level::Error
                || (cmd.strict && finding.level == Level::Warning)
        });
        let name = recipe.display().to_string();
        if cmd.json {
            report.insert(name, serde_json::to_value(&findings)?);
        } else {
            print_findings(&name, &findings);
        }
    }
    for archive in &cmd.archives {
        let mut findings = lint_archive(archive, &ignore, strip)?;
        findings.extend(dependency_report(
            archive,
            &built,
            recipe.as_ref(),
            &ignore
        )?);
        findings.sort_by_key(|finding| finding.level);
        failing |= findings.iter().any(|finding| {
            finding.level == Level::Error
                || (cmd.strict && finding.level == Level::Warning)
        });
        let name = archive.display().to_string();
        if cmd.json {
            report.insert(name, serde_json::to_value(&findings)?);
        } else {
            print_findings(&name, &findings);
        }
    }
    if cmd.json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    }
    Ok(!failing)
}
