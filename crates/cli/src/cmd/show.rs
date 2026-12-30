//! Logic for the `show` command.

use std::collections::BTreeSet;
use std::fmt::Write;
use std::fs;

use anyhow::{Result, anyhow};
use colored::Colorize;

use crate::cmd::package_json;
use crate::pkg::{local, resolve, types};
use crate::utils;

/// The installed package `term` names (`name`, `name:sub` or
/// `@repo/name`), with the definition the store keeps for it: for a package
/// installed from a local recipe or archive, which no registry knows.
/// Only those in the scope `only` count, when it is given. `None` when nothing
/// installed matches, or its definition was not kept.
pub(crate) fn installed_definition(
    term: &str,
    only: Option<types::Scope>
) -> Option<(types::InstallManifest, std::path::PathBuf)> {
    let request = resolve::parse_source_string(term).ok()?;
    let mut manifests: Vec<types::InstallManifest> =
        local::get_installed_packages()
            .ok()?
            .into_iter()
            .filter(|m| {
                m.name == request.name
                    && only.is_none_or(|scope| m.scope == scope)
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

/// A package `zoi show` was asked about.
struct Found {
    /// What was asked for; the new ID of a package that was moved.
    request: resolve::PackageRequest,
    /// Its recipe.
    path: std::path::PathBuf,
    /// The version or channel asked for (`rust@nightly`), resolved.
    version: Option<String>,
    /// The package, when a build was asked for that has a recipe of its own.
    older: Option<types::Package>,
    /// The repository it is in.
    repo: Option<String>,
    /// The handle of the registry it is from.
    registry: Option<String>
}

/// Finds the package `source`: in a registry, or among the installed ones in
/// the scope `only`. One installed from a local recipe or archive is in no
/// registry; its definition is kept in the store. With `with_version`, the
/// version it asks for is looked up.
///
/// # Errors
///
/// Returns an error if there is no such package.
fn find(
    source: &str,
    only: Option<types::Scope>,
    with_version: bool
) -> Result<Found> {
    let mut request = resolve::parse_source_string(source)?;
    match resolve::resolve_source(source, None, false, false) {
        Ok(resolved) => {
            let requested = if with_version {
                zoi_install::older::requested(source)?
            } else {
                None
            };
            let (version, older) = match requested {
                Some(build) => (Some(build.version), Some(build.pkg)),
                None if with_version => {
                    let version = resolve::resolve_requested_version_spec(
                        source, None, true, false
                    )?;
                    (version, None)
                }
                None => (None, None)
            };
            // A moved package is shown under its new ID.
            if let Some(moved) = resolved.moved_source(&request) {
                request = resolve::parse_source_string(&moved)?;
            }
            Ok(Found {
                request,
                path: resolved.path,
                version,
                older,
                repo: resolved.repo_name,
                registry: resolved.registry_handle
            })
        }
        Err(e) => match installed_definition(source, only) {
            Some((manifest, path)) => Ok(Found {
                request,
                path,
                version: None,
                older: None,
                repo: Some(manifest.repo),
                registry: Some(manifest.registry_handle)
            }),
            None => Err(e)
        }
    }
}

impl Found {
    /// Reads its recipe. The version is `None` when it has no default one.
    ///
    /// # Errors
    ///
    /// Returns an error if the recipe cannot be read, or has no such
    /// sub-package.
    fn package(&self) -> Result<types::Package> {
        let mut pkg = match &self.older {
            Some(older) => older.clone(),
            None => crate::pkg::lua::parser::parse_lua_package(
                self.path.to_str().ok_or_else(|| {
                    anyhow!(
                        "Path contains invalid UTF-8 characters: {}",
                        self.path.display()
                    )
                })?,
                self.version.as_deref(),
                None,
                false
            )?
        };
        if let Some(sub) = self.request.sub_package.as_deref() {
            zoi_install::resolver::check_sub_package(&pkg, sub)?;
        }
        if let Some(repo) = &self.repo {
            pkg.repo.clone_from(repo);
        }
        pkg.version = self.version.clone().or_else(|| {
            resolve::get_default_version(&pkg, self.registry.as_deref()).ok()
        });
        Ok(pkg)
    }
}

/// What `zoi show --json` prints about the package `source`. `installed` has
/// every copy of it, in the scope `only` or in any.
///
/// # Errors
///
/// Returns an error if the package cannot be found or read.
pub fn report(
    source: &str,
    only: Option<types::Scope>
) -> Result<serde_json::Value> {
    let found = find(source.trim(), only, true)?;
    let pkg = found.package()?;
    let mut package = package_json::available(
        &pkg,
        pkg.version.as_deref(),
        found.registry.as_deref()
    );
    let (runtime, build, test) = declared_dependencies(&pkg);
    let subs: Vec<_> = sub_packages(&pkg)
        .into_iter()
        .map(|sub| {
            serde_json::json!({
                "name": sub.name,
                "default": sub.default,
                "bins": sub.bins,
            })
        })
        .collect();
    let more = serde_json::json!({
        "sub_package": found.request.sub_package,
        "website": pkg.website,
        "git": Some(&pkg.git).filter(|url| !url.is_empty()),
        "maintainer": pkg.maintainer,
        "author": pkg.author,
        "bins": pkg.bins.clone().unwrap_or_default(),
        "sub_packages": subs,
        "conflicts": pkg.conflicts.clone().unwrap_or_default(),
        "provides": pkg.provides.clone().unwrap_or_default(),
        "replaces": pkg.replaces.clone().unwrap_or_default(),
        "dependencies": {
            "runtime": runtime,
            "build": build,
            "test": test,
        },
    });
    if let (Some(fields), serde_json::Value::Object(more)) =
        (package.as_object_mut(), more)
    {
        fields.extend(more);
    }
    let installed: Vec<_> =
        crate::cmd::installed_select::candidates(&found.request, only)?
            .iter()
            .map(package_json::installed)
            .collect();
    Ok(serde_json::json!({
        "schema": "zoi.show.v1",
        "package": package,
        "installed": installed,
    }))
}

/// Displays detailed information about a package.
///
/// This command fetches and parses the package definition (possibly from a
/// PURL), and prints metadata such as description, version, dependencies, and
/// installation status: of the copy in the scope `only`, when it is given.
/// Dependencies are only counted: `zoi tree` lists
/// them. With `versions`, the versions its registry has are listed instead.
///
/// # Errors
///
/// Returns an error if:
/// - PURL fetching fails.
/// - The package source cannot be resolved.
/// - The package definition cannot be parsed.
pub fn run(
    source: &str,
    raw: bool,
    purl: bool,
    versions: bool,
    only: Option<types::Scope>
) -> Result<()> {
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
    let found = find(source, only, !raw)?;
    if raw {
        let content = fs::read_to_string(&found.path)?;
        println!("{content}");
        return Ok(());
    }
    let mut pkg = found.package()?;
    pkg.version.get_or_insert_with(|| "N/A".to_string());
    let Found {
        request,
        registry: registry_handle,
        ..
    } = found;

    let installed_manifest = match find_installed_manifest(&request, only) {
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

    if versions {
        return print_versions(
            &pkg,
            sub.as_deref(),
            registry_handle.as_deref(),
            installed_manifest.as_ref()
        );
    }
    print_beautiful(&pkg, installed_manifest.as_ref());
    println!("{}", dependency_summary(&pkg, source));
    if let Some(detected) = &detected {
        print_detected(detected);
    }
    Ok(())
}

/// Prints the builds of `pkg` that registry `handle` has, the newest first:
/// of the archive of sub-package `sub`, its version, its download size and
/// which one is installed.
///
/// # Errors
///
/// Returns an error if the package is from no registry.
fn print_versions(
    pkg: &types::Package,
    sub: Option<&str>,
    handle: Option<&str>,
    installed: Option<&types::InstallManifest>
) -> Result<()> {
    use zoi_install::versions;

    let handle =
        handle.ok_or_else(|| anyhow!("'{}' is from no registry.", pkg.name))?;
    let newest = crate::pkg::db::get_indexed_full_version(
        handle, &pkg.name, None, &pkg.repo
    )?;
    let archive =
        crate::pkg::db::get_indexed_archive(handle, &pkg.name, sub, &pkg.repo)?;
    let known = versions::downloads(
        handle,
        &pkg.repo,
        &pkg.name,
        sub.unwrap_or_default(),
        versions::Fetch::IfNeeded
    );
    println!("{}", format!("@{}/{}", pkg.repo, pkg.name).bold());
    let is_installed = |build: &str| {
        if installed.is_some_and(|m| m.store_version() == build) {
            format!("  {}", "installed".green())
        } else {
            String::new()
        }
    };
    if let Some(newest) = &newest {
        let what = if archive.is_none() && known.is_some() {
            "newest, still being built".yellow()
        } else {
            "newest".cyan()
        };
        println!(
            "  {}  {what}{}",
            versions::shown(newest),
            is_installed(newest)
        );
    }
    for (build, size) in known.iter().flatten() {
        let size = size.map_or_else(String::new, |size| {
            format!("  {}", zoi_core::utils::format_bytes(size).dimmed())
        });
        println!("  {}{size}{}", versions::shown(build), is_installed(build));
    }
    if known.is_none() {
        println!(
            "Registry '{handle}' does not say which older versions it has."
        );
    }
    Ok(())
}

/// Prints what a build was detected to provide (the libraries and
/// pkg-config packages other packages' builds can need). What it was
/// detected to need is listed by `zoi tree --all`.
fn print_detected(detected: &zoi_core::autodeps::DetectedDeps) {
    let provided: Vec<&String> = detected
        .provides
        .iter()
        .filter(|p| !p.contains('('))
        .collect();
    if !provided.is_empty() {
        println!("\n{}:", "Detected from the build (automatic)".bold());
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
}

/// Adds every package `group` depends on (required, any of its choices,
/// optional, recommended, and its sub-packages' own) to `out`. What the
/// group supplements is not a dependency of it.
fn collect_group(group: &types::DependencyGroup, out: &mut BTreeSet<String>) {
    out.extend(group.required().iter().cloned());
    for option in group.options() {
        out.extend(option.depends.iter().cloned());
    }
    out.extend(group.optional().iter().cloned());
    out.extend(group.recommends().iter().cloned());
    if let types::DependencyGroup::Complex(complex) = group
        && let Some(subs) = &complex.sub_packages
    {
        for sub_group in subs.values() {
            collect_group(sub_group, out);
        }
    }
}

/// The different packages `pkg` declares as runtime, build (any build type)
/// and test dependencies.
fn declared_dependencies(
    pkg: &types::Package
) -> (BTreeSet<String>, BTreeSet<String>, BTreeSet<String>) {
    let mut runtime = BTreeSet::new();
    let mut build = BTreeSet::new();
    let mut test = BTreeSet::new();
    let Some(deps) = &pkg.dependencies else {
        return (runtime, build, test);
    };
    if let Some(group) = &deps.runtime {
        collect_group(group, &mut runtime);
    }
    match &deps.build {
        Some(types::BuildDependencies::Group(group)) => {
            collect_group(group, &mut build);
        }
        Some(types::BuildDependencies::Typed(typed)) => {
            for group in typed.types.values() {
                collect_group(group, &mut build);
            }
        }
        Some(types::BuildDependencies::List(entries)) => {
            for entry in entries {
                build.extend(entry.packages.iter().cloned());
            }
        }
        None => {}
    }
    if let Some(group) = &deps.test {
        collect_group(group, &mut test);
    }
    (runtime, build, test)
}

/// How many different packages `pkg` declares (see
/// [`declared_dependencies`]).
fn dependency_counts(pkg: &types::Package) -> (usize, usize, usize) {
    let (runtime, build, test) = declared_dependencies(pkg);
    (runtime.len(), build.len(), test.len())
}

/// The `Dependencies:` line of `zoi show`: how many of each kind `pkg`
/// declares, and the `zoi tree` command (for `source`) that lists them.
fn dependency_summary(pkg: &types::Package, source: &str) -> String {
    let (runtime, build, test) = dependency_counts(pkg);
    if runtime + build + test == 0 {
        return format!("{}: none", "Dependencies".bold());
    }
    format!(
        "{}: {runtime} runtime, {build} build, {test} test (run '{}' to list \
         them, '--all' for build and test ones)",
        "Dependencies".bold(),
        format!("zoi tree {source}").cyan()
    )
}

/// Finds the installed manifest for a package request, in the scope `only` or
/// in any.
fn find_installed_manifest(
    request: &crate::pkg::resolve::PackageRequest,
    only: Option<types::Scope>
) -> Result<Option<types::InstallManifest>> {
    let candidates = crate::cmd::installed_select::candidates(request, only)?;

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

/// One sub-package of a split package, as `zoi show` lists it.
#[derive(Debug, PartialEq, Eq)]
struct SubPackage {
    /// Its name (`dev` in `foo:dev`).
    name: String,
    /// Installed when the package is asked for without a sub-package.
    default: bool,
    /// The commands it ships.
    bins: Vec<String>
}

/// The sub-packages of `pkg`: those it declares, in order, and the `debug`
/// one its build splits off (`debug = { sub_package = true }`). The default
/// ones are its `main_subs`, or `main` when it declares none, as the
/// installer picks them.
fn sub_packages(pkg: &types::Package) -> Vec<SubPackage> {
    let mut names: Vec<String> = pkg.sub_packages.clone().unwrap_or_default();
    let splits_debug = pkg
        .debug
        .as_ref()
        .is_some_and(|d| d.sub_package && d.strip != types::StripMode::None);
    if splits_debug && !names.iter().any(|n| n == types::DEBUG_SUB_PACKAGE) {
        names.push(types::DEBUG_SUB_PACKAGE.to_string());
    }
    if names.is_empty() {
        return Vec::new();
    }
    let defaults = pkg
        .main_subs
        .clone()
        .filter(|subs| !subs.is_empty())
        .unwrap_or_else(|| vec!["main".to_string()]);
    names
        .into_iter()
        .map(|name| SubPackage {
            default: defaults.contains(&name),
            bins: pkg
                .sub_bins
                .as_ref()
                .and_then(|b| b.get(&name))
                .cloned()
                .unwrap_or_default(),
            name
        })
        .collect()
}

/// Prints which archive `manifest` was installed from, and who signed it.
fn print_archive(manifest: &types::InstallManifest) {
    let Some(archive) = &manifest.archive else {
        return;
    };
    if let Some(digest) = &archive.digest {
        println!("{}: {digest}", "Archive".bold());
    }
    if archive.signers.is_empty() {
        println!("{}: {}", "Signed by".bold(), "no trusted key".yellow());
        return;
    }
    let keys = crate::pkg::pgp::get_all_local_keys_info().unwrap_or_default();
    for signer in &archive.signers {
        let name = keys
            .iter()
            .find(|key| key.cert.fingerprint().to_hex() == *signer)
            .map_or_else(String::new, |key| format!(" ({})", key.name));
        println!("{}: {signer}{name}", "Signed by".bold());
    }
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

    let subs = sub_packages(pkg);
    if !subs.is_empty() {
        println!(
            "{} (installed with `{}`: {}):",
            "Sub-packages".bold(),
            pkg.name,
            subs.iter()
                .filter(|s| s.default)
                .map(|s| s.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        );
        let width = subs.iter().map(|s| s.name.len()).max().unwrap_or(0);
        for sub in &subs {
            let mut line =
                format!("  {}:{:<width$}", pkg.name, sub.name.cyan());
            let tag = if sub.default {
                "default".green().to_string()
            } else {
                " ".repeat("default".len())
            };
            let _ = write!(line, "  {tag}");
            if !sub.bins.is_empty() {
                let _ = write!(line, "  {}", sub.bins.join(", "));
            } else if sub.name == types::DEBUG_SUB_PACKAGE {
                let _ = write!(line, "  {}", "debug information".dimmed());
            }
            println!("{}", line.trim_end());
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
        print_archive(manifest);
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
        if !service.restart {
            println!("  Restarted by an update: {}", "No".yellow());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{dependency_counts, types};

    /// Sub-packages are listed in order with the commands they ship, the
    /// defaults marked, and the debug sub-package a build splits off added.
    #[test]
    fn sub_packages_mark_the_defaults_and_add_debug() {
        let pkg = types::Package {
            name: "dbus".into(),
            sub_packages: Some(vec!["main".into(), "x11".into()]),
            sub_bins: Some(
                [("x11".to_string(), vec!["dbus-launch".to_string()])]
                    .into_iter()
                    .collect()
            ),
            debug: Some(types::DebugConfig {
                sub_package: true,
                ..Default::default()
            }),
            ..Default::default()
        };
        let subs = super::sub_packages(&pkg);
        let names: Vec<_> = subs.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["main", "x11", "debug"]);
        assert!(subs.first().is_some_and(|s| s.default));
        assert!(subs.iter().skip(1).all(|s| !s.default));
        assert_eq!(
            subs.get(1).map(|s| s.bins.clone()),
            Some(vec!["dbus-launch".to_string()])
        );
    }

    /// `main_subs` picks the defaults; a package without sub-packages and
    /// no debug split has none to list.
    #[test]
    fn main_subs_are_the_defaults() {
        let pkg = types::Package {
            name: "apparmor".into(),
            sub_packages: Some(vec![
                "main".into(),
                "profiles".into(),
                "dev".into(),
            ]),
            main_subs: Some(vec!["main".into(), "profiles".into()]),
            ..Default::default()
        };
        let defaults: Vec<_> = super::sub_packages(&pkg)
            .into_iter()
            .filter(|s| s.default)
            .map(|s| s.name)
            .collect();
        assert_eq!(defaults, ["main", "profiles"]);
        assert_eq!(super::sub_packages(&types::Package::default()), Vec::new());
    }

    /// A package declaring `dependencies` (as JSON).
    fn package(dependencies: serde_json::Value) -> types::Package {
        types::Package {
            dependencies: Some(
                serde_json::from_value(dependencies)
                    .expect("test dependencies should deserialize")
            ),
            ..Default::default()
        }
    }

    /// Every kind of declared runtime dependency counts once per package;
    /// what a package supplements is not a dependency of it.
    #[test]
    fn runtime_dependencies_are_counted_once() {
        let pkg = package(serde_json::json!({
            "runtime": {
                "required": ["glibc"],
                "options": [{
                    "name": "tls",
                    "desc": "TLS backend",
                    "depends": ["openssl", "gnutls"]
                }],
                "optional": ["bubblewrap"],
                "recommends": ["man-db"],
                "supplements": ["shell"],
                "sub_packages": { "main": ["glibc", "zstd"] }
            }
        }));
        assert_eq!(dependency_counts(&pkg), (6, 0, 0));
    }

    /// Build dependencies of every build type are counted together, each
    /// package once.
    #[test]
    fn build_dependencies_of_every_type_are_counted() {
        let pkg = package(serde_json::json!({
            "build": {
                "types": {
                    "source": ["rust", "pkgconf"],
                    "pre-compiled": ["pkgconf"]
                }
            },
            "test": ["bash"]
        }));
        assert_eq!(dependency_counts(&pkg), (0, 2, 1));
    }

    /// A package without dependencies counts none.
    #[test]
    fn no_dependencies_count_none() {
        assert_eq!(dependency_counts(&types::Package::default()), (0, 0, 0));
    }
}
