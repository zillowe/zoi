//! Adding packages to the live system: what a choice needs before the disks
//! are touched, and live systems do not come with (ZFS, Stratis).

use anyhow::Result;

use crate::distro::Distro;
use crate::run::Runner;

/// `package` (`@repo/name:sub`) as the build of it that is `installed`
/// (package names and full versions), when one is: kernel modules only load
/// into the kernel they were built with, which the registry may have
/// replaced.
fn pinned(package: &str, installed: &[(String, String)]) -> String {
    let base = package.rsplit_once(':').map_or(package, |(base, _)| base);
    installed.iter().find(|(name, _)| name == base).map_or_else(
        || package.to_string(),
        |(_, version)| format!("{package}@{version}")
    )
}

/// Installs the packages of `distro`'s `feature` into this live system,
/// from the registries or, with `offline`, from that package set.
///
/// # Errors
///
/// Returns an error if they cannot be installed.
pub fn add_feature(
    runner: &mut Runner,
    distro: &Distro,
    feature: &str,
    zoi: &str,
    offline: Option<&str>
) -> Result<()> {
    let installed: Vec<(String, String)> = if runner.dry_run() {
        Vec::new()
    } else {
        zoi_resolver::local::get_installed_packages()?
            .into_iter()
            .map(|p| {
                let version = zoi_core::version::file_version(
                    p.epoch,
                    &p.version,
                    &p.revision
                );
                (format!("@{}/{}", p.repo, p.name), version)
            })
            .collect()
    };
    let packages: Vec<String> = distro
        .feature(feature)
        .iter()
        .map(|p| pinned(p, &installed))
        .collect();
    let mut args = vec!["install", "--yes", "--accept-advisory", "all"];
    if let Some(dir) = offline {
        args.extend(["--archives", dir]);
    }
    args.extend(packages.iter().map(String::as_str));
    runner.run(zoi, &args)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modules_are_asked_for_the_kernel_that_runs() {
        let installed =
            [("@core/linux".to_string(), "7.3.9.parlex.2-7".to_string())];
        assert_eq!(
            pinned("@core/linux:zfs", &installed),
            "@core/linux:zfs@7.3.9.parlex.2-7"
        );
        assert_eq!(pinned("@extra/zfs", &installed), "@extra/zfs");
    }
}
