//! Packages the system cannot do without.
//!
//! On a system of Zoi's (`ZoiOS`) these are the base system and what boots
//! it, everywhere Zoi itself and the running kernel, and what the
//! `protected_packages` setting adds. What a protected package needs cannot
//! go either, as the package stays.
//!
//! They are never removed on the side: not as a dependency nothing needs any
//! more, nor by an update. Whoever names one has to say `--remove-protected`,
//! which `-y` does not.

use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::anyhow;
use zoi_core::progress::Code;
use zoi_core::types::{InstallManifest, Scope};
use zoi_resolver::resolve::{self, PackageRequest};

use crate::plan::asks_for;

/// What a `ZoiOS` system is made of.
const BASE_SYSTEM: [&str; 2] = ["@core/base", "@core/parlex"];

/// Set by `--remove-protected` (see [`set_allowed`]).
static ALLOWED: AtomicBool = AtomicBool::new(false);

/// Sets whether the packages this process is told to remove may be protected
/// ones (`--remove-protected`).
pub fn set_allowed(allowed: bool) {
    ALLOWED.store(allowed, Ordering::SeqCst);
}

/// Why a package is protected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    /// The base system needs it.
    Base,
    /// The `protected_packages` setting names it.
    Setting,
    /// It is Zoi.
    Zoi,
    /// It is the kernel that runs now.
    Kernel
}

impl std::fmt::Display for Why {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Base => "it is the base system, which nothing works without",
            Self::Setting => "the 'protected_packages' setting names it",
            Self::Zoi => "it is Zoi itself",
            Self::Kernel => "it is the kernel that runs now"
        })
    }
}

/// Which packages are protected.
#[derive(Debug, Default)]
pub struct Protection {
    /// The packages named in a list, and in which.
    named: Vec<(PackageRequest, Why)>,
    /// The release of the running kernel, when this is about the running
    /// system.
    kernel: Option<String>,
    /// Whether `--remove-protected` has no effect.
    locked: bool
}

impl Protection {
    /// Reads what is protected on this system.
    #[must_use]
    pub fn load() -> Self {
        let config = zoi_core::config::read_config().unwrap_or_default();
        let base: &[&str] = if zoi_core::utils::is_zoios() {
            &BASE_SYSTEM
        } else {
            &[]
        };
        let base = base.iter().map(|name| (*name, Why::Base));
        let named = config
            .protected_packages
            .iter()
            .map(|name| (name.as_str(), Why::Setting));
        Self {
            named: base
                .chain(named)
                .filter_map(|(name, why)| {
                    Some((resolve::parse_source_string(name).ok()?, why))
                })
                .collect(),
            kernel: zoi_core::sysroot::get_sysroot()
                .is_none()
                .then(|| {
                    std::fs::read_to_string("/proc/sys/kernel/osrelease").ok()
                })
                .flatten()
                .map(|release| release.trim().to_string())
                .filter(|release| !release.is_empty()),
            locked: config.policy.protected_packages_unoverridable
        }
    }

    /// Why the installed package `manifest` is protected, if it is.
    #[must_use]
    pub fn why(&self, manifest: &InstallManifest) -> Option<Why> {
        if manifest.name == "zoi"
            && manifest
                .sub_package
                .as_ref()
                .is_none_or(|sub| sub == "main")
            && manifest
                .installed_files
                .iter()
                .any(|file| file.ends_with("/bin/zoi"))
        {
            return Some(Why::Zoi);
        }
        if manifest.scope != Scope::System {
            return None;
        }
        // Only a kernel brings its image; packages with more modules for it
        // install into the same directory.
        if let Some(kernel) = &self.kernel
            && manifest.installed_files.iter().any(|file| {
                file.ends_with(&format!("/lib/modules/{kernel}/vmlinuz"))
            })
        {
            return Some(Why::Kernel);
        }
        self.named
            .iter()
            .find(|(request, _)| asks_for(request, manifest))
            .map(|(_, why)| *why)
    }

    /// Refuses to remove `packages`, which someone asked for, if one of them
    /// is protected and that was not allowed.
    ///
    /// # Errors
    ///
    /// Returns an error that names the protected ones and says why.
    pub fn check<'a>(
        &self,
        packages: impl IntoIterator<Item = &'a InstallManifest>
    ) -> anyhow::Result<()> {
        if ALLOWED.load(Ordering::SeqCst) && !self.locked {
            return Ok(());
        }
        let protected: Vec<String> = packages
            .into_iter()
            .filter_map(|manifest| {
                let source = crate::unversioned_manifest_source(manifest);
                Some(format!("{source}: {}", self.why(manifest)?))
            })
            .collect();
        if protected.is_empty() {
            return Ok(());
        }
        let way = if self.locked {
            "The policy of this system does not let anyone remove them."
        } else {
            "Without them this system may not start any more. If you really \
             want that, add --remove-protected."
        };
        Err(Code::Protected.mark(anyhow!(
            "These packages are protected, so nothing was removed:\n  - \
             {}\n{way}",
            protected.join("\n  - ")
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The installed package `name` in `scope` with `files`.
    fn installed(
        name: &str,
        sub: Option<&str>,
        scope: &str,
        files: &[&str]
    ) -> InstallManifest {
        serde_json::from_value(serde_json::json!({
            "name": name, "version": "1", "revision": "1",
            "repo": "core", "repo_type": "official",
            "registry_handle": "reg", "package_type": "package",
            "description": "", "reason": "Direct", "scope": scope,
            "sub_package": sub, "bins": null, "conflicts": null,
            "replaces": null, "provides": null, "backup": null,
            "installed_dependencies": [], "chosen_options": [],
            "chosen_optionals": [], "install_method": null,
            "service": null, "installed_files": files
        }))
        .expect("a manifest")
    }

    #[test]
    fn what_the_system_needs_is_protected() {
        let request = |name| resolve::parse_source_string(name).expect("name");
        let protection = Protection {
            named: vec![
                (request("@core/base:main"), Why::Base),
                (request("@core/vim"), Why::Setting),
            ],
            kernel: Some("7.1.0-parlex".to_string()),
            locked: false
        };
        let why = |name, sub, scope, files: &[&str]| {
            protection.why(&installed(name, sub, scope, files))
        };
        assert_eq!(why("base", Some("main"), "system", &[]), Some(Why::Base));
        assert_eq!(why("base", Some("dev"), "system", &[]), None);
        assert_eq!(why("vim", None, "system", &[]), Some(Why::Setting));
        assert_eq!(why("vim", None, "user", &[]), None, "not the system's");
        let zoi = ["${usrroot}/usr/bin/zoi"];
        assert_eq!(why("zoi", Some("main"), "system", &zoi), Some(Why::Zoi));
        assert_eq!(why("zoi", None, "user", &zoi), Some(Why::Zoi));
        let module = "${usrroot}/usr/lib/modules/7.1.0-parlex/extra/a.ko";
        assert_eq!(why("driver", None, "system", &[module]), None);
        let image = "${usrroot}/usr/lib/modules/7.1.0-parlex/vmlinuz";
        assert_eq!(
            why("linux", Some("main"), "system", &[image]),
            Some(Why::Kernel)
        );
        let other = "${usrroot}/usr/lib/modules/6.1.0/vmlinuz";
        assert_eq!(why("linux-old", None, "system", &[other]), None);
    }

    #[test]
    fn a_protected_package_is_not_removed_without_saying_so() {
        let mut protection = Protection::default();
        let zoi = installed("zoi", None, "user", &["/home/a/bin/zoi"]);
        let other = installed("other", None, "user", &[]);
        protection.check([&other]).expect("not protected");
        let error = protection.check([&other, &zoi]).expect_err("protected");
        assert_eq!(Code::of(&error), Some(Code::Protected));
        assert!(error.to_string().contains("--remove-protected"), "{error}");
        assert!(!error.to_string().contains("other"), "{error}");
        protection.locked = true;
        let error = protection.check([&zoi]).expect_err("protected");
        assert!(!error.to_string().contains("--remove-protected"), "{error}");
    }
}
