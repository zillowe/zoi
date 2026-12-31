//! What Zoi would ask before it goes on, so that the person sees it first.
//!
//! The window answers Zoi's questions with `--yes`, which does not accept
//! packages with known security problems. So Zoi's own plan of a change is
//! looked at before the change ([`of_plan`]), and Zoi is told which of them
//! the person read of. Root has its own lists of software, which can know
//! more: Zoi refuses then, and says what it is ([`of_refusal`]). What a
//! recipe says is only printed, so that is watched ([`Watch`]).

use std::sync::{Mutex, PoisonError};

use serde_json::Value;
use zoi_core::progress::{Code, Details, Event, KnownProblem, Phase};
use zoi_core::types::{Advisory, InstallManifest, Scope, Severity};
use zoi_core::version::{
    FullVersion, split_epoch, split_revision, version_in_range
};

use crate::model::{Action, Returning, Task};
use crate::process::{Cancelled, Said};

/// What the notices of a recipe begin with. A question follows that `--yes`
/// answers.
const NOTICES: &str = "Important Updates:";

/// Something Zoi wants an answer to: nothing was changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asked {
    /// What it is about, in a sentence.
    pub about: String,
    /// What there is to know, a line each.
    pub lines: Vec<String>,
    /// The IDs of the known security problems among them.
    pub advisories: Vec<String>
}

impl std::fmt::Display for Asked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.about)
    }
}

impl std::error::Error for Asked {}

impl Asked {
    /// A warning that says `lines`, some of them of `advisories`.
    fn warning(lines: Vec<String>, advisories: Vec<String>) -> Self {
        Self {
            about: "Zoi knows of something you should read before it goes on. \
                    Nothing has been changed yet."
                .to_string(),
            lines,
            advisories
        }
    }
}

/// The arguments that print what `action` would do, for one that may be
/// asked about.
#[must_use]
pub fn plan_arguments(action: &Action) -> Option<Vec<String>> {
    let planned = match action {
        Action::Install { source, scope, .. } => Action::Install {
            source: source.clone(),
            scope: *scope,
            declare: false
        },
        Action::Several {
            sources,
            scope,
            removes: false,
            ..
        } => Action::Several {
            sources: sources.clone(),
            scope: *scope,
            removes: false,
            declare: false
        },
        // What is only downloaded is asked about when it is installed.
        Action::Update {
            download: false, ..
        } => action.clone(),
        // Installed again.
        Action::Run(Task { args, .. })
            if args.first().is_some_and(|arg| arg == "install") =>
        {
            action.clone()
        }
        _ => return None
    };
    let mut args = planned.arguments(true);
    args.extend(["--dry-run", "--plan-json"].map(String::from));
    Some(args)
}

/// What Zoi would ask about `action`, whose plan is in `printed`.
#[must_use]
pub fn of_plan(action: &Action, printed: &[String]) -> Option<Asked> {
    // Without a plan there is nothing to do.
    let plan = read_plan(printed)?;
    // Zoi shows a recipe's notices for these only.
    let notices = !matches!(action, Action::Update { sources, .. }
        if sources.is_empty());
    let refused = is_refused();
    let installed =
        zoi_resolver::local::get_installed_packages().unwrap_or_default();
    let mut lines = Vec::new();
    let mut advisories = Vec::new();
    for package in packages(&plan) {
        // A registry that cannot be read is one Zoi does not ask about.
        let indexed = zoi_db::get_indexed_package(
            &package.registry,
            &package.repo,
            &package.name
        )
        .ok()
        .flatten();
        if !refused {
            let epoch = indexed.as_ref().map_or(0, |p| p.epoch);
            let mut known = package.advisories();
            // An update does not bring those, and may be on the way to the
            // version without them.
            known.retain(|advisory| {
                !package.has_already(advisory, action.scope(), &installed)
            });
            for problem in package.problems(epoch, &known) {
                lines.push(told(&package.name, &problem));
                advisories.push(problem.id);
            }
        }
        if notices {
            lines.extend(
                indexed.and_then(|p| p.updates).into_iter().flatten().map(
                    |notice| format!("{}: {}", package.name, notice.message)
                )
            );
        }
    }
    (!lines.is_empty()).then(|| Asked::warning(lines, advisories))
}

/// Whether the policy of this computer has Zoi refuse packages with known
/// security problems: there is no going on then.
fn is_refused() -> bool {
    zoi_core::config::read_config()
        .is_ok_and(|c| c.policy.advisory_enforcement_unoverridable)
}

/// What Zoi wants an answer to, when it ended with `error` for that.
#[must_use]
pub fn of_refusal(error: &anyhow::Error) -> Option<Asked> {
    if Code::of(error) != Some(Code::Vulnerable) || is_refused() {
        return None;
    }
    let problems = Details::of(error).advisories;
    let lines: Vec<String> = problems
        .iter()
        .map(|problem| {
            let name = parts(&problem.package).map_or_else(
                || problem.package.clone(),
                |(_, _, name, _)| name.to_string()
            );
            told(&name, problem)
        })
        .collect();
    let ids = problems.into_iter().map(|problem| problem.id).collect();
    (!lines.is_empty()).then(|| Asked::warning(lines, ids))
}

/// The security problem `problem` of the package people know as `name`, in a
/// sentence.
fn told(name: &str, problem: &KnownProblem) -> String {
    let fixed = problem.fixed_in.as_ref().map_or_else(
        || "There is no fixed version yet.".to_string(),
        |version| format!("Fixed in {version}.")
    );
    format!(
        "{name} {} has a known security problem: {} ({}, {}). {fixed}",
        problem.version, problem.summary, problem.id, problem.severity
    )
}

/// The plan in the lines Zoi printed, among anything else it said.
pub(crate) fn read_plan(printed: &[String]) -> Option<Value> {
    let start = printed.iter().position(|line| line.starts_with('{'))?;
    let text = printed.get(start..)?.join("\n");
    serde_json::Deserializer::from_str(&text)
        .into_iter::<Value>()
        .next()?
        .ok()
}

/// A package a plan installs.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Planned {
    /// Its registry.
    registry: String,
    /// Its repository there.
    repo: String,
    /// Its name.
    name: String,
    /// Which part of it, if only one.
    sub: Option<String>,
    /// The version.
    version: String,
    /// The version's build.
    revision: String
}

/// The packages `plan` installs: those of an install, or of an update with
/// what comes with it.
fn packages(plan: &Value) -> Vec<Planned> {
    let list = |name: &str| {
        plan.get(name)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
    };
    let mut found: Vec<Planned> = list("packages")
        .chain(plan.get("package"))
        .chain(list("new_dependencies"))
        .filter_map(Planned::read)
        .collect();
    found.extend(list("plans").flat_map(packages));
    found
}

/// The registry, the repository, the name and the sub-package in `source`
/// (`#zoidberg@core/gcc:libs`).
#[must_use]
pub fn parts(source: &str) -> Option<(&str, &str, &str, Option<&str>)> {
    let (registry, path) = source.strip_prefix('#')?.split_once('@')?;
    let (repo, name) = path.rsplit_once('/')?;
    let (name, sub) = name
        .split_once(':')
        .map_or((name, None), |(name, sub)| (name, Some(sub)));
    Some((registry, repo, name, sub))
}

/// The known security problems of the build `build` (`1.4.5-1`) of the package
/// `source`, a sentence each.
#[must_use]
pub fn known_problems(source: &str, build: &str) -> Vec<String> {
    let Some((epoch, package)) = Planned::of(source, build) else {
        return Vec::new();
    };
    package
        .problems(epoch, &package.advisories())
        .iter()
        .map(|problem| told(&package.name, problem))
        .collect()
}

/// The known security problems that come back with `builds`, a sentence
/// each: those that what is installed now does not have.
#[must_use]
pub fn problems_brought_back(builds: &[Returning]) -> Vec<String> {
    returning(
        builds,
        &zoi_resolver::local::get_installed_packages().unwrap_or_default()
    )
}

/// The known security problems of `builds` that `installed` does not have, a
/// sentence each.
fn returning(
    builds: &[Returning],
    installed: &[InstallManifest]
) -> Vec<String> {
    let mut lines = Vec::new();
    for back in builds {
        let Some((epoch, package)) = Planned::of(&back.source, &back.build)
        else {
            continue;
        };
        let mut advisories = package.advisories();
        advisories.retain(|advisory| {
            !package.has_already(advisory, back.scope, installed)
        });
        for problem in package.problems(epoch, &advisories) {
            let line = told(&package.name, &problem);
            // Two parts of a package have the same ones.
            if !lines.contains(&line) {
                lines.push(line);
            }
        }
    }
    lines
}

impl Planned {
    /// The build `build` (`1.4.5-1`) of the package `source`, and its epoch.
    fn of(source: &str, build: &str) -> Option<(u32, Self)> {
        let (registry, repo, name, sub) = parts(source)?;
        let (epoch, rest) = split_epoch(build);
        let (version, revision) = split_revision(rest);
        let package = Self {
            registry: registry.to_string(),
            repo: repo.to_string(),
            name: name.to_string(),
            sub: sub.map(str::to_string),
            version: version.to_string(),
            revision: revision.unwrap_or("1").to_string()
        };
        Some((epoch, package))
    }

    /// Reads one of a plan's packages.
    fn read(package: &Value) -> Option<Self> {
        let field = |name: &str| package.get(name).and_then(Value::as_str);
        let (registry, repo, name, sub) =
            match (field("registry"), field("repo"), field("name")) {
                (Some(registry), Some(repo), Some(name)) => {
                    (registry, repo, name, field("sub_package"))
                }
                _ => parts(field("source")?)?
            };
        Some(Self {
            registry: registry.to_string(),
            repo: repo.to_string(),
            name: name.to_string(),
            sub: sub.map(str::to_string),
            version: field("to_version")
                .or_else(|| field("version"))?
                .to_string(),
            revision: field("to_revision")
                .or_else(|| field("revision"))
                .unwrap_or("1")
                .to_string()
        })
    }

    /// Whether the build among `installed` that it takes the place of in
    /// `scope` has the problem `advisory` too.
    fn has_already(
        &self,
        advisory: &Advisory,
        scope: Scope,
        installed: &[InstallManifest]
    ) -> bool {
        installed.iter().any(|old| {
            old.scope == scope
                && old.registry_handle.eq_ignore_ascii_case(&self.registry)
                && old.repo == self.repo
                && old.name == self.name
                // One from before it was split has all of it.
                && (old.sub_package == self.sub || old.sub_package.is_none())
                && version_in_range(
                    &advisory.affected_range,
                    FullVersion::new(old.epoch, &old.version, &old.revision)
                ) == Some(true)
        })
    }

    /// What its registry knows of security problems in any version of it.
    fn advisories(&self) -> Vec<Advisory> {
        // Opening a database that does not exist would create an empty one.
        if !zoi_db::get_db_path(&self.registry).is_ok_and(|p| p.is_file()) {
            return Vec::new();
        }
        zoi_db::get_advisories_for_package_in_repo(
            &self.registry,
            Some(&self.repo),
            &self.name,
            self.sub.as_deref()
        )
        .unwrap_or_default()
    }

    /// Those of `advisories` that are about this version.
    fn problems(
        &self,
        epoch: u32,
        advisories: &[Advisory]
    ) -> Vec<KnownProblem> {
        let version = FullVersion::new(epoch, &self.version, &self.revision);
        advisories
            .iter()
            .filter(|advisory| {
                version_in_range(&advisory.affected_range, version)
                    == Some(true)
            })
            .map(|advisory| KnownProblem {
                id: advisory.id.clone(),
                package: self.name.clone(),
                version: self.version.clone(),
                severity: match advisory.severity {
                    Severity::Low => "low",
                    Severity::Medium => "medium",
                    Severity::High => "high",
                    Severity::Critical => "critical"
                }
                .to_string(),
                summary: advisory.summary.clone(),
                fixed_in: advisory.fixed_in.clone()
            })
            .collect()
    }
}

/// What a [`Watch`] is hearing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Hearing {
    /// Nothing that matters.
    #[default]
    Nothing,
    /// A warning, which `--yes` accepts.
    Warning,
    /// A warning, after which Zoi was to be stopped.
    Stopped
}

/// What a [`Watch`] knows.
#[derive(Debug, Default)]
struct Heard {
    /// What it is hearing.
    hearing: Hearing,
    /// What was said about it.
    lines: Vec<String>
}

/// Listens to Zoi for something nobody was shown.
#[derive(Debug, Default)]
pub struct Watch(Mutex<Heard>);

impl Watch {
    /// Takes in what Zoi says. Returns whether Zoi is to be stopped: it
    /// warned of something, and goes on.
    pub fn hear(&self, said: &Said) -> bool {
        let mut heard = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let goes_on = match said {
            Said::Line(line) => {
                let line = line.trim();
                if line.contains(NOTICES) {
                    heard.hearing = Hearing::Warning;
                    return false;
                }
                line.starts_with("::")
            }
            Said::Progress(line) => matches!(
                line.event,
                Event::Phase {
                    phase: Phase::Download | Phase::Verify | Phase::Change,
                    ..
                }
            ),
            Said::GoesOn | Said::Ask(_) => false
        };
        match (heard.hearing, said) {
            (Hearing::Warning, _) if goes_on => {
                heard.hearing = Hearing::Stopped;
                return true;
            }
            (Hearing::Warning, Said::Line(line)) => {
                heard.lines.push(line.trim().to_string());
            }
            _ => {}
        }
        false
    }

    /// What Zoi asked, when that is why it ended with `error`.
    #[must_use]
    pub fn asked(&self, error: &anyhow::Error) -> Option<Asked> {
        let heard = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        (heard.hearing == Hearing::Stopped && error.is::<Cancelled>())
            .then(|| Asked::warning(heard.lines.clone(), Vec::new()))
    }
}

#[cfg(test)]
mod tests {
    use anyhow::anyhow;
    use serde_json::json;
    use zoi_core::progress::Line;

    use super::*;

    /// A plan's text as the lines it is printed in, after something else.
    fn printed(plan: &Value) -> Vec<String> {
        let text = format!(
            "Checking {{things}}...\n{}",
            serde_json::to_string_pretty(plan).expect("JSON")
        );
        text.lines().map(str::to_string).collect()
    }

    /// What `plan` installs, each as `registry repo name sub version
    /// revision`.
    fn installed_by(plan: &Value) -> Vec<String> {
        let plan = read_plan(&printed(plan)).expect("a plan");
        packages(&plan)
            .into_iter()
            .map(|p| {
                let sub = p.sub.unwrap_or_else(|| "-".to_string());
                [p.registry, p.repo, p.name, sub, p.version, p.revision]
                    .join(" ")
            })
            .collect()
    }

    #[test]
    fn every_kind_of_plan_is_read() {
        let install = json!({"packages": [{
            "source": "#z@main/kate", "registry": "z", "repo": "main",
            "name": "kate", "sub_package": null, "version": "26.4",
            "revision": "2"
        }]});
        assert_eq!(installed_by(&install), ["z main kate - 26.4 2"]);
        let all = json!({
            "packages": [{"source": "#z@core/gcc:libs", "name": "gcc",
                "from_version": "16.2", "to_version": "16.3",
                "to_revision": "1"}],
            "new_dependencies": [{"source": "#z@core/isl", "version": "0.27",
                "revision": "3"}]
        });
        assert_eq!(
            installed_by(&all),
            ["z core gcc libs 16.3 1", "z core isl - 0.27 3"]
        );
        let one = json!({
            "package": {"name": "kate", "sub_package": null, "registry": "z",
                "repo": "main", "to_version": "26.8", "to_revision": "1"},
            "new_dependencies": []
        });
        assert_eq!(installed_by(&one), ["z main kate - 26.8 1"]);
        assert_eq!(
            installed_by(&json!({"plans": [one, {"package": null}]})),
            ["z main kate - 26.8 1"]
        );
        assert!(read_plan(&["Nothing to do.".to_string()]).is_none());
    }

    #[test]
    fn only_problems_of_this_version_are_told() {
        let advisory = |id: &str, range: &str| Advisory {
            id: id.to_string(),
            package: "curl".to_string(),
            sub_package: None,
            summary: "Reads too much".to_string(),
            severity: Severity::High,
            cvss: None,
            affected_range: range.to_string(),
            fixed_in: Some("8.9".to_string()),
            description: String::new(),
            references: None
        };
        let curl = Planned {
            registry: "z".to_string(),
            repo: "core".to_string(),
            name: "curl".to_string(),
            sub: None,
            version: "8.8".to_string(),
            revision: "1".to_string()
        };
        let known = [advisory("ZSA-1", "<8.9"), advisory("ZSA-2", "<8.0")];
        let problems = curl.problems(0, &known);
        let lines: Vec<String> = problems
            .iter()
            .map(|problem| told("curl", problem))
            .collect();
        assert_eq!(
            lines,
            [
                "curl 8.8 has a known security problem: Reads too much \
                 (ZSA-1, high). Fixed in 8.9."
            ]
        );

        // One that is there already does not come with an update.
        let old: InstallManifest = serde_json::from_value(json!({
            "registry_handle": "z", "repo": "core", "name": "curl",
            "version": "8.7", "scope": "system", "reason": "Direct",
            "package_type": "package", "bins": null
        }))
        .expect("a manifest");
        let [first, _] = &known;
        let old = std::slice::from_ref(&old);
        assert!(curl.has_already(first, Scope::System, old));
        assert!(!curl.has_already(first, Scope::User, old));
        assert!(!curl.has_already(first, Scope::System, &[]));
    }

    #[test]
    fn a_refusal_of_zoi_is_a_question() {
        let problem = KnownProblem {
            id: "ZSA-7".to_string(),
            package: "#z@core/curl".to_string(),
            version: "8.8-1".to_string(),
            severity: "low".to_string(),
            summary: "Reads too much".to_string(),
            fixed_in: None
        };
        let details = Details {
            advisories: vec![problem],
            ..Details::default()
        };
        let error =
            Code::Vulnerable.mark_with(anyhow!("refused"), details.clone());
        let asked = of_refusal(&error).expect("a question");
        assert_eq!(asked.advisories, ["ZSA-7"]);
        assert_eq!(
            asked.lines,
            ["curl 8.8-1 has a known security problem: Reads too much \
              (ZSA-7, low). There is no fixed version yet."]
        );
        let other = Code::Busy.mark_with(anyhow!("busy"), details);
        assert_eq!(of_refusal(&other), None);
    }

    #[test]
    fn a_plan_is_asked_for_before_packages_are_installed() {
        let install = Action::Install {
            source: "#z@main/kate".to_string(),
            scope: Scope::System,
            declare: true
        };
        assert_eq!(
            plan_arguments(&install).expect("a plan").join(" "),
            "--yes install --scope system #z@main/kate --dry-run --plan-json"
        );
        let remove = Action::Remove {
            source: "#z@main/kate".to_string(),
            scope: Scope::System,
            declare: false
        };
        assert_eq!(plan_arguments(&remove), None);
    }

    /// Whether `watch` stops Zoi when it says `text`.
    fn hears(watch: &Watch, text: &str) -> bool {
        watch.hear(&Said::Line(text.to_string()))
    }

    #[test]
    fn a_warning_nobody_saw_stops_zoi() {
        let watch = Watch::default();
        assert!(!hears(&watch, ":: Resolving"));
        assert!(!hears(&watch, "SECURITY WARNING"));
        assert!(!hears(&watch, ":: These were accepted."));
        assert!(!hears(&watch, "Important Updates:"));
        assert!(!hears(&watch, "[NOTE] Move your settings"));
        assert!(hears(&watch, ":: Downloading"));
        assert!(!hears(&watch, ":: Downloading"), "it is told once");
        let asked = watch.asked(&Cancelled.into()).expect("it asked");
        assert_eq!(asked.lines, ["[NOTE] Move your settings"]);
        assert_eq!(watch.asked(&anyhow!("the disk is full")), None);

        let watch = Watch::default();
        let change = Line::parse(
            r#"{"event":"phase","phase":"change","cancel":"undo"}"#
        )
        .expect("a line");
        assert!(!watch.hear(&Said::Progress(change.clone())));
        assert!(!hears(&watch, "Important Updates:"));
        assert!(watch.hear(&Said::Progress(change)));
        assert_eq!(Watch::default().asked(&Cancelled.into()), None);
    }

    /// `core/tool` as it is installed at `version`.
    fn tool(version: &str) -> InstallManifest {
        serde_json::from_value(json!({
            "name": "tool", "version": version, "revision": "1",
            "repo": "core", "repo_type": "official",
            "registry_handle": "undo-reg", "package_type": "package",
            "description": "", "reason": "Direct", "scope": "user",
            "bins": null, "conflicts": null, "replaces": null,
            "provides": null, "backup": null, "installed_dependencies": [],
            "chosen_options": [], "chosen_optionals": [],
            "install_method": null, "service": null, "installed_files": []
        }))
        .expect("a manifest")
    }

    #[test]
    fn undoing_names_the_problems_that_come_back() {
        let dir = tempfile::tempdir().expect("a directory");
        let back = |build: &str| {
            [Returning {
                source: "#undo-reg@core/tool".to_string(),
                build: build.to_string(),
                scope: Scope::User
            }]
        };
        zoi_core::utils::set_db_dir_override(Some(dir.path().into()));
        assert_eq!(returning(&back("1.0-1"), &[]), [] as [String; 0]);
        assert!(!dir.path().join("undo-reg.db").exists(), "it only reads");

        let advisory = Advisory {
            id: "ZSA-2026-7".to_string(),
            package: "tool".to_string(),
            sub_package: None,
            summary: "A bug".to_string(),
            severity: Severity::High,
            cvss: None,
            affected_range: "<2.0".to_string(),
            fixed_in: Some("2.0".to_string()),
            description: String::new(),
            references: None
        };
        let conn = zoi_db::open_connection("undo-reg").expect("a database");
        zoi_db::update_advisory(&conn, &advisory, "core", "undo-reg")
            .expect("an advisory");
        let twice = [back("1.0-1"), back("1.0-1")].concat();
        let lines = returning(&twice, &[tool("2.0")]);
        let fixed = returning(&back("2.0-1"), &[tool("2.1")]);
        let had = returning(&back("1.0-1"), &[tool("1.1")]);
        zoi_core::utils::set_db_dir_override(None);

        assert_eq!(
            lines,
            ["tool 1.0 has a known security problem: A bug (ZSA-2026-7, \
              high). Fixed in 2.0."]
        );
        assert!(fixed.is_empty(), "2.0 is not affected: {fixed:?}");
        assert!(had.is_empty(), "1.1 has it too: {had:?}");
    }
}
