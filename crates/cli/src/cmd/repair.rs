//! Implementation of `zoi system repair`: one command that checks what a
//! `ZoiOS` system needs to start and work, and puts it in order again.
//!
//! It looks at everything first, says what is wrong and what it would do, and
//! asks once. Then it repairs in the order in which one needs the other:
//! interrupted transactions and databases, the files of the packages, the boot
//! files made from them ([`zoi_system::repair`]), and the `SELinux` labels of
//! all that was written. What fails does not stop the rest. Each part is
//! checked again afterwards, so the end says what is repaired rather than what
//! was tried.

use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use colored::Colorize;
use rayon::prelude::*;
use zoi_system::repair::{self, BootCheck};
use zoi_system::security;
use zoi_uninstall::plan::same_package;
use zoi_uninstall::unversioned_manifest_source;

use crate::pkg::install::restore;
use crate::pkg::install::verify::{self, FileStatus, VerifyStatus};
use crate::pkg::{local, lock, types};

/// How many lines a list has at most.
const SHOWN: usize = 20;

/// What checks the whole system and repairs it, as it is typed: on `ZoiOS`
/// only, and not in a snapshot, which is not repaired.
#[must_use]
pub(crate) fn command() -> Option<String> {
    let root = zoi_core::sysroot::get_sysroot();
    let can = zoi_core::utils::is_zoios()
        && (root.is_some() || zoi_system::snapshot::running_from().is_none());
    can.then(|| typed(root.as_deref()))
}

/// [`command`] for the system under `root`.
fn typed(root: Option<&Path>) -> String {
    root.map_or_else(
        || "sudo zoi system repair".to_string(),
        |root| format!("sudo zoi --root {} system repair", root.display())
    )
}

/// A package with damaged files.
struct Damaged {
    /// The package.
    manifest: types::InstallManifest,
    /// What is wrong with its files.
    files: Vec<FileStatus>
}

/// What is wrong with the files of the system's packages.
#[derive(Default)]
struct FileCheck {
    /// The packages with damaged files.
    damaged: Vec<Damaged>,
    /// The configuration files that are not as they were installed. They are
    /// the user's.
    changed: Vec<String>,
    /// The packages that could not be checked, and why.
    unread: Vec<String>
}

impl FileCheck {
    /// Whether nothing is wrong.
    fn is_clean(&self) -> bool {
        self.damaged.is_empty() && self.unread.is_empty()
    }

    /// What is wrong, a line for each file.
    fn lines(&self) -> Vec<String> {
        let files = self.damaged.iter().flat_map(|package| {
            package.files.iter().map(|file| {
                format!("{} ({})", describe(file), package.manifest.name)
            })
        });
        files.chain(self.unread.iter().cloned()).collect()
    }
}

/// The path of `file` as the user knows it.
fn shown_path(file: &FileStatus) -> String {
    file.path.replace("${usrroot}", "")
}

/// What is wrong with `file`, for the user.
fn describe(file: &FileStatus) -> String {
    let path = shown_path(file);
    if file.details.is_empty() {
        format!("{path}: {}", file.status.as_tag())
    } else {
        format!("{path}: {}", file.details.join("; "))
    }
}

/// Checks the files of `manifests`.
fn check_files(manifests: Vec<types::InstallManifest>) -> FileCheck {
    let results: Vec<_> = manifests
        .into_par_iter()
        .map(|manifest| {
            let files = verify::verify_installed(&manifest);
            (manifest, files)
        })
        .collect();
    let mut check = FileCheck::default();
    for (manifest, files) in results {
        let files = match files {
            Ok(files) => files,
            Err(e) => {
                check.unread.push(format!(
                    "The files of {} cannot be checked: {e:#}",
                    manifest.name
                ));
                continue;
            }
        };
        let (damage, others): (Vec<_>, Vec<_>) =
            files.into_iter().partition(FileStatus::is_damage);
        check.changed.extend(
            others
                .iter()
                .filter(|file| {
                    file.config
                        && !matches!(
                            file.status,
                            VerifyStatus::Ok | VerifyStatus::Unverified
                        )
                })
                .map(shown_path)
        );
        if !damage.is_empty() {
            check.damaged.push(Damaged {
                manifest,
                files: damage
            });
        }
    }
    check
}

/// The packages installed for the system.
///
/// # Errors
///
/// Returns an error if they cannot be read.
fn system_packages() -> Result<Vec<types::InstallManifest>> {
    let mut packages = local::get_installed_packages()?;
    packages.retain(|manifest| manifest.scope == types::Scope::System);
    Ok(packages)
}

/// Checks the files of the system's packages, all or those of `only`.
fn check_packages(only: Option<&[types::InstallManifest]>) -> FileCheck {
    match system_packages() {
        Ok(mut packages) => {
            if let Some(only) = only {
                packages.retain(|package| {
                    only.iter().any(|wanted| same_package(wanted, package))
                });
            }
            check_files(packages)
        }
        Err(e) => FileCheck {
            unread: vec![format!(
                "The installed packages cannot be read: {e:#}"
            )],
            ..FileCheck::default()
        }
    }
}

/// How many installs and transactions were interrupted and can be undone or
/// finished from here.
fn count_interrupted() -> usize {
    let transactions = super::transaction::interrupted()
        .iter()
        .filter(|tx| zoi_transaction::other_project(tx).is_none())
        .count();
    let is_waiting =
        crate::pkg::install::journal::is_waiting(types::Scope::System);
    // A transaction has a journal while it changes files.
    transactions.max(usize::from(is_waiting))
}

/// What is wrong with a system.
struct Check {
    /// How many transactions were interrupted.
    interrupted: usize,
    /// The damaged databases.
    databases: Vec<PathBuf>,
    /// The files of its packages.
    files: FileCheck,
    /// What it starts with, unless it is a container.
    boot: Option<BootCheck>,
    /// The files with a wrong `SELinux` label, or why they cannot be found.
    /// `None` when files need no label.
    labels: Option<Result<Vec<String>>>
}

impl Check {
    /// Checks the system under `root`.
    fn of(root: &Path) -> Self {
        let part = |name: &str| {
            println!("{} Checking {name}...", "::".bold().blue());
        };
        part("the packages and their files");
        let interrupted = count_interrupted();
        let databases = super::database::damaged(true);
        let files = check_packages(None);
        part("the boot files");
        let boot = repair::check_boot(root);
        let labels = security::has_labels(root).then(|| {
            part("the SELinux labels");
            security::wrong_labels(root)
        });
        Self {
            interrupted,
            databases,
            files,
            boot,
            labels
        }
    }

    /// Prints what is wrong, and what is worth telling.
    fn print(&self) {
        let mut before = Vec::new();
        if self.interrupted > 0 {
            before.push(format!(
                "{} change(s) of packages were interrupted",
                self.interrupted
            ));
        }
        before.extend(
            self.databases
                .iter()
                .map(|path| format!("{} is damaged", path.display()))
        );
        section("Zoi's own records", &before);
        section("Files of packages", &self.files.lines());
        if let Some(boot) = &self.boot {
            let faults: Vec<String> =
                boot.faults.iter().map(|fault| fault.text.clone()).collect();
            section("Boot files", &faults);
        }
        match &self.labels {
            Some(Ok(wrong)) => section("SELinux labels", wrong),
            Some(Err(e)) => section("SELinux labels", &[format!("{e:#}")]),
            None => {}
        }
        if !self.files.changed.is_empty() {
            println!(
                "\n{} {} configuration file(s) are not as they were \
                 installed. They are yours and stay as they are:",
                "Note:".yellow().bold(),
                self.files.changed.len()
            );
            list(&self.files.changed);
        }
        for note in self.boot.iter().flat_map(|boot| &boot.notes) {
            println!("\n{} {note}", "Note:".yellow().bold());
        }
    }

    /// Whether nothing is wrong.
    fn is_clean(&self) -> bool {
        self.interrupted == 0
            && self.databases.is_empty()
            && self.files.is_clean()
            && self.boot.as_ref().is_none_or(|boot| boot.faults.is_empty())
            && self
                .labels
                .as_ref()
                .is_none_or(|labels| labels.as_ref().is_ok_and(Vec::is_empty))
    }

    /// What a repair would do, for the user.
    fn steps(&self) -> Vec<String> {
        let mut steps = Vec::new();
        if self.interrupted > 0 {
            steps.push(
                "undo what was interrupted, or finish it if its packages are \
                 all in place"
                    .to_string()
            );
        }
        if !self.databases.is_empty() {
            steps.push("make the damaged databases again".to_string());
        }
        if !self.files.damaged.is_empty() {
            let names: Vec<&str> = self
                .files
                .damaged
                .iter()
                .map(|package| package.manifest.name.as_str())
                .collect();
            steps.push(format!(
                "put back owners, permissions and links, and install a \
                 package again if that is not enough: {}",
                names.join(", ")
            ));
        }
        if let Some(boot) = &self.boot {
            steps.extend(boot.steps());
        }
        let has_wrong_label = matches!(
            &self.labels,
            Some(Ok(wrong)) if !wrong.is_empty()
        );
        if has_wrong_label {
            steps.push("give files their SELinux labels".to_string());
        }
        steps
    }
}

/// Prints the first [`SHOWN`] of `lines`, and how many more there are.
fn list(lines: &[String]) {
    for line in lines.iter().take(SHOWN) {
        println!("  {line}");
    }
    if lines.len() > SHOWN {
        println!("  ... and {} more", lines.len() - SHOWN);
    }
}

/// Prints `lines`, what is wrong with the part `title`, if anything is.
fn section(title: &str, lines: &[String]) {
    if !lines.is_empty() {
        println!("\n{} {title}:", "::".bold().red());
        list(lines);
    }
}

/// What a repair did, part by part.
#[derive(Default)]
struct Outcome {
    /// The parts that are in order again.
    repaired: Vec<&'static str>,
    /// What is still wrong, and what failed.
    left: Vec<String>
}

impl Outcome {
    /// Records the part `name`, of which `left` is still wrong.
    fn part(&mut self, name: &'static str, left: Vec<String>) {
        if left.is_empty() {
            self.repaired.push(name);
        } else {
            self.left.extend(left);
        }
    }

    /// Prints it.
    ///
    /// # Errors
    ///
    /// Returns an error if something is still wrong.
    fn finish(self) -> Result<()> {
        println!();
        for part in &self.repaired {
            println!("{} {part}", "Repaired:".green().bold());
        }
        if self.left.is_empty() {
            println!("{} The system is in order again.", "Success:".green());
            return Ok(());
        }
        section("Not repaired", &self.left);
        println!();
        bail!("{} problem(s) could not be repaired", self.left.len())
    }
}

/// Checks the system, or the one under `--root`, and repairs it after asking,
/// unless `yes`. With `dry_run` it only looks.
///
/// # Errors
///
/// Returns an error if this is not root, the system cannot be checked as it
/// is, or something is wrong with it afterwards.
pub fn run(dry_run: bool, yes: bool) -> Result<()> {
    let root = zoi_system::kernel::system_root();
    if !zoi_core::utils::is_effective_root() {
        bail!("Checking and repairing the system needs root");
    }
    if root == Path::new("/") && zoi_system::kernel::runs_live_system() {
        bail!(
            "This is a live system. Mount the installed one with all its \
             partitions and name it: zoi --root /mnt system repair"
        );
    }
    if !dry_run {
        zoi_system::snapshot::refuse_in_snapshot()?;
    }
    let obstacles = repair::obstacles(&root, dry_run);
    if !obstacles.is_empty() {
        bail!("{}", obstacles.join("\n"));
    }
    let _lock = if dry_run {
        if lock::is_held() {
            bail!("Another Zoi changes the system now: try again when it ends");
        }
        None
    } else {
        Some(lock::acquire_lock()?)
    };

    let check = Check::of(&root);
    check.print();
    if check.is_clean() {
        println!(
            "\n{} Nothing is wrong. If the system does not start all the \
             same, 'zoi system boot regenerate' makes all its boot files \
             again.",
            "Success:".green()
        );
        return Ok(());
    }
    let steps = check.steps();
    if steps.is_empty() {
        println!();
        bail!("Nothing of this can be repaired here");
    }
    println!("\n{} To repair it, Zoi will:", "::".bold().blue());
    for step in &steps {
        println!("  - {step}");
    }
    println!();
    if dry_run {
        bail!("The system needs a repair. Nothing was changed");
    }
    if !crate::utils::confirm_command("Repair the system?", yes)? {
        bail!("Nothing was changed");
    }
    let _interrupts = crate::interrupt::start_change();
    repair_all(&root, check).finish()
}

/// Repairs what `check` found in the system under `root`.
fn repair_all(root: &Path, check: Check) -> Outcome {
    let mut outcome = Outcome::default();
    let mut files = check.files;
    if check.interrupted > 0 {
        super::transaction::recover_interrupted();
        let left = count_interrupted();
        outcome.part(
            "interrupted changes of packages",
            (left > 0)
                .then(|| {
                    format!(
                        "{left} interrupted change(s) of packages: see 'zoi \
                         transaction list'"
                    )
                })
                .into_iter()
                .collect()
        );
        // It changed files, and maybe which packages there are.
        files = check_packages(None);
    }
    if !check.databases.is_empty() {
        super::database::repair();
        let left = super::database::damaged(true);
        outcome.part(
            "databases",
            left.iter()
                .map(|path| format!("{} is damaged", path.display()))
                .collect()
        );
    }
    if !files.is_clean() {
        outcome.part("files of packages", repair_files(files));
    }
    // The packages' steps may have made boot files again, and those that are
    // left are made from the files that are whole now.
    let had_faults = check.boot.is_some_and(|boot| !boot.faults.is_empty());
    if let Some(boot) = repair::check_boot(root) {
        if !boot.faults.is_empty() {
            println!("\n{} Repairing the boot files...", "::".bold().blue());
            let mut left = repair::repair_boot(root, &boot);
            left.extend(
                repair::check_boot(root)
                    .into_iter()
                    .flat_map(|boot| boot.faults)
                    .map(|fault| fault.text)
            );
            outcome.part("boot files", left);
        } else if had_faults {
            outcome.part("boot files", Vec::new());
        }
    }
    if security::has_labels(root) {
        println!("\n{} Labelling files for SELinux...", "::".bold().blue());
        let left: Vec<String> = security::restore_labels(root)
            .err()
            .map(|e| format!("{e:#}"))
            .into_iter()
            .collect();
        let had_wrong =
            !matches!(&check.labels, Some(Ok(wrong)) if wrong.is_empty());
        // Those of what was just written are no part of their own.
        if had_wrong || !left.is_empty() {
            outcome.part("SELinux labels", left);
        }
    }
    outcome
}

/// Puts back the files `check` found damaged: what the package store tells
/// about them first, then a reinstall of the packages that need their content.
/// Returns what is still wrong.
fn repair_files(check: FileCheck) -> Vec<String> {
    println!(
        "\n{} Repairing the files of packages...",
        "::".bold().blue()
    );
    let packages: Vec<types::InstallManifest> = check
        .damaged
        .into_iter()
        .map(|package| package.manifest)
        .collect();
    let mut errors = Vec::new();
    let mut again = Vec::new();
    for manifest in &packages {
        match restore::restore(manifest) {
            Ok(done) => {
                let lines: Vec<String> = done
                    .restored
                    .iter()
                    .map(|(path, was)| format!("restored {path}: {was}"))
                    .collect();
                list(&lines);
                if !done.damaged.is_empty() {
                    again.push(manifest);
                }
            }
            Err(e) => errors.push(format!(
                "The files of {} could not be put back: {e:#}",
                manifest.name
            ))
        }
    }
    errors.extend(reinstall(&again));
    let after = check_packages(Some(&packages));
    errors.extend(after.lines());
    errors.extend(check.unread);
    errors
}

/// Installs `packages` again, each on its own so that one that fails does not
/// keep the others from it, and returns what failed. The steps after them run
/// once, and there is one snapshot before them.
fn reinstall(packages: &[&types::InstallManifest]) -> Vec<String> {
    let mut errors = Vec::new();
    let mut failed = Vec::new();
    let _snapshot = super::snapshot::PreSnapshot::session();
    let batch = super::post_transaction::Batch::open();
    for manifest in packages {
        if manifest.registry_handle == "local" {
            errors.push(format!(
                "{} is not from a registry: install it again from its recipe \
                 or archive with 'zoi install --force'",
                manifest.name
            ));
            continue;
        }
        let version = manifest.store_version();
        let done = super::downgrade::install_version(
            manifest, &version, None, true, None
        );
        if let Err(e) = done {
            errors.push(format!(
                "{} could not be installed again: {e:#}",
                manifest.name
            ));
            failed.push(format!(
                "'{}@{version}'",
                unversioned_manifest_source(manifest)
            ));
        }
    }
    // The boot files are checked after this.
    errors.extend(
        batch
            .finish()
            .into_iter()
            .filter(|p| !super::post_transaction::is_boot_problem(p))
    );
    if !failed.is_empty() {
        errors.push(try_again(
            zoi_core::sysroot::get_sysroot().as_deref(),
            &failed
        ));
    }
    errors
}

/// Says how to install `packages` again by hand in the system under `root`.
fn try_again(root: Option<&Path>, packages: &[String]) -> String {
    let root = root
        .map_or_else(String::new, |root| format!("--root {} ", root.display()));
    format!(
        "To try again with a network connection: zoi {root}install --force \
         --scope system {}",
        packages.join(" ")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A file with `status`.
    fn file(status: VerifyStatus, details: &[&str]) -> FileStatus {
        FileStatus {
            path: "${usrroot}/usr/bin/tool".to_string(),
            status,
            config: false,
            details: details.iter().map(ToString::to_string).collect()
        }
    }

    #[test]
    fn damage_is_told_with_the_path_on_the_system() {
        assert_eq!(
            describe(&file(VerifyStatus::Missing, &[])),
            "/usr/bin/tool: missing"
        );
        assert_eq!(
            describe(&file(VerifyStatus::Attributes, &["mode 600", "owner 5"])),
            "/usr/bin/tool: mode 600; owner 5"
        );
    }

    #[test]
    fn the_command_is_for_the_same_root() {
        assert_eq!(typed(None), "sudo zoi system repair");
        assert_eq!(
            typed(Some(Path::new("/mnt"))),
            "sudo zoi --root /mnt system repair"
        );
    }

    #[test]
    fn a_system_in_order_has_no_steps() {
        let mut check = Check {
            interrupted: 0,
            databases: Vec::new(),
            files: FileCheck {
                changed: vec!["/etc/fstab".to_string()],
                ..FileCheck::default()
            },
            boot: Some(BootCheck::default()),
            labels: Some(Ok(Vec::new()))
        };
        assert!(check.is_clean());
        assert_eq!(check.steps(), Vec::<String>::new());

        // Labels that cannot be checked are no reason to ask.
        check.labels = Some(Err(anyhow::anyhow!("setfiles is missing")));
        assert!(!check.is_clean());
        assert_eq!(check.steps(), Vec::<String>::new());

        check.labels = Some(Ok(vec!["/etc/shadow".to_string()]));
        check.files.damaged.push(Damaged {
            manifest: serde_json::from_value(serde_json::json!({
                "name": "tool",
                "version": "1.0.0",
                "repo": "core",
                "registry_handle": "zoidberg",
                "scope": "system",
                "reason": "Direct",
                "package_type": "package",
                "description": "",
                "platform": "linux-amd64",
                "installed_files": []
            }))
            .expect("manifest"),
            files: vec![file(VerifyStatus::Missing, &[])]
        });
        check.interrupted = 1;
        assert_eq!(check.steps().len(), 3, "{:?}", check.steps());
    }

    #[test]
    fn what_is_left_makes_the_command_fail() {
        let mut outcome = Outcome::default();
        outcome.part("boot files", Vec::new());
        assert!(outcome.finish().is_ok());
        let mut outcome = Outcome::default();
        outcome.part("boot files", Vec::new());
        outcome.part("databases", vec!["damaged".to_string()]);
        assert_eq!(outcome.repaired, ["boot files"]);
        assert!(outcome.finish().is_err());
    }

    #[test]
    fn the_command_to_try_again_names_the_root() {
        let packages = ["'#zoidberg@core/bash@5.3-1'".to_string()];
        assert_eq!(
            try_again(Some(Path::new("/mnt")), &packages),
            "To try again with a network connection: zoi --root /mnt install \
             --force --scope system '#zoidberg@core/bash@5.3-1'"
        );
    }
}
