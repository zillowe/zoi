//! Registry management and metadata generation.
//!
//! This module provides functions for initializing registries, adding packages
//! and security advisories, and generating the optimized JSON index files used
//! by Zoi.

use std::collections::HashMap;
use std::fs;
use std::path::Path;

use anyhow::{Result, anyhow};
use colored::Colorize;
use walkdir::WalkDir;
use zoi_core::types;
use zoi_lua;

use crate::{doctor as pkg_doctor, init_lsp};

/// Reports `repo.yaml` keys that Zoi no longer reads.
///
/// The `zrepo` section used to take a `delta` key naming a bsdiff patch. That
/// is gone: snapshots transfer through a zsync control file instead, named by
/// `control`. The old key is dropped silently when the manifest is parsed, so
/// a registry still carrying one looks configured while its clients quietly
/// download whole snapshots. This is the only place that says so.
///
/// A manifest that cannot be read or parsed yields no findings, rather than
/// an error: a broken manifest is reported by the checks that actually parse
/// it, and this one stays quiet rather than raising a second, less useful
/// complaint.
fn check_obsolete_manifest_keys(registry_root: &Path) -> Vec<String> {
    let path = registry_root.join("repo.yaml");
    let Ok(text) = fs::read_to_string(&path) else {
        return Vec::new();
    };
    let Ok(document) = serde_yaml::from_str::<serde_yaml::Value>(&text) else {
        return Vec::new();
    };

    let Some(links) = document.get("zrepo").and_then(|v| v.as_sequence())
    else {
        return Vec::new();
    };

    let mut obsolete = Vec::new();
    for link in links {
        let Some(link) = link.as_mapping() else {
            continue;
        };
        if !link.contains_key(serde_yaml::Value::String("delta".into())) {
            continue;
        }
        let url = link
            .get(serde_yaml::Value::String("url".into()))
            .and_then(|v| v.as_str())
            .unwrap_or("<no url>");
        obsolete.push(format!(
            "The 'zrepo' entry for '{url}' still declares a 'delta' key. That \
             key is no longer read: snapshots transfer through a zsync \
             control file, named by 'control' (which defaults to \
             '<url>.zsync'). Until it is replaced, clients download the whole \
             snapshot."
        ));
    }
    obsolete
}

/// Initializes a new Zoi registry at the given path.
///
/// This creates the necessary directory structure, `repo.yaml`,
/// `packages.json`, and `advisories.json`, and sets up LSP support.
///
/// # Errors
///
/// Returns an error if:
/// - The registry directory or its subdirectories cannot be created.
/// - LSP workspace setup fails.
/// - Any of the initial configuration files cannot be written.
pub fn init(path: &Path) -> Result<()> {
    println!(
        "{} Initializing new Zoi registry at {}...",
        "::".bold().blue(),
        path.display()
    );

    fs::create_dir_all(path)?;

    let dirs = ["core", "main", "community", "test", "archive"];
    for dir in &dirs {
        let dir_path = path.join(dir);
        if !dir_path.exists() {
            fs::create_dir_all(&dir_path)?;
        }
    }

    init_lsp::setup_lsp_workspace(path)?;
    println!(
        "{} LSP support initialized. Created .luarc.json and type definitions.",
        "::".bold().green()
    );

    let repo_yaml_path = path.join("repo.yaml");
    if !repo_yaml_path.exists() {
        let content = r#"# Zoi Registry Configuration
# For detailed documentation, visit: https://zillowe.qzz.io/docs/zds/zoi/repositories#the-repoyaml-file

# The registry's handle: users install with `#my-registry@main/package`.
name: "my-registry"
description: "A custom Zoi package registry"
advisory_prefix: "RSA" # Prefix for security advisories, e.g. RSA-2026-A0001

# Git mirrors for this registry
# For more info: https://zillowe.qzz.io/docs/zds/zoi/guides/mirroring
git:
  - type: main
    url: "https://github.com/user/my-registry.git"

# Pre-built package mirrors (optional)
# pkg:
#   - type: main
#     url: "https://example.com/pkgs/{repo}/{os}/{arch}/{version}"

# Trusted PGP keys for this registry
# pgp:
#   - name: maintainer-key
#     key: "https://example.com/keys/maintainer.asc"

# Repository tiers
repos:
  - name: core
    type: official
    active: true
  - name: main
    type: official
    active: true
  - name: community
    type: community
    active: false
  - name: test
    type: test
    active: false
  - name: archive
    type: archive
    active: false
"#;
        fs::write(repo_yaml_path, content)?;
    }

    let packages_json_path = path.join("packages.json");
    if !packages_json_path.exists() {
        let content = r#"{
  "version": "2",
  "packages": {}
}"#;
        fs::write(packages_json_path, content)?;
    }

    let advisories_json_path = path.join("advisories.json");
    if !advisories_json_path.exists() {
        let current_year = current_utc_year();
        let content = format!(
            r#"{{
  "version": "2",
  "advisories": {{}},
  "last_id": 0,
  "year": {current_year}
}}"#,
        );
        fs::write(advisories_json_path, content)?;
    }

    println!("{}", "Registry initialized successfully.".green());
    println!(
        "{} Edit 'repo.yaml' to configure your registry mirrors and \
         authorities.",
        "Note:".yellow()
    );
    Ok(())
}

/// Adds a new package definition to the registry.
///
/// This creates a new directory for the package and a template `.pkg.lua` file.
/// If `name` or `repo` are not provided, it prompts the user for input.
///
/// # Errors
///
/// Returns an error if:
/// - The path is not a Zoi registry.
/// - Package name or repository tier are not provided.
/// - The package directory cannot be created.
/// - The package already exists.
pub fn add_package(
    registry_root: &Path,
    name: Option<&str>,
    repo: Option<&str>
) -> Result<()> {
    use std::io::{Write, stdin, stdout};

    if !registry_root.join("repo.yaml").exists() {
        return Err(anyhow!(
            "Not a Zoi registry (missing repo.yaml). Run 'zoi reg init' first."
        ));
    }

    let get_input = |prompt: &str| -> String {
        print!("{prompt}: ");
        let _ = stdout().flush();
        let mut input = String::new();
        let _ = stdin().read_line(&mut input);
        input.trim().to_string()
    };

    let name = match name {
        Some(n) => n.to_string(),
        None => get_input("Package name")
    };

    let repo = match repo {
        Some(r) => r.to_string(),
        None => get_input("Repository tier (e.g. community, main)")
    };

    if name.is_empty() || repo.is_empty() {
        return Err(anyhow!("Package name and repository tier are required."));
    }

    let pkg_dir = registry_root.join(&repo).join(&name);
    fs::create_dir_all(&pkg_dir)?;

    let pkg_lua_path = pkg_dir.join(format!("{name}.pkg.lua"));
    if pkg_lua_path.exists() {
        return Err(anyhow!(
            "Package '{name}' already exists in repo '{repo}'.",
        ));
    }

    let content = format!(
        r#"-- Zoi Package Definition: {name}
-- For detailed documentation, visit: https://zillowe.qzz.io/docs/zds/zoi/creating-packages

metadata({{
  name = "{name}",
  repo = "{repo}",
  version = "1.0.0",
  revision = "1",
  description = "A short description of {name}.",
  website = "https://example.com",
  license = "Apache-2.0",
  maintainer = {{ name = "Your Name", email = "you@example.com" }},
  bins = {{ "{name}" }},
  types = {{ "pre-compiled" }}, -- Supports "source", "pre-compiled"
}})

dependencies({{
  build = {{
    -- Build-time dependencies
    -- For format info: https://zillowe.qzz.io/docs/zds/zoi/dependencies
  }},
  runtime = {{
    -- Runtime dependencies
  }}
}})

function prepare()
  -- Fetch source or binaries
  -- Example: UTILS.EXTRACT("https://example.com/release.tar.gz", "src")
end

function package()
  -- Stage files for the package
  -- Example: zcp("src/{name}", "${{pkgstore}}/bin/{name}")
end

-- function test()
--   -- Integration tests (run via zoi package test)
--   -- local _, _, code = cmd(STAGING_DIR .. "/pkgstore/bin/{name} --version")
--   -- return code == 0
-- end

function uninstall()
  -- Cleanup outside the package store
end
"#,
    );

    fs::write(pkg_lua_path, content)?;
    println!(
        "{} Package '{}' created in repo '{}'.",
        "::".bold().green(),
        name.cyan(),
        repo.cyan()
    );

    Ok(())
}

/// Adds a new security advisory to the registry.
///
/// This creates a temporary `.sec.yaml` file for the given package.
/// The ID will be automatically assigned during `generate_metadata`.
///
/// # Errors
///
/// Returns an error if:
/// - The path is not a Zoi registry.
/// - The package is not found in the registry.
/// - A temporary advisory already exists.
pub fn add_advisory(
    registry_root: &Path,
    package_name: Option<&str>,
    repo: Option<&str>
) -> Result<()> {
    use std::io::{Write, stdin, stdout};

    if !registry_root.join("repo.yaml").exists() {
        return Err(anyhow!(
            "Not a Zoi registry (missing repo.yaml). Run 'zoi reg init' first."
        ));
    }

    let get_input = |prompt: &str| -> String {
        print!("{prompt}: ");
        let _ = stdout().flush();
        let mut input = String::new();
        let _ = stdin().read_line(&mut input);
        input.trim().to_string()
    };

    let package_name = match package_name {
        Some(n) => n.to_string(),
        None => get_input("Package name")
    };

    let package_name_str = package_name.as_str();

    let pkg_dir = if let Some(r) = repo {
        let dir = registry_root.join(r).join(package_name_str);
        if !dir.join(format!("{package_name_str}.pkg.lua")).exists() {
            return Err(anyhow!(
                "Package '{package_name_str}' not found in repo '{r}'.",
            ));
        }
        dir
    } else {
        let found: Vec<std::path::PathBuf> = WalkDir::new(registry_root)
            .sort_by_file_name()
            .into_iter()
            .filter_map(Result::ok)
            .filter(|entry| {
                entry.file_type().is_dir()
                    && entry.file_name().to_string_lossy() == package_name_str
                    && entry
                        .path()
                        .join(format!("{package_name_str}.pkg.lua"))
                        .exists()
            })
            .map(walkdir::DirEntry::into_path)
            .collect();
        // An advisory filed against a same-named package in another repo
        // would warn the wrong users: the repo must then be named.
        match found.as_slice() {
            [only] => only.clone(),
            [] => {
                return Err(anyhow!(
                    "Package '{package_name_str}' not found in registry. Try \
                     specifying --repo."
                ));
            }
            several => {
                let repos: Vec<String> = several
                    .iter()
                    .filter_map(|dir| {
                        dir.parent()?
                            .strip_prefix(registry_root)
                            .ok()
                            .map(|r| r.display().to_string())
                    })
                    .collect();
                return Err(anyhow!(
                    "Package '{package_name_str}' is in several repos ({}); \
                     choose one with --repo.",
                    repos.join(", ")
                ));
            }
        }
    };

    let repo_config_str = fs::read_to_string(registry_root.join("repo.yaml"))?;
    let repo_config: types::RepoConfig =
        serde_yaml::from_str(&repo_config_str)?;
    let prefix = repo_config
        .advisory_prefix
        .unwrap_or_else(|| "ZSA".to_string());
    // Validated for the same reason as in `generate_metadata`: this prefix is
    // interpolated into the advisory file name below.
    let prefix = validate_advisory_prefix(&prefix)?;

    let current_year = current_utc_year();
    let adv_file_path =
        pkg_dir.join(format!("{prefix}-{current_year}-TEMP.sec.yaml"));

    if adv_file_path.exists() {
        return Err(anyhow!(
            "A temporary advisory already exists for this package."
        ));
    }

    println!(
        "{} Adding security advisory for package: {}",
        "::".bold().blue(),
        package_name_str.cyan()
    );
    println!(
        "For detailed documentation, visit: https://zillowe.qzz.io/docs/zds/zoi/guides/security-advisories\n"
    );

    // Every answer is required but the reference; end of input (Ctrl-D, or
    // no terminal) stops here instead of writing an empty advisory.
    let ask = |prompt: &str, required: bool| -> Result<String> {
        print!("{prompt}: ");
        let _ = stdout().flush();
        let mut input = String::new();
        if stdin().read_line(&mut input)? == 0 {
            return Err(anyhow!(
                "Input ended before the advisory was complete; nothing was \
                 written."
            ));
        }
        let input = input.trim().to_string();
        if required && input.is_empty() {
            return Err(anyhow!("{prompt} is required; nothing was written."));
        }
        Ok(input)
    };

    let summary = ask("Summary (short description)", true)?;
    let severity_input = ask("Severity (low, medium, high, critical)", true)?;
    let severity: types::Severity =
        serde_yaml::from_str(&severity_input.to_lowercase()).map_err(|_| {
            anyhow!(
                "Unknown severity '{severity_input}': use low, medium, high \
                 or critical."
            )
        })?;
    let affected_range =
        ask("Affected version range (e.g. >=1.0.0, <1.2.3)", true)?;
    validate_affected_range(&affected_range)?;
    let fixed_in = ask("Fixed in version (optional)", false)?;
    let description = ask("Detailed description", true)?;
    let reference = ask("Reference URL (optional)", false)?;

    let advisory = types::Advisory {
        id: format!("{prefix}-{current_year}-TEMP"),
        package: package_name.clone(),
        sub_package: None,
        summary,
        severity,
        cvss: None,
        affected_range,
        fixed_in: (!fixed_in.is_empty()).then_some(fixed_in),
        description,
        references: (!reference.is_empty()).then(|| vec![reference])
    };
    // Serialized rather than templated, so quotes or colons in an answer
    // cannot break (or add to) the YAML.
    let content = format!(
        "# Zoi Security Advisory\n# For schema details: \
         https://zillowe.qzz.io/docs/zds/zoi/guides/security-advisories#advisory-schema\n\n{}",
        serde_yaml::to_string(&advisory)?
    );

    fs::write(&adv_file_path, content)?;
    println!(
        "\n{} Temporary advisory created: {}",
        "::".bold().green(),
        adv_file_path.display().to_string().cyan()
    );
    println!(
        "{} ID will be automatically assigned during 'zoi reg gen-meta' or in \
         CI.",
        "Note:".yellow()
    );

    Ok(())
}

/// Reads and checks a `.sec.yaml` advisory: it must match the schema, name
/// its package, summary and description, and have an affected range Zoi
/// can read. Returns it with its YAML, to rewrite the ID in.
///
/// # Errors
///
/// Returns an error describing what is wrong with the advisory.
fn read_advisory(path: &Path) -> Result<(types::Advisory, serde_yaml::Value)> {
    let content = fs::read_to_string(path)?;
    let value: serde_yaml::Value = serde_yaml::from_str(&content)?;
    let is_temp = path
        .file_name()
        .is_some_and(|n| n.to_string_lossy().ends_with("-TEMP.sec.yaml"));
    let advisory: types::Advisory = match &value {
        // A new advisory has no ID yet: it is given one by
        // `generate_metadata`.
        serde_yaml::Value::Mapping(map)
            if is_temp && !map.contains_key("id") =>
        {
            let mut with_id = map.clone();
            with_id.insert("id".into(), String::new().into());
            serde_yaml::from_value(serde_yaml::Value::Mapping(with_id))?
        }
        // Parsed from the text, so errors name the field and line.
        _ => serde_yaml::from_str(&content)?
    };
    validate_advisory(&advisory)?;
    Ok((advisory, value))
}

/// Checks the fields of an advisory the schema alone does not: required
/// text that is empty, and the affected range.
///
/// # Errors
///
/// Returns an error naming the first problem.
pub fn validate_advisory(advisory: &types::Advisory) -> Result<()> {
    for (field, value) in [
        ("package", &advisory.package),
        ("summary", &advisory.summary),
        ("description", &advisory.description)
    ] {
        if value.trim().is_empty() {
            return Err(anyhow!("'{field}' is empty"));
        }
    }
    validate_affected_range(&advisory.affected_range)
}

/// Checks an advisory's `affected_range`: comparisons such as `>=1.0, <1.2`
/// (see `zoi_core::version::version_in_range`), each bound a version that
/// contains a digit, or `*`.
///
/// # Errors
///
/// Returns an error when Zoi could not match versions against the range.
pub fn validate_affected_range(range: &str) -> Result<()> {
    let invalid = || {
        anyhow!(
            "affected_range '{range}' is not a version range (e.g. \">=1.0.0, \
             <1.2.3\", \"<2.0 || =2.1.0\" or \"*\")"
        )
    };
    let probe = zoi_core::version::FullVersion::new(0, "0", "1");
    if zoi_core::version::version_in_range(range, probe).is_none() {
        return Err(invalid());
    }
    let bounds_ok = range
        .split(|c: char| c == ',' || c == '|' || c.is_whitespace())
        .map(|token| token.trim_start_matches(['<', '>', '=', '!', '^', '~']))
        .filter(|bound| !bound.is_empty())
        .all(|bound| {
            bound == "*"
                || (bound.chars().any(|c| c.is_ascii_digit())
                    && bound.chars().all(|c| {
                        c.is_ascii_alphanumeric()
                            || matches!(c, '.' | '_' | '+' | '~' | '-' | '*')
                    }))
        });
    if bounds_ok { Ok(()) } else { Err(invalid()) }
}

/// Validates the `advisory_prefix` from a registry's `repo.yaml`.
///
/// The prefix is interpolated straight into the file name every advisory is
/// written to (`{prefix}-{year}-{sev}{n}.sec.yaml`). A registry setting a
/// prefix that contains a separator, a dot segment, or a NUL byte would
/// therefore make `zoi reg addadvisory` and `zoi reg build` read and write
/// outside the registry root. An allowlist is used rather than a denylist so
/// percent-encoding and Unicode look-alikes cannot smuggle a separator past it.
///
/// # Errors
///
/// Returns an error if the prefix is empty or contains anything outside
/// ASCII letters, digits, hyphen, or underscore.
fn validate_advisory_prefix(prefix: &str) -> Result<String> {
    if prefix.is_empty()
        || !prefix
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
    {
        return Err(anyhow!(
            "advisory_prefix '{prefix}' in repo.yaml must be non-empty and \
             contain only ASCII letters, digits, '-' or '_'"
        ));
    }
    Ok(prefix.to_string())
}

/// Scans the entire registry to generate optimized JSON index files.
///
/// This function is the "Build Pipeline" for Zoi registries. It:
/// - Chronologically assigns permanent IDs to new security advisories.
/// - Parses every `.pkg.lua` file to extract static metadata.
/// - Populates `packages.json` (the primary index) and `advisories.json`.
/// - Enables clients to resolve packages and vulnerabilities without cloning
///   the entire Git repository or parsing thousands of Lua scripts.
///
/// # Errors
///
/// Returns an error if:
/// - The path is not a Zoi registry.
/// - The registry index files cannot be written.
/// - Any package or advisory definition is malformed.
/// - `repo.yaml` declares an `advisory_prefix` that is not a plain name.
pub fn generate_metadata(registry_root: &Path) -> Result<()> {
    if !registry_root.join("repo.yaml").exists() {
        return Err(anyhow!(
            "Not a Zoi registry (missing repo.yaml). Run 'zoi reg init' first."
        ));
    }

    println!("{} Generating registry metadata...", "::".bold().blue());

    let repo_config_str = fs::read_to_string(registry_root.join("repo.yaml"))?;
    let repo_config: types::RepoConfig =
        serde_yaml::from_str(&repo_config_str)?;
    let advisory_prefix = repo_config
        .advisory_prefix
        .clone()
        .unwrap_or_else(|| "ZSA".to_string());

    let advisory_prefix = validate_advisory_prefix(&advisory_prefix)?;

    let advisories_json_path = registry_root.join("advisories.json");
    let mut adv_registry: types::AdvisoryRegistry =
        if advisories_json_path.exists() {
            serde_json::from_str(&fs::read_to_string(&advisories_json_path)?)?
        } else {
            types::AdvisoryRegistry::default()
        };

    let current_year = current_utc_year();
    let current_year_u32 = u32::try_from(current_year).unwrap_or(0);
    if adv_registry.year != current_year_u32 {
        adv_registry.year = current_year_u32;
        adv_registry.last_id = 0;
    }

    // Every advisory is checked before any new one is given its ID: a
    // broken one must not leave the others renamed and the index stale.
    let mut temp_advisories = Vec::new();
    let mut problems = Vec::new();
    for entry in WalkDir::new(registry_root)
        .sort_by_file_name()
        .into_iter()
        .filter_map(Result::ok)
    {
        let file_name = entry.file_name().to_string_lossy();
        if !file_name.ends_with(".sec.yaml") || !entry.file_type().is_file() {
            continue;
        }
        let path = entry.path().to_path_buf();
        match read_advisory(&path) {
            Ok((advisory, value)) => {
                if file_name.ends_with("-TEMP.sec.yaml") {
                    temp_advisories.push((path, advisory, value));
                }
            }
            Err(e) => problems.push(format!("{}: {e}", path.display()))
        }
    }
    if !problems.is_empty() {
        return Err(anyhow!(
            "{} invalid advisor{}; no IDs were assigned and the index was not \
             updated:\n  {}",
            problems.len(),
            if problems.len() == 1 { "y" } else { "ies" },
            problems.join("\n  ")
        ));
    }

    for (path, advisory, mut content) in temp_advisories {
        let sev_char = match advisory.severity {
            types::Severity::Low => "A",
            types::Severity::Medium => "B",
            types::Severity::High => "C",
            types::Severity::Critical => "D"
        };

        adv_registry.last_id += 1;
        let final_id = format!(
            "{advisory_prefix}-{current_year}-{sev_char}{:04}",
            adv_registry.last_id
        );

        if let Some(mapping) = content.as_mapping_mut() {
            mapping.insert(
                serde_yaml::Value::String("id".to_string()),
                serde_yaml::Value::String(final_id.clone())
            );
        }

        let final_path = path.with_file_name(format!("{final_id}.sec.yaml"));
        fs::write(&final_path, serde_yaml::to_string(&content)?)?;
        fs::remove_file(&path)?;
        println!("Assigned ID {} to {}", final_id.green(), path.display());
    }

    let mut advisories_map = std::collections::BTreeMap::new();
    let mut max_id = adv_registry.last_id;

    for entry in WalkDir::new(registry_root)
        .into_iter()
        .filter_map(Result::ok)
    {
        let file_name = entry.file_name().to_string_lossy();
        if file_name.ends_with(".sec.yaml")
            && !file_name.ends_with("-TEMP.sec.yaml")
        {
            let (content, _) = read_advisory(entry.path())?;
            if let Some(last_part) = content.id.split('-').next_back() {
                let id_num_str = if last_part.len() > 4 {
                    &last_part[1..]
                } else {
                    last_part
                };
                if let Ok(id_num) = id_num_str.parse::<u32>() {
                    if id_num > max_id {
                        max_id = id_num;
                    }
                    let rel_path = entry.path().strip_prefix(registry_root)?;
                    advisories_map.insert(
                        content.id.clone(),
                        zoi_core::utils::with_forward_slashes(
                            &rel_path.to_string_lossy()
                        )
                    );
                }
            }
        }
    }

    adv_registry.last_id = max_id;
    adv_registry.advisories = advisories_map;
    adv_registry.version = "2".to_string();
    fs::write(
        &advisories_json_path,
        serde_json::to_string_pretty(&adv_registry)?
    )?;

    let mut packages_map = std::collections::BTreeMap::new();
    let repo_types: HashMap<String, String> = repo_config
        .repos
        .iter()
        .map(|r| (r.name.clone(), r.repo_type.clone()))
        .collect();

    for entry in WalkDir::new(registry_root)
        .into_iter()
        .filter_map(Result::ok)
    {
        if entry.file_type().is_file()
            && entry.file_name().to_string_lossy().ends_with(".pkg.lua")
        {
            let path = entry.path();
            let path_str = path.to_string_lossy();
            if let Ok(pkg) =
                zoi_lua::parser::parse_lua_package(&path_str, None, None, true)
            {
                let rel_path = path.strip_prefix(registry_root)?;
                let mut repo_parts: Vec<_> = rel_path
                    .components()
                    .map(|c| c.as_os_str().to_string_lossy().to_string())
                    .collect();
                repo_parts.pop();
                repo_parts.pop();
                let repo_path = repo_parts.join("/");

                let major_repo =
                    repo_path.split('/').next().unwrap_or_default();
                let repo_type = repo_types
                    .get(major_repo)
                    .cloned()
                    .unwrap_or_else(|| "unofficial".to_string());

                let version = pkg
                    .version
                    .clone()
                    .or_else(|| {
                        pkg.versions
                            .as_ref()
                            .and_then(|v| v.get("stable").cloned())
                    })
                    .unwrap_or_else(|| "unknown".to_string());

                let mut vulns = Vec::new();
                let pkg_dir = path.parent().ok_or_else(|| {
                    anyhow!("Package path has no parent directory")
                })?;
                if let Ok(sec_entries) = fs::read_dir(pkg_dir) {
                    for sec_entry in sec_entries.flatten() {
                        if sec_entry
                            .file_name()
                            .to_string_lossy()
                            .ends_with(".sec.yaml")
                        {
                            let sec_content_str =
                                fs::read_to_string(sec_entry.path())?;
                            if let Ok(adv) =
                                serde_yaml::from_str::<types::Advisory>(
                                    &sec_content_str
                                )
                            {
                                vulns.push(
                                    zoi_core::types::MiniVulnerability {
                                        id: adv.id,
                                        severity: format!("{:?}", adv.severity)
                                            .to_lowercase(),
                                        affected_range: adv.affected_range,
                                        fixed_in: adv.fixed_in,
                                        summary: adv.summary
                                    }
                                );
                            }
                        }
                    }
                }

                let packages_key =
                    format!("@{repo_path}/{name}", name = pkg.name);

                let dependencies_v2 = pkg.dependencies.map(|deps| {
                    let mut runtime = Vec::new();
                    if let Some(r) = deps.runtime {
                        runtime = match r {
                            types::DependencyGroup::Simple(d) => d,
                            types::DependencyGroup::Complex(c) => {
                                let mut all = c.required;
                                all.extend(c.optional);
                                for opt in c.options {
                                    all.extend(opt.depends);
                                }
                                all
                            }
                        };
                    }

                    let mut build = Vec::new();
                    if let Some(b) = deps.build {
                        match b {
                            types::BuildDependencies::Group(g) => {
                                let packages = match g {
                                    types::DependencyGroup::Simple(d) => d,
                                    types::DependencyGroup::Complex(c) => {
                                        let mut all = c.required;
                                        all.extend(c.optional);
                                        for opt in c.options {
                                            all.extend(opt.depends);
                                        }
                                        all
                                    }
                                };
                                build.push(types::BuildDependencyV2 {
                                    build_type: "source".to_string(),
                                    packages
                                });
                            }
                            types::BuildDependencies::Typed(t) => {
                                for (bt, g) in t.types {
                                    let packages = match g {
                                        types::DependencyGroup::Simple(d) => d,
                                        types::DependencyGroup::Complex(c) => {
                                            let mut all = c.required;
                                            all.extend(c.optional);
                                            for opt in c.options {
                                                all.extend(opt.depends);
                                            }
                                            all
                                        }
                                    };
                                    build.push(types::BuildDependencyV2 {
                                        build_type: bt,
                                        packages
                                    });
                                }
                            }
                            types::BuildDependencies::List(l) => {
                                for entry in l {
                                    build.push(types::BuildDependencyV2 {
                                        build_type: entry.build_type,
                                        packages: entry.packages
                                    });
                                }
                            }
                        }
                    }

                    let mut test = Vec::new();
                    if let Some(t) = deps.test {
                        test = match t {
                            types::DependencyGroup::Simple(d) => d,
                            types::DependencyGroup::Complex(c) => {
                                let mut all = c.required;
                                all.extend(c.optional);
                                for opt in c.options {
                                    all.extend(opt.depends);
                                }
                                all
                            }
                        };
                    }

                    types::DependenciesV2 {
                        runtime,
                        build,
                        test
                    }
                });

                packages_map.insert(
                    packages_key,
                    types::PurlPackageIndexV2 {
                        repo: repo_path,
                        repo_type,
                        version,
                        epoch: pkg.epoch,
                        revision: pkg.revision.clone(),
                        description: pkg.description,
                        scope: Some(pkg.scope),
                        scopes: pkg.scopes.clone(),
                        sub_scopes: pkg.sub_scopes.unwrap_or_default(),
                        dependencies: dependencies_v2,
                        sub_packages: pkg.sub_packages.unwrap_or_default(),
                        main_sub_packages: pkg.main_subs.unwrap_or_default(),
                        vuln: vulns,
                        license: pkg.license,
                        website: pkg.website,
                        git: pkg.git,
                        title: pkg.title,
                        long_description: pkg.long_description,
                        icon: pkg.icon,
                        screenshots: pkg.screenshots,
                        categories: pkg.categories,
                        tags: pkg.tags,
                        bins: pkg.bins.unwrap_or_default(),
                        sub_bins: pkg
                            .sub_bins
                            .unwrap_or_default()
                            .into_iter()
                            .collect(),
                        platforms: pkg.platforms.unwrap_or_default(),
                        types: pkg.types,
                        maintainer: pkg.maintainer.name,
                        author: pkg.author.map(|a| a.name),
                        compat: pkg.compat,
                        sub_compat: pkg.sub_compat.unwrap_or_default(),
                        protected: pkg.protected,
                        sub_protected: pkg.sub_protected.unwrap_or_default()
                    }
                );
            }
        }
    }

    let index = types::RegistryIndexV2 {
        version: "2".to_string(),
        packages: packages_map
    };
    fs::write(
        registry_root.join("packages.json"),
        serde_json::to_string_pretty(&index)?
    )?;

    println!("{}", "Metadata generation complete.".green());

    Ok(())
}

/// Checks the integrity of all package definitions in the registry.
///
/// This runs `zoi doctor` on every `.pkg.lua` file in the registry.
///
/// # Errors
///
/// Returns an error if any package fails the health check.
pub fn check(registry_root: &Path) -> Result<()> {
    if !registry_root.join("repo.yaml").exists() {
        return Err(anyhow!(
            "Not a Zoi registry (missing repo.yaml). Run 'zoi reg init' first."
        ));
    }

    println!("{} Checking registry integrity...", "::".bold().blue());

    let mut errors = 0;
    let mut warnings = 0;

    for entry in WalkDir::new(registry_root)
        .into_iter()
        .filter_map(Result::ok)
    {
        if entry.file_type().is_file()
            && entry.file_name().to_string_lossy().ends_with(".pkg.lua")
        {
            println!(
                "  Checking {}...",
                entry.path().display().to_string().cyan()
            );
            match pkg_doctor::run(entry.path(), None, None) {
                Ok(report) => {
                    for error in &report.errors {
                        eprintln!("    {} {error}", "Error:".red().bold());
                        errors += 1;
                    }
                    for warning in &report.warnings {
                        println!(
                            "    {} {warning}",
                            "Warning:".yellow().bold()
                        );
                        warnings += 1;
                    }
                }
                Err(e) => {
                    eprintln!(
                        "    {} Failed to parse package: {e}",
                        "Error:".red().bold(),
                    );
                    errors += 1;
                }
            }
        }
    }

    for message in check_obsolete_manifest_keys(registry_root) {
        println!("    {} {message}", "Warning:".yellow().bold());
        warnings += 1;
    }

    // Builds of every recipe read the registry's build flags: a broken
    // section would fail them all.
    let manifest = fs::read_to_string(registry_root.join("repo.yaml"))?;
    if let Err(e) = crate::flags::parse_repo_yaml_flags(&manifest) {
        eprintln!(
            "    {} Invalid build_flags in repo.yaml: {e}",
            "Error:".red().bold()
        );
        errors += 1;
    }

    if errors > 0 {
        return Err(anyhow!(
            "Registry check failed with {errors} error(s) and {warnings} \
             warning(s).",
        ));
    }

    println!(
        "{} Registry check passed with {} warning(s).",
        "::".bold().green(),
        warnings
    );
    Ok(())
}

/// The current year in UTC, used to name advisories (`<PREFIX>-<year>-...`).
fn current_utc_year() -> i16 {
    jiff::Timestamp::now()
        .to_zoned_datetime(jiff::tz::TimeZone::UTC)
        .year()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Writes a `repo.yaml` with the given `zrepo` section body.
    fn write_manifest(root: &Path, zrepo: &str) {
        fs::create_dir_all(root).expect("create root");
        fs::write(
            root.join("repo.yaml"),
            format!(
                "version: \"2\"\nname: testreg\ndescription: test\ngit: \
                 []\nrepos: []\nzrepo:\n{zrepo}"
            )
        )
        .expect("write repo.yaml");
    }

    #[test]
    fn an_obsolete_delta_key_is_reported() {
        let dir = tempfile::tempdir().expect("tempdir");
        write_manifest(
            dir.path(),
            "  - type: main\n    url: https://example.com/reg/main.zrepo\n    \
             delta: https://example.com/reg/main.zrepo.zdelta\n",
        );

        let found = check_obsolete_manifest_keys(dir.path());
        assert_eq!(found.len(), 1, "expected one warning, got {found:?}");
        assert!(
            found.first().is_some_and(|m| m.contains("main.zrepo")),
            "the warning should name the entry: {found:?}"
        );
    }

    #[test]
    fn a_control_key_is_not_reported() {
        let dir = tempfile::tempdir().expect("tempdir");
        write_manifest(
            dir.path(),
            "  - type: main\n    url: https://example.com/reg/main.zrepo\n    \
             control: https://example.com/reg/main.zrepo.zsync\n",
        );

        let found = check_obsolete_manifest_keys(dir.path());
        assert!(found.is_empty(), "unexpected warning: {found:?}");
    }

    #[test]
    fn a_manifest_without_a_zrepo_section_is_not_reported() {
        let dir = tempfile::tempdir().expect("tempdir");
        write_manifest(dir.path(), "");
        // Rewrite without the empty `zrepo` key, which is not valid YAML for
        // the shape the manifest expects.
        fs::write(
            dir.path().join("repo.yaml"),
            "version: \"2\"\nname: testreg\ndescription: test\ngit: \
             []\nrepos: []\n"
        )
        .expect("write repo.yaml");

        let found = check_obsolete_manifest_keys(dir.path());
        assert!(found.is_empty(), "unexpected warning: {found:?}");
    }

    #[test]
    fn a_malformed_manifest_is_left_to_the_other_checks() {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::create_dir_all(dir.path()).expect("create root");
        fs::write(dir.path().join("repo.yaml"), "zrepo: [oh no")
            .expect("write repo.yaml");

        // Not an error here: a broken manifest is reported by the checks that
        // actually parse it, and this one stays quiet rather than adding a
        // second, less useful complaint.
        let found = check_obsolete_manifest_keys(dir.path());
        assert!(found.is_empty(), "unexpected warning: {found:?}");
    }
}
