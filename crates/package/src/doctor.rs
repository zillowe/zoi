//! Package health and metadata validation.
//!
//! This module implements the `zoi package doctor` command, which performs
//! static analysis on a `.pkg.lua` file to identify potential issues,
//! such as missing metadata, invalid dependency strings, or missing
//! lifecycle functions.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use anyhow::{Result, anyhow};
use regex::Regex;
use zoi_core::types;
use zoi_deps as dependencies;
use zoi_lua;

/// A report containing errors and warnings found during package validation.
#[derive(Debug, Default)]
pub struct DoctorReport {
    /// List of critical issues that prevent the package from being built or
    /// used correctly.
    pub errors: Vec<String>,
    /// List of non-critical issues or suggestions for improvement.
    pub warnings: Vec<String>
}

/// Runs a health check on a Zoi package definition.
///
/// # Errors
///
/// Returns an error if the package file path contains invalid UTF-8 characters,
/// or if parsing the Lua package definition fails.
/// # Errors
///
/// Returns an error if the package file cannot be read or parsed.
pub fn run(
    package_file: &Path,
    platform_override: Option<&str>,
    version_override: Option<&str>
) -> Result<DoctorReport> {
    let package_path_str = package_file.to_str().ok_or_else(|| {
        anyhow!(
            "Path contains invalid UTF-8 characters: {}",
            package_file.display()
        )
    })?;

    let platform = match platform_override {
        Some(p) => p.to_string(),
        None => zoi_core::utils::get_platform()?
    };

    let package = zoi_lua::parser::parse_lua_package_for_platform(
        package_path_str,
        &platform,
        version_override,
        None,
        true
    )?;

    let mut report = DoctorReport::default();

    if package.name.trim().is_empty() {
        report.errors.push("metadata.name is empty.".to_string());
    }
    if package.repo.trim().is_empty() {
        report.errors.push("metadata.repo is empty.".to_string());
    }
    if package.description.trim().is_empty() {
        report
            .errors
            .push("metadata.description is empty.".to_string());
    }
    validate_presentation(&package, &mut report);
    if package.license.trim().is_empty() {
        report.warnings.push(
            "metadata.license is empty; set an SPDX license expression."
                .to_string()
        );
    } else if spdx::Expression::parse(&package.license).is_err() {
        report.warnings.push(format!(
            "metadata.license '{}' is not an SPDX license expression (use an \
             identifier such as 'MIT', an expression such as 'MIT OR \
             Apache-2.0', or 'LicenseRef-<name>' for another license).",
            package.license
        ));
    }
    if package.maintainer.name.trim().is_empty() {
        report
            .warnings
            .push("metadata.maintainer.name is empty.".to_string());
    }
    if package.maintainer.email.trim().is_empty() {
        report
            .warnings
            .push("metadata.maintainer.email is empty.".to_string());
    }

    if package.version.is_none()
        && package.versions.as_ref().is_none_or(HashMap::is_empty)
    {
        report.errors.push(
            "Package has no version information. Set metadata.version or \
             metadata.versions."
                .to_string()
        );
    }

    if package.types.is_empty() {
        report.errors.push(
            "metadata.types is empty; at least one build type is required."
                .to_string()
        );
    } else {
        let known = ["source", "pre-compiled"];
        for t in &package.types {
            if !known.contains(&t.as_str()) {
                report.warnings.push(format!(
                    "Build type '{t}' is custom. Ensure your pipeline \
                     supports it.",
                ));
            }
        }
    }

    if let Some(subs) = &package.sub_packages {
        let mut seen = HashSet::new();
        for sub in subs {
            if !seen.insert(sub.clone()) {
                report.errors.push(format!(
                    "Duplicate sub-package '{sub}' in metadata.sub_packages.",
                ));
            }
        }
    }

    if let Some(main_subs) = &package.main_subs {
        let allowed = package
            .sub_packages
            .as_ref()
            .map(|v| v.iter().cloned().collect::<HashSet<String>>())
            .unwrap_or_default();
        for sub in main_subs {
            if !allowed.contains(sub) {
                report.errors.push(format!(
                    "main_subs contains '{sub}' but it is missing from \
                     sub_packages.",
                ));
            }
        }
    }

    validate_sub_package_keys(&package, &mut report);
    validate_regenerated(&package, &mut report);
    validate_messages(&package, &mut report);

    if let Err(e) = super::autodeps::filters(&package) {
        report.errors.push(format!("{e}."));
    }
    if package.auto_deps == Some(false)
        && (!package.provides_exclude.is_empty()
            || !package.requires_exclude.is_empty())
    {
        report.warnings.push(
            "provides_exclude and requires_exclude do nothing with auto_deps \
             = false."
                .to_string()
        );
    }

    if let Some(deps) = &package.dependencies {
        if let Some(runtime) = &deps.runtime {
            validate_dependency_group(
                runtime,
                "runtime",
                &package,
                &mut report
            );
        }
        if let Some(build) = &deps.build {
            match build {
                types::BuildDependencies::Group(group) => {
                    validate_dependency_group(
                        group,
                        "build",
                        &package,
                        &mut report
                    );
                }
                types::BuildDependencies::Typed(typed) => {
                    if typed.types.is_empty() {
                        report.errors.push(
                            "dependencies.build.types is empty.".to_string()
                        );
                    }
                    for (build_type, group) in &typed.types {
                        if !package.types.contains(build_type) {
                            report.warnings.push(format!(
                                "dependencies.build.types has '{build_type}' \
                                 but metadata.types does not list it.",
                            ));
                        }
                        validate_dependency_group(
                            group,
                            &format!("build.type={build_type}"),
                            &package,
                            &mut report
                        );
                    }
                }
                types::BuildDependencies::List(entries) => {
                    if entries.is_empty() {
                        report.errors.push(
                            "dependencies.build list is empty.".to_string()
                        );
                    }
                    for entry in entries {
                        let context =
                            format!("build.type={}", entry.build_type);
                        if !package.types.contains(&entry.build_type) {
                            report.warnings.push(format!(
                                "dependencies.build has type '{}' but \
                                 metadata.types does not list it.",
                                entry.build_type,
                            ));
                        }
                        for dep in &entry.packages {
                            validate_dependency_string(
                                dep,
                                &context,
                                "packages",
                                &mut report
                            );
                        }
                    }
                }
            }
        }
    }

    let lua_code = std::fs::read_to_string(package_file)?;
    validate_lua_functions(&lua_code, !package.sources.is_empty(), &mut report);
    validate_lua_utils(package_file, &lua_code, &mut report);

    validate_path_consistency(package_file, &package, &mut report);

    let pkg_dir = super::bundle::package_dir(package_file);
    for issue in super::sources::check(&package, &pkg_dir) {
        if issue.error {
            report.errors.push(issue.message);
        } else {
            report.warnings.push(issue.message);
        }
    }

    Ok(report)
}

/// Checks what software centers show about a package: its categories are
/// known ones, and its icon and screenshots are HTTPS URLs.
fn validate_presentation(package: &types::Package, report: &mut DoctorReport) {
    for category in &package.categories {
        if !types::PACKAGE_CATEGORIES.contains(&category.as_str()) {
            report.warnings.push(format!(
                "metadata.categories: '{category}' is not a category (use {}).",
                types::PACKAGE_CATEGORIES.join(", ")
            ));
        }
    }
    let icon = package.icon.iter().map(|url| ("icon", url));
    let shots = package.screenshots.iter().map(|s| ("screenshots", &s.url));
    for (field, url) in icon.chain(shots) {
        if !url.starts_with("https://") {
            report.warnings.push(format!(
                "metadata.{field}: '{url}' is not an https:// URL, so \
                 software centers do not show it."
            ));
        }
    }
}

/// Validates a dependency group, ensuring all dependency strings are
/// well-formed and consistent.
fn validate_dependency_group(
    group: &types::DependencyGroup,
    context: &str,
    package: &types::Package,
    report: &mut DoctorReport
) {
    for dep in group.required() {
        validate_dependency_string(dep, context, "required", report);
    }

    for option in group.options() {
        for dep in &option.depends {
            validate_dependency_string(
                dep,
                context,
                &format!("options.{}", option.name),
                report
            );
        }
    }

    for dep in group.optional() {
        validate_dependency_string(dep, context, "optional", report);
    }

    validate_weak_dependencies(group, context, report);

    if let types::DependencyGroup::Complex(complex) = group
        && let Some(subs) = &complex.sub_packages
    {
        let declared_subs = package
            .sub_packages
            .as_ref()
            .map(|v| v.iter().cloned().collect::<HashSet<String>>())
            .unwrap_or_default();

        for (sub_name, sub_group) in subs {
            if !declared_subs.is_empty() && !declared_subs.contains(sub_name) {
                report.warnings.push(format!(
                    "Dependency group for sub-package '{sub_name}' is \
                     declared, but metadata.sub_packages does not include it.",
                ));
            }
            validate_dependency_group(
                sub_group,
                &format!("{context}.sub_package={sub_name}"),
                package,
                report
            );
        }
    }
}

/// Validates a group's `recommends` and `supplements`: they must parse,
/// only runtime dependencies have them, and only Zoi packages can be
/// recommended (another manager's are ignored).
fn validate_weak_dependencies(
    group: &types::DependencyGroup,
    context: &str,
    report: &mut DoctorReport
) {
    let runtime = context.starts_with("runtime");
    for (bucket, entries) in [
        ("recommends", group.recommends()),
        ("supplements", group.supplements())
    ] {
        if !entries.is_empty() && !runtime {
            report.warnings.push(format!(
                "{context}.{bucket} is ignored: only runtime dependencies can \
                 be recommended or supplement others."
            ));
        }
        for dep in entries {
            validate_dependency_string(dep, context, bucket, report);
            let foreign =
                dependencies::dependency_terms(dep).into_iter().any(|term| {
                    dependencies::parse_dependency_string(&term)
                        .is_ok_and(|d| d.manager != "zoi")
                });
            if foreign {
                report.warnings.push(format!(
                    "'{dep}' in {context}.{bucket} names another manager's \
                     package; only Zoi packages are recommended or \
                     supplemented, so it is ignored."
                ));
            }
        }
    }
}

/// Validates an individual dependency string. A boolean dependency
/// (`(a or b)`, see `zoi_deps::DepExpr`) must be well-formed, and is only
/// understood in runtime dependencies.
fn validate_dependency_string(
    dep: &str,
    context: &str,
    bucket: &str,
    report: &mut DoctorReport
) {
    if dependencies::is_rich_dependency(dep) {
        match dependencies::check_dependency(dep) {
            Err(err) => report.errors.push(format!(
                "Invalid dependency '{dep}' in {context}.{bucket}: {err}",
            )),
            Ok(warnings) => {
                if !context.starts_with("runtime") {
                    report.errors.push(format!(
                        "Boolean dependency '{dep}' in {context}.{bucket}: \
                         boolean dependencies are only supported in runtime \
                         dependencies."
                    ));
                }
                for warning in warnings {
                    report
                        .warnings
                        .push(format!("{context}.{bucket}: {warning}"));
                }
            }
        }
        return;
    }
    match dependencies::parse_dependency_string(dep) {
        Err(err) => report.errors.push(format!(
            "Invalid dependency '{dep}' in {context}.{bucket}: {err}",
        )),
        // `name:rest` without a known manager is the Zoi package `name`
        // with sub-package `rest` (`gcc:libgcc`), which a mistyped manager
        // (`bogus-manager:foo`) also reads as.
        Ok(parsed) if parsed.manager == "zoi" && !dep.starts_with("zoi:") => {
            if let Some((prefix, _)) = dep.split_once(':')
                && !prefix.starts_with(['@', '#', '.', '/'])
            {
                report.warnings.push(format!(
                    "Dependency '{dep}' in {context}.{bucket} has no known \
                     manager prefix, so it reads as the Zoi package \
                     '{prefix}' (with a sub-package). Write 'zoi:{dep}' if \
                     that is meant, or use a known manager."
                ));
            }
        }
        Ok(_) => {}
    }
}

/// Reports messages for updates to a version that the package does not have
/// yet: nobody gets to see them.
fn validate_messages(package: &types::Package, report: &mut DoctorReport) {
    use zoi_core::version::FullVersion;

    let Some(version) = &package.version else {
        return;
    };
    let own = FullVersion::new(package.epoch, version, &package.revision);
    for since in package.messages.iter().flat_map(|m| m.update.keys()) {
        if FullVersion::parse(since) > own {
            report.warnings.push(format!(
                "metadata.messages.update: '{since}' is newer than the \
                 package, so its message is not shown."
            ));
        }
    }
}

/// Reports entries of `regenerated` that cannot match a file, and those that
/// are configuration files at the same time: an update keeps what is in
/// these, and replaces the others.
fn validate_regenerated(package: &types::Package, report: &mut DoctorReport) {
    let configs: HashSet<&String> = package
        .backup
        .iter()
        .chain(package.sub_backup.iter().flat_map(HashMap::values))
        .flatten()
        .collect();
    for entry in &package.regenerated {
        if let Err(e) = glob::Pattern::new(entry) {
            report.errors.push(format!(
                "metadata.regenerated: '{entry}' is no valid pattern: {e}."
            ));
        }
        if configs.contains(entry) {
            report.warnings.push(format!(
                "'{entry}' is in both metadata.backup and \
                 metadata.regenerated. An update keeps what is in a \
                 configuration file, so only list files there that the user \
                 changes."
            ));
        }
    }
}

/// Reports `sub_*` metadata keyed by a sub-package the package does not
/// declare (`sub_bins = { ghost = ... }`): such entries are ignored.
fn validate_sub_package_keys(
    package: &types::Package,
    report: &mut DoctorReport
) {
    let mut declared: HashSet<&str> = package
        .sub_packages
        .iter()
        .flatten()
        .map(String::as_str)
        .collect();
    if !declared.is_empty() {
        declared.insert("main");
    }
    if package.debug.as_ref().is_some_and(|d| d.sub_package) {
        declared.insert("debug");
    }
    let mut keyed: Vec<(&str, Vec<&str>)> = vec![
        (
            "sub_bins",
            package
                .sub_bins
                .iter()
                .flatten()
                .map(|(k, _)| k.as_str())
                .collect()
        ),
        (
            "sub_provides",
            package
                .sub_provides
                .iter()
                .flatten()
                .map(|(k, _)| k.as_str())
                .collect()
        ),
        (
            "sub_conflicts",
            package
                .sub_conflicts
                .iter()
                .flatten()
                .map(|(k, _)| k.as_str())
                .collect()
        ),
        (
            "sub_backup",
            package
                .sub_backup
                .iter()
                .flatten()
                .map(|(k, _)| k.as_str())
                .collect()
        ),
        (
            "sub_replaces",
            package
                .sub_replaces
                .iter()
                .flatten()
                .map(|(k, _)| k.as_str())
                .collect()
        ),
        (
            "sub_scopes",
            package
                .sub_scopes
                .iter()
                .flatten()
                .map(|(k, _)| k.as_str())
                .collect()
        ),
        (
            "sub_zoios",
            package
                .sub_zoios
                .iter()
                .flatten()
                .map(|(k, _)| k.as_str())
                .collect()
        ),
        (
            "sub_protected",
            package
                .sub_protected
                .iter()
                .flatten()
                .map(|(k, _)| k.as_str())
                .collect()
        ),
        (
            "sub_compat",
            package
                .sub_compat
                .iter()
                .flatten()
                .map(|(k, _)| k.as_str())
                .collect()
        ),
    ];
    for (field, keys) in &mut keyed {
        keys.sort_unstable();
        for key in keys.iter() {
            if !declared.contains(key) {
                report.errors.push(format!(
                    "metadata.{field} has an entry for '{key}', which \
                     metadata.sub_packages does not declare."
                ));
            }
        }
    }
}

/// Scans Lua code for expected lifecycle functions and reports missing ones as
/// warnings. A recipe with `sources` needs no `prepare()` to fetch them.
fn validate_lua_functions(
    lua_code: &str,
    has_sources: bool,
    report: &mut DoctorReport
) {
    let has_prepare = Regex::new(r"(?m)\bfunction\s+prepare\s*\(")
        .is_ok_and(|re| re.is_match(lua_code));
    let has_package = Regex::new(r"(?m)\bfunction\s+package\s*\(")
        .is_ok_and(|re| re.is_match(lua_code));
    let has_test = Regex::new(r"(?m)\bfunction\s+test\s*\(")
        .is_ok_and(|re| re.is_match(lua_code));

    if !has_prepare && !has_sources {
        report.warnings.push(
            "No prepare() function detected. Add it if source fetching/setup \
             is needed."
                .to_string()
        );
    }
    if !has_package {
        report.warnings.push(
            "No package() function detected. Build/install steps may be \
             incomplete."
                .to_string()
        );
    }
    if !has_test {
        report.warnings.push(
            "No test() function detected. Add package tests for \
             maintainability."
                .to_string()
        );
    }
}

/// Reports each module the recipe loads with `REQUIRE("<name>")` that
/// cannot be found (see [`zoi_lua::api::lifecycle::resolve_lua_util`]), or
/// whose name is not a module name. Loading it would only fail once the
/// build uses it.
fn validate_lua_utils(
    package_file: &Path,
    lua_code: &str,
    report: &mut DoctorReport
) {
    use zoi_lua::api::lifecycle::{
        LUA_UTILS_DIR, is_lua_util_name, required_lua_util_names,
        resolve_lua_util
    };
    for name in required_lua_util_names(lua_code) {
        if !is_lua_util_name(&name) {
            report.errors.push(format!(
                "REQUIRE(\"{name}\"): not a module name (lowercase letters, \
                 digits, '-' and '_')."
            ));
        } else if resolve_lua_util(package_file, &name).is_none() {
            report.errors.push(format!(
                "REQUIRE(\"{name}\"): {LUA_UTILS_DIR}/{name}.lua is neither \
                 next to the recipe nor at the root of its registry (next to \
                 repo.yaml)."
            ));
        }
    }
}

/// Ensures that the package's declared repo matches its filesystem location
/// within a registry.
fn validate_path_consistency(
    package_file: &Path,
    package: &types::Package,
    report: &mut DoctorReport
) {
    let Ok(abs_path) = std::fs::canonicalize(package_file) else {
        return;
    };

    let mut current = abs_path.parent();
    let mut registry_root = None;
    while let Some(path) = current {
        if path.join("repo.yaml").exists() {
            registry_root = Some(path.to_path_buf());
            break;
        }
        current = path.parent();
    }

    if let Some(root) = registry_root
        && let Ok(rel_path) = abs_path.strip_prefix(&root)
    {
        let rel_dir = rel_path.parent().unwrap_or(Path::new(""));
        let rel_dir_str =
            zoi_core::utils::with_forward_slashes(&rel_dir.to_string_lossy());

        let mut parts: Vec<&str> = rel_dir_str.split('/').collect();
        if !parts.is_empty() {
            parts.pop();
        }
        let expected_repo = parts.join("/");

        if !expected_repo.is_empty() && package.repo != expected_repo {
            report.errors.push(format!(
                "Path-Repo mismatch: metadata.repo is '{}' but file is \
                 located in registry tier '{expected_repo}'.",
                package.repo
            ));
        } else if expected_repo.is_empty() && !package.repo.is_empty() {
            report.errors.push(format!(
                "Path-Repo mismatch: metadata.repo is '{}' but file is \
                 located at the registry root.",
                package.repo
            ));
        }
    }
}
