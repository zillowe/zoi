//! The entries of `services({...})`: background services of the user, those
//! that are there and those Zoi writes.
//!
//! What Zoi writes is a file like the dotfiles, and is replaced and removed
//! as they are ([`super::files`]). Here is what the service manager is told.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use zoi_core::service::{
    self, Action, AtBoot, Manager, Services, State, Target, Unit
};
use zoi_core::types::Service;

use super::files::{FilePlan, Want, key_of};
use super::record::Record;
use crate::plan::Change;
use crate::secret::{decrypt_secret, is_secret};

/// One service.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct HomeService {
    /// Whether it starts at login, and runs now.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enable: Option<bool>,
    /// The command; with it, Zoi writes the service.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run: Option<String>,
    /// The folder it runs in.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub working_dir: Option<String>,
    /// Its variables, which may be secrets.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    /// The file for what it prints.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub log_path: Option<String>,
    /// The file for the errors it prints.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_log_path: Option<String>
}

/// What the record has about a service, by its name for the manager.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceEntry {
    /// Its name in `home.lua`.
    pub name: String,
    /// Whether Zoi enabled it, or else disabled it.
    pub enabled: bool,
    /// Whether it was enabled before.
    pub was_enabled: bool,
    /// The file Zoi wrote for it, by its name in the record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    /// The `home.lua` that declared it.
    pub by: PathBuf
}

/// The folders the service managers look for programs in.
const PROGRAM_DIRS: &[&str] = &["/usr/local/bin", "/usr/bin", "/bin"];

/// `text` with `~/` at the start of a word as the path of `home`.
fn with_home(text: &str, home: &Path) -> String {
    let home = home.to_string_lossy();
    if text == "~" {
        return home.into_owned();
    }
    let mut filled = String::with_capacity(text.len());
    let mut is_start = true;
    let mut chars = text.chars().peekable();
    while let Some(char) = chars.next() {
        if is_start && char == '~' && chars.peek() == Some(&'/') {
            filled.push_str(&home);
        } else {
            filled.push(char);
        }
        is_start = char.is_whitespace() || matches!(char, '"' | '\'' | '=');
    }
    filled
}

/// The command `run` with the whole path of a program in `bin`, where the
/// packages of the user are and service managers do not look. One that is
/// nowhere yet is thought to come with a package.
fn with_program(run: &str, bin: &Path) -> String {
    let run = run.trim_start();
    let end = run.find(char::is_whitespace).unwrap_or(run.len());
    let (program, rest) = run.split_at(end);
    let is_path = program.contains(['/', '"', '\'', '$']);
    let own = bin.join(program);
    let is_known = || {
        PROGRAM_DIRS
            .iter()
            .any(|dir| Path::new(dir).join(program).exists())
    };
    if is_path || (!own.exists() && is_known()) {
        run.to_string()
    } else {
        format!("{}{rest}", own.display())
    }
}

/// `name` without the ending every service has.
fn stem(name: &str) -> &str {
    name.strip_suffix(".service").unwrap_or(name)
}

impl HomeService {
    /// Whether it is to start at login.
    #[must_use]
    pub fn is_enabled(&self) -> bool {
        self.enable.unwrap_or(self.run.is_some())
    }

    /// It as Zoi knows the services of packages.
    fn service(&self) -> Service {
        Service {
            run: self.run.clone(),
            working_dir: self.working_dir.clone(),
            env: Some(self.env.clone().into_iter().collect()),
            log_path: self.log_path.clone(),
            error_log_path: self.error_log_path.clone(),
            ..Service::default()
        }
    }

    /// Finds what is wrong with the service `name`, whatever the computer.
    ///
    /// # Errors
    ///
    /// Returns an error that says what.
    pub(super) fn check(&self, name: &str) -> Result<()> {
        service::check_unit_name(name)?;
        if self.run.is_some() {
            if stem(name).contains(['.', '@', '\\', ':']) {
                bail!(
                    "with `run`, its name can have letters, digits, - and _: \
                     write a timer or another unit with `dotfiles`, and \
                     enable it here"
                );
            }
            return service::validate(&self.service());
        }
        if self.enable.is_none() {
            bail!("needs `enable`, or `run` for a service Zoi writes");
        }
        let only_enable = Self {
            enable: self.enable,
            ..Self::default()
        };
        if *self != only_enable {
            bail!(
                "without `run` it is a service that is there already, and has \
                 only `enable`"
            );
        }
        Ok(())
    }

    /// Whether a secret is in its file.
    fn is_private(&self) -> bool {
        self.env.values().any(|value| is_secret(value))
    }

    /// The file Zoi writes for it as `unit`.
    fn file(&self, target: &Target, unit: &str, home: &Path) -> Result<Want> {
        let mut service = self.service();
        for (name, value) in service.env.iter_mut().flatten() {
            *value = decrypt_secret(value)
                .map_err(|e| anyhow!("the variable '{name}': {e:#}"))?;
        }
        for field in [
            &mut service.run,
            &mut service.working_dir,
            &mut service.log_path,
            &mut service.error_log_path
        ] {
            if let Some(value) = field.as_mut() {
                *value = with_home(value, home);
            }
        }
        if let Some(run) = service.run.as_mut() {
            *run = with_program(run, &zoi_core::utils::get_user_bin_dir()?);
        }
        // A secret can have several lines.
        service::validate(&service)?;
        Ok(Want::File {
            content: service::generated_text(target, unit, &service)?
                .into_bytes(),
            mode: if self.is_private() { 0o600 } else { 0o644 },
            private: self.is_private(),
            header: None
        })
    }
}

/// Refuses two entries of `services` that are one service.
pub(super) fn check_new(
    services: &HashMap<String, HomeService>,
    name: &str
) -> Result<()> {
    let other = services
        .keys()
        .find(|other| *other != name && stem(other) == stem(name));
    if let Some(other) = other {
        bail!("'{name}' and '{other}' are the same service");
    }
    Ok(())
}

/// What is wanted, and what is known.
pub struct Request<'a> {
    /// The home directory.
    pub home: &'a Path,
    /// What Zoi did there.
    pub record: &'a Record,
    /// The `home.lua` this is about.
    pub file: &'a Path,
    /// The services it declares.
    pub services: &'a HashMap<String, HomeService>,
    /// Which of them this is about, by their names in it.
    pub touches: &'a dyn Fn(&str) -> bool
}

/// A service, and what is known about it.
#[derive(Debug, Clone)]
struct Step {
    /// What the manager calls it.
    unit: Unit,
    /// Where a file of the user's for it is, by its name in the record.
    key: String,
    /// What the record says once it is done, or for one that goes, now.
    entry: ServiceEntry,
    /// Whether the manager knows it.
    is_known: bool,
    /// Whether it starts at login now.
    at_login: AtBoot,
    /// What it does now.
    state: State
}

/// What is done with a service.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Do {
    /// Start it at login, and now.
    Enable,
    /// Start it, as it failed before.
    Retry,
    /// Have it run what its file says now.
    Restart,
    /// Stop it, and no longer start it at login.
    Disable
}

/// What is done with the services.
#[derive(Debug, Default)]
pub struct ServicePlan {
    /// Where they are; `None` when they cannot be managed here.
    target: Option<Target>,
    /// Those that are declared.
    wanted: Vec<Step>,
    /// Those that are not any more.
    gone: Vec<Step>,
    /// The files of those Zoi writes, by their names in the record.
    pub files: BTreeMap<String, Result<Want, String>>,
    /// The files that stay as they are, as their services do.
    pub held: BTreeSet<String>,
    /// What does not work on this kind of system.
    pub warnings: Vec<String>,
    /// What cannot be done.
    pub problems: Vec<String>
}

/// The services of this user, or why Zoi cannot manage them: `Err(Ok(_))`
/// when this kind of system has none it could.
fn target() -> Result<Target, Result<String, String>> {
    let target = match Manager::detect() {
        Ok(Manager::OpenRc | Manager::Windows) => {
            return Err(Ok("Zoi manages services of a user only with \
                           systemd and launchd"
                .to_string()));
        }
        Ok(_) => Target::detect(true),
        Err(e) => return Err(Ok(format!("{e:#}")))
    };
    let target = target.map_err(|e| Err(format!("{e:#}")))?;
    target.require_live().map_err(|e| Err(format!("{e:#}")))?;
    Ok(target)
}

/// Decides what has to be done for `request`. Nothing is changed.
#[must_use]
pub fn plan(request: &Request) -> ServicePlan {
    let mut plan = ServicePlan::default();
    let mut wanted: Vec<(&String, &HomeService)> = request
        .services
        .iter()
        .filter(|(name, _)| (request.touches)(name))
        .collect();
    wanted.sort_by_key(|(name, _)| *name);
    let own: Vec<(&String, &ServiceEntry)> = request
        .record
        .services
        .iter()
        .filter(|(_, entry)| {
            entry.by == request.file && (request.touches)(&entry.name)
        })
        .collect();
    if wanted.is_empty() && own.is_empty() {
        return plan;
    }
    let found = target().and_then(|target| {
        look(request, &wanted, &own, &target)
            .map(|steps| (target, steps))
            .map_err(|e| Err(format!("{e:#}")))
    });
    match found {
        Ok((target, (wanted_steps, gone))) => {
            for (step, (name, service)) in wanted_steps.iter().zip(&wanted) {
                if let Some(key) = &step.entry.file {
                    let want = service
                        .file(&target, &step.unit.name, request.home)
                        .map_err(|e| {
                            format!(
                                "The service '{name}' stays as it is: {e:#}"
                            )
                        });
                    plan.files.insert(key.clone(), want);
                }
            }
            plan.target = Some(target);
            plan.wanted = wanted_steps;
            plan.gone = gone;
        }
        Err(why) => {
            plan.held
                .extend(own.iter().filter_map(|(_, entry)| entry.file.clone()));
            let say = |why| {
                format!("The services of `services` stay as they are: {why}")
            };
            match why {
                Ok(why) => plan.warnings.push(say(why)),
                Err(why) => plan.problems.push(say(why))
            }
        }
    }
    plan
}

/// The declared services and those that go, as they are now.
fn look(
    request: &Request,
    wanted: &[(&String, &HomeService)],
    own: &[(&String, &ServiceEntry)],
    target: &Target
) -> Result<(Vec<Step>, Vec<Step>)> {
    let mut units = Vec::new();
    for (name, service) in wanted {
        units.push(if service.run.is_some() {
            Unit {
                name: service::unit_name(
                    target.manager(),
                    &format!("zoi-home-{}", stem(name))
                ),
                generated: true
            }
        } else {
            service::find(target, name)?.unwrap_or_else(|| Unit {
                name: service::unit_name(target.manager(), name),
                generated: false
            })
        });
    }
    let declared = units.len();
    let going: Vec<_> = own
        .iter()
        .filter(|(unit, _)| !units.iter().any(|other| other.name == **unit))
        .collect();
    units.extend(going.iter().map(|(unit, entry)| Unit {
        name: (*unit).clone(),
        generated: entry.file.is_some()
    }));
    let mut statuses = service::statuses(target, &units)?.into_iter();
    let mut steps = Vec::new();
    for (index, unit) in units.into_iter().enumerate() {
        let status = statuses.next().unwrap_or_default();
        let path = service::generated_path(target, &unit.name)?;
        let key = key_of(request.home, &path);
        let known = request.record.services.get(&unit.name);
        let entry = match (wanted.get(index), known) {
            (Some((name, service)), known) => ServiceEntry {
                name: (*name).clone(),
                enabled: service.is_enabled(),
                was_enabled: known.map_or_else(
                    || !unit.generated && status.enabled == AtBoot::Enabled,
                    |entry| entry.was_enabled
                ),
                file: unit.generated.then(|| key.clone()),
                by: request.file.to_path_buf()
            },
            (None, Some(entry)) => entry.clone(),
            (None, None) => continue
        };
        steps.push(Step {
            unit,
            key,
            entry,
            is_known: status.loaded,
            at_login: status.enabled,
            state: status.state
        });
    }
    let gone = steps.split_off(declared.min(steps.len()));
    Ok((steps, gone))
}

impl Step {
    /// What is done with it when it is declared; `is_new` says that its file
    /// is written.
    fn wanted(&self, is_new: bool) -> Option<Do> {
        let is_enabled = self.at_login == AtBoot::Enabled
            // It never is, and this is all there is to it.
            || (self.at_login == AtBoot::OnDemand
                && self.state == State::Running);
        if !self.entry.enabled {
            return is_enabled.then_some(Do::Disable);
        }
        // launchd counts what it was not told about as enabled.
        if !is_enabled || (is_new && !self.is_known) {
            Some(Do::Enable)
        } else if self.state == State::Failed {
            Some(Do::Retry)
        } else {
            is_new.then_some(Do::Restart)
        }
    }

    /// What is done with it when it is not declared any more: it is as it
    /// was before, unless the user changed that since.
    fn gone(&self) -> Option<Do> {
        let is_enabled = self.at_login == AtBoot::Enabled;
        if self.entry.file.is_some() {
            let runs = matches!(
                self.state,
                State::Running | State::Starting | State::Failed
            );
            return (is_enabled || runs).then_some(Do::Disable);
        }
        match (self.entry.enabled, self.entry.was_enabled) {
            (true, false) if is_enabled => Some(Do::Disable),
            (false, true) if self.at_login == AtBoot::Disabled => {
                Some(Do::Enable)
            }
            _ => None
        }
    }

    /// It with what is done, for a person.
    fn described(&self, what: Do) -> Change {
        let unit = &self.unit.name;
        Change::update(&match what {
            Do::Enable => format!("enable and start {unit}"),
            Do::Retry => format!("start {unit}, which failed"),
            Do::Restart => format!("restart {unit} if it runs"),
            Do::Disable => format!("disable and stop {unit}")
        })
    }
}

/// Tells the manager to do `action` with `unit`.
fn perform(target: &Target, unit: &Unit, action: Action) -> Result<()> {
    let services = Services {
        units: vec![unit.clone()],
        manifest: None
    };
    service::perform(target, &[services], action)
}

/// Disables and stops `unit`, and leaves its file, which is at `path`, when
/// that is a link: systemd removes such a one.
fn disable(target: &Target, unit: &Unit, path: &Path) -> Result<()> {
    let link = fs::read_link(path).ok();
    let done = perform(target, unit, Action::Disable);
    #[cfg(unix)]
    if let Some(to) = link
        && path.symlink_metadata().is_err()
    {
        std::os::unix::fs::symlink(to, path)
            .map_err(|e| anyhow!("linking {} again: {e}", path.display()))?;
    }
    #[cfg(not(unix))]
    drop(link);
    done
}

impl ServicePlan {
    /// What it does, for a person, when `files` is carried out.
    #[must_use]
    pub fn changes(&self, files: &FilePlan) -> Vec<Change> {
        let gone = self
            .gone
            .iter()
            .filter_map(|step| Some(step.described(step.gone()?)));
        let wanted = self.wanted.iter().filter_map(|step| {
            let is_new = files.writes(&step.key);
            Some(step.described(self.action(step, is_new)?))
        });
        gone.chain(wanted).collect()
    }

    /// What is done with the declared `step`: nothing when what it runs is
    /// not known.
    fn action(&self, step: &Step, is_new: bool) -> Option<Do> {
        let has_no_file = self.files.get(&step.key).is_some_and(Result::is_err);
        if has_no_file {
            return None;
        }
        step.wanted(is_new)
    }

    /// Whether `key` is the file of a service this is about.
    #[must_use]
    pub fn has_file(&self, key: &str) -> bool {
        self.files.contains_key(key)
            || self
                .gone
                .iter()
                .any(|step| step.entry.file.as_deref() == Some(key))
    }

    /// The names of the declared services nothing brings yet: neither is
    /// there a file, nor does `files` write one.
    #[must_use]
    pub fn missing(&self, files: &FilePlan) -> Vec<&str> {
        self.wanted
            .iter()
            .filter(|step| {
                step.entry.enabled
                    && !step.is_known
                    && !step.unit.generated
                    && !files.writes(&step.key)
            })
            .map(|step| step.entry.name.as_str())
            .collect()
    }

    /// Puts what may be Zoi's doing once this was carried out, or was
    /// interrupted, into `record`.
    pub fn announce(&self, record: &mut Record) {
        for step in &self.wanted {
            record
                .services
                .insert(step.unit.name.clone(), step.entry.clone());
        }
    }

    /// Stops the services that go, before their files do, and says so in
    /// `record`. The file of one that cannot be stopped stays in `files`.
    /// Returns what failed.
    pub fn stop(
        &self,
        home: &Path,
        files: &mut FilePlan,
        record: &mut Record
    ) -> Vec<String> {
        let Some(target) = &self.target else {
            return Vec::new();
        };
        let mut problems = Vec::new();
        for step in &self.gone {
            let done = match step.gone() {
                Some(Do::Disable) => {
                    disable(target, &step.unit, &home.join(&step.key))
                }
                Some(_) => perform(target, &step.unit, Action::Enable),
                None => Ok(())
            };
            if let Err(e) = done {
                files.hold(&step.key);
                problems.push(format!(
                    "The service {} stays: {e:#}",
                    step.unit.name
                ));
            } else {
                record.services.remove(&step.unit.name);
            }
        }
        problems
    }

    /// Starts the declared services, now that `files` is carried out, and
    /// stops those that are declared so. Returns what failed: that is tried
    /// again by the next apply.
    pub fn start(
        &self,
        home: &Path,
        files: &FilePlan,
        record: &mut Record
    ) -> Vec<String> {
        let Some(target) = &self.target else {
            return Vec::new();
        };
        let mut problems = Vec::new();
        let is_changed = |step: &Step| {
            Path::new(&step.key)
                .parent()
                .is_some_and(|dir| files.changes_in(dir))
        };
        if self.gone.iter().chain(&self.wanted).any(is_changed)
            && let Err(e) = service::reload(target)
        {
            problems.push(format!("Services: {e:#}"));
        }
        for step in &self.wanted {
            let Some(what) = self.action(step, files.writes(&step.key)) else {
                continue;
            };
            let done = match what {
                Do::Enable | Do::Retry => enable(target, step, record),
                Do::Restart => service::try_restart(
                    target,
                    std::slice::from_ref(&step.unit)
                ),
                Do::Disable => {
                    disable(target, &step.unit, &home.join(&step.key))
                }
            };
            if let Err(e) = done {
                problems
                    .push(format!("The service '{}': {e:#}", step.entry.name));
            }
        }
        problems
    }
}

/// Enables and starts the service of `step`. A package may have brought it
/// only now, and as a timer or socket: `record` gets its name then.
fn enable(target: &Target, step: &Step, record: &mut Record) -> Result<()> {
    if step.unit.generated || step.is_known {
        return perform(target, &step.unit, Action::Enable);
    }
    let Some(unit) = service::find(target, &step.entry.name)? else {
        bail!(
            "there is none of this name: no installed package has it, and no \
             file in `dotfiles`"
        );
    };
    if unit != step.unit
        && let Some(entry) = record.services.remove(&step.unit.name)
    {
        record.services.insert(unit.name.clone(), entry);
    }
    perform(target, &unit, Action::Enable)
}

/// What services mean, and what is wrong with them.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::home::parse_home_lua_at;

    #[test]
    fn mistakes_are_named() {
        for (entry, said) in [
            ("a = {}", "needs `enable`"),
            ("a = true", "table"),
            ("a = { run = '' }", "run"),
            ("a = { enable = true, env = { A = '1' } }", "only `enable`"),
            ("a = { run = 'x', restart = true }", "restart"),
            ("['a.timer'] = { run = 'x' }", "timer"),
            ("['../a'] = { enable = true }", "'../a'"),
            ("a = { run = 'x', env = { ['A B'] = '1' } }", "'A B'"),
            ("a = { run = 'x\\ny' }", "single line"),
            (
                "a = { run = 'x' }, ['a.service'] = { enable = true }",
                "same service"
            )
        ] {
            let text = format!("services({{ {entry} }})");
            let error = parse_home_lua_at(&text, Path::new("/x/home.lua"))
                .expect_err(entry);
            let error = format!("{error:#}");
            assert!(error.contains(said), "{entry}: {error}");
        }
    }

    #[test]
    fn a_command_finds_its_program_and_the_home() {
        let home = Path::new("/home/alex");
        for (text, filled) in [
            ("~/bin/a --in=~/x ~/y a~/z", {
                "/home/alex/bin/a --in=/home/alex/x /home/alex/y a~/z"
            }),
            ("~", "/home/alex"),
            ("~alex/x", "~alex/x")
        ] {
            assert_eq!(with_home(text, home), filled);
        }
        let dir = tempfile::tempdir().expect("temp dir");
        fs::write(dir.path().join("sh"), "").expect("write");
        let own =
            |program: &str| dir.path().join(program).display().to_string();
        let run = |command: &str| with_program(command, dir.path());
        assert_eq!(run("sh -c x"), format!("{} -c x", own("sh")));
        assert_eq!(run("not-there-yet"), own("not-there-yet"));
        assert_eq!(run("/opt/x y"), "/opt/x y");
        fs::remove_file(dir.path().join("sh")).expect("rm");
        #[cfg(unix)]
        assert_eq!(run("sh -c x"), "sh -c x");
    }

    /// A step in this state, for an entry that enables (`on`) it.
    fn step(on: bool, was: bool, at_login: AtBoot, state: State) -> Step {
        Step {
            unit: Unit {
                name: "a.service".into(),
                generated: false
            },
            key: ".config/systemd/user/a.service".into(),
            entry: ServiceEntry {
                name: "a".into(),
                enabled: on,
                was_enabled: was,
                file: None,
                by: "/x/home.lua".into()
            },
            is_known: true,
            at_login,
            state
        }
    }

    #[test]
    fn a_service_goes_back_to_what_it_was() {
        use AtBoot::{Disabled, Enabled};
        use State::{Running, Stopped};
        let gone = |on, was, now| step(on, was, now, Running).gone();
        assert_eq!(gone(true, false, Enabled), Some(Do::Disable));
        assert_eq!(gone(true, true, Enabled), None);
        // The user changed it since.
        assert_eq!(gone(true, false, Disabled), None);
        assert_eq!(gone(false, true, Enabled), None);
        assert_eq!(gone(false, true, Disabled), Some(Do::Enable));

        let wanted =
            |on, now, state, is_new| step(on, false, now, state).wanted(is_new);
        assert_eq!(wanted(true, Disabled, Stopped, false), Some(Do::Enable));
        assert_eq!(wanted(true, Enabled, Stopped, false), None);
        assert_eq!(wanted(true, Enabled, Running, true), Some(Do::Restart));
        assert_eq!(
            wanted(true, Enabled, State::Failed, false),
            Some(Do::Retry)
        );
        assert_eq!(wanted(false, Enabled, Running, false), Some(Do::Disable));
        assert_eq!(wanted(false, Disabled, Stopped, false), None);
    }
}
