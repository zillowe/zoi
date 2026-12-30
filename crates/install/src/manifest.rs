//! Installation manifest creation logic.

use std::collections::BTreeMap;

use anyhow::{Result, anyhow};
use zoi_core::types;

/// Creates an installation manifest for a package.
///
/// # Errors
///
/// Returns an error if the package version is missing.
pub fn create_manifest(
    pkg: &types::Package,
    reason: types::InstallReason,
    installed_dependencies: Vec<String>,
    install_method: Option<String>,
    installed_files: Vec<String>,
    registry_handle: &str,
    repo_type: String,
    chosen_options: &[String],
    chosen_optionals: &[String],
    sub_package: Option<String>,
    file_digests: BTreeMap<String, String>
) -> Result<types::InstallManifest> {
    let platform = zoi_core::utils::get_platform().unwrap_or_default();

    let mut installed_dependencies = installed_dependencies;
    installed_dependencies.sort();

    let mut installed_files = installed_files;
    installed_files.sort();

    let mut chosen_options = chosen_options.to_vec();
    chosen_options.sort();

    let mut chosen_optionals = chosen_optionals.to_vec();
    chosen_optionals.sort();

    let mut bins = pkg.bins.clone();
    if let Some(ref mut b) = bins {
        b.sort();
    }

    // Only those this install brought along: a recipe declares them for all
    // its sub-packages, and the link to a program that is not there would
    // take the command from one that is.
    let has_file = |path: &str| {
        let plain = |path: &str| {
            path.strip_prefix("${usrroot}").unwrap_or(path).to_string()
        };
        let path = plain(path);
        installed_files.iter().any(|file| plain(file) == path)
    };
    // Sorted so a package declaring two implementations of the same command
    // registers them in a stable order. Sequence numbers, and therefore
    // tie-breaking, stay deterministic across machines.
    let mut alternatives = pkg.alternatives.clone();
    if let Some(ref mut a) = alternatives {
        a.retain(|entry| has_file(&entry.path));
        a.sort_by(|x, y| x.name.cmp(&y.name).then_with(|| x.path.cmp(&y.path)));
    }
    let alternatives = alternatives.filter(|entries| !entries.is_empty());

    let mut conflicts = pkg.conflicts.clone();
    if let Some(ref mut c) = conflicts {
        c.sort();
    }

    let mut replaces = pkg.replaces.clone();
    if let Some(ref mut r) = replaces {
        r.sort();
    }

    let mut provides = pkg.provides.clone();
    if let Some(ref mut p) = provides {
        p.sort();
    }

    let mut backup = pkg.backup.clone();
    if let Some(ref mut b) = backup {
        b.sort();
    }

    // What this install needs: its sub-package's dependencies too, and only
    // the options that were chosen.
    let mut dependencies_v2 = pkg.dependencies.as_ref().map(|dependencies| {
        dependencies.resolve(
            &chosen_options,
            &chosen_optionals,
            sub_package.as_deref(),
            false,
            None
        )
    });
    if let Some(ref mut deps) = dependencies_v2 {
        deps.runtime.sort();
        for b in &mut deps.build {
            b.packages.sort();
        }
    }

    let mut completions = pkg.completions.clone();
    if let Some(ref mut c) = completions {
        c.sort_by(|a, a2| {
            a.shell
                .cmp(&a2.shell)
                .then_with(|| a.filename.cmp(&a2.filename))
        });
    }

    let protected = pkg.is_protected(sub_package.as_deref());
    Ok(types::InstallManifest {
        name: pkg.name.clone(),
        version: pkg.version.clone().ok_or_else(|| {
            anyhow!(
                "Version should be resolved but was missing for package '{}'",
                pkg.name
            )
        })?,
        epoch: pkg.epoch,
        revision: pkg.revision.clone(),
        sub_package,
        repo: pkg.repo.clone(),
        repo_type,
        registry_handle: registry_handle.to_string(),
        package_type: pkg.package_type,
        description: pkg.description.clone(),
        reason,
        scope: pkg.scope,
        bins,
        alternatives,
        conflicts,
        replaces,
        provides,
        detected_deps: pkg.detected_deps.clone(),
        backup,
        installed_dependencies,
        recommended: Vec::new(),
        protected,
        dependencies_v2,
        chosen_options,
        chosen_optionals,
        install_method,
        platform,
        service: pkg.service.clone(),
        installed_files: installed_files.into(),
        file_digests: if file_digests.is_empty() {
            None
        } else {
            Some(file_digests.into())
        },
        // Set by the installer once the archive's signature has checked out.
        signature_verified: false,
        archive: None,
        attributes: None,
        installed_size: pkg.installed_size,
        sandbox: pkg.sandbox.clone(),
        completions
    })
}
