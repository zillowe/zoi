//! The audit command checks for vulnerabilities in installed or available
//! packages.
use anyhow::{Result, anyhow};
use colored::Colorize;
use comfy_table::presets::UTF8_FULL;
use comfy_table::{Attribute, Cell, ContentArrangement, Table};
use serde_json::{Value, json};

use crate::pkg::{config, db, local, types};

/// The status `zoi audit` exits with when it finds vulnerable packages, so a
/// script can tell that from a failed audit (1).
pub const VULNERABLE_EXIT_CODE: i32 = 3;

/// An advisory, with the repository and the registry it is from.
type KnownAdvisory = (types::Advisory, String, String);

/// An installed package an advisory is about.
type Match = (types::Advisory, types::InstallManifest);

/// The advisories of `registries`, and the registries whose advisories could
/// not be read, with the reason.
fn load_advisories(
    registries: Vec<String>
) -> (Vec<KnownAdvisory>, Vec<(String, String)>) {
    let mut advisories = Vec::new();
    let mut failed = Vec::new();
    for handle in registries {
        // Opening a database that does not exist would create an empty one.
        let known = db::get_db_path(&handle).and_then(|path| {
            if path.is_file() {
                db::list_all_advisories(&handle)
            } else {
                Err(anyhow!("it is not synced (run `zoi sync`)"))
            }
        });
        match known {
            Ok(known) => advisories.extend(
                known
                    .into_iter()
                    .map(|(adv, repo)| (adv, repo, handle.clone()))
            ),
            Err(e) => failed.push((handle, format!("{e:#}")))
        }
    }
    (advisories, failed)
}

/// Finds the `installed` packages `advisories` affect. The second list has
/// those whose advisory names versions Zoi cannot compare theirs with.
#[must_use]
pub fn match_installed(
    installed: &[types::InstallManifest],
    advisories: &[KnownAdvisory]
) -> (Vec<Match>, Vec<Match>) {
    let mut vulnerable = Vec::new();
    let mut unchecked = Vec::new();
    for manifest in installed {
        for (adv, repo, reg) in advisories {
            // An index written by an older Zoi recorded the advisory's
            // repository with the package's directory (`core/curl`).
            let repo_match = *repo == manifest.repo
                || repo.strip_suffix(&format!("/{}", adv.package))
                    == Some(manifest.repo.as_str());
            let package_match = adv.package == manifest.name
                && repo_match
                && *reg == manifest.registry_handle;
            let sub_package_match = adv.sub_package.is_none()
                || adv.sub_package == manifest.sub_package;
            if !package_match || !sub_package_match {
                continue;
            }
            let affected = zoi_core::version::version_in_range(
                &adv.affected_range,
                zoi_core::version::FullVersion::new(
                    manifest.epoch,
                    &manifest.version,
                    &manifest.revision
                )
            );
            let found = (adv.clone(), manifest.clone());
            match affected {
                Some(true) => vulnerable.push(found),
                Some(false) => {}
                None => unchecked.push(found)
            }
        }
    }
    (vulnerable, unchecked)
}

/// The JSON form of the matches in a report.
fn matches_json(matches: &[Match]) -> Vec<Value> {
    matches
        .iter()
        .map(|(advisory, manifest)| {
            json!({
                "package": manifest.name,
                "sub_package": manifest.sub_package,
                "version": manifest.store_version(),
                "registry": manifest.registry_handle,
                "repo": manifest.repo,
                "scope": manifest.scope,
                "advisory": advisory
            })
        })
        .collect()
}

/// Executes the audit command. Returns whether installed packages are
/// vulnerable (never with `all`, which lists the advisories).
///
/// # Errors
///
/// Returns an error if the configuration or the installed packages cannot be
/// read, or, after printing what was found, if the audit is incomplete: the
/// advisories of a registry could not be read, or an advisory's versions
/// could not be compared. Vulnerable packages come before that error.
pub fn run(
    all: bool,
    registry_filter: Option<String>,
    repo_filter: Option<&str>,
    json: bool
) -> Result<bool> {
    if !json {
        let doing = if all {
            "Listing all known vulnerabilities..."
        } else {
            "Auditing installed packages for vulnerabilities..."
        };
        println!("{} {doing}", "::".bold().blue());
    }

    let config = config::read_config()?;
    let registries = match registry_filter {
        Some(registry) => vec![registry],
        None => config
            .default_registry
            .iter()
            .chain(&config.added_registries)
            .map(|registry| registry.handle.clone())
            .collect()
    };

    let (mut advisories, failed) = load_advisories(registries);
    if let Some(rf) = repo_filter {
        advisories.retain(|(_, repo, _)| {
            if rf.contains('/') {
                repo == rf
            } else {
                repo.split('/').any(|part| part == rf)
            }
        });
    }

    let (vulnerable, unchecked) = if all {
        (Vec::new(), Vec::new())
    } else {
        match_installed(&local::get_installed_packages()?, &advisories)
    };

    if json {
        let errors: Vec<Value> = failed
            .iter()
            .map(|(registry, error)| {
                json!({ "registry": registry, "error": error })
            })
            .collect();
        let report = if all {
            let advisories: Vec<Value> = advisories
                .iter()
                .map(|(advisory, repo, registry)| {
                    json!({
                        "registry": registry,
                        "repo": repo,
                        "advisory": advisory
                    })
                })
                .collect();
            json!({ "advisories": advisories, "errors": errors })
        } else {
            json!({
                "vulnerabilities": matches_json(&vulnerable),
                "unchecked": matches_json(&unchecked),
                "errors": errors
            })
        };
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        for (adv, manifest) in &unchecked {
            eprintln!(
                "{}: {} affects {} {}, but {} {} cannot be compared with that.",
                "Warning".yellow().bold(),
                adv.id,
                adv.package,
                adv.affected_range,
                manifest.name,
                manifest.store_version()
            );
        }
        let complete = failed.is_empty() && unchecked.is_empty();
        if all && !advisories.is_empty() {
            print_advisories_table(&advisories);
        } else if !vulnerable.is_empty() {
            println!(
                "\n{} Found {} vulnerabilities in installed packages:",
                "Warning".red().bold(),
                vulnerable.len()
            );
            print_vulnerable_table(&vulnerable);
        } else if complete {
            let clean = if all {
                "No vulnerabilities found matching your criteria."
            } else {
                "No vulnerabilities found in installed packages."
            };
            println!("\n{}", clean.green());
        }
    }

    let mut problems: Vec<String> = failed
        .iter()
        .map(|(registry, error)| format!("registry '{registry}': {error}"))
        .collect();
    if !unchecked.is_empty() {
        problems.push(format!(
            "{} advisories have versions that cannot be compared",
            unchecked.len()
        ));
    }
    if problems.is_empty() {
        return Ok(!vulnerable.is_empty());
    }
    let message = format!("The audit is incomplete: {}", problems.join("; "));
    if vulnerable.is_empty() {
        return Err(anyhow!(message));
    }
    eprintln!("{}: {message}", "Warning".yellow().bold());
    Ok(true)
}

/// Audits what a fresh system of the distribution `name` gets when
/// `packages` are installed in it, with all they need, before it is: `zoi
/// audit --for`. Returns whether there are known problems.
///
/// # Errors
///
/// Returns an error if `name` is no `ZoiOS` distribution, the packages
/// cannot be resolved, or, after printing what was found and when that was
/// nothing, if the audit is incomplete.
pub fn run_for(name: &str, packages: &[String], json: bool) -> Result<bool> {
    use zoi_install::preflight::{KnownProblems, NewBuild, known_problems};

    if !super::download::is_zoios_distro(name) {
        return Err(anyhow!(
            "--for {name}: only ZoiOS distributions (parlex, zoios) can be \
             resolved for"
        ));
    }
    let _root = super::download::fresh_root()?;
    let (graph, _) = zoi_install::resolver::resolve_dependency_graph(
        packages,
        Some(types::Scope::System),
        false,
        true,
        false,
        None,
        true,
        None
    )?;
    let builds: Vec<NewBuild<'_>> =
        graph.nodes.values().map(NewBuild::from).collect();
    let KnownProblems {
        mut affected,
        unchecked,
        mut failed
    } = known_problems(&builds);
    let registries: std::collections::BTreeSet<&str> =
        builds.iter().map(|build| build.registry).collect();
    for registry in registries {
        // Without an index nothing is known, which is not "no problems".
        if !failed.iter().any(|(name, _)| name == registry)
            && !db::is_indexed(registry)?
        {
            failed.push((
                registry.to_string(),
                "it is not synced (run `zoi sync`)".to_string()
            ));
        }
    }
    affected.sort_by(|a, b| (&a.package, &a.id).cmp(&(&b.package, &b.id)));

    if json {
        let errors: Vec<Value> = failed
            .iter()
            .map(|(registry, error)| {
                json!({ "registry": registry, "error": error })
            })
            .collect();
        let report = json!({
            "packages": builds.len(),
            "vulnerabilities": affected,
            "unchecked": unchecked,
            "errors": errors
        });
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        println!(
            "{} {} packages would be installed, with {} known security \
             problems.",
            "::".bold().blue(),
            builds.len(),
            affected.len()
        );
        for problem in &affected {
            println!(
                "- {} {}: {} ({}, {}{})",
                problem.package.cyan(),
                problem.version,
                problem.summary,
                problem.id,
                problem.severity,
                problem
                    .fixed_in
                    .as_ref()
                    .map(|version| format!(", fixed in {version}"))
                    .unwrap_or_default()
            );
        }
    }
    let mut problems: Vec<String> = failed
        .iter()
        .map(|(registry, error)| format!("registry '{registry}': {error}"))
        .collect();
    problems.extend(unchecked.iter().map(|problem| {
        format!(
            "{} cannot be compared with {} {}",
            problem.id, problem.package, problem.version
        )
    }));
    if problems.is_empty() {
        return Ok(!affected.is_empty());
    }
    let message = format!("The audit is incomplete: {}", problems.join("; "));
    if affected.is_empty() {
        return Err(anyhow!(message));
    }
    eprintln!("{}: {message}", "Warning".yellow().bold());
    Ok(true)
}

/// Prints a table of all matching advisories.
fn print_advisories_table(advisories: &[(types::Advisory, String, String)]) {
    let mut table = Table::new();
    table
        .load_style(UTF8_FULL)
        .set_content_arrangement(ContentArrangement::Dynamic)
        .set_header(vec![
            Cell::new("ID").add_attribute(Attribute::Bold),
            Cell::new("Package").add_attribute(Attribute::Bold),
            Cell::new("Severity").add_attribute(Attribute::Bold),
            Cell::new("Affected").add_attribute(Attribute::Bold),
            Cell::new("Fixed In").add_attribute(Attribute::Bold),
            Cell::new("Summary").add_attribute(Attribute::Bold),
        ]);

    for (adv, _, _) in advisories {
        let severity_cell = match adv.severity {
            types::Severity::Low => {
                Cell::new("Low").fg(comfy_table::Color::Blue)
            }
            types::Severity::Medium => {
                Cell::new("Medium").fg(comfy_table::Color::Yellow)
            }
            types::Severity::High => {
                Cell::new("High").fg(comfy_table::Color::Red)
            }
            types::Severity::Critical => Cell::new("Critical")
                .fg(comfy_table::Color::Magenta)
                .add_attribute(Attribute::Bold)
        };

        let package_display = adv.sub_package.as_ref().map_or_else(
            || adv.package.clone(),
            |sub| {
                let pkg = &adv.package;
                format!("{pkg}:{sub}")
            }
        );

        table.add_row(vec![
            Cell::new(&adv.id).fg(comfy_table::Color::Cyan),
            Cell::new(package_display),
            severity_cell,
            Cell::new(&adv.affected_range),
            Cell::new(adv.fixed_in.as_deref().unwrap_or("N/A"))
                .fg(comfy_table::Color::Green),
            Cell::new(&adv.summary),
        ]);
    }

    println!("{table}");
}

/// Prints a table of vulnerabilities found in installed packages.
fn print_vulnerable_table(
    vulnerable: &[(types::Advisory, types::InstallManifest)]
) {
    let mut table = Table::new();
    table
        .load_style(UTF8_FULL)
        .set_content_arrangement(ContentArrangement::Dynamic)
        .set_header(vec![
            Cell::new("Package").add_attribute(Attribute::Bold),
            Cell::new("Installed").add_attribute(Attribute::Bold),
            Cell::new("ID").add_attribute(Attribute::Bold),
            Cell::new("Severity").add_attribute(Attribute::Bold),
            Cell::new("Fixed In").add_attribute(Attribute::Bold),
            Cell::new("Summary").add_attribute(Attribute::Bold),
        ]);

    for (adv, manifest) in vulnerable {
        let severity_cell = match adv.severity {
            types::Severity::Low => {
                Cell::new("Low").fg(comfy_table::Color::Blue)
            }
            types::Severity::Medium => {
                Cell::new("Medium").fg(comfy_table::Color::Yellow)
            }
            types::Severity::High => {
                Cell::new("High").fg(comfy_table::Color::Red)
            }
            types::Severity::Critical => Cell::new("Critical")
                .fg(comfy_table::Color::Magenta)
                .add_attribute(Attribute::Bold)
        };

        let package_display = manifest.sub_package.as_ref().map_or_else(
            || manifest.name.clone(),
            |sub| {
                let name = &manifest.name;
                format!("{name}:{sub}")
            }
        );

        table.add_row(vec![
            Cell::new(package_display).fg(comfy_table::Color::Cyan),
            Cell::new(&manifest.version).fg(comfy_table::Color::Red),
            Cell::new(&adv.id).fg(comfy_table::Color::DarkGrey),
            severity_cell,
            Cell::new(adv.fixed_in.as_deref().unwrap_or("N/A"))
                .fg(comfy_table::Color::Green),
            Cell::new(&adv.summary),
        ]);
    }

    println!("{table}");
}
