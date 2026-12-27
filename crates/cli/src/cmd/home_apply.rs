//! Carrying a `home.lua` out: the order of the steps, for `zoi home apply`
//! and for the commands that change the file.
//!
//! [`prepare`] decides and changes nothing. [`Prepared::carry_out`] does what
//! was decided, and first writes down everything that may be Zoi's then, so
//! that an interrupted apply can be finished or undone.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use colored::Colorize;
use zoi_core::types::{InstallManifest, InstallReason, Scope};
use zoi_system::edit::{Change, same_package};
use zoi_system::home::desktop::{self, DesktopPlan};
use zoi_system::home::env::{self, Places};
use zoi_system::home::files::{self, FilePlan, Replace, Request, Want};
use zoi_system::home::flatpak::{self, FlatpakPlan};
use zoi_system::home::generations::Generations;
use zoi_system::home::record::{Record, State, Store, joined};
use zoi_system::home::services::{self, ServicePlan};
use zoi_system::home::{self, HomeConfig};
use zoi_system::plan::{
    self as changes, DESKTOP, FILES, FLATPAK, Plan, SERVICES, VARIABLES
};
use zoi_uninstall::plan::{self, asked_for};

use crate::cmd::home_shells::{self, LinePlan};
use crate::cmd::system_plan;

/// What is to be carried out.
pub struct Job<'a> {
    /// The `home.lua`.
    pub file: &'a Path,
    /// What it declares.
    pub config: &'a HomeConfig,
    /// The edit only which is carried out; `None` for the whole file.
    pub edit: Option<Edit<'a>>,
    /// The generation this goes back to, and `config` is of.
    pub back_to: Option<u32>,
    /// Whether files the user changed are replaced.
    pub replace: Replace,
    /// Whether nothing is asked.
    pub yes: bool
}

/// An edit of the file.
#[derive(Clone, Copy)]
pub struct Edit<'a> {
    /// What the file declared before it.
    pub before: &'a HomeConfig,
    /// The changes made.
    pub changes: &'a [Change]
}

/// The entries of a `home.lua` that are carried out.
enum Touched {
    /// All of them.
    All,
    /// These, by their block and their name in it.
    Only(BTreeSet<(&'static str, String)>)
}

impl Touched {
    /// The entries `edit` is about, which led to `after`: those that differ,
    /// and those it names although they were so already.
    fn by(edit: &Edit, after: &HomeConfig) -> Self {
        /// The keys at which two blocks differ.
        fn differing<T: PartialEq>(
            old: &HashMap<String, T>,
            new: &HashMap<String, T>
        ) -> Vec<String> {
            old.keys()
                .chain(new.keys())
                .filter(|key| old.get(*key) != new.get(*key))
                .cloned()
                .collect()
        }
        let before = edit.before;
        let mut only: BTreeSet<_> = [
            ("dotfiles", differing(&before.dotfiles, &after.dotfiles)),
            ("env", differing(&before.env, &after.env)),
            ("services", differing(&before.services, &after.services)),
            (
                "desktop",
                differing(
                    &named_settings(before, &[]),
                    &named_settings(after, &[])
                )
            )
        ]
        .into_iter()
        .flat_map(|(block, keys)| keys.into_iter().map(move |k| (block, k)))
        .collect();
        for change in edit.changes {
            let (Change::Set { path, .. } | Change::Unset { path }) = change
            else {
                continue;
            };
            if let [block, place @ ..] = path.as_slice()
                && block == "desktop"
            {
                for config in [before, after] {
                    let settings = named_settings(config, place);
                    only.extend(settings.into_keys().map(|k| ("desktop", k)));
                }
            }
            if let [block, key, ..] = path.as_slice()
                && let Some(block) = ["dotfiles", "env", "services"]
                    .into_iter()
                    .find(|b| b == block)
            {
                only.insert((block, key.clone()));
            }
        }
        Self::Only(only)
    }

    /// Whether anything in `block` is carried out.
    fn any(&self, block: &str) -> bool {
        match self {
            Self::All => true,
            Self::Only(only) => only.iter().any(|(b, _)| *b == block)
        }
    }

    /// Whether the entry `key` of `block` is carried out.
    fn has(&self, block: &str, key: &str) -> bool {
        match self {
            Self::All => true,
            Self::Only(only) => {
                only.iter().any(|(b, k)| *b == block && k == key)
            }
        }
    }

    /// The names of the entries of `block` when not all are carried out.
    fn only(&self, block: &str) -> impl Iterator<Item = &String> {
        let only = match self {
            Self::All => None,
            Self::Only(only) => Some(only)
        };
        only.into_iter()
            .flatten()
            .filter(move |(b, _)| *b == block)
            .map(|(_, key)| key)
    }
}

/// The settings of the desktop `config` declares below `place`, by their
/// names.
fn named_settings(
    config: &HomeConfig,
    place: &[String]
) -> HashMap<String, String> {
    config
        .desktop
        .settings()
        .into_iter()
        .filter(|(other, _)| other.starts_with(place))
        .map(|(place, value)| (desktop::name_of(&place), value))
        .collect()
}

/// The packages listed in `list` but not in `others`.
fn only_in(list: &[String], others: &[String]) -> Vec<String> {
    list.iter()
        .filter(|p| !others.iter().any(|other| same_package(p, other)))
        .cloned()
        .collect()
}

/// `base` with the entries `touched` as they are in `after`.
fn merged(
    base: &HomeConfig,
    after: &HomeConfig,
    touched: &Touched,
    packages: Vec<String>
) -> HomeConfig {
    let mut config = base.clone();
    for key in touched.only("dotfiles") {
        let place = files::normal_key(key).ok();
        config
            .dotfiles
            .retain(|other, _| files::normal_key(other).ok() != place);
        if let Some(value) = after.dotfiles.get(key) {
            config.dotfiles.insert(key.clone(), value.clone());
        }
    }
    for key in touched.only("env") {
        match after.env.get(key) {
            Some(value) => config.env.insert(key.clone(), value.clone()),
            None => config.env.remove(key)
        };
    }
    for key in touched.only("services") {
        match after.services.get(key) {
            Some(value) => config.services.insert(key.clone(), value.clone()),
            None => config.services.remove(key)
        };
    }
    let mut places: BTreeSet<_> = base.desktop.settings().into_keys().collect();
    places.extend(after.desktop.settings().into_keys());
    for place in places {
        if touched.has("desktop", &desktop::name_of(&place)) {
            config.desktop.take_from(&after.desktop, &place);
        }
    }
    config.packages = packages;
    config.packages_v2.extend(after.packages_v2.clone());
    config
}

/// What will be done, and what is known about the computer.
pub struct Prepared {
    /// The real path of the `home.lua`.
    file: PathBuf,
    /// The home directory.
    home: PathBuf,
    /// Where the record is kept.
    store: Store,
    /// The record as it was.
    saved: Record,
    /// The record that is worked on.
    record: Record,
    /// What the record will say that the file declares.
    config: HomeConfig,
    /// The packages the file declared when it was applied before.
    listed: Vec<String>,
    /// The packages that are installed.
    pub install: Vec<String>,
    /// The packages that go.
    pub gone: Vec<InstallManifest>,
    /// What is done with Flatpak applications.
    flatpaks: FlatpakPlan,
    /// What is done with files.
    files: FilePlan,
    /// What is done with the startup files of shells.
    lines: LinePlan,
    /// What is done with services.
    services: ServicePlan,
    /// What is done with settings of the desktop.
    desktop: DesktopPlan,
    /// What is told, and what cannot be done.
    pub plan: Plan,
    /// Whether this is about an edit, which is taken back when nothing of it
    /// can be carried out.
    is_edit: bool,
    /// The generation this goes back to.
    back_to: Option<u32>
}

/// Decides what `job` takes. `dry_run` leaves even a damaged record alone.
///
/// # Errors
///
/// Returns an error if what Zoi did before or what is installed is not
/// known.
pub fn prepare(job: &Job, dry_run: bool) -> Result<Prepared> {
    let store = Store::open()?;
    let loaded = store.load(!dry_run)?;
    let saved = loaded.record;
    let mut record = saved.clone();
    let file = home::real_path(job.file);
    record.take_over(&file);
    let home = zoi_core::utils::get_user_home()
        .ok_or_else(|| anyhow!("Could not find home directory"))?;
    let mut plan = Plan {
        warnings: loaded.warnings,
        ..Plan::default()
    };

    let applied = record.configs.get(&file).cloned();
    let elsewhere: Vec<String> = record
        .others(&file)
        .flat_map(|config| config.packages.iter().cloned())
        .collect();
    let (touched, config, install, dropped) = match &job.edit {
        None => {
            let before = applied.as_ref().map(|c| c.packages.as_slice());
            let dropped =
                only_in(before.unwrap_or_default(), &job.config.packages);
            let install = job.config.packages.clone();
            (Touched::All, job.config.clone(), install, dropped)
        }
        Some(edit) => {
            let touched = Touched::by(edit, job.config);
            let dropped = only_in(&edit.before.packages, &job.config.packages);
            let mut install =
                only_in(&job.config.packages, &edit.before.packages);
            for change in edit.changes {
                if let Change::AddPackage { package } = change {
                    let package = package.trim().to_string();
                    if !install.contains(&package) {
                        install.push(package);
                    }
                }
            }
            let base = applied.as_ref().unwrap_or(edit.before);
            let packages = joined(
                &only_in(&base.packages, &joined(&dropped, &install)),
                &install
            );
            let config = merged(base, job.config, &touched, packages);
            home::adopt(
                &mut record,
                &home,
                &file,
                edit.before,
                |block, key| touched.has(block, key)
            )?;
            (touched, config, install, dropped)
        }
    };

    let kept = joined(&config.packages, &elsewhere);
    // Flatpak's go another way than those of the other managers.
    let (apps, install): (Vec<String>, Vec<String>) = install
        .into_iter()
        .partition(|entry| flatpak::id_of(entry).is_some());
    let is_flatpak = |list: &[String], id: &str| {
        list.iter().any(|p| flatpak::id_of(p) == Some(id))
    };
    let gone_apps: Vec<&str> = record
        .flatpaks
        .iter()
        .filter(|entry| {
            entry.by == file
                && !is_flatpak(&kept, &entry.id)
                && (matches!(touched, Touched::All)
                    || is_flatpak(&dropped, &entry.id))
        })
        .map(|entry| entry.id.as_str())
        .collect();
    let apps: Vec<&str> = apps
        .iter()
        .filter_map(|entry| flatpak::id_of(entry))
        .collect();
    let flatpaks = flatpak::plan(&apps, &gone_apps);
    plan.push(FLATPAK, flatpaks.changes());
    plan.problems.extend(flatpaks.problems.iter().cloned());
    let gone = dropped_packages(&dropped, &kept)?;
    plan.warnings.extend(
        only_in(&dropped, &kept)
            .iter()
            .filter_map(|entry| left_installed(entry))
    );

    let (mut wanted, problems) =
        home::wanted_files(&config, record.others(&file), &home)?;
    if touched.any("env") {
        plan.problems.extend(problems);
    }
    let services = services::plan(&services::Request {
        home: &home,
        record: &record,
        file: &file,
        services: &config.services,
        touches: &|name| touched.has("services", name)
    });
    for (key, want) in &services.files {
        if wanted.contains_key(key) {
            plan.problems.push(format!(
                "'{key}' is where Zoi writes one of `services`: it cannot be \
                 in `dotfiles` too"
            ));
        } else {
            wanted.insert(key.clone(), want.clone());
        }
    }
    let env = Places::new(&home)?.keys(&home);
    let own_files: BTreeSet<String> = touched
        .only("dotfiles")
        .filter_map(|key| files::normal_key(key).ok())
        .collect();
    let concerns = |key: &str| match &touched {
        _ if services.held.contains(key) => false,
        Touched::All => true,
        Touched::Only(_) if env.contains(key) => touched.any("env"),
        Touched::Only(_) if services.has_file(key) => true,
        Touched::Only(_) => own_files.contains(key)
    };
    let mut replace = job.replace.clone();
    let plan_files = |replace: &Replace| {
        files::plan(&Request {
            home: &home,
            record: &record,
            file: &file,
            wanted: &wanted,
            touches: &concerns,
            replace
        })
    };
    let mut files = plan_files(&replace);
    if !files.changed.is_empty() && !dry_run && !job.yes {
        let mut chosen: BTreeSet<String> = files
            .changed
            .iter()
            .filter(|key| {
                zoi_core::utils::ask_for_confirmation(
                    &format!(
                        "You changed ~/{key} since Zoi put it there. Replace \
                         it, and keep yours as .zoi-bak?"
                    ),
                    false
                )
            })
            .cloned()
            .collect();
        if !chosen.is_empty() {
            if let Replace::These(named) = &replace {
                chosen.extend(named.iter().cloned());
            }
            replace = Replace::These(chosen);
            files = plan_files(&replace);
        }
    }
    let lines = if touched.any("env") {
        let has_env = env.iter().any(|key| wanted.contains_key(key));
        home_shells::plan(&home, has_env, &record.shell_lines, &|profile| {
            text_of_dotfile(
                &files::key_of(&home, profile),
                &wanted,
                &record,
                &file
            )
        })?
    } else {
        LinePlan::default()
    };
    let mut file_changes = files.changes();
    file_changes.extend(lines.changes(&home));
    plan.push(FILES, file_changes);
    plan.warnings.extend(lines.said.iter().cloned());
    if touched.any("env") {
        let mut refused: Vec<&String> = config
            .env
            .iter()
            .filter(|(name, value)| env::is_refused(name, value))
            .map(|(name, _)| name)
            .collect();
        refused.sort();
        plan.warnings.extend(refused.into_iter().map(|name| {
            format!(
                "The variable {name} is one of the shell's own: zsh, for one, \
                 does not take this value. Give it another name"
            )
        }));
    }
    let before = applied.as_ref().map(|c| c.env.clone());
    plan.push(
        VARIABLES,
        changes::declared_env(&before.unwrap_or_default(), &config.env)
    );
    plan.push(SERVICES, services.changes(&files));
    plan.warnings.extend(services.warnings.iter().cloned());
    plan.warnings
        .extend(services.missing(&files).into_iter().map(|name| {
            format!(
                "There is no service '{name}' yet: a package or a file in \
                 `dotfiles` has to bring it"
            )
        }));
    plan.problems.extend(services.problems.iter().cloned());
    let kde_files = std::env::var_os("XDG_CONFIG_HOME")
        .map_or_else(|| home.join(".config"), PathBuf::from);
    let desktop = desktop::plan(&desktop::Request {
        record: &record,
        file: &file,
        desktop: &config.desktop,
        touches: &|place| touched.has("desktop", &desktop::name_of(place)),
        is_dotfile: &|name| {
            let key = files::key_of(&home, &kde_files.join(name));
            wanted
                .keys()
                .any(|other| Path::new(&key).starts_with(other))
        }
    });
    plan.push(DESKTOP, desktop.changes());
    plan.warnings.extend(desktop.warnings.iter().cloned());
    plan.problems.extend(desktop.problems.iter().cloned());
    plan.problems.extend(files.problems.iter().cloned());
    plan.problems.extend(files.changed.iter().map(|key| {
        format!(
            "'{key}' stays as you changed it: `zoi home apply --replace` \
             replaces it, and keeps yours as .zoi-bak"
        )
    }));
    Ok(Prepared {
        file,
        home,
        store,
        saved,
        record,
        listed: applied.map(|config| config.packages).unwrap_or_default(),
        config,
        install,
        gone,
        flatpaks,
        files,
        lines,
        services,
        desktop,
        plan,
        is_edit: job.edit.is_some(),
        back_to: job.back_to
    })
}

/// The text the file `key` will have when it is one of the dotfiles
/// `wanted`, or in a folder that is; also when another file declared it.
fn text_of_dotfile(
    key: &str,
    wanted: &BTreeMap<String, Result<Want, String>>,
    record: &Record,
    file: &Path
) -> Option<String> {
    let within = |place: &str| Path::new(key).strip_prefix(place).ok();
    let read = |to: &Path, rest: &Path| {
        // Joining nothing would add a `/`.
        let path = if rest.as_os_str().is_empty() {
            to.to_path_buf()
        } else {
            to.join(rest)
        };
        let bytes = std::fs::read(path).unwrap_or_default();
        String::from_utf8_lossy(&bytes).into_owned()
    };
    for (place, want) in wanted {
        let Some(rest) = within(place) else {
            continue;
        };
        return Some(match want {
            Ok(Want::File { content, .. }) => {
                String::from_utf8_lossy(content).into_owned()
            }
            Ok(Want::Link { to }) => read(to, rest),
            Err(_) => String::new()
        });
    }
    record.files.iter().find_map(|(place, entry)| {
        let rest = within(place)?;
        // One this file declared before goes now.
        if entry.by == file {
            return None;
        }
        Some(match &entry.state {
            State::Link { to } => read(to, rest),
            State::File { .. } => String::new()
        })
    })
}

impl Prepared {
    /// Writes the record.
    fn save(&self, packages: Vec<String>) -> Result<()> {
        let mut record = self.record.clone();
        record.file = Some(self.file.clone());
        record.configs.insert(
            self.file.clone(),
            HomeConfig {
                packages,
                ..self.config.clone()
            }
        );
        self.store.save(&record)
    }

    /// Keeps this apply as a generation, if it is another than the last.
    fn keep(&self) -> Result<()> {
        let generations = Generations::of(&self.store);
        let source = match self.back_to {
            Some(id) => generations.source(id)?,
            None => std::fs::read_to_string(&self.file)
                .with_context(|| format!("reading {}", self.file.display()))?
        };
        generations
            .add(&self.home, &self.file, &self.config, &source, self.back_to)
            .map(|_| ())
    }

    /// Shows what would be done, and changes nothing. As `json` it is for
    /// programs, with the problems in it.
    ///
    /// # Errors
    ///
    /// Returns an error if something could not be done, unless it is JSON.
    pub fn preview(mut self, json: bool) -> Result<()> {
        system_plan::add_listed(
            &system_plan::Listed {
                scope: Scope::User,
                packages: &self.install,
                project: &user_project(&self.config, &self.install)
            },
            self.gone,
            &mut self.plan
        );
        if json {
            println!("{}", serde_json::to_string_pretty(&self.plan)?);
            return Ok(());
        }
        self.plan.print();
        if !self.plan.problems.is_empty() {
            bail!(
                "{} part(s) of the configuration cannot be carried out. \
                 Nothing was changed.",
                self.plan.problems.len()
            );
        }
        println!(
            "\n{} {}",
            "::".bold().blue(),
            if self.plan.is_empty() {
                "Everything is as the configuration declares it."
            } else {
                "Dry run: nothing was changed."
            }
        );
        Ok(())
    }

    /// Does what was decided. One part that fails does not stop the others.
    /// Returns what failed or could not be done.
    ///
    /// # Errors
    ///
    /// Returns an error if nothing was done: the record cannot be written,
    /// or the packages of an edit cannot be installed.
    pub fn carry_out(mut self) -> Result<Vec<String>> {
        let mut problems = std::mem::take(&mut self.plan.problems);
        self.plan.print();

        // Everything that may be Zoi's, old and new, before anything is.
        self.files.announce(&mut self.record);
        self.lines.announce(&mut self.record.shell_lines);
        self.services.announce(&mut self.record);
        self.flatpaks
            .announce(&self.file, &mut self.record.flatpaks);
        self.desktop.announce(&mut self.record);
        let all = joined(&self.config.packages, &self.listed);
        self.save(all.clone())
            .context("What Zoi does cannot be recorded, so nothing was done")?;

        let installed = install_user_packages(&self.config, &self.install);
        let apps = self.flatpaks.install(&mut self.record.flatpaks);
        let installed = match (installed, apps) {
            (Err(e), Err(apps)) => Err(anyhow!("{e:#}\n{apps:#}")),
            (Err(e), Ok(())) | (Ok(()), Err(e)) => Err(e),
            (Ok(()), Ok(())) => Ok(())
        };
        let all_installed = installed.is_ok();
        if let Err(e) = installed {
            if self.is_edit {
                self.store.save(&self.saved)?;
                return Err(e);
            }
            problems.push(format!("{e:#}"));
        }

        problems.extend(self.services.stop(
            &self.home,
            &mut self.files,
            &mut self.record
        ));
        problems.extend(self.files.write(&mut self.record));
        problems.extend(self.files.remove(&self.home, &mut self.record));
        problems.extend(self.lines.carry_out(&mut self.record.shell_lines));
        problems.extend(self.services.start(
            &self.home,
            &self.files,
            &mut self.record
        ));
        problems.extend(self.desktop.carry_out(&mut self.record));

        let mut all_removed = true;
        let has_gone =
            !self.gone.is_empty() || !self.flatpaks.remove.is_empty();
        if has_gone && !all_installed {
            all_removed = false;
            problems.push(
                "No package is removed, as others could not be installed"
                    .to_string()
            );
        } else {
            for (package, e) in crate::cmd::system::remove_packages(
                std::mem::take(&mut self.gone)
            ) {
                all_removed = false;
                problems.push(format!("Failed to remove {package}: {e:#}"));
            }
            problems.extend(self.flatpaks.remove(&mut self.record.flatpaks));
        }
        // What is still to be removed is not forgotten.
        let packages = if all_removed {
            self.config.packages.clone()
        } else {
            all
        };
        if let Err(e) = self.save(packages) {
            problems.push(format!("What was done is not recorded: {e:#}"));
        }
        if let Err(e) = self.keep() {
            problems.push(format!("This apply is not kept: {e:#}"));
        }
        Ok(problems)
    }
}

/// Shows what the `home.lua` at `path`, which declares `config`, says
/// differently from generation `id`, or from when it was applied last.
///
/// # Errors
///
/// Returns an error if it was never applied, or if the record or generation
/// cannot be read.
pub fn diff(path: &Path, config: &HomeConfig, id: Option<u32>) -> Result<()> {
    let store = Store::open()?;
    if let Some(id) = id {
        let old = Generations::of(&store).config(id)?;
        show_diff(path, &old, config, &format!("generation {id}"));
        return Ok(());
    }
    let mut record = store.load(false)?.record;
    let file = home::real_path(path);
    record.take_over(&file);
    let old = record.configs.get(&file).ok_or_else(|| {
        anyhow!(
            "{} was not applied yet. `zoi home apply --dry-run` shows what \
             the first apply would change.",
            path.display()
        )
    })?;
    show_diff(path, old, config, "what was applied last");
    Ok(())
}

/// Prints how `new`, which the file at `path` declares, differs from `old`,
/// which is `what`.
fn show_diff(path: &Path, old: &HomeConfig, new: &HomeConfig, what: &str) {
    let plan = Plan::between_homes(old, new);
    if plan.is_empty() {
        println!("{} declares the same as {what}.", path.display());
    } else {
        println!("From {what} to {}:", path.display());
        plan.print();
    }
}

/// Lists the generations, the newest last.
///
/// # Errors
///
/// Returns an error if they cannot be read.
pub fn list_generations(json: bool) -> Result<()> {
    let all = Generations::of(&Store::open()?).list()?;
    if json {
        println!("{}", serde_json::to_string_pretty(&all)?);
        return Ok(());
    }
    if all.is_empty() {
        println!("Nothing was applied yet.");
        return Ok(());
    }
    let current = all.last().map(|generation| generation.id);
    let one_file = all.windows(2).all(|pair| match pair {
        [a, b] => a.file == b.file,
        _ => true
    });
    println!("{:<5} {:<24} Changes", "ID", "Created At");
    println!("{:-<70}", "");
    for generation in all {
        let mut words = Vec::new();
        if let Some(id) = generation.back_to {
            words.push(format!("back to {id}"));
        }
        words.extend(generation.changes.iter().take(3).cloned());
        if generation.changes.len() > 3 {
            words.push(format!("{} more", generation.changes.len() - 3));
        }
        if !one_file {
            words.push(format!("from {}", generation.file.display()));
        }
        println!(
            "{:<5} {:<24} {}{}",
            generation.id,
            generation.created_at.strftime("%Y-%m-%d %H:%M:%S UTC"),
            words.join(", "),
            if current == Some(generation.id) {
                " (current)"
            } else {
                ""
            }
        );
    }
    Ok(())
}

/// Goes back to generation `id`, or to the one before. That is an apply of
/// what it declared, and a generation of its own. With `show` that is only
/// shown, as JSON if it is `true`.
///
/// # Errors
///
/// Returns an error if there is no such generation, or if a part of it could
/// not be carried out.
pub fn rollback(
    id: Option<u32>,
    replace: Replace,
    show: Option<bool>,
    yes: bool
) -> Result<()> {
    let generations = Generations::of(&Store::open()?);
    let id = id.map_or_else(|| generations.before_last(), Ok)?;
    let generation = generations.read(id)?;
    let home = zoi_core::utils::get_user_home()
        .ok_or_else(|| anyhow!("Could not find home directory"))?;
    let config = generations.config_to_apply(id, &home)?;
    if show != Some(true) {
        println!(
            "Going back to generation {id} of {}...",
            generation.file.display().to_string().cyan()
        );
    }
    let job = Job {
        file: &generation.file,
        config: &config,
        edit: None,
        back_to: Some(id),
        replace,
        yes
    };
    let prepared = prepare(&job, show.is_some())?;
    if let Some(json) = show {
        return prepared.preview(json);
    }
    let problems = prepared.carry_out()?;
    println!(
        "{} {} still says what it said: the next `zoi home apply` brings that \
         back.",
        "::".bold().blue(),
        generation.file.display()
    );
    report(&generation.file, &problems)
}

/// Fails with `problems` about the file at `path`, if there are any.
///
/// # Errors
///
/// Returns an error that names them.
pub fn report(path: &Path, problems: &[String]) -> Result<()> {
    if problems.is_empty() {
        println!("{}", "User environment applied successfully.".green());
        return Ok(());
    }
    bail!(
        "Not all of {} could be carried out:\n  {}",
        path.display(),
        problems.join("\n").replace('\n', "\n  ")
    )
}

/// Installs `packages`, which `config` lists, for the user, with the
/// options their entries carry.
///
/// # Errors
///
/// Returns an error if the install fails (it is then rolled back).
fn install_user_packages(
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
        Some(user_project(config, packages))
    )
    .map(|_| ())
}

/// `packages` of `config` as a project, which carries the options of table
/// entries to the install.
fn user_project(
    config: &HomeConfig,
    packages: &[String]
) -> zoi_project::config::ProjectConfig {
    zoi_project::config::ProjectConfig {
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
    }
}

/// This user's installed packages that the entries `dropped` name and those
/// in `kept` do not. Only those the user installed: a dependency goes with
/// what needs it.
fn dropped_packages(
    dropped: &[String],
    kept: &[String]
) -> Result<Vec<InstallManifest>> {
    if dropped.is_empty() {
        return Ok(Vec::new());
    }
    let installed = zoi_resolver::local::get_installed_packages()?;
    let own = installed.iter().filter(|m| m.scope == Scope::User);
    let listed = |entries: &[String]| -> Vec<_> {
        entries
            .iter()
            .filter(|entry| external(entry).is_none())
            .filter_map(|p| zoi_resolver::resolve::parse_source_string(p).ok())
            .flat_map(|request| asked_for(&request, own.clone()))
            .collect()
    };
    let (known, kept) = (listed(dropped), listed(kept));
    Ok(own
        .clone()
        .filter(|m| {
            let is_in = |list: &[&InstallManifest]| {
                list.iter().any(|listed| plan::same_package(listed, m))
            };
            matches!(m.reason, InstallReason::Direct)
                && is_in(&known)
                && !is_in(&kept)
        })
        .cloned()
        .collect())
}

/// The other package manager the entry `entry` of `packages` is for, and
/// its name there.
fn external(entry: &str) -> Option<(&str, &str)> {
    let (manager, _) = entry.split_once(':')?;
    zoi_deps::MANAGERS.get(manager)?;
    let dep = zoi_deps::parse_dependency_string(entry).ok()?;
    Some((manager, dep.package))
}

/// What to say when `entry` is of another package manager and no longer
/// listed. Zoi cannot tell who else uses it, so it does not remove it.
fn left_installed(entry: &str) -> Option<String> {
    if flatpak::id_of(entry).is_some() {
        return None;
    }
    let (manager, package) = external(entry)?;
    let command = zoi_deps::MANAGERS
        .get(manager)?
        .uninstall
        .replace("{package}", package);
    Some(format!(
        "{entry} is no longer listed but stays installed, as something else \
         may need it. This removes it: {command}"
    ))
}

/// Which packages are meant.
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn another_managers_package_is_named_with_its_command() {
        let said = left_installed("cargo:ripgrep").expect("cargo's");
        assert!(said.ends_with("cargo uninstall ripgrep"), "{said}");
        // Zoi knows whether it installed one of Flatpak's.
        for entry in
            ["@core/bat", "gcc:libs", "/tmp/a.pkg.lua", "flatpak:org.a.B"]
        {
            assert!(left_installed(entry).is_none(), "{entry}");
        }
    }

    #[test]
    fn an_edit_carries_out_only_itself() {
        let config = |text: &str| {
            home::parse_home_lua_at(text, Path::new("/x/home.lua"))
                .expect("home.lua")
        };
        let base = config("env({ A = '1', B = '1' })");
        let before = config("env({ A = '2', B = '1', C = '1' })");
        let after = config("env({ A = '2', B = '2', C = '1' })");
        let changes = [Change::Set {
            path: vec!["env".into(), "C".into()],
            value: "1".into()
        }];
        let edit = Edit {
            before: &before,
            changes: &changes
        };
        let touched = Touched::by(&edit, &after);
        let merged = merged(&base, &after, &touched, Vec::new());
        let expected = config("env({ A = '1', B = '2', C = '1' })");
        assert_eq!(merged, expected);
        assert!(!touched.any("dotfiles"));
    }
}
