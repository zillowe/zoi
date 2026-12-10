//! Command for removing unused packages (orphans).

use anyhow::Result;
use colored::Colorize;

use crate::pkg::{self, local, transaction, types};

/// Whether `a` and `b` are the same install (package, sub-package, build
/// and scope).
fn same_install(
    a: &types::InstallManifest,
    b: &types::InstallManifest
) -> bool {
    a.name == b.name
        && a.sub_package == b.sub_package
        && a.repo == b.repo
        && a.registry_handle == b.registry_handle
        && a.scope == b.scope
        && a.store_version() == b.store_version()
}

/// The installs in `before` that are not in `after`.
fn removed_installs(
    before: Vec<types::InstallManifest>,
    after: &[types::InstallManifest]
) -> Vec<types::InstallManifest> {
    before
        .into_iter()
        .filter(|m| !after.iter().any(|a| same_install(a, m)))
        .collect()
}

/// Runs the autoremove command.
///
/// The packages it removes are recorded as one transaction, like an
/// uninstall, so `zoi transaction undo` can bring them back.
///
/// # Errors
///
/// Returns an error if the autoremove operation fails.
pub fn run(yes: bool, dry_run: bool) -> Result<()> {
    if dry_run {
        println!(
            "{} Autoremoving unused packages (Dry-run)...",
            "::".bold().yellow()
        );
        return pkg::autoremove::run(yes, dry_run);
    }
    println!("{} Autoremoving unused packages...", "::".bold().blue());

    let before = local::get_installed_packages()?;
    let result = pkg::autoremove::run(yes, dry_run);
    let after = local::get_installed_packages()?;
    let removed = removed_installs(before, &after);

    if !removed.is_empty() {
        let mut tx = transaction::begin()?;
        for manifest in removed {
            transaction::record_operation(
                &mut tx,
                types::TransactionOperation::Uninstall {
                    manifest: Box::new(manifest)
                }
            )?;
        }
        transaction::commit(&tx.id)?;
    }
    result?;

    println!("\n{}", "Cleanup complete.".green());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An installed `name` at `version`.
    fn manifest(name: &str, version: &str) -> types::InstallManifest {
        serde_json::from_value(serde_json::json!({
            "name": name,
            "version": version,
            "repo": "core",
            "registry_handle": "zoidberg",
            "scope": "user",
            "reason": "Direct",
            "package_type": "package",
            "description": "",
            "platform": "linux-amd64",
            "installed_files": []
        }))
        .expect("test manifest should deserialize")
    }

    #[test]
    fn only_installs_that_are_gone_count_as_removed() {
        let before = vec![manifest("tree", "2.1.0"), manifest("jq", "1.7")];
        let after = vec![manifest("jq", "1.7")];
        let removed = removed_installs(before, &after);
        assert_eq!(removed.len(), 1);
        assert_eq!(removed.first().map(|m| m.name.as_str()), Some("tree"));
    }
}
