//! Implementation of the `mark` command, which allows changing the installation
//! reason of a package.

use anyhow::{Result, anyhow};
use colored::Colorize;

use crate::pkg::uninstall::plan::Installed;
use crate::pkg::{db, local, recorder, resolve, types};

/// Runs the `mark` command, for the packages in the scope `only`, or in any.
///
/// Only the installed package is consulted: its manifest, database row and
/// lockfile entry get the new reason, and nothing else about them changes,
/// so a package whose recipe has since changed (or left the registry) is
/// marked as it is installed.
///
/// # Errors
///
/// Returns an error if:
/// - Neither `--as-dependency` nor `--as-explicit` is provided.
/// - Package name parsing fails.
/// - Updating the manifest reason fails.
pub fn run(
    package_names: &[String],
    as_dependency: bool,
    as_explicit: bool,
    only: Option<types::Scope>
) -> Result<()> {
    let new_reason = if as_dependency {
        types::InstallReason::Dependency {
            parent: "manual".to_string()
        }
    } else if as_explicit {
        types::InstallReason::Direct
    } else {
        return Err(anyhow!(
            "Either --as-dependency or --as-explicit must be provided."
        ));
    };

    let reason_str = if as_dependency {
        "dependency".cyan()
    } else {
        "explicit".green()
    };

    let mut failed = 0usize;
    for name in package_names {
        println!("Marking '{}' as {}...", name.blue().bold(), reason_str);

        let request = resolve::parse_source_string(name)?;
        let candidates =
            crate::cmd::installed_select::candidates(&request, only)?;
        if candidates.is_empty() {
            eprintln!(
                "{}: {}",
                "Error".red().bold(),
                crate::cmd::installed_select::not_installed(name, only)
            );
            failed += 1;
            continue;
        }

        let manifest =
            match crate::cmd::installed_select::choose_installed_manifest(
                name,
                &candidates,
                false
            ) {
                Ok(manifest) => manifest,
                Err(e) => {
                    eprintln!("{}: {}", "Error".red().bold(), e);
                    failed += 1;
                    continue;
                }
            };

        set_reason(&manifest, &new_reason)?;

        println!(
            "Successfully marked '{}' as {}.",
            local::installed_manifest_source(&manifest).cyan(),
            reason_str
        );
        if as_dependency {
            say_who_recommends(&manifest)?;
        }
    }

    if failed > 0 {
        return Err(anyhow!(
            "{failed} of {} package(s) could not be marked.",
            package_names.len()
        ));
    }
    Ok(())
}

/// Says which packages recommend `manifest`, when none needs it: `zoi
/// autoremove` keeps it because of them.
fn say_who_recommends(manifest: &types::InstallManifest) -> Result<()> {
    let installed = Installed::new(local::get_installed_packages()?)?;
    let by = installed.recommended_by(manifest);
    if by.is_empty() || !installed.needed_by(manifest, &[]).is_empty() {
        return Ok(());
    }
    let by: Vec<String> =
        by.iter().map(local::installed_manifest_source).collect();
    println!(
        "It is only recommended, by {}: 'zoi autoremove' keeps it while that \
         is installed.",
        by.join(", ").cyan()
    );
    Ok(())
}

/// Records `reason` as why the installed package `manifest` is installed: in
/// its manifest, the database and the lockfile.
///
/// # Errors
///
/// Returns an error if the manifest cannot be written.
pub(crate) fn set_reason(
    manifest: &types::InstallManifest,
    reason: &types::InstallReason
) -> Result<()> {
    local::update_manifest_reason(manifest, reason.clone())?;
    record_reason_in_db(manifest, reason);
    let _ = recorder::update_package_reason(manifest, reason);
    Ok(())
}

/// Sets the install reason of the database row of the package `manifest`
/// describes, leaving the rest of the row as it is. A package without a row
/// gets one, written from its manifest.
fn record_reason_in_db(
    manifest: &types::InstallManifest,
    reason: &types::InstallReason
) {
    let Ok(conn) = db::open_connection("local") else {
        return;
    };
    let reason_str = match reason {
        types::InstallReason::Direct => "direct".to_string(),
        types::InstallReason::Dependency { parent } => {
            format!("dependency:{parent}")
        }
    };
    let scope = format!("{:?}", manifest.scope).to_lowercase();
    let updated = conn.execute(
        "UPDATE packages SET reason = ?1 WHERE name = ?2 AND sub_package IS \
         ?3 AND repo = ?4 AND scope IS ?5 AND registry IS ?6",
        (
            reason_str,
            &manifest.name,
            manifest.sub_package.as_deref(),
            &manifest.repo,
            scope,
            &manifest.registry_handle
        )
    );
    if matches!(updated, Ok(0)) {
        let mut pkg = manifest.clone().into_package();
        pkg.revision.clone_from(&manifest.revision);
        pkg.description.clone_from(&manifest.description);
        let _ = db::update_package(
            &conn,
            &pkg,
            &manifest.registry_handle,
            Some(manifest.scope),
            manifest.sub_package.as_deref(),
            Some(reason)
        );
    }
}
