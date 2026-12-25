//! What Zoi would ask before it goes on, so that the person sees it first.
//!
//! The window answers Zoi's questions with `--yes`, and that also accepts
//! packages with known security problems. So Zoi's own plan of a change is
//! looked at before the change ([`of_plan`]), and what Zoi says while it
//! works is watched ([`Watch`]): root has its own lists of software, which
//! can know more.

use std::sync::{Mutex, PoisonError};

use serde_json::Value;
use zoi_core::progress::{Event, Phase};
use zoi_core::types::{Advisory, Severity};
use zoi_core::version::{
    FullVersion, split_epoch, split_revision, version_in_range
};

use crate::model::{Action, Task};
use crate::zoi::{Cancelled, Said};

/// What Zoi's messages begin with when a question follows that `--yes`
/// answers.
const WARNINGS: [&str; 2] = ["SECURITY WARNING", "Important Updates:"];

/// What the list of an extension's changes begins with.
const EXTENSION: &str = "This extension makes these changes:";

/// Something Zoi wants an answer to: nothing was changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asked {
    /// What it is about, in a sentence.
    pub about: String,
    /// What there is to know, a line each.
    pub lines: Vec<String>,
    /// Whether going on can do harm.
    pub risky: bool
}

impl std::fmt::Display for Asked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.about)
    }
}

impl std::error::Error for Asked {}

impl Asked {
    /// A warning that says `lines`.
    fn warning(lines: Vec<String>) -> Self {
        Self {
            about: "Zoi knows of something you should read before it goes on. \
                    Nothing has been changed yet."
                .to_string(),
            lines,
            risky: true
        }
    }
}

/// Whether Zoi lists what `action` does and asks, which it cannot without a
/// terminal: it is run without `--yes` first, for that list.
#[must_use]
pub fn is_listed_by_zoi(action: &Action) -> bool {
    matches!(action, Action::Run(Task { args, .. })
        if args.starts_with(&["extension", "add"].map(String::from)))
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
        Action::Update { .. } => action.clone(),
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
    let notices = !matches!(action, Action::Update { source: None, .. });
    // Zoi refuses then, and says so: there is no going on.
    let refused = zoi_core::config::read_config()
        .is_ok_and(|c| c.policy.advisory_enforcement_unoverridable);
    let lines: Vec<String> = packages(&plan)
        .iter()
        .flat_map(|package| package.warnings(!refused, notices))
        .collect();
    (!lines.is_empty()).then(|| Asked::warning(lines))
}

/// The plan in the lines Zoi printed, among anything else it said.
fn read_plan(printed: &[String]) -> Option<Value> {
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
    let Some((registry, repo, name, sub)) = parts(source) else {
        return Vec::new();
    };
    let (epoch, rest) = split_epoch(build);
    let (version, revision) = split_revision(rest);
    let package = Planned {
        registry: registry.to_string(),
        repo: repo.to_string(),
        name: name.to_string(),
        sub: sub.map(str::to_string),
        version: version.to_string(),
        revision: revision.unwrap_or("1").to_string()
    };
    package.problems(epoch, &package.advisories())
}

impl Planned {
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

    /// What there is to know before it is installed: its known security
    /// problems when `problems`, and what its recipe says when `notices`.
    fn warnings(&self, problems: bool, notices: bool) -> Vec<String> {
        // A registry that cannot be read is one Zoi does not ask about.
        let indexed =
            zoi_db::get_indexed_package(&self.registry, &self.repo, &self.name)
                .ok()
                .flatten();
        let mut lines = Vec::new();
        if problems {
            let epoch = indexed.as_ref().map_or(0, |p| p.epoch);
            lines.extend(self.problems(epoch, &self.advisories()));
        }
        if notices {
            lines.extend(
                indexed
                    .and_then(|p| p.updates)
                    .into_iter()
                    .flatten()
                    .map(|notice| format!("{}: {}", self.name, notice.message))
            );
        }
        lines
    }

    /// What its registry knows of security problems in any version of it.
    fn advisories(&self) -> Vec<Advisory> {
        zoi_db::get_advisories_for_package_in_repo(
            &self.registry,
            Some(&self.repo),
            &self.name,
            self.sub.as_deref()
        )
        .unwrap_or_default()
    }

    /// Those of `advisories` that are about this version.
    fn problems(&self, epoch: u32, advisories: &[Advisory]) -> Vec<String> {
        let version = FullVersion::new(epoch, &self.version, &self.revision);
        advisories
            .iter()
            .filter(|advisory| {
                version_in_range(&advisory.affected_range, version)
                    == Some(true)
            })
            .map(|advisory| {
                let severity = match advisory.severity {
                    Severity::Low => "low",
                    Severity::Medium => "medium",
                    Severity::High => "high",
                    Severity::Critical => "critical"
                };
                let fixed = advisory.fixed_in.as_ref().map_or_else(
                    || "There is no fixed version yet.".to_string(),
                    |version| format!("Fixed in {version}.")
                );
                format!(
                    "{} {} has a known security problem: {} ({}, {severity}). \
                     {fixed}",
                    self.name, self.version, advisory.summary, advisory.id
                )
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
    Stopped,
    /// The changes of an extension.
    Extension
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
                if WARNINGS.iter().any(|w| line.contains(w)) {
                    heard.hearing = Hearing::Warning;
                    return false;
                }
                if line == EXTENSION {
                    heard.hearing = Hearing::Extension;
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
            )
        };
        match (heard.hearing, said) {
            (Hearing::Warning, _) if goes_on => {
                heard.hearing = Hearing::Stopped;
                return true;
            }
            (Hearing::Warning, Said::Line(line)) => {
                heard.lines.push(line.trim().to_string());
            }
            (Hearing::Extension, Said::Line(line)) => {
                if let Some(change) = line.trim().strip_prefix("- ") {
                    heard.lines.push(change.to_string());
                }
            }
            _ => {}
        }
        false
    }

    /// What Zoi asked, when that is why it ended with `error`.
    #[must_use]
    pub fn asked(&self, error: &anyhow::Error) -> Option<Asked> {
        let heard = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        match heard.hearing {
            Hearing::Stopped if error.is::<Cancelled>() => {
                Some(Asked::warning(heard.lines.clone()))
            }
            Hearing::Extension
                if error.to_string().contains("needs a confirmation") =>
            {
                Some(Asked {
                    about: "It would make these changes to Zoi. Only go on if \
                            you trust who made it."
                        .to_string(),
                    lines: heard.lines.clone(),
                    risky: false
                })
            }
            _ => None
        }
    }
}

#[cfg(test)]
mod tests {
    use anyhow::anyhow;
    use serde_json::json;
    use zoi_core::progress::Line;
    use zoi_core::types::Scope;

    use super::*;
    use crate::model::Purpose;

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
        let lines = curl.problems(
            0,
            &[advisory("ZSA-1", "<8.9"), advisory("ZSA-2", "<8.0")]
        );
        assert_eq!(
            lines,
            [
                "curl 8.8 has a known security problem: Reads too much \
                 (ZSA-1, high). Fixed in 8.9."
            ]
        );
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
        assert!(!hears(
            &watch,
            "Package curl v8.8 is known to be vulnerable:"
        ));
        assert!(hears(&watch, ":: Downloading"));
        assert!(!hears(&watch, ":: Downloading"), "it is told once");
        let asked = watch.asked(&Cancelled.into()).expect("it asked");
        assert!(asked.risky);
        assert_eq!(
            asked.lines,
            ["Package curl v8.8 is known to be vulnerable:"]
        );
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

    #[test]
    fn the_changes_of_an_extension_are_shown() {
        let watch = Watch::default();
        for line in [
            "Adding extension: @main/x",
            EXTENSION,
            "  - Adds the registry https://example.org/r.git",
            "They are written out in /tmp/x.pkg.lua"
        ] {
            assert!(!hears(&watch, line));
        }
        let error = anyhow!(
            "Adding an extension needs a confirmation, but there is no \
             terminal to ask on."
        );
        let asked = watch.asked(&error).expect("it asked");
        assert!(!asked.risky);
        assert_eq!(
            asked.lines,
            ["Adds the registry https://example.org/r.git"]
        );
        let task = |args: &[&str]| {
            Action::Run(Task::new("x", args, Scope::User, Purpose::Change))
        };
        assert!(is_listed_by_zoi(&task(&["extension", "add", "@main/x"])));
        assert!(!is_listed_by_zoi(&task(&["extension", "remove", "x"])));
    }
}
