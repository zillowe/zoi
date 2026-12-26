/// Command-line arguments for the `install` command.
pub mod args;
/// High-level installation orchestration.
pub mod orchestrator;

use anyhow::Result;
use colored::Colorize;
use zoi_project as project;

use crate::pkg::types;

/// How an install that did not fail ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Everything asked for is installed now.
    Installed,
    /// There was nothing to install: it is all there already, or nothing was
    /// asked for.
    NothingToDo,
    /// The user declined it, and nothing was changed.
    Declined,
    /// It was a dry run.
    Planned
}

/// Whether the source `dep` is a Zoi package, not one of another package
/// manager.
fn is_zoi_package(dep: &str) -> bool {
    !zoi_deps::parse_dependency_string(dep)
        .is_ok_and(|parsed| parsed.manager != "zoi")
}

/// The source to install for `dep`, a dependency as a recipe has it: a Zoi
/// package without its `zoi:`, as a user would name it.
fn source_of(dep: &str) -> String {
    match zoi_deps::parse_dependency_string(dep) {
        Ok(parsed) if parsed.manager == "zoi" => match &parsed.version_str {
            Some(version) => format!("{}@{version}", parsed.package),
            None => parsed.package.to_string()
        },
        _ => dep.to_string()
    }
}

/// The primary high-level orchestration for the `zoi install` command.
///
/// Returns how it ended: the user declining the install is not an error.
///
/// # Errors
///
/// Returns an error if the installation process fails.
pub fn run(
    sources: &[String],
    repo: Option<String>,
    force: bool,
    all_optional: bool,
    yes: bool,
    scope: Option<crate::cli::InstallScope>,
    local: bool,
    global: bool,
    save: bool,
    deps_only: bool,
    build_deps_only: bool,
    build_type: Option<&str>,
    dry_run: bool,
    plugin_manager: Option<&crate::pkg::plugin::PluginManager>,
    build: bool,
    frozen: bool,
    explain: bool,
    plan_json: bool,
    retry: u32,
    verbose: bool,
    purl: bool,
    keep_siblings: bool,
    project_config: Option<project::config::ProjectConfig>
) -> Result<Outcome> {
    if plan_json && !dry_run {
        return Err(anyhow::anyhow!("--plan-json requires --dry-run"));
    }
    let mut resolved_scope = scope.map(|s| match s {
        crate::cli::InstallScope::User => types::Scope::User,
        crate::cli::InstallScope::System => types::Scope::System,
        crate::cli::InstallScope::Project => types::Scope::Project
    });

    if local {
        resolved_scope = Some(types::Scope::Project);
    } else if global {
        resolved_scope = Some(types::Scope::User);
    }

    // In a project, the project's store unless its zoi.lua sets
    // `config.local = false`.
    let scope =
        resolved_scope.unwrap_or_else(project::config::resolve_fallback_scope);

    // --build-deps-only resolves the package definitions up front and turns
    // their declared build dependencies into the install sources. This works
    // for any source type (local .pkg.lua, registry package, URL, git).
    let effective_sources: Vec<String> = if build_deps_only {
        if sources.is_empty() && repo.is_none() {
            return Err(anyhow::anyhow!(
                "--build-deps-only requires at least one package source."
            ));
        }
        let platform = zoi_core::utils::get_platform()?;
        let mut all_build_deps: Vec<String> = Vec::new();
        for source in sources {
            let resolved = zoi_resolver::resolve::resolve_source(
                source,
                Some(scope),
                true,
                yes
            )?;
            let deps = crate::pkg::package::build::get_build_dependencies(
                resolved.path.as_path(),
                build_type,
                &platform,
                None,
                false
            )?
            .unwrap_or_default();
            if !plan_json {
                println!(
                    "{} Build dependencies for {source}: {}",
                    "::".bold().blue(),
                    if deps.is_empty() {
                        "none".dimmed().to_string()
                    } else {
                        deps.join(", ")
                    }
                );
            }
            all_build_deps.extend(deps.iter().map(|dep| source_of(dep)));
        }
        // Dependencies, so a name several packages match is met by one of
        // them.
        let names: Vec<String> = all_build_deps
            .iter()
            .filter(|dep| is_zoi_package(dep))
            .cloned()
            .collect();
        for dep in &mut all_build_deps {
            if is_zoi_package(dep) {
                *dep = zoi_install::resolver::exact_dependency(
                    dep,
                    &names,
                    Some(scope),
                    yes
                );
            }
        }
        all_build_deps.sort();
        all_build_deps.dedup();
        if all_build_deps.is_empty() {
            if plan_json {
                return orchestrator::emit_empty_plan(scope, frozen, retry, 0);
            }
            println!(
                "{}",
                "Nothing to install - no build dependencies found.".green()
            );
            return Ok(Outcome::NothingToDo);
        }
        all_build_deps
    } else {
        sources.to_vec()
    };

    let options = orchestrator::InstallOptions {
        scope,
        force,
        all_optional,
        yes,
        save,
        deps_only,
        build_type,
        dry_run,
        plugin_manager,
        build,
        frozen,
        explain,
        plan_json,
        retry,
        verbose,
        purl,
        keep_siblings,
        project_config
    };

    let orchestrator = orchestrator::Orchestrator::new(options);
    orchestrator.run(&effective_sources, repo)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `zoi:@core/gcc` would be the sub-package `@core/gcc` of `zoi`.
    #[test]
    fn a_build_dependency_is_installed_as_the_package_it_names() {
        for (dep, source) in [
            ("zoi:@core/gcc", "@core/gcc"),
            ("zoi:@core/glibc:dev", "@core/glibc:dev"),
            ("zoi:make", "make"),
            ("native:make", "native:make")
        ] {
            assert_eq!(source_of(dep), source);
            assert_eq!(is_zoi_package(source), dep.starts_with("zoi:"));
        }
        let request = zoi_resolver::resolve::parse_source_string(&source_of(
            "zoi:@core/glibc:dev"
        ))
        .expect("a source");
        assert_eq!(request.name, "glibc");
        assert_eq!(request.repo.as_deref(), Some("core"));
        assert_eq!(request.sub_package.as_deref(), Some("dev"));
    }
}
