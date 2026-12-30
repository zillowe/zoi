//! Packages the system cannot do without.
//!
//! These are Zoi itself and the running kernel, the packages of the system
//! whose recipe says so (`protected = true`), and what the
//! `protected_packages` setting adds. The setting `unprotected_packages`
//! takes the word of a recipe back, but not Zoi and the kernel. What a
//! protected package needs cannot go either, as the package stays.
//!
//! A recipe can come from anywhere, and all it gets by this is a question:
//! `--remove-protected` removes the package, and `zoi unprotect` ends it. Only
//! the policy `protected_packages_unoverridable` makes it more.
//!
//! They are never removed on the side: not as a dependency nothing needs any
//! more, nor by an update. Whoever names one has to say `--remove-protected`,
//! which `-y` does not.

use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::anyhow;
use zoi_core::progress::Code;
use zoi_core::types::{Config, InstallManifest, Scope};
use zoi_resolver::resolve::{self, PackageRequest};

use crate::plan::asks_for;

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
    /// Its recipe says that the system needs it.
    Recipe,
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
            Self::Recipe => "its recipe says that the system needs it",
            Self::Setting => "the 'protected_packages' setting names it",
            Self::Zoi => "it is Zoi itself",
            Self::Kernel => "it is the kernel that runs now"
        })
    }
}

impl Why {
    /// Whether `zoi unprotect` can end it.
    #[must_use]
    pub fn can_end(self) -> bool {
        matches!(self, Self::Recipe | Self::Setting)
    }

    /// Its name in JSON.
    #[must_use]
    pub fn id(self) -> &'static str {
        match self {
            Self::Recipe => "recipe",
            Self::Setting => "setting",
            Self::Zoi => "zoi",
            Self::Kernel => "kernel"
        }
    }
}

/// Which packages are protected.
#[derive(Debug, Default)]
pub struct Protection {
    /// The packages the `protected_packages` setting names.
    named: Vec<PackageRequest>,
    /// The packages the `unprotected_packages` setting names.
    unprotected: Vec<PackageRequest>,
    /// The release of the running kernel, when this is about the running
    /// system.
    kernel: Option<String>,
    /// Whether neither `--remove-protected` nor `unprotected_packages` has an
    /// effect.
    locked: bool
}

/// Reads the packages a setting lists. What names none is left out.
fn read_list(names: &[String]) -> Vec<PackageRequest> {
    names
        .iter()
        .filter_map(|name| resolve::parse_source_string(name).ok())
        .collect()
}

/// `manifest` as `zoi protect` and the settings name it: `@repo/name[:sub]`.
#[must_use]
pub fn short_name(manifest: &InstallManifest) -> String {
    let sub = manifest
        .sub_package
        .as_ref()
        .map_or_else(String::new, |sub| format!(":{sub}"));
    format!("@{}/{}{sub}", manifest.repo, manifest.name)
}

impl Protection {
    /// Reads what is protected on this system.
    #[must_use]
    pub fn load() -> Self {
        Self::of(&zoi_core::config::read_config().unwrap_or_default())
    }

    /// What is protected on this system with the settings `config`.
    #[must_use]
    pub fn of(config: &Config) -> Self {
        Self {
            named: read_list(&config.protected_packages),
            unprotected: read_list(&config.unprotected_packages),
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
        let has = |list: &[PackageRequest]| {
            list.iter().any(|request| asks_for(request, manifest))
        };
        if has(&self.named) {
            Some(Why::Setting)
        } else {
            (manifest.protected && (self.locked || !has(&self.unprotected)))
                .then_some(Why::Recipe)
        }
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
        let protected: Vec<(&InstallManifest, Why)> = packages
            .into_iter()
            .filter_map(|manifest| Some((manifest, self.why(manifest)?)))
            .collect();
        if protected.is_empty() {
            return Ok(());
        }
        let list: Vec<String> = protected
            .iter()
            .map(|(manifest, why)| {
                let source = crate::unversioned_manifest_source(manifest);
                format!("{source}: {why}")
            })
            .collect();
        let way = if self.locked {
            "The policy of this system does not let anyone remove them."
                .to_string()
        } else {
            let can_end: Vec<String> = protected
                .iter()
                .filter(|(_, why)| why.can_end())
                .map(|(manifest, _)| short_name(manifest))
                .collect();
            let other = if can_end.is_empty() {
                String::new()
            } else {
                format!(
                    " To protect them no longer: zoi unprotect {}",
                    can_end.join(" ")
                )
            };
            format!(
                "Without them this system may not start any more. If you \
                 really want that, add --remove-protected.{other}"
            )
        };
        Err(Code::Protected.mark(anyhow!(
            "These packages are protected, so nothing was removed:\n  - \
             {}\n{way}",
            list.join("\n  - ")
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
        let protection = Protection {
            named: read_list(&["@core/vim".to_string()]),
            kernel: Some("7.1.0-parlex".to_string()),
            ..Protection::default()
        };
        let why = |name, sub, scope, files: &[&str]| {
            protection.why(&installed(name, sub, scope, files))
        };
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

    #[test]
    fn the_word_of_a_recipe_can_be_taken_back() {
        let protection = |unprotected: &str, locked| Protection {
            unprotected: read_list(&[unprotected.to_string()]),
            locked,
            ..Protection::default()
        };
        let mut base = installed("base", Some("main"), "system", &[]);
        assert_eq!(Protection::default().why(&base), None);
        base.protected = true;
        assert_eq!(Protection::default().why(&base), Some(Why::Recipe));
        assert_eq!(protection("base:dev", false).why(&base), Some(Why::Recipe));
        assert_eq!(protection("@core/base", false).why(&base), None);
        // The policy is above it.
        let locked = protection("@core/base", true);
        assert_eq!(locked.why(&base), Some(Why::Recipe));
        let error = locked.check([&base]).expect_err("protected").to_string();
        assert!(!error.contains("unprotect"), "{error}");

        let error = Protection::default().check([&base]).expect_err("no");
        let error = error.to_string();
        for part in [
            "its recipe says",
            "--remove-protected",
            "zoi unprotect @core/base:main"
        ] {
            assert!(error.contains(part), "{part}: {error}");
        }
        // Neither ends Zoi's own protection.
        let mut zoi = installed("zoi", None, "system", &["/usr/bin/zoi"]);
        zoi.protected = true;
        let protection = protection("@core/zoi", false);
        assert_eq!(protection.why(&zoi), Some(Why::Zoi));
        let error = protection.check([&zoi]).expect_err("protected");
        assert!(!error.to_string().contains("unprotect"), "{error}");
        // It is the system's word only.
        let own = installed("base", None, "user", &[]);
        let own = InstallManifest {
            protected: true,
            ..own
        };
        assert_eq!(Protection::default().why(&own), None);
    }
}
