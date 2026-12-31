//! Implementation of the `doctor` command for diagnosing system issues.

use std::borrow::Cow;
use std::collections::BTreeSet;
use std::fmt::Write as _;

use anyhow::Result;
use colored::Colorize;
use serde::Serialize;

use crate::pkg;

/// How much a finding matters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Level {
    /// Something does not work.
    Error,
    /// Something may not work, or needs a look.
    Warning,
    /// Good to know: it is not counted as an issue.
    Note
}

/// What does something about a finding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Fix {
    /// What it does, the same for every finding it is for.
    pub id: &'static str,
    /// Whether it needs the administrator: `user` or `system`.
    pub scope: &'static str,
    /// What it does, for people.
    pub about: &'static str,
    /// The arguments for `zoi` that do it.
    pub command: Cow<'static, [Cow<'static, str>]>
}

/// Something the doctor found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Finding {
    /// The kind of finding, for programs.
    pub id: &'static str,
    /// How much it matters.
    pub level: Level,
    /// What is wrong, in a sentence.
    pub title: String,
    /// What is known about it, or what a person can do.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub detail: String,
    /// What does something about it, when Zoi can.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fix: Option<Fix>,
    /// Its line in the list below the check's heading, when it has one.
    #[serde(skip)]
    line: Option<String>
}

impl Finding {
    /// A warning.
    fn warning(id: &'static str, title: impl Into<String>) -> Self {
        Self {
            id,
            level: Level::Warning,
            title: title.into(),
            detail: String::new(),
            fix: None,
            line: None
        }
    }

    /// With `detail`.
    fn detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = detail.into();
        self
    }

    /// As `line` in a list.
    fn line(mut self, line: impl Into<String>) -> Self {
        self.line = Some(line.into());
        self
    }

    /// With `fix`.
    fn fix(mut self, fix: Fix) -> Self {
        self.fix = Some(fix);
        self
    }

    /// With another `level`.
    fn level(mut self, level: Level) -> Self {
        self.level = level;
        self
    }
}

/// `zoi sync`.
const SYNC: Fix = Fix {
    id: "sync",
    scope: "user",
    about: "Fetch the registries' lists again",
    command: Cow::Borrowed(&[Cow::Borrowed("sync")])
};

/// `zoi autoremove`.
const AUTOREMOVE: Fix = Fix {
    id: "autoremove",
    scope: "user",
    about: "Remove what nothing needs",
    command: Cow::Borrowed(&[Cow::Borrowed("autoremove")])
};

/// `zoi doctor --fix ghost-dependents`.
const PRUNE: Fix = Fix {
    id: "ghost-dependents",
    scope: "user",
    about: "Forget the packages that are gone",
    command: Cow::Borrowed(&[
        Cow::Borrowed("doctor"),
        Cow::Borrowed("--fix"),
        Cow::Borrowed("ghost-dependents")
    ])
};

/// `zoi doctor --rebuild-db`.
const REBUILD: Fix = Fix {
    id: "rebuild-db",
    scope: "user",
    about: "Make the databases again",
    command: Cow::Borrowed(&[
        Cow::Borrowed("doctor"),
        Cow::Borrowed("--rebuild-db")
    ])
};

/// `zoi system boot regenerate`.
const BOOT: Fix = Fix {
    id: "boot-files",
    scope: "system",
    about: "Write the boot files again",
    command: Cow::Borrowed(&[
        Cow::Borrowed("system"),
        Cow::Borrowed("boot"),
        Cow::Borrowed("regenerate")
    ])
};

/// `zoi update --all`.
const UPDATE: Fix = Fix {
    id: "update",
    scope: "user",
    about: "Update everything, so that it fits together",
    command: Cow::Borrowed(&[Cow::Borrowed("update"), Cow::Borrowed("--all")])
};

/// One of the doctor's checks.
struct Check {
    /// What it does, for people.
    doing: &'static str,
    /// Said when it finds nothing.
    good: &'static str,
    /// Said above a list of what it finds.
    heading: &'static str,
    /// Said below.
    advice: &'static str,
    /// Does it.
    run: fn() -> Result<Vec<Finding>>
}

/// The checks every system gets, in order.
const CHECKS: &[Check] = &[
    Check {
        doing: "Checking for broken symlinks",
        good: "No broken symlinks found.",
        heading: "Broken symlinks",
        advice: "Consider running 'zoi uninstall <package>' and reinstalling \
                 it for the affected packages.",
        run: || {
            Ok(pkg::doctor::check_broken_symlinks()?
                .iter()
                .map(|link| {
                    let link = link.display().to_string();
                    Finding::warning(
                        "broken-link",
                        format!("The link {link} leads nowhere.")
                    )
                    .detail("Installing the package it is from again mends it.")
                    .line(link)
                })
                .collect())
        }
    },
    Check {
        doing: "Checking PATH configuration",
        good: "PATH configuration looks good.",
        heading: "",
        advice: "Please run 'zoi shell <shell>' to add Zoi's binary directory \
                 to your PATH.",
        run: || {
            Ok(pkg::doctor::check_path_configuration()?
                .map(|warning| {
                    Finding::warning("path", warning).detail(
                        "'zoi shell <shell>' adds Zoi's binary directory."
                    )
                })
                .into_iter()
                .collect())
        }
    },
    Check {
        doing: "Checking for outdated repositories",
        good: "Repositories look up to date.",
        heading: "",
        advice: "Consider running 'zoi sync' to update your local package \
                 database.",
        run: || {
            Ok(pkg::doctor::check_outdated_repos()?
                .map(|warning| {
                    Finding::warning("outdated-lists", warning).fix(SYNC)
                })
                .into_iter()
                .collect())
        }
    },
    Check {
        doing: "Checking for duplicate package IDs",
        good: "No duplicate package IDs found.",
        heading: "Duplicate package IDs across registries",
        advice: "This may cause ambiguity during installation. Consider \
                 specifying the registry handle (e.g. #registry@repo/name).",
        run: || {
            Ok(pkg::doctor::check_duplicate_packages()?
                .into_iter()
                .map(|(id, registries)| {
                    let registries = registries.join(", ");
                    Finding::warning(
                        "duplicate-package",
                        format!("Several registries have {id}: {registries}.")
                    )
                    .detail("Name the registry when you install it.")
                    .line(format!("{} (found in: {registries})", id.cyan()))
                })
                .collect())
        }
    },
    Check {
        doing: "Checking PGP configurations",
        good: "PGP configuration looks valid.",
        heading: "The following trusted PGP keys are missing from your keyring",
        advice: "Run 'zoi pgp add --name <name> --url <url>' to add missing \
                 keys.",
        run: || {
            Ok(pkg::doctor::check_pgp_configuration()?
                .into_iter()
                .map(|key| {
                    Finding::warning(
                        "missing-key",
                        format!("The trusted PGP key {key} is missing.")
                    )
                    .detail("'zoi pgp add' adds it.")
                    .line(key.red().to_string())
                })
                .collect())
        }
    },
    Check {
        doing: "Validating zoi.lock integrity",
        good: "zoi.lock integrity is good.",
        heading: "The following packages are recorded but missing from the \
                  store",
        advice: "Your package record file is out of sync with the actual \
                 installation store.",
        run: || {
            Ok(pkg::doctor::validate_lockfile_integrity(&unfinished_splits()?)?
                .into_iter()
                .map(|package| {
                    Finding::warning(
                        "missing-package",
                        format!(
                            "{package} is recorded as installed, but its \
                             files are gone."
                        )
                    )
                    .detail("Install it again, or uninstall it.")
                    .line(package.red().to_string())
                })
                .collect())
        }
    },
    Check {
        doing: "Checking for orphaned packages",
        good: "No orphaned packages found.",
        heading: "Orphaned packages (unused dependencies)",
        advice: "Consider running 'zoi autoremove' to clean up these packages.",
        run: || {
            Ok(pkg::doctor::check_orphaned_packages()?
                .into_iter()
                .map(|package| {
                    Finding::warning(
                        "unused-package",
                        format!("Nothing needs {package} any more.")
                    )
                    .fix(AUTOREMOVE)
                    .line(package.cyan().to_string())
                })
                .collect())
        }
    },
    Check {
        doing: "Checking what the installed packages need",
        good: "Every installed package has what it needs.",
        heading: "Packages without something they need",
        advice: "",
        run: unmet_dependencies
    },
    Check {
        doing: "Checking for missing files",
        good: "No file of an installed package is missing. 'zoi package \
               verify' checks what is in them.",
        heading: "Packages without some of their files",
        advice: "'zoi package verify' lists all of them, and also checks what \
                 is in the others.",
        run: missing_files
    },
    Check {
        doing: "Checking Zoi's databases",
        good: "The databases can be used.",
        heading: "Damaged databases",
        advice: "Zoi works without them, but slower. No package is lost: they \
                 are made from the package store and the registries.",
        run: || Ok(damaged_databases())
    },
    Check {
        doing: "Checking for ghost dependents",
        good: "No ghost dependents found.",
        heading: "Broken dependent links (ghost-dependents)",
        advice: "Run 'zoi doctor --fix ghost-dependents' to prune them.",
        run: || {
            Ok(pkg::doctor::check_ghost_dependents(&unfinished_splits()?)?
                .into_iter()
                .map(|(_, parent)| {
                    Finding::warning(
                        "ghost-dependent",
                        format!(
                            "A package is kept for {parent}, which is not \
                             installed."
                        )
                    )
                    .fix(PRUNE)
                    .line(format!("parent missing: {}", parent.cyan()))
                })
                .collect())
        }
    },
    Check {
        doing: "Checking for external tools",
        good: "All essential and recommended tools are installed.",
        heading: "Tools are missing",
        advice: "Zoi needs the essential ones to work; without the others \
                 some features are limited.",
        run: || Ok(missing_tools())
    },
    Check {
        doing: "Checking how hooks run",
        good: "Hooks run without the network and with a /tmp of their own, \
               unless they say that they need more.",
        heading: "Hooks are not kept apart from the system",
        advice: "They work all the same, with the network and the /tmp of the \
                 system, and only those of packages with a verified signature \
                 run without a question.",
        run: || Ok(open_hooks())
    },
    Check {
        doing: "Checking for hooks that failed",
        good: "The hooks of all updates worked.",
        heading: "Packages whose post-upgrade hook failed",
        advice: "",
        run: failed_hooks
    },
    Check {
        doing: "Checking for registry drift",
        good: "No registry drift detected.",
        heading: "Local .pkg.lua files differ from database hash",
        advice: "This usually means the package registry was synced but the \
                 package wasn't updated.",
        run: || {
            Ok(pkg::doctor::check_registry_drift()?
                .into_iter()
                .map(|drifted| {
                    Finding::warning(
                        "registry-drift",
                        format!(
                            "The recipe of a package is not the one its \
                             registry's list was made from: {drifted}"
                        )
                    )
                    .fix(SYNC)
                    .line(drifted)
                })
                .collect())
        }
    },
    Check {
        doing: "Checking for lockfile mismatches",
        good: "No lockfile mismatches found.",
        heading: "",
        advice: "This lockfile was generated for another system and may lead \
                 to resolution failures.",
        run: || {
            Ok(pkg::doctor::check_lockfile_mismatch()?
                .map(|warning| Finding::warning("lockfile-mismatch", warning))
                .into_iter()
                .collect())
        }
    }
];

/// Whether the packages of the host count, which they do not on `ZoiOS`.
const HOST_PROVIDED: Check = Check {
    doing: "Checking dependencies this system provides",
    good: "This system still provides every dependency it did at install time.",
    heading: "This system no longer provides dependencies that installed \
              packages rely on",
    advice: "",
    run: host_provided_issues
};

/// Whether the boot menu's kernels are there.
const BOOT_MENU: Check = Check {
    doing: "Checking the boot menu",
    good: "Every kernel in the boot menu has its files.",
    heading: "Problems with the boot menu",
    advice: "Run 'sudo zoi system boot regenerate' before you restart.",
    run: || {
        Ok(
            zoi_system::menu_check::check(&zoi_system::kernel::system_root())
                .unwrap_or_default()
                .into_iter()
                .map(|problem| {
                    Finding::warning("boot-menu", problem.text.clone())
                        .detail("Do this before you restart.")
                        .fix(BOOT)
                        .line(problem.text)
                })
                .collect()
        )
    }
};

/// `args` as they are typed in a shell.
fn typed(args: &[Cow<'static, str>]) -> String {
    args.iter()
        .map(|arg| {
            if arg.starts_with('#') {
                format!("'{arg}'")
            } else {
                arg.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// The packages in one piece that were split and are not completely replaced:
/// they stay on record until the next update finishes that.
///
/// # Errors
///
/// Returns an error if the installed packages cannot be read.
fn unfinished_splits() -> Result<Vec<pkg::types::InstallManifest>> {
    Ok(pkg::install::split::lost(
        &pkg::local::get_installed_packages()?
    ))
}

/// The dependencies and libraries that installed packages need and that are
/// not there, or only in a version they do not accept.
///
/// # Errors
///
/// Returns an error if the installed packages cannot be read.
fn unmet_dependencies() -> Result<Vec<Finding>> {
    use pkg::install::unmet::{Problem, unmet};

    let installed = pkg::local::get_installed_packages()?;
    let elsewhere: BTreeSet<String> = pkg::recorder::get_recorded_packages()?
        .into_iter()
        .flat_map(|package| package.host_provided)
        .filter_map(|dep| pkg::resolve::parse_source_string(&dep.name).ok())
        .map(|request| request.name.to_ascii_lowercase())
        .collect();
    let mut unmet = unmet(&installed, &elsewhere);
    // A package that was renamed is there under its new name.
    unmet.retain(|one| {
        one.problem != Problem::Missing
            || !pkg::resolve::resolve_package_and_version(
                &one.needs, None, true, false
            )
            .is_ok_and(|(new, ..)| {
                installed.iter().any(|manifest| {
                    manifest.name.eq_ignore_ascii_case(&new.name)
                })
            })
    });

    let default = pkg::config::read_config()
        .ok()
        .and_then(|config| config.default_registry)
        .map(|registry| registry.handle);
    // One command brings what all packages of a scope lack.
    let lacking = |scope| {
        let packages: BTreeSet<String> = unmet
            .iter()
            .filter(|one| {
                one.scope == scope
                    && matches!(
                        one.problem,
                        Problem::Missing | Problem::Library(_)
                    )
            })
            .map(|one| {
                if default.as_ref() == Some(&one.registry) {
                    one.package.clone()
                } else {
                    format!("#{}{}", one.registry, one.package)
                }
            })
            .collect();
        let name = scope.to_string();
        let options = ["install", "--deps-only", "--scope", name.as_str()];
        Fix {
            id: if scope == pkg::types::Scope::System {
                "install-missing-system"
            } else {
                "install-missing"
            },
            scope: if scope == pkg::types::Scope::System {
                "system"
            } else {
                "user"
            },
            about: "Install what is missing",
            command: options
                .into_iter()
                .map(ToString::to_string)
                .chain(packages)
                .map(Cow::Owned)
                .collect()
        }
    };
    Ok(unmet
        .iter()
        .map(|one| {
            let (package, needs) = (&one.package, &one.needs);
            let used_by = |files: &[String]| {
                if files.is_empty() {
                    String::new()
                } else {
                    format!(" (used by {})", files.join(", "))
                }
            };
            let (title, fix) = match &one.problem {
                Problem::Missing => (
                    format!("{package} needs {needs}, which is not installed."),
                    lacking(one.scope)
                ),
                Problem::Version(version) => (
                    format!(
                        "{package} needs {needs}, but {version} is installed."
                    ),
                    UPDATE
                ),
                Problem::Private(files, owner) => {
                    let by = used_by(files);
                    let title = format!(
                        "{package} needs {needs}{by}. {owner} has it in a \
                         directory of its own: that works if the program \
                         looks there."
                    );
                    return Finding::warning("private-library", title.clone())
                        .level(Level::Note)
                        .line(title);
                }
                Problem::Library(files) => {
                    let by = used_by(files);
                    let title = format!(
                        "{package} needs {needs}{by}, which nothing installed \
                         provides."
                    );
                    (title, lacking(one.scope))
                }
            };
            let command = typed(&fix.command);
            let line = format!("{title}\n      zoi {command}");
            Finding::warning("unmet-dependency", title)
                .level(Level::Error)
                .detail(format!("This should mend it: zoi {command}"))
                .fix(fix)
                .line(line)
        })
        .collect())
}

/// The installed packages of which files are not there any more. Whether the
/// others have what they should is for `zoi package verify`: that reads them
/// all.
///
/// # Errors
///
/// Returns an error if the installed packages cannot be read.
fn missing_files() -> Result<Vec<Finding>> {
    use rayon::prelude::*;

    let installed = pkg::local::installed_manifests()?;
    let mut found = installed
        .par_iter()
        .map(|manifest| {
            let missing = pkg::install::verify::missing(manifest)?;
            Ok((manifest, missing))
        })
        .collect::<Result<Vec<_>>>()?;
    found.retain(|(_, missing)| !missing.is_empty());
    Ok(found
        .into_iter()
        .map(|(manifest, missing)| {
            let source = pkg::uninstall::unversioned_manifest_source(manifest);
            let count = missing.len();
            let first = missing.first().map(|path| path.display().to_string());
            let title = format!(
                "{source} lacks {count} of its files, such as {}.",
                first.unwrap_or_default()
            );
            let finding = Finding::warning("missing-files", title.clone())
                .level(Level::Error);
            // No registry has it.
            if manifest.registry_handle == "local" {
                let how = "Install its file again to bring them back.";
                return finding
                    .detail(how)
                    .line(format!("{title}\n      {how}"));
            }
            let mut args = vec!["install", "--force", "--scope"];
            args.push(match manifest.scope {
                pkg::types::Scope::User => "user",
                pkg::types::Scope::System => "system",
                pkg::types::Scope::Project => "project"
            });
            args.push(&source);
            let command: Vec<Cow<'static, str>> = args
                .into_iter()
                .map(|arg| Cow::Owned(arg.to_string()))
                .collect();
            let typed = typed(&command);
            finding
                .detail(format!("This brings them back: zoi {typed}"))
                .fix(Fix {
                    id: "reinstall",
                    scope: if manifest.scope == pkg::types::Scope::System {
                        "system"
                    } else {
                        "user"
                    },
                    about: "Install the package again",
                    command: Cow::Owned(command)
                })
                .line(format!("{title}\n      zoi {typed}"))
        })
        .collect())
}

/// Zoi's own databases that cannot be used.
fn damaged_databases() -> Vec<Finding> {
    crate::cmd::database::damaged(true)
        .into_iter()
        .map(|path| {
            let needs_root = crate::cmd::database::needs_root(&path);
            let fix = Fix {
                scope: if needs_root { "system" } else { "user" },
                ..REBUILD
            };
            let title = format!("The database {} is damaged.", path.display());
            let sudo = if needs_root { "sudo " } else { "" };
            let command = format!("{sudo}zoi {}", typed(&fix.command));
            Finding::warning("damaged-database", title.clone())
                .detail(format!(
                    "Zoi works without it, but slower. This makes it again: \
                     {command}"
                ))
                .fix(fix)
                .line(format!("{title}\n      {command}"))
        })
        .collect()
}

/// The tools that are not installed.
fn missing_tools() -> Vec<Finding> {
    let tools = pkg::doctor::check_external_tools();
    let essential = tools.essential_missing.into_iter().map(|tool| {
        Finding::warning(
            "missing-tool",
            format!("{tool} is not installed, and Zoi needs it.")
        )
        .level(Level::Error)
        .line(format!("{} (essential)", tool.red()))
    });
    let recommended = tools.recommended_missing.into_iter().map(|tool| {
        let without = if tool == "bwrap" {
            "without it Zoi cannot build packages in an environment of their \
             own (--pure), run programs in a sandbox or install into another \
             root. Hooks of packages do not need it"
        } else {
            "some of what Zoi does is limited without it"
        };
        Finding::warning(
            "missing-tool",
            format!("{tool} is not installed: {without}.")
        )
        .level(Level::Note)
        .line(format!("{} (recommended): {without}.", tool.yellow()))
    });
    essential.chain(recommended).collect()
}

/// The packages whose post-upgrade hook has yet to work.
///
/// # Errors
///
/// Returns an error if the installed packages cannot be read.
fn failed_hooks() -> Result<Vec<Finding>> {
    Ok(crate::cmd::failed_hooks::marked(None)?
        .iter()
        .map(|manifest| {
            let command: Vec<Cow<'static, str>> =
                crate::cmd::failed_hooks::command(manifest)
                    .into_iter()
                    .map(Cow::Owned)
                    .collect();
            let typed = typed(&command);
            let title = format!(
                "{} is updated, but its post-upgrade hook failed.",
                manifest.name
            );
            Finding::warning("failed-hook", title.clone())
                .level(Level::Error)
                .detail(format!("This runs it again: zoi {typed}"))
                .fix(Fix {
                    id: "failed-hook",
                    scope: if manifest.scope == pkg::types::Scope::System {
                        "system"
                    } else {
                        "user"
                    },
                    about: "Run the hook again",
                    command: Cow::Owned(command)
                })
                .line(format!("{title}\n      zoi {typed}"))
        })
        .collect())
}

/// Whether hooks run with more than they need.
fn open_hooks() -> Vec<Finding> {
    if crate::pkg::hooks::isolate::works() {
        return Vec::new();
    }
    let title = "Hooks of packages run with the network and the /tmp of the \
                 system: the kernel does not let Zoi keep them away from it, \
                 as in most containers.";
    vec![
        Finding::warning("open-hooks", title)
            .level(Level::Note)
            .line(title),
    ]
}

/// The dependencies recorded as provided by this system (`host_provided` in
/// zoi.lock) that it no longer provides: one entry per dependency, with
/// what is missing, which packages need it and how to get it back.
///
/// # Errors
///
/// Returns an error if the lockfiles cannot be read.
fn host_provided_issues() -> Result<Vec<Finding>> {
    use std::collections::BTreeMap;

    // Each dependency once, with every package that relies on it.
    let mut needed: BTreeMap<String, (pkg::types::Compat, Vec<String>)> =
        BTreeMap::new();
    for detail in pkg::recorder::get_recorded_packages()? {
        let parent = detail.sub_package.as_ref().map_or_else(
            || format!("@{}/{}", detail.repo, detail.name),
            |sub| format!("@{}/{}:{sub}", detail.repo, detail.name)
        );
        for dep in detail.host_provided {
            needed
                .entry(dep.name)
                .or_insert_with(|| (dep.compat, Vec::new()))
                .1
                .push(parent.clone());
        }
    }

    let mut issues = Vec::new();
    for (name, (compat, parents)) in needed {
        let missing = pkg::install::compat::missing(&compat);
        if missing.is_empty() {
            continue;
        }
        let parents = parents.join(", ");
        let missing = missing.join(", ");
        let mut line = format!(
            "{} (needed by {parents})\n      missing: {missing}",
            name.cyan()
        );
        let mut detail = format!("Missing: {missing}.");
        if let Some(command) = pkg::install::compat::host_hint(&compat) {
            let _ = write!(line, "\n      install it with: {command}");
            let _ = write!(detail, " Install it with: {command}");
        }
        issues.push(
            Finding::warning(
                "host-dependency",
                format!(
                    "This system has no {name} any more, which {parents} \
                     needs."
                )
            )
            .detail(detail)
            .line(line)
        );
    }
    Ok(issues)
}

/// The transactions that were interrupted. Those of a Zoi that is running are
/// not.
fn interrupted() -> Result<Vec<Finding>> {
    if zoi_core::lock::is_held() {
        return Ok(Vec::new());
    }
    Ok(pkg::transaction::interrupted()?
        .iter()
        .map(|tx| {
            Finding::warning(
                "interrupted",
                format!(
                    "A change that began at {} did not finish.",
                    tx.start_time
                )
            )
            .detail(format!(
                "Undo it with 'zoi transaction undo {}', or keep what it did \
                 with 'zoi transaction commit {}'.",
                tx.id, tx.id
            ))
        })
        .collect())
}

/// Whether the boot files were not written again after a rollback. zoid holds
/// the lock while it writes them.
fn boot_files_are_old() -> Option<Finding> {
    let old = zoi_core::utils::is_effective_root()
        && !zoi_core::lock::is_held()
        && zoi_system::snapshot::SnapshotManager::detect(
            &zoi_system::snapshot::SystemRunner
        )
        .is_ok_and(|manager| manager.needs_resync());
    old.then(|| {
        Finding::warning(
            "boot-files",
            "The boot files were not written again after a rollback, finished \
             or interrupted, so the boot menu can lack kernels."
        )
        .detail(
            "zoid does that when it starts ('systemctl status zoid' tells why \
             it did not), or run 'sudo zoi system boot regenerate'."
        )
        .fix(BOOT)
    })
}

/// Whether the system runs from a snapshot. What is found then is about the
/// snapshot, and its boot files are not in `/boot`, which is the normal
/// system's.
fn runs_from_a_snapshot() -> Option<Finding> {
    zoi_system::snapshot::running_from().map(|number| {
        Finding::warning(
            "booted-snapshot",
            format!("The system runs from snapshot {number}.")
        )
        .detail(
            "Changes to it are lost at the next start, and the boot files are \
             not looked at. To keep it, run 'sudo zoi system snapshot \
             rollback' and restart. To go back to the normal system, restart."
        )
        .level(Level::Note)
    })
}

/// Whether `zoi system repair` repairs what `finding` is about: what the
/// system needs, not what one user has.
fn is_repaired(finding: &Finding) -> bool {
    match finding.id {
        "boot-menu" | "boot-files" | "interrupted" => true,
        "missing-files" | "damaged-database" => finding
            .fix
            .as_ref()
            .is_some_and(|fix| fix.scope == "system"),
        _ => false
    }
}

/// What to say of `zoi system repair` when it repairs some of `found`: on
/// `ZoiOS` only.
fn repair_note(found: &[Finding]) -> Option<Finding> {
    let command = found
        .iter()
        .any(is_repaired)
        .then(crate::cmd::repair::command)??;
    Some(
        Finding::warning(
            "system-repair",
            "One command can repair what the system needs to start and work."
        )
        .level(Level::Note)
        .detail(format!(
            "'{command}' checks the packages' files, the boot files and more, \
             says what is wrong and asks before it repairs that."
        ))
    )
}

/// The checks this system gets, in order.
fn checks() -> Vec<&'static Check> {
    let mut checks: Vec<&'static Check> = CHECKS.iter().collect();
    if !pkg::utils::is_zoios() {
        checks.push(&HOST_PROVIDED);
    }
    let root = zoi_system::kernel::system_root();
    // Only root can read the boot partition.
    if (pkg::utils::is_zoios() || root != std::path::Path::new("/"))
        && zoi_core::utils::is_effective_root()
        && zoi_system::snapshot::running_from().is_none()
        && zoi_system::menu_check::check(&root).is_some()
    {
        checks.push(&BOOT_MENU);
    }
    checks
}

/// The finding for a check that could not be made: what it was `doing`, and
/// why.
fn could_not(doing: &str, error: &anyhow::Error) -> Finding {
    Finding::warning("check-failed", format!("{doing} failed: {error:#}"))
        .level(Level::Error)
}

/// Everything the doctor finds.
#[must_use]
pub fn findings() -> Vec<Finding> {
    let mut found = Vec::from_iter(runs_from_a_snapshot());
    found.extend(interrupted().unwrap_or_else(|e| {
        vec![could_not("Looking for interrupted transactions", &e)]
    }));
    for check in checks() {
        match (check.run)() {
            Ok(more) => found.extend(more),
            Err(e) => found.push(could_not(check.doing, &e))
        }
    }
    found.extend(boot_files_are_old());
    found.extend(repair_note(&found));
    found
}

/// [`findings`] as `zoi doctor --json` prints them.
#[must_use]
pub fn report() -> serde_json::Value {
    serde_json::json!({
        "schema": "zoi.doctor.v1",
        "findings": findings()
    })
}

/// Writes this user's database of installed packages anew, from the package
/// store, and those indexes of registries that are damaged (`zoi doctor
/// --rebuild-db`).
///
/// # Errors
///
/// Returns an error if the installed packages cannot be read or a database
/// cannot be written.
pub fn rebuild_db() -> Result<()> {
    println!(
        "{} Rebuilding the database of installed packages...",
        "::".bold().blue()
    );
    let rebuilt = pkg::uninstall::database::rebuild()?;
    if let Some(path) = rebuilt.damaged {
        println!(
            "The old one was damaged. It is kept as {}. {}",
            path.display(),
            pkg::uninstall::database::LOST
        );
    }
    println!(
        "{}",
        format!("{} installed package(s) recorded.", rebuilt.packages).green()
    );
    println!("{} Checking the registries' indexes...", "::".bold().blue());
    pkg::sync::repair_indexes(true)
}

/// Forgets the packages that others are kept for but that are not installed
/// (`zoi doctor --fix ghost-dependents`).
///
/// # Errors
///
/// Returns an error if they cannot be looked for or forgotten.
pub fn prune_dependents() -> Result<()> {
    let ghosts = pkg::doctor::check_ghost_dependents(&unfinished_splits()?)?;
    if ghosts.is_empty() {
        println!("{}", "No ghost dependents found.".green());
        return Ok(());
    }
    pkg::doctor::prune_ghost_dependents(&ghosts)?;
    println!(
        "{}",
        format!("Pruned {} broken dependent link(s).", ghosts.len()).green()
    );
    Ok(())
}

/// Runs the `doctor` command to diagnose system issues.
///
/// # Errors
///
/// Returns an error if pruning ghost dependents fails.
pub fn run() -> Result<()> {
    println!("{} Running Zoi doctor...", "::".bold().blue());
    println!("Checking your system for potential issues...");
    if let Some(finding) = runs_from_a_snapshot() {
        println!("\n{}: {} {}", "Note".cyan(), finding.title, finding.detail);
    }

    // One of a Zoi that is running is not interrupted.
    let mut issues = if zoi_core::lock::is_held() {
        0
    } else {
        crate::cmd::transaction::warn_interrupted()
    };
    let mut all = if issues > 0 {
        interrupted().unwrap_or_default()
    } else {
        Vec::new()
    };
    for check in checks() {
        println!("\n{} {}...", "->".bold().cyan(), check.doing);
        let found = match (check.run)() {
            Ok(found) => found,
            Err(e) => {
                eprintln!("{}: {} failed: {e}", "Error".red(), check.doing);
                issues += 1;
                continue;
            }
        };
        if found.is_empty() {
            println!("{}", check.good.green());
            continue;
        }
        issues += print_found(check, &found);
        if found.iter().any(|finding| finding.fix == Some(PRUNE))
            && crate::utils::ask_for_confirmation(
                "\nDo you want to prune these broken links?",
                false
            )
        {
            prune_dependents()?;
            issues -= found.len();
        }
        all.extend(found);
    }
    if let Some(finding) = boot_files_are_old() {
        issues += 1;
        println!(
            "\n{}: {} {}",
            "Warning".yellow(),
            finding.title,
            finding.detail
        );
        all.push(finding);
    }
    if let Some(note) = repair_note(&all) {
        println!("\n{}: {} {}", "Note".cyan(), note.title, note.detail);
    }

    if issues == 0 {
        println!(
            "\n{}",
            "Zoi is looking healthy! No issues found.".green().bold()
        );
    } else {
        println!("\nFound {issues} potential issues.");
    }
    Ok(())
}

/// Prints what `check` found, and returns how many issues that is.
fn print_found(check: &Check, found: &[Finding]) -> usize {
    let label = if found.iter().any(|f| f.level == Level::Error) {
        "Error".red().bold()
    } else if found.iter().all(|f| f.level == Level::Note) {
        "Note".yellow().bold()
    } else {
        "Warning".yellow()
    };
    if !check.heading.is_empty() {
        println!("{label}: {} ({}):", check.heading, found.len());
    }
    for finding in found {
        match &finding.line {
            Some(line) => println!("  - {line}"),
            None => println!("{label}: {}", finding.title)
        }
    }
    if !check.advice.is_empty() {
        println!("\n{}", check.advice);
    }
    found.iter().filter(|f| f.level != Level::Note).count()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_finding_looks_as_documented() {
        let orphan = Finding::warning("unused-package", "Nothing needs a.")
            .fix(AUTOREMOVE)
            .line("a");
        assert_eq!(
            serde_json::to_value(&orphan).expect("JSON"),
            serde_json::json!({
                "id": "unused-package",
                "level": "warning",
                "title": "Nothing needs a.",
                "fix": {
                    "id": "autoremove",
                    "scope": "user",
                    "about": "Remove what nothing needs",
                    "command": ["autoremove"]
                }
            })
        );
        let note = Finding::warning("missing-tool", "less")
            .level(Level::Note)
            .detail("more");
        assert_eq!(
            serde_json::to_value(&note).expect("JSON"),
            serde_json::json!({
                "id": "missing-tool",
                "level": "note",
                "title": "less",
                "detail": "more"
            })
        );
    }

    #[test]
    fn only_what_the_system_needs_is_for_its_repair() {
        let of = |id, scope| {
            is_repaired(
                &Finding::warning(id, "x").fix(Fix { scope, ..REBUILD })
            )
        };
        assert!(is_repaired(&Finding::warning("interrupted", "x")));
        assert!(of("boot-menu", "system"));
        assert!(of("missing-files", "system"));
        assert!(!of("missing-files", "user"));
        assert!(!of("damaged-database", "user"));
        assert!(!of("unmet-dependency", "system"));
        assert_eq!(repair_note(&[]), None);
    }

    #[test]
    fn a_note_is_no_issue() {
        let check = CHECKS.first().expect("a check");
        let note = Finding::warning("a", "b").level(Level::Note);
        let warning = Finding::warning("a", "b").line("b");
        assert_eq!(print_found(check, &[note, warning]), 1);
    }
}
