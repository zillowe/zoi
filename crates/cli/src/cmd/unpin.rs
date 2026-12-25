//! Logic for the `unpin` command.

use anyhow::Result;
use colored::Colorize;

use crate::pkg::{pin, resolve};

/// Run the unpin command.
///
/// Removes the lock `zoi pin` put on a package, whatever its kind, and for
/// a lock that kept a version, the preferred-version entries it wrote in
/// the `versions:` map of `config.yaml`. A package that no registry knows
/// any more (a forbidden one, say) is unpinned by name.
///
/// # Errors
///
/// Returns an error if the package name cannot be read or updating the pin
/// configuration fails.
pub fn run(source: &str, yes: bool) -> Result<()> {
    let resolved =
        resolve::resolve_package_and_version(source, None, true, yes)
            .ok()
            .map(|(pkg, ..)| pkg);
    let name = match &resolved {
        Some(pkg) => pkg.name.clone(),
        None => resolve::parse_source_string(source)?.name
    };
    let mut pinned_packages = pin::get_pinned_packages()?;

    let Some(removed) =
        pinned_packages.iter().find(|p| p.is_for(&name)).cloned()
    else {
        println!("Package '{name}' was not pinned.");
        return Ok(());
    };
    pinned_packages.retain(|p| !p.is_for(&name));
    pin::write_pinned_packages(&pinned_packages)?;

    if removed.kind == pin::LockKind::Keep {
        crate::cmd::pin::forget_kept_version(
            &name,
            resolved.as_ref().and_then(|pkg| pkg.bins.as_deref())
        )?;
    }

    println!("Unpinned {}", name.green());
    Ok(())
}
