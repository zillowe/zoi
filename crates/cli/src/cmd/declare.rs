//! Changing `/etc/zoi/system.lua` and `~/.config/zoi/home.lua` from the
//! command line, and carrying the change out: the subcommands `zoi system`
//! and `zoi home` share.
//!
//! Only the lines a change is about are touched
//! ([`zoi_system::edit`]). When nothing could be carried out, the file is
//! put back as it was, so it keeps describing the machine.

use std::io::Read as _;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use clap::Subcommand;
use colored::Colorize;
use serde_json::Value;
use zoi_core::progress::Code;
use zoi_core::types::Scope;
use zoi_system::edit::{self, Change, File, same_package};
use zoi_system::home::{HomeConfig, apply_home_config, parse_home_lua};
use zoi_uninstall::plan::{self, asked_for};

/// What `zoi home` writes at the top of a `home.lua` it creates.
const NEW_HOME: &str = "-- This user's packages, dotfiles and \
                        environment.\n-- Apply changes made by hand with 'zoi \
                        home apply'.\n";

/// Subcommands that show or change the file.
#[derive(Subcommand, Debug)]
pub enum DeclareSubcommands {
    /// Print what the file declares, as JSON (without password hashes)
    Show,
    /// Add packages to the file and install them
    Add {
        /// Packages, as `zoi install` takes them
        #[arg(required = true)]
        packages: Vec<String>,
        /// Only change the file
        #[arg(long)]
        no_apply: bool
    },
    /// Remove packages from the file and uninstall them
    #[command(alias = "rm")]
    Remove {
        /// Packages listed in the file
        #[arg(required = true)]
        packages: Vec<String>,
        /// Only change the file
        #[arg(long)]
        no_apply: bool
    },
    /// Give a setting a value, and apply it
    Set {
        /// The block and the keys in it: system.hostname,
        /// services."sshd.service".enable
        key: String,
        /// The value: JSON (true, 5, [1, 2]), or text
        value: String,
        /// Only change the file
        #[arg(long)]
        no_apply: bool
    },
    /// Remove a setting, and apply that
    Unset {
        /// The block and the keys in it, as for `set`
        key: String,
        /// Only change the file
        #[arg(long)]
        no_apply: bool
    },
    /// Make several changes at once, given as a JSON list
    Edit {
        /// The file with the list, or - for standard input. A change is one
        /// of set (path, value), unset (path), `add_package` and
        /// `remove_package` (package)
        file: String,
        /// Only change the file
        #[arg(long)]
        no_apply: bool,
        /// Only show what the changes would do, and change nothing
        #[arg(long, conflicts_with = "no_apply")]
        dry_run: bool
    }
}

impl DeclareSubcommands {
    /// Whether it only reads the file.
    #[must_use]
    pub fn is_read_only(&self) -> bool {
        matches!(self, Self::Show)
    }

    /// Whether it only shows what it would do.
    fn is_dry_run(&self) -> bool {
        matches!(self, Self::Edit { dry_run: true, .. })
    }

    /// The changes it asks for, and whether to carry them out.
    fn changes(self) -> Result<(Vec<Change>, bool)> {
        Ok(match self {
            Self::Show => (Vec::new(), false),
            Self::Add { packages, no_apply } => (
                packages
                    .into_iter()
                    .map(|package| Change::AddPackage { package })
                    .collect(),
                !no_apply
            ),
            Self::Remove { packages, no_apply } => (
                packages
                    .into_iter()
                    .map(|package| Change::RemovePackage { package })
                    .collect(),
                !no_apply
            ),
            Self::Set {
                key,
                value,
                no_apply
            } => (
                vec![Change::Set {
                    path: edit::parse_path(&key)?,
                    value: read_value(&value)
                }],
                !no_apply
            ),
            Self::Unset { key, no_apply } => (
                vec![Change::Unset {
                    path: edit::parse_path(&key)?
                }],
                !no_apply
            ),
            Self::Edit { file, no_apply, .. } => {
                let mut text = String::new();
                if file == "-" {
                    std::io::stdin().read_to_string(&mut text)?;
                } else {
                    text = std::fs::read_to_string(&file)
                        .with_context(|| format!("reading {file}"))?;
                }
                let changes = serde_json::from_str(&text)
                    .context("the list of changes is not valid")?;
                (changes, !no_apply)
            }
        })
    }
}

/// A value typed on the command line: JSON, or else the text itself.
fn read_value(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or_else(|_| Value::from(text))
}

/// The packages `changes` removes.
fn removals(changes: &[Change]) -> impl Iterator<Item = &str> {
    changes.iter().filter_map(|change| match change {
        Change::RemovePackage { package } => Some(package.as_str()),
        _ => None
    })
}

/// Prints an evaluated file, with password hashes replaced: they are not
/// needed to show it, and can be attacked by whoever sees them.
fn print_config(mut config: Value) -> Result<()> {
    if let Some(fields) = config.as_object_mut() {
        fields.remove("source");
    }
    if let Some(users) = config.get_mut("users").and_then(Value::as_object_mut)
    {
        for user in users.values_mut() {
            if let Some(hash) =
                user.get_mut("password_hash").filter(|hash| !hash.is_null())
            {
                *hash = Value::from("hidden");
            }
        }
    }
    println!("{}", serde_json::to_string_pretty(&config)?);
    Ok(())
}

/// Says what was written.
fn report(path: &Path, changed: bool, applied: bool, command: &str) {
    let path = path.display().to_string();
    if !changed {
        println!("{} already says so.", path.cyan());
    } else if !applied {
        println!("Changed {}. Carry it out with '{command}'.", path.cyan());
    }
}

/// Puts `source` back at `path` and returns `error`, saying so.
fn put_back(path: &Path, source: &str, error: &anyhow::Error) -> anyhow::Error {
    let told = match edit::write(path, source, 0o600) {
        Ok(()) => {
            anyhow!("{error:#}\n{} was put back as it was.", path.display())
        }
        Err(e) => anyhow!(
            "{error:#}\n{} could not be put back as it was: {e:#}",
            path.display()
        )
    };
    Code::keep(error, told)
}

// MARK: system.lua

/// The packages to add to `system.lua` with a change: the ones somebody
/// installed with `zoi install --scope system`, which applying the file
/// would remove without having been asked to.
///
/// A package an earlier `system.lua` listed is not one of them: leaving it
/// out was a decision.
#[cfg(unix)]
fn adopted(
    undeclared: &[zoi_core::types::InstallManifest],
    applied: &[String],
    removed: &[&str]
) -> Result<Vec<Change>> {
    let mut adopted = Vec::new();
    for manifest in undeclared {
        let mut source = format!(
            "#{}@{}/{}",
            manifest.registry_handle, manifest.repo, manifest.name
        );
        if let Some(sub) = &manifest.sub_package {
            source = format!("{source}:{sub}");
        }
        if applied.iter().any(|p| same_package(p, &source))
            || removed.iter().any(|p| same_package(p, &source))
        {
            continue;
        }
        if manifest.registry_handle == "local" {
            bail!(
                "'{}' was installed from a file and is not in system.lua, so \
                 applying system.lua would remove it. Uninstall it, or add it \
                 to system.lua by hand",
                manifest.name
            );
        }
        adopted.push(Change::AddPackage { package: source });
    }
    Ok(adopted)
}

/// Runs a subcommand for `/etc/zoi/system.lua`, through the `zoid` daemon.
///
/// # Errors
///
/// Returns an error if the file cannot be read or changed, or if applying
/// it fails.
#[cfg(unix)]
pub fn run_system(command: DeclareSubcommands) -> Result<()> {
    use zoi_system::config::parse_system_lua;
    use zoi_system::protocol::{NOTHING_CHANGED, Request, Response};

    let path = PathBuf::from("/etc/zoi/system.lua");
    let source = std::fs::read_to_string(&path).map_err(|e| {
        match e.kind() {
            std::io::ErrorKind::PermissionDenied => anyhow!(
                "Only the administrator can read {}: run this with sudo",
                path.display()
            ),
            // Creating one that lists a single package would make applying
            // it remove everything else.
            std::io::ErrorKind::NotFound => anyhow!(
                "There is no {}, so this system is not managed by one",
                path.display()
            ),
            _ => anyhow!("Could not read {}: {e}", path.display())
        }
    })?;
    if command.is_read_only() {
        return print_config(serde_json::to_value(parse_system_lua(&source)?)?);
    }
    if !zoi_core::utils::is_effective_root() {
        bail!("Changing {} needs root: run this with sudo", path.display());
    }
    let dry_run = command.is_dry_run();
    let (changes, apply) = command.changes()?;
    let mut text = edit::edit(File::System, &source, &changes)?;
    let before = parse_system_lua(&source)?;

    let undeclared = crate::cmd::system::undeclared_system_packages(
        &parse_system_lua(&text)?
    );
    let removed: Vec<&str> = removals(&changes).collect();
    for package in &removed {
        let known = before.packages.iter().any(|p| same_package(p, package))
            || undeclared.iter().any(|m| {
                same_package(
                    &zoi_resolver::local::installed_manifest_source(m),
                    package
                )
            });
        if !known {
            bail!("'{package}' is not in {}", path.display());
        }
    }
    if apply {
        let applied = zoi_system::apply::read_applied_state(Path::new("/"))
            .config
            .map(|config| config.packages)
            .unwrap_or_default();
        let adopted = adopted(&undeclared, &applied, &removed)?;
        for change in &adopted {
            if let Change::AddPackage { package } = change {
                println!(
                    "{} {} is installed but was not in {}: adding it, so that \
                     it stays.",
                    "::".bold().blue(),
                    package.cyan(),
                    path.display()
                );
            }
        }
        text = edit::edit(File::System, &text, &adopted)?;
    }
    if dry_run {
        return crate::cmd::system_plan::dry_run(&parse_system_lua(&text)?);
    }

    let differs = text != source;
    if differs {
        edit::write(&path, &text, 0o600)?;
    }
    report(&path, differs, apply, "zoi system apply");
    if !apply {
        return Ok(());
    }
    println!("Applying {}...", path.display().to_string().cyan());
    let mut config = parse_system_lua(&text)?;
    config.run = Some(crate::cmd::system::run_options());
    match zoi_system::client::send_request(Request::ApplySystemConfig(
        Box::new(config)
    )) {
        // The daemon may have been reached and stopped half way: the file
        // then stays, and applying it again finishes the work.
        Ok(Response::Error(error)) if error.ends_with(NOTHING_CHANGED) => {
            Err(put_back(&path, &source, &anyhow!("{error}")))
        }
        Ok(failed)
            if matches!(
                &failed,
                Response::Failed { message, .. }
                    if message.ends_with(NOTHING_CHANGED)
            ) =>
        {
            let error = crate::cmd::system::handle_response(failed)
                .err()
                .unwrap_or_else(|| anyhow!("{NOTHING_CHANGED}"));
            Err(put_back(&path, &source, &error))
        }
        Ok(response) => crate::cmd::system::handle_response(response),
        Err(e) if is_unreachable(&e) => Err(put_back(&path, &source, &e)),
        Err(e) => Err(e)
    }
}

/// Whether the daemon was never reached.
#[cfg(unix)]
fn is_unreachable(error: &anyhow::Error) -> bool {
    error.to_string().contains("Failed to connect")
}

// MARK: home.lua

/// `~/.config/zoi/home.lua`.
///
/// # Errors
///
/// Returns an error if the user has no home directory.
pub fn home_path() -> Result<PathBuf> {
    Ok(zoi_core::utils::get_user_home()
        .ok_or_else(|| anyhow!("Could not determine user home directory."))?
        .join(".config/zoi/home.lua"))
}

/// Runs a subcommand for `~/.config/zoi/home.lua`, creating the file with
/// the first change.
///
/// # Errors
///
/// Returns an error if the file cannot be read or changed, or if applying
/// it fails.
pub fn run_home(command: DeclareSubcommands) -> Result<()> {
    let path = home_path()?;
    let existing = match std::fs::read_to_string(&path) {
        Ok(source) => Some(source),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => {
            return Err(e)
                .with_context(|| format!("reading {}", path.display()));
        }
    };
    let source = existing.clone().unwrap_or_else(|| NEW_HOME.to_string());
    let before = parse_home_lua(&source)?;
    if command.is_read_only() {
        return print_config(serde_json::to_value(before)?);
    }
    let dry_run = command.is_dry_run();
    let (changes, apply) = command.changes()?;
    for package in removals(&changes) {
        if !before.packages.iter().any(|p| same_package(p, package)) {
            bail!("'{package}' is not in {}", path.display());
        }
    }
    let text = edit::edit(File::Home, &source, &changes)?;
    let after = parse_home_lua(&text)?;
    if dry_run {
        return preview_home(&before, &after);
    }
    let differs = text != source;
    if differs {
        edit::write(&path, &text, 0o600)?;
    }
    report(&path, differs, apply, "zoi home apply");
    if !apply {
        return Ok(());
    }

    // Packages first: they are what can fail before anything changed.
    let added: Vec<String> = changes
        .iter()
        .filter_map(|change| match change {
            Change::AddPackage { package } => Some(package.trim().to_string()),
            _ => None
        })
        .collect();
    if let Err(e) = install_user_packages(&after, &added) {
        return Err(match &existing {
            Some(source) => put_back(&path, source, &e),
            None => match std::fs::remove_file(&path) {
                Ok(()) => e,
                Err(_) => put_back(&path, NEW_HOME, &e)
            }
        });
    }
    let mut problems: Vec<String> =
        crate::cmd::system::remove_packages(dropped_packages(&before, &after)?)
            .into_iter()
            .map(|(package, e)| format!("Failed to remove {package}: {e:#}"))
            .collect();
    if before.dotfiles != after.dotfiles || before.env != after.env {
        problems.extend(
            unlink_dotfiles(&before, &after)
                .and_then(|()| apply_home_config(&after))
                .err()
                .map(|e| format!("{e:#}"))
        );
    }
    if !problems.is_empty() {
        bail!(
            "{} was changed, but not all of it could be carried out:\n  {}",
            path.display(),
            problems.join("\n  ")
        );
    }
    println!("{}", "User environment applied successfully.".green());
    Ok(())
}

/// Shows what going from `before` to `after` would do, changing nothing.
///
/// # Errors
///
/// Returns an error if the installed packages cannot be read.
fn preview_home(before: &HomeConfig, after: &HomeConfig) -> Result<()> {
    let mut lines: Vec<String> = after
        .packages
        .iter()
        .filter(|new| !before.packages.iter().any(|p| same_package(p, new)))
        .map(|new| format!("{} install {new}", "+".green()))
        .collect();
    lines.extend(dropped_packages(before, after)?.iter().map(|old| {
        format!(
            "{} remove {}",
            "-".red(),
            zoi_uninstall::unversioned_manifest_source(old)
        )
    }));
    if before.dotfiles != after.dotfiles {
        lines.push(format!("{} link the dotfiles again", "~".yellow()));
    }
    if before.env != after.env {
        lines.push(format!("{} set the environment again", "~".yellow()));
    }
    for line in &lines {
        println!("  {line}");
    }
    println!(
        "{} {}",
        "::".bold().blue(),
        if lines.is_empty() {
            "There is nothing to do."
        } else {
            "Dry run: nothing was changed."
        }
    );
    Ok(())
}

/// Installs `packages`, which `config` lists, for the user, with the
/// options their entries carry.
///
/// # Errors
///
/// Returns an error if the install fails (it is then rolled back).
pub fn install_user_packages(
    config: &HomeConfig,
    packages: &[String]
) -> Result<()> {
    if packages.is_empty() {
        return Ok(());
    }
    println!(
        "{} Installing {} user packages...",
        "::".bold().blue(),
        packages.len().to_string().cyan()
    );
    let project_config = zoi_project::config::ProjectConfig {
        name: "home".to_string(),
        registries: std::collections::HashMap::new(),
        packages: Vec::new(),
        pkgs: packages.to_vec(),
        pkgs_v2: config.packages_v2.clone(),
        config: zoi_project::config::ProjectLocalConfig::default(),
        commands: Vec::new(),
        environments: Vec::new(),
        shell: Some(zoi_project::config::ShellSpec::default()),
        imports: std::collections::BTreeMap::default(),
        package_export: None
    };
    crate::cmd::install::run(
        packages,
        None,
        false,
        false,
        true, // yes
        Some(crate::cli::InstallScope::User),
        false,
        false,
        false,
        false,
        false,
        None,
        false,
        None,
        false,
        false,
        false,
        false,
        3,
        false,
        false,
        false,
        Some(project_config)
    )
    .map(|_| ())
}

/// This user's installed packages that `before` lists and `after` does not.
/// Only those the user installed: a dependency goes with what needs it.
fn dropped_packages(
    before: &HomeConfig,
    after: &HomeConfig
) -> Result<Vec<zoi_core::types::InstallManifest>> {
    let installed = zoi_resolver::local::get_installed_packages()?;
    let own = installed.iter().filter(|m| m.scope == Scope::User);
    let listed = |config: &HomeConfig| -> Vec<_> {
        config
            .packages
            .iter()
            .filter_map(|p| zoi_resolver::resolve::parse_source_string(p).ok())
            .flat_map(|request| asked_for(&request, own.clone()))
            .collect()
    };
    let (known, kept) = (listed(before), listed(after));
    Ok(own
        .clone()
        .filter(|m| {
            let is_in = |list: &[&zoi_core::types::InstallManifest]| {
                list.iter().any(|listed| plan::same_package(listed, m))
            };
            matches!(m.reason, zoi_core::types::InstallReason::Direct)
                && is_in(&known)
                && !is_in(&kept)
        })
        .cloned()
        .collect())
}

/// Removes the links of the dotfiles `after` no longer has. Only a link
/// that still leads where `before` pointed it is removed.
fn unlink_dotfiles(before: &HomeConfig, after: &HomeConfig) -> Result<()> {
    let home = zoi_core::utils::get_user_home()
        .ok_or_else(|| anyhow!("Could not find home directory"))?;
    for (target, source) in &before.dotfiles {
        if after.dotfiles.contains_key(target) {
            continue;
        }
        let target = zoi_system::home::dotfile_target(&home, target)?;
        let source = zoi_system::secret::decrypt_secret(source)?;
        let source = zoi_core::utils::expand_tilde(&source);
        if std::fs::read_link(&target)
            .is_ok_and(|current| current == Path::new(&source))
        {
            std::fs::remove_file(&target)
                .with_context(|| format!("removing {}", target.display()))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_value_is_json_or_text() {
        assert_eq!(read_value("true"), json!(true));
        assert_eq!(read_value("5"), json!(5));
        assert_eq!(read_value("[\"a\"]"), json!(["a"]));
        assert_eq!(read_value("Europe/Berlin"), json!("Europe/Berlin"));
        assert_eq!(read_value("\"5\""), json!("5"));
    }

    #[test]
    fn a_setting_is_named_by_its_keys() {
        let command = DeclareSubcommands::Set {
            key: "services.\"sshd.service\".enable".into(),
            value: "true".into(),
            no_apply: true
        };
        let (changes, apply) = command.changes().expect("changes");
        assert!(!apply);
        assert_eq!(
            changes,
            [Change::Set {
                path: ["services", "sshd.service", "enable"]
                    .map(String::from)
                    .to_vec(),
                value: json!(true)
            }]
        );
    }

    #[cfg(unix)]
    #[test]
    fn only_what_no_system_lua_listed_is_adopted() {
        let manifest = |name: &str, handle: &str| {
            serde_json::from_value::<zoi_core::types::InstallManifest>(json!({
                "name": name,
                "version": "1.0",
                "repo": "main",
                "registry_handle": handle,
                "package_type": "package",
                "installed_at": "2026-01-01T00:00:00Z",
                "scope": "system",
                "reason": "Direct"
            }))
            .expect("manifest")
        };
        let undeclared = [
            manifest("btop", "zoidberg"),
            manifest("dropped", "zoidberg"),
            manifest("unwanted", "zoidberg")
        ];
        let found =
            adopted(&undeclared, &["@main/dropped".into()], &["unwanted"])
                .expect("adopted");
        assert_eq!(
            found,
            [Change::AddPackage {
                package: "#zoidberg@main/btop".into()
            }]
        );
        // Applying would need its recipe, which no registry has.
        assert!(adopted(&[manifest("mine", "local")], &[], &[]).is_err());
    }
}
