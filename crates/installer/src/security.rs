//! The known security problems of what an installation installs, shown
//! before anything is changed. They never stop it.
//!
//! `zoi audit --for` finds them: it resolves the packages of the new
//! system's `system.lua` ([`crate::system_lua::packages`]) for an empty
//! system, as `zoi system distro build` does. What the live system has
//! installed says nothing about that: none of it is copied.

use std::process::{Command, Stdio};

use anyhow::{Context, Result, anyhow};
use serde::Deserialize;
use zoi_core::progress::KnownProblem;

use crate::config::{Credentials, DiskConfig, InstallConfig};
use crate::distro::Distro;
use crate::install::{self, Options};
use crate::run::Runner;

/// How long the reason why something could not be checked may get.
const MAX_REASON: usize = 300;

/// What is known about the security of the packages to install.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SecurityCheck {
    /// The problems, the most severe first.
    pub problems: Vec<KnownProblem>,
    /// What could not be checked, for people: `problems` may lack some then.
    pub unchecked: Vec<String>,
    /// What was chosen and is left out of the installation, as there is no
    /// package of it to install, for people.
    pub left_out: Vec<String>
}

/// What an installation is looked at from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Vantage {
    /// The machine to install, right before installing: its package lists
    /// are updated first, as the installation does anyway.
    Target,
    /// The machine to install, without changing anything on it.
    DryRun,
    /// Any other machine (`--check`): what is found on it says nothing.
    Elsewhere
}

/// What `zoi audit --for --json` prints.
#[derive(Debug, Default, Deserialize)]
struct Report {
    /// The problems of the packages.
    vulnerabilities: Vec<KnownProblem>,
    /// Those of versions that cannot be compared.
    #[serde(default)]
    unchecked: Vec<KnownProblem>,
    /// The registries whose advisories cannot be read.
    #[serde(default)]
    errors: Vec<RegistryError>
}

/// A registry whose advisories cannot be read.
#[derive(Debug, Deserialize)]
struct RegistryError {
    /// Its handle.
    registry: String,
    /// Why.
    error: String
}

/// How bad `severity` is, the worst first.
fn rank(severity: &str) -> u8 {
    match severity {
        "low" => 3,
        "medium" => 2,
        "high" => 1,
        _ => 0
    }
}

/// The package of `problem` for people: without its registry.
#[must_use]
pub fn package(problem: &KnownProblem) -> &str {
    problem
        .package
        .find('@')
        .and_then(|at| problem.package.get(at..))
        .unwrap_or(&problem.package)
}

/// Which version fixes `problem`, for people.
#[must_use]
pub fn fixed(problem: &KnownProblem) -> String {
    problem.fixed_in.as_ref().map_or_else(
        || "no fix yet".to_string(),
        |version| format!("fixed in {version}")
    )
}

impl SecurityCheck {
    /// A check that found nothing out, for `reason`.
    fn unknown(reason: &str) -> Self {
        Self {
            unchecked: vec![reason.to_string()],
            ..Self::default()
        }
    }

    /// What `report` says.
    fn of(report: Report) -> Self {
        let mut problems = report.vulnerabilities;
        problems.sort_by(|a, b| {
            (rank(&a.severity), package(a), &a.id).cmp(&(
                rank(&b.severity),
                package(b),
                &b.id
            ))
        });
        let mut unchecked: Vec<String> = report
            .errors
            .iter()
            .map(|e| format!("the registry {}: {}", e.registry, e.error))
            .collect();
        unchecked.extend(report.unchecked.iter().map(|problem| {
            format!(
                "whether {} {} has {}: {}",
                package(problem),
                problem.version,
                problem.id,
                problem.summary
            )
        }));
        Self {
            problems,
            unchecked,
            left_out: Vec::new()
        }
    }

    /// The short line: how many problems there are, and the worst.
    #[must_use]
    pub fn headline(&self) -> String {
        match self.problems.as_slice() {
            [] if self.unchecked.is_empty() => "No known security problems in \
                                                the packages to install"
                .to_string(),
            [] => "Could not check the packages to install for known security \
                   problems"
                .to_string(),
            [only] => {
                format!("1 known security problem, severity {}", only.severity)
            }
            [worst, ..] => format!(
                "{} known security problems, the highest severity is {}",
                self.problems.len(),
                worst.severity
            )
        }
    }

    /// What there is to do about the problems; empty without any.
    #[must_use]
    pub fn advice(&self) -> &'static str {
        let fixed = self.problems.iter().filter(|p| p.fixed_in.is_some());
        match (self.problems.len(), fixed.count()) {
            (0, _) => "",
            (_, 0) => {
                "They do not stop the installation. None has a fix yet: \
                 updates bring them once there are."
            }
            (all, fixed) if all == fixed => {
                "They do not stop the installation. Updating the new system \
                 fixes them, once the fixed versions are in its registries."
            }
            _ => {
                "They do not stop the installation. Updating the new system \
                 fixes those with a fixed version, once that is in its \
                 registries. The others have no fix yet."
            }
        }
    }

    /// All of it as lines of text, the headline first.
    #[must_use]
    pub fn lines(&self) -> Vec<String> {
        let mut lines = vec![self.headline()];
        if !self.problems.is_empty() {
            lines.push(self.advice().to_string());
        }
        lines.extend(self.problems.iter().map(|problem| {
            format!(
                "- {}: {} {}, {} ({}, {})",
                problem.severity,
                package(problem),
                problem.version,
                problem.summary,
                problem.id,
                fixed(problem)
            )
        }));
        lines.extend(
            self.unchecked
                .iter()
                .map(|what| format!("Could not check {what}"))
        );
        lines
    }
}

/// The reason in what Zoi printed on standard error.
pub(crate) fn reason(stderr: &str) -> String {
    let line = stderr
        .lines()
        .rev()
        .find_map(|line| line.strip_prefix("Error: "))
        .or_else(|| stderr.lines().rev().find(|line| !line.trim().is_empty()))
        .unwrap_or("Zoi does not say why");
    line.chars().take(MAX_REASON).collect()
}

/// Has `zoi` look for the problems of `packages` in a new system, installed
/// from the package set `offline`, if any.
fn audit(
    zoi: &str,
    packages: &[String],
    offline: Option<&str>
) -> Result<Report> {
    let mut command = Command::new(zoi);
    if let Some(dir) = offline {
        command.args(["--archives", dir]);
    }
    let output = command
        .args(["audit", "--json", "--for", "zoios", "--"])
        .args(packages)
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("starting {zoi}"))?;
    // It fails when there are problems, too: what it prints counts.
    serde_json::from_slice(&output.stdout)
        .map_err(|_| anyhow!(reason(&String::from_utf8_lossy(&output.stderr))))
}

/// Looks for the known security problems of what `config` installs. Takes a
/// while: it resolves all packages.
#[must_use]
pub fn check(
    distro: &Distro,
    config: &InstallConfig,
    credentials: &Credentials,
    options: &Options,
    place: Vantage
) -> SecurityCheck {
    let mut unchecked = Vec::new();
    let mut runner = if place == Vantage::Target {
        Runner::silent()
    } else {
        Runner::silent_dry_run()
    };
    if let Some(proxy) = &config.proxy {
        runner.set_environment(crate::netlink::proxy_environment(proxy));
    }
    let zoi = options.zoi.as_str();
    let offline = match &config.offline_packages {
        Some(spec) => match crate::offline::resolve(&mut runner, spec) {
            Ok(dir) => Some(dir.to_string_lossy().into_owned()),
            Err(e) => {
                return SecurityCheck::unknown(&format!(
                    "the packages in {spec}: {e:#}"
                ));
            }
        },
        None if place == Vantage::Target => {
            if let Err(e) =
                install::sync_registries(&mut runner, distro, config, zoi)
            {
                unchecked.push(format!(
                    "for problems found lately, as the package lists could \
                     not be updated: {e:#}"
                ));
            }
            None
        }
        None => None
    };
    // Only asks Zoi for packages.
    let checked = install::defaulted_access_control_checked(
        &mut Runner::silent(),
        distro,
        config,
        zoi,
        offline.as_deref()
    )
    .unwrap_or_else(|e| {
        unchecked.push(format!("the access control: {e:#}"));
        None
    });
    let config = checked.as_ref().unwrap_or(config);
    let (fewer, left_out) =
        install::without_unpublished(distro, config, |package| {
            install::package_available(zoi, package, offline.as_deref())
        })
        .unzip();
    let config = fewer.as_ref().unwrap_or(config);

    let elsewhere = place == Vantage::Elsewhere;
    let own_disk = matches!(config.disk, Some(DiskConfig::WholeDisk(_)));
    let layout = if elsewhere && !own_disk {
        unchecked.push(
            "the tools for the disk's filesystems, as only the computer to \
             install knows them"
                .to_string()
        );
        crate::disk::Layout::default()
    } else {
        // What setting the disks up would make, without doing it.
        install::set_up_disks(
            &mut Runner::silent_dry_run(),
            distro,
            config,
            credentials,
            options
        )
        .unwrap_or_else(|e| {
            unchecked
                .push(format!("the tools for the disk's filesystems: {e:#}"));
            crate::disk::Layout::default()
        })
    };
    let mut extras = install::extras(distro, config, options);
    if elsewhere {
        extras.detected_firmware.clear();
        extras.detected_drivers.clear();
        extras.wifi = false;
        unchecked.push(
            "the firmware and drivers of the computer to install".to_string()
        );
    }
    let packages =
        crate::system_lua::packages(config, distro, &layout, &extras);
    let mut found = match audit(zoi, &packages, offline.as_deref()) {
        Ok(report) => SecurityCheck::of(report),
        // Nothing else matters then.
        Err(e) => {
            unchecked.clear();
            SecurityCheck::unknown(&format!("the packages: {e:#}"))
        }
    };
    found.unchecked.extend(unchecked);
    found.left_out = left_out.unwrap_or_default();
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A report as Zoi prints it.
    fn report() -> Report {
        serde_json::from_str(
            r##"{
              "packages": 3,
              "vulnerabilities": [
                {"id": "ZSA-2026-B0002", "package": "#zoidberg@core/zlib",
                 "version": "1.3-1", "severity": "medium",
                 "summary": "Overflow", "fixed_in": "1.3.1"},
                {"id": "ZSA-2026-D0001",
                 "package": "#zoidberg@core/openssl:libs",
                 "version": "3.5.1-1", "severity": "critical",
                 "summary": "Bad"}
              ],
              "unchecked": [],
              "errors": []
            }"##
        )
        .expect("a report")
    }

    #[test]
    fn the_worst_problem_comes_first() {
        let check = SecurityCheck::of(report());
        assert_eq!(
            check.headline(),
            "2 known security problems, the highest severity is critical"
        );
        assert!(check.advice().contains("fixes those with a fixed version"));
        let lines = check.lines();
        assert_eq!(
            lines.get(2).map(String::as_str),
            Some(
                "- critical: @core/openssl:libs 3.5.1-1, Bad (ZSA-2026-D0001, \
                 no fix yet)"
            )
        );
        assert_eq!(
            lines.get(3).map(String::as_str),
            Some(
                "- medium: @core/zlib 1.3-1, Overflow (ZSA-2026-B0002, fixed \
                 in 1.3.1)"
            )
        );
    }

    #[test]
    fn not_knowing_is_not_the_same_as_none() {
        let none = SecurityCheck::default();
        assert!(none.headline().starts_with("No known"), "{none:?}");
        let unknown = SecurityCheck::unknown("the packages: not synced");
        assert!(unknown.headline().starts_with("Could not check"));
        assert!(
            unknown
                .lines()
                .contains(&"Could not check the packages: not synced".into())
        );
        // A registry that cannot be read, with nothing found in the others.
        let mut failed = report();
        failed.vulnerabilities.clear();
        failed.errors.push(RegistryError {
            registry: "parlex".to_string(),
            error: "it is not synced".to_string()
        });
        let failed = SecurityCheck::of(failed);
        assert!(failed.headline().starts_with("Could not check"));
    }

    #[test]
    fn the_reason_is_zois_error() {
        assert_eq!(
            reason("Warning: old\nError: no registry\n\n"),
            "no registry"
        );
        assert_eq!(reason("killed\n"), "killed");
        assert_eq!(reason(""), "Zoi does not say why");
    }

    /// The options of an installation with the program `zoi`.
    fn options(zoi: &std::path::Path) -> Options {
        Options {
            target: "/mnt".into(),
            zoi: zoi.to_string_lossy().into_owned(),
            uefi: true,
            secure_boot: zoi_system::secure_boot::SecureBootState::Unsupported,
            security: None
        }
    }

    /// Everything the new system gets is asked about, also what only its
    /// disk needs, and nothing is synced but right before installing.
    #[cfg(unix)]
    #[test]
    fn all_packages_of_the_new_system_are_asked_about() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().expect("tempdir");
        let zoi = dir.path().join("zoi");
        let log = dir.path().join("log");
        std::fs::write(
            &zoi,
            format!(
                "#!/bin/sh\necho \"$*\" >> '{}'\ncase \"$*\" in *audit*) echo \
                 '{{\"vulnerabilities\": [], \"unchecked\": [], \"errors\": \
                 []}}';; esac\n",
                log.display()
            )
        )
        .expect("script");
        std::fs::set_permissions(&zoi, PermissionsExt::from_mode(0o755))
            .expect("mode");
        let distro = Distro::builtin().expect("distro");
        let mut config = InstallConfig::defaults(&distro);
        let mut disk = crate::config::WholeDisk::plain("/dev/vda");
        disk.encrypt = true;
        disk.filesystem = crate::config::Filesystem::Btrfs;
        config.disk = Some(DiskConfig::WholeDisk(disk));
        config.bootloader = Some(config.default_bootloader(&distro, true));
        config.packages = vec!["@main/htop".to_string()];
        let credentials = Credentials {
            encryption_password: Some("secret".to_string()),
            ..Credentials::default()
        };
        let run = |place| {
            let _ = std::fs::remove_file(&log);
            let found =
                check(&distro, &config, &credentials, &options(&zoi), place);
            (found, std::fs::read_to_string(&log).expect("log"))
        };

        let (found, asked) = run(Vantage::DryRun);
        assert_eq!(found, SecurityCheck::default());
        assert!(!asked.contains("sync"), "{asked}");
        assert!(!asked.contains("secret"), "{asked}");
        let audit = asked
            .lines()
            .find(|line| line.starts_with("audit --json --for zoios --"))
            .expect("the audit");
        let expected = ["@main/htop".to_string()]
            .into_iter()
            .chain(distro.base_packages.clone())
            .chain(distro.feature("btrfs"))
            .chain(distro.feature("luks"));
        for package in expected {
            assert!(
                audit.split(' ').any(|word| word == package),
                "{package}: {audit}"
            );
        }

        // Firmware is what the other computer has.
        let (found, _) = run(Vantage::Elsewhere);
        assert!(found.headline().starts_with("Could not check"), "{found:?}");
        let (_, asked) = run(Vantage::Target);
        assert!(asked.lines().any(|line| line == "sync"), "{asked}");
    }

    #[test]
    fn without_zoi_nothing_is_known() {
        let distro = Distro::builtin().expect("distro");
        let config = InstallConfig::defaults(&distro);
        let found = check(
            &distro,
            &config,
            &Credentials::default(),
            &options(std::path::Path::new("/nonexistent/zoi")),
            Vantage::Elsewhere
        );
        assert_eq!(found.problems, Vec::new());
        assert!(found.headline().starts_with("Could not check"), "{found:?}");
    }
}
