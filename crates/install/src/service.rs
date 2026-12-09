//! `zoi service`: acts on the services of installed packages.
//!
//! The service managers themselves are driven by `zoi_core::service`;
//! this module finds the installed package a command names.

use anyhow::{Result, anyhow};
pub use zoi_core::service::Action as ServiceAction;
use zoi_core::service::{self, Manager};
use zoi_core::types;
use zoi_resolver::local;

/// Runs a service action on an installed package's services.
///
/// # Errors
///
/// Returns an error if the package is not installed, does not define a
/// service, or the service manager fails.
pub fn manage_service(package_name: &str, action: ServiceAction) -> Result<()> {
    let manifest = local::get_installed_packages()?
        .into_iter()
        .find(|p| p.name == package_name && p.service.is_some())
        .ok_or_else(|| {
            if local::get_installed_packages()
                .is_ok_and(|all| all.iter().any(|p| p.name == package_name))
            {
                anyhow!(
                    "Package '{package_name}' does not define a background \
                     service."
                )
            } else {
                anyhow!("Package '{package_name}' is not installed.")
            }
        })?;
    service::control(&manifest, action)
}

/// Lists the services of installed packages: package, service name and
/// state.
///
/// # Errors
///
/// Returns an error if the installed packages cannot be read.
pub fn list_services() -> Result<Vec<(String, String, String)>> {
    let mut services = Vec::new();
    for pkg in local::get_installed_packages()? {
        if pkg.service.is_none() {
            continue;
        }
        let label = pkg
            .sub_package
            .as_ref()
            .map_or_else(|| pkg.name.clone(), |s| format!("{}:{s}", pkg.name));
        match service::status_lines(&pkg) {
            Ok(lines) => {
                for (unit, state) in lines {
                    services.push((label.clone(), unit, state));
                }
            }
            Err(e) => services.push((label, "-".to_string(), e.to_string()))
        }
    }
    Ok(services)
}

/// The service manager services are handled by, for display.
#[must_use]
pub fn manager_name() -> String {
    Manager::detect().map_or_else(|e| e.to_string(), |m| m.key().to_string())
}

/// Sets up an installed package's services (see
/// `zoi_core::service::activate`), reporting a failure as a warning: the
/// package is installed either way.
pub fn activate_or_warn(manifest: &types::InstallManifest, fresh: bool) {
    if manifest.service.is_none() {
        return;
    }
    if let Err(e) = service::activate(manifest, fresh) {
        eprintln!(
            "Warning: could not set up the service of '{}': {e}",
            manifest.name
        );
    }
}
