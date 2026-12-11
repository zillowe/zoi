//! Logic for the `show` command.

use std::fmt::Write;
use std::fs;

use anyhow::{Result, anyhow};
use colored::Colorize;

use crate::pkg::{local, resolve, types};
use crate::utils;

/// The installed package `term` names (`name`, `name:sub` or
/// `@repo/name`), with the definition the store keeps for it: for a package
/// installed from a local recipe or archive, which no registry knows.
/// `None` when nothing installed matches, or its definition was not kept.
pub(crate) fn installed_definition(
    term: &str
) -> Option<(types::InstallManifest, std::path::PathBuf)> {
    let request = resolve::parse_source_string(term).ok()?;
    let mut manifests: Vec<types::InstallManifest> =
        local::get_installed_packages()
            .ok()?
            .into_iter()
            .filter(|m| {
                m.name == request.name
                    && request.repo.as_ref().is_none_or(|r| *r == m.repo)
                    && request
                        .sub_package
                        .as_ref()
                        .is_none_or(|s| m.sub_package.as_ref() == Some(s))
            })
            .collect();
    // The base package's own manifest first, then its sub-packages.
    manifests.sort_by_key(|m| m.sub_package.is_some());
    manifests.into_iter().find_map(|manifest| {
        let path = local::get_package_source_path(&manifest).ok()?;
        path.is_file().then_some((manifest, path))
    })
}

/// Prints a dependency group with the specified indentation.
fn print_dependency_group(group: &types::DependencyGroup, indent: usize) {
    let prefix = " ".repeat(indent * 2);
    let mut count = 0;

    let required = group.required();
    if !required.is_empty() {
        for dep in required {
            println!("{prefix}- {dep} (required)");
            count += 1;
        }
    }

    let options = group.options();
    if !options.is_empty() {
        for opt_group in options {
            println!(
                "{}{}: {} (choose {})",
                prefix,
                opt_group.name.bold(),
                opt_group.desc,
                if opt_group.all { "any" } else { "one" }
            );
            for dep in &opt_group.depends {
                println!("{prefix}  - {dep}");
                count += 1;
            }
        }
    }

    let optional = group.optional();
    if !optional.is_empty() {
        for dep in optional {
            println!("{prefix}- {dep} (optional)");
            count += 1;
        }
    }

    for dep in group.recommends() {
        println!("{prefix}- {dep} (recommended)");
        count += 1;
    }

    for dep in group.supplements() {
        println!("{prefix}- {} {dep}", "supplements".italic());
        count += 1;
    }

    if let types::DependencyGroup::Complex(complex) = group
        && let Some(subs) = &complex.sub_packages
    {
        for (sub_name, sub_group) in subs {
            println!("{}{}:", prefix, sub_name.bold().cyan());
            print_dependency_group(sub_group, indent + 1);
            count += 1;
        }
    }

    if count == 0 {
        println!("{}- {}", prefix, "None".italic());
    }
}

/// Displays detailed information about a package.
///
/// This command fetches and parses the package definition (possibly from a
/// PURL), and prints metadata such as description, version, dependencies, and
/// installation status.
///
/// # Errors
///
/// Returns an error if:
/// - PURL fetching fails.
/// - The package source cannot be resolved.
/// - The package definition cannot be parsed.
pub fn run(source: &str, raw: bool, purl: bool) -> Result<()> {
    let mut source_str = source.trim().to_string();
    if purl {
        println!(
            "{} Fetching PURL package '{}'...",
            "::".bold().blue(),
            source_str
        );
        source_str =
            crate::pkg::purl::fetch_and_store_purl_package(&source_str)?;
    }
    let source = source_str.as_str();
    // A package installed from a local recipe or archive is in no registry;
    // its definition is kept in the store.
    let (path, repo_name, registry_handle) =
        match resolve::resolve_source(source, None, false, false) {
            Ok(resolved) => {
                (resolved.path, resolved.repo_name, resolved.registry_handle)
            }
            Err(e) => match installed_definition(source) {
                Some((manifest, path)) => {
                    (path, Some(manifest.repo), Some(manifest.registry_handle))
                }
                None => return Err(e)
            }
        };

    if raw {
        let content = fs::read_to_string(&path)?;
        println!("{content}");
        return Ok(());
    }
    let mut pkg: types::Package = crate::pkg::lua::parser::parse_lua_package(
        path.to_str().ok_or_else(|| {
            anyhow!(
                "Path contains invalid UTF-8 characters: {}",
                path.display()
            )
        })?,
        None,
        None,
        false
    )?;
    if let Some(repo_name) = repo_name {
        pkg.repo = repo_name;
    }
    pkg.version = Some(
        resolve::get_default_version(&pkg, registry_handle.as_deref())
            .unwrap_or_else(|_| "N/A".to_string())
    );

    let request = resolve::parse_source_string(source)?;
    let installed_manifest = match find_installed_manifest(&request) {
        Ok(manifest) => manifest,
        Err(e) => {
            eprintln!("Warning: could not check installation status: {e}");
            None
        }
    };

    // What the published archive (else the installed build) was detected
    // to provide and need.
    let sub = pkg
        .effective_sub_package(request.sub_package.as_deref())
        .map(str::to_string);
    let detected = registry_handle
        .as_deref()
        .and_then(|handle| {
            crate::pkg::db::get_detected_deps(
                handle,
                &pkg.repo,
                &pkg.name,
                sub.as_deref(),
                pkg.version.as_deref()
            )
            .ok()
            .flatten()
        })
        .or_else(|| {
            installed_manifest
                .as_ref()
                .and_then(|m| m.detected_deps.clone())
        });

    print_beautiful(&pkg, installed_manifest.as_ref());
    if let Some(detected) = &detected {
        print_detected(detected);
    }
    Ok(())
}

/// Prints what a build was detected to provide and need: these are
/// dependencies Zoi adds itself, apart from the declared ones.
fn print_detected(detected: &zoi_core::autodeps::DetectedDeps) {
    if detected.is_empty() {
        return;
    }
    println!("\n{}:", "Detected from the build (automatic)".bold());
    let provided: Vec<&String> = detected
        .provides
        .iter()
        .filter(|p| !p.contains('('))
        .collect();
    if !provided.is_empty() {
        println!("  Provides:");
        for provide in provided {
            let versions = detected
                .provides
                .iter()
                .filter(|p| p.starts_with(&format!("{provide}(")))
                .count();
            if versions == 0 {
                println!("    - {}", provide.green());
            } else {
                println!(
                    "    - {} ({versions} symbol version{})",
                    provide.green(),
                    if versions == 1 { "" } else { "s" }
                );
            }
        }
    }
    let requirements = detected.requirements();
    if !requirements.is_empty() {
        println!("  Requires:");
        for req in requirements {
            let mut line = format!("    - {}", req.key.cyan());
            if let Some(newest) = req
                .symbol_versions
                .iter()
                .max_by(|a, b| zoi_core::version::vercmp(a, b))
            {
                let _ = write!(line, " ({newest})");
            }
            for (op, version) in &req.constraints {
                let _ = write!(line, " {op} {version}");
            }
            if !req.needed_by.is_empty() {
                let _ = write!(
                    line,
                    " {}",
                    format!("for {}", req.needed_by.join(", ")).dimmed()
                );
            }
            println!("{line}");
        }
    }
}

/// Finds the installed manifest for a package request.
fn find_installed_manifest(
    request: &crate::pkg::resolve::PackageRequest
) -> Result<Option<types::InstallManifest>> {
    let mut candidates = Vec::new();
    for scope in [
        types::Scope::User,
        types::Scope::System,
        types::Scope::Project
    ] {
        candidates
            .extend(local::find_installed_manifests_matching(request, scope)?);
    }

    if candidates.is_empty() {
        return Ok(None);
    }

    let package_name = if let Some(sub) = &request.sub_package {
        format!("{}:{}", request.name, sub)
    } else {
        request.name.clone()
    };
    Ok(Some(
        crate::cmd::installed_select::choose_installed_manifest(
            &package_name,
            &candidates,
            false
        )?
    ))
}

/// Prints the package information in a beautiful format.
fn print_beautiful(
    pkg: &crate::pkg::types::Package,
    installed_manifest: Option<&types::InstallManifest>
) {
    let mut version_display = if pkg.epoch > 0 {
        format!("{}:", pkg.epoch)
    } else {
        String::new()
    };

    version_display.push_str(pkg.version.as_deref().unwrap_or("N/A"));

    if pkg.revision != "1" {
        version_display = format!("{}-{}", version_display, pkg.revision);
    }

    let repo_display = if pkg.repo.starts_with("git/") {
        format!("#git@{}", &pkg.repo[4..])
    } else {
        pkg.repo.clone()
    };

    println!(
        "{} {} - {}",
        pkg.name.bold().green(),
        version_display.dimmed(),
        repo_display
    );
    if let Some(website) = &pkg.website {
        println!("Website: {}", website.cyan().underline());
    }
    if !pkg.git.is_empty() {
        println!("Git Repo: {}", pkg.git.cyan().underline());
    }
    println!("{}", pkg.description);

    if let Some(subs) = &pkg.sub_packages {
        println!("{}: {}", "Sub-packages".bold(), subs.join(", "));
        if let Some(main_subs) = &pkg.main_subs {
            println!(
                "{}: {}",
                "Main sub-packages".bold(),
                main_subs.join(", ")
            );
        }
    }

    if let Some(manifest) = installed_manifest {
        let status_text = if let Some(sub) = &manifest.sub_package {
            format!("Installed ({sub})")
        } else {
            "Installed".to_string()
        };

        let installed_version_display = if manifest.revision == "1" {
            manifest.version.clone()
        } else {
            format!("{}-{}", manifest.version, manifest.revision)
        };

        println!(
            "{}: {} ({})",
            "Status".bold(),
            status_text.green(),
            installed_version_display
        );
    } else {
        println!("{}: {}", "Status".bold(), "Not Installed".red());
    }

    if !pkg.license.is_empty() {
        println!("{}: {}", "License".bold(), pkg.license);
        utils::check_license(&pkg.license);
    }

    let mut maintainer_line = format!(
        "{}: {} <{}>",
        "Maintainer".bold(),
        pkg.maintainer.name,
        pkg.maintainer.email
    );
    if let Some(website) = &pkg.maintainer.website {
        let _ = write!(maintainer_line, " - {}", website.cyan().underline());
    }
    println!("{maintainer_line}");

    if let Some(author) = &pkg.author {
        let mut author_line = format!("{}: {}", "Author".bold(), author.name);
        if let Some(email) = &author.email {
            let _ = write!(author_line, " <{email}>");
        }
        if let Some(website) = &author.website {
            let _ = write!(author_line, " - {}", website.cyan().underline());
        }
        println!("{author_line}");
    }

    let type_display = match pkg.package_type {
        crate::pkg::types::PackageType::Package => "Package",
        crate::pkg::types::PackageType::Collection => "Collection",
        crate::pkg::types::PackageType::App => "App",
        crate::pkg::types::PackageType::Extension => "Extension"
    };
    println!("{}: {}", "Type".bold(), type_display);

    let scope_display = match pkg.scope {
        crate::pkg::types::Scope::User => "User",
        crate::pkg::types::Scope::System => "System",
        crate::pkg::types::Scope::Project => "Project"
    };
    println!("{}: {}", "Scope".bold(), scope_display);

    if !pkg.tags.is_empty() {
        println!("{}: {}", "Tags".bold(), pkg.tags.join(", "));
    }

    if let Some(bins) = &pkg.bins
        && !bins.is_empty()
    {
        println!("{}: {}", "Provides".bold(), bins.join(", ").green());
    }

    if let Some(conflicts) = &pkg.conflicts
        && !conflicts.is_empty()
    {
        println!("{}: {}", "Conflicts".bold(), conflicts.join(", ").red());
    }

    if pkg.package_type == crate::pkg::types::PackageType::Package {
        println!("{}: {}", "Available types".bold(), pkg.types.join(", "));
    }

    if let Some(service) = &pkg.service {
        println!("\n{}:", "Service".bold());
        if let Some(run) = &service.run {
            println!("  Run: {}", run.cyan());
        }
        for (manager, units) in &service.units {
            println!("  {manager}: {}", units.join(", ").cyan());
        }
        println!(
            "  Run at load: {}",
            if service.run_at_load {
                "Yes".green()
            } else {
                "No".yellow()
            }
        );
    }

    if let Some(deps) = &pkg.dependencies {
        println!("\n{}:", "Dependencies".bold());

        if let Some(runtime) = &deps.runtime {
            println!("  Runtime:");
            print_dependency_group(runtime, 2);
        }

        if let Some(build_deps) = &deps.build {
            println!("  Build Dependencies:");
            match build_deps {
                types::BuildDependencies::Group(group) => {
                    print_dependency_group(group, 2);
                }
                types::BuildDependencies::Typed(typed_build_deps) => {
                    for (name, group) in &typed_build_deps.types {
                        println!("    {}:", name.cyan());
                        print_dependency_group(group, 3);
                    }
                }
                types::BuildDependencies::List(entries) => {
                    for entry in entries {
                        println!("    {}:", entry.build_type.cyan());
                        for package in &entry.packages {
                            println!("      - {package}");
                        }
                    }
                }
            }
        }

        if let Some(test_deps) = &deps.test {
            println!("  Test Dependencies:");
            print_dependency_group(test_deps, 2);
        }
    }
}
