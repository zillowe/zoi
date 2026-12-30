//! Packages as `zoi list`, `zoi search` and `zoi show` print them with
//! `--json`. The fields are documented in `docs/features.mdx`: new ones may be
//! added, the ones there are stay.

use serde_json::{Value, json};

use crate::pkg::types;

/// An installed package.
#[must_use]
pub fn installed(manifest: &types::InstallManifest) -> Value {
    let archive = manifest.archive.clone().unwrap_or_default();
    // A Zoi before 1.44 did not record it.
    let size = manifest.installed_size.or_else(|| {
        Some(super::uninstall::installed_size(manifest))
            .filter(|&size| size > 0 || manifest.installed_files.is_empty())
    });
    json!({
        "name": manifest.name,
        "sub_package": manifest.sub_package,
        "version": manifest.store_version(),
        "registry": manifest.registry_handle,
        "repo": manifest.repo,
        "type": manifest.package_type,
        "scope": manifest.scope,
        "reason": match manifest.reason {
            types::InstallReason::Direct => "explicit",
            types::InstallReason::Dependency { .. } => "dependency"
        },
        "description": manifest.description,
        "installed_size": size,
        "archive_digest": archive.digest,
        "signers": archive.signers,
    })
}

/// A package of a registry, whose version is `version` without epoch and
/// revision. `handle` is the registry, when the package does not say it.
#[must_use]
pub fn available(
    pkg: &types::Package,
    version: Option<&str>,
    handle: Option<&str>
) -> Value {
    let handle = pkg.registry_handle.as_deref().or(handle);
    // Recipes read from a registry's checkout can have its handle in front.
    let repo = handle
        .and_then(|handle| pkg.repo.strip_prefix(handle)?.strip_prefix('/'))
        .unwrap_or(&pkg.repo);
    json!({
        "name": pkg.name,
        "sub_package": pkg.sub_package,
        "version": version.map(|version| {
            zoi_core::version::file_version(pkg.epoch, version, &pkg.revision)
        }),
        "registry": handle,
        "repo": repo,
        "type": pkg.package_type,
        "description": pkg.description,
        "license": pkg.license,
        "tags": pkg.tags,
    })
}

/// The document of `command` with the packages `packages`.
#[must_use]
pub fn document(command: &str, packages: &[Value]) -> Value {
    json!({
        "schema": format!("zoi.{command}.v1"),
        "packages": packages,
    })
}
