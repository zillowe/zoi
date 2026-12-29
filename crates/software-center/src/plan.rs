//! What a change comes to, by Zoi's own plan of it (`--dry-run
//! --plan-json`), to be read before it is made: what comes or goes with a
//! package, how much that is, the choices its packages leave open, and what
//! Zoi would warn of.

use serde_json::Value;

use crate::asks::{self, Asked};
use crate::model::{Action, Choices};

/// A package that comes, or goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Part {
    /// Its name, with the sub-package if it is one.
    pub name: String,
    /// The version.
    pub version: String
}

/// Something to pick: a dependency.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offer {
    /// What tells Zoi of it.
    pub entry: String,
    /// The package people know it as.
    pub name: String,
    /// What it is for, if its package says so.
    pub about: Option<String>,
    /// Whether it is picked.
    pub picked: bool
}

/// A choice that a package leaves open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    /// What is asked.
    pub question: String,
    /// Whether any number can be picked, not exactly one.
    pub many: bool,
    /// What there is.
    pub options: Vec<Offer>
}

/// What a change comes to.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Planned {
    /// What comes, or goes, besides what was asked for.
    pub others: Vec<Part>,
    /// Bytes to download.
    pub download: u64,
    /// Bytes on disk that are taken, or freed.
    pub disk: u64,
    /// The bytes needed and free where there is not enough space.
    pub short: Option<(u64, u64)>,
    /// What other package managers have to bring.
    pub foreign: Vec<String>,
    /// The choices to make.
    pub choices: Vec<Choice>,
    /// Optional packages.
    pub extras: Vec<Offer>,
    /// The packages that need what is to go: Zoi keeps it for them.
    pub kept_by: Vec<String>,
    /// What Zoi would warn of.
    pub asked: Option<Asked>
}

/// The arguments that print the plan of `action`, for one that is read
/// before it is made.
#[must_use]
pub fn arguments(action: &Action, choices: &Choices) -> Option<Vec<String>> {
    let mut args = choices.arguments();
    let removal = match action {
        Action::Remove { source, scope, .. } => Some(Action::Remove {
            source: source.clone(),
            scope: *scope,
            declare: false
        }),
        Action::Several {
            sources,
            scope,
            removes: true,
            ..
        } => Some(Action::Several {
            sources: sources.clone(),
            scope: *scope,
            removes: true,
            declare: false
        }),
        _ => None
    };
    if let Some(planned) = removal {
        args.extend(planned.arguments(true));
        args.extend(["--dry-run", "--plan-json"].map(String::from));
        return Some(args);
    }
    args.extend(asks::plan_arguments(action)?);
    Some(args)
}

/// The text at `name` in `value`.
fn text(value: &Value, name: &str) -> String {
    value
        .get(name)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

/// The list at `name` in `value`.
fn list<'a>(value: &'a Value, name: &str) -> impl Iterator<Item = &'a Value> {
    value
        .get(name)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
}

/// The name people know the package `source` by (`#z@core/gcc:libs@1`).
fn short(source: &str) -> String {
    let name = source.rsplit('/').next().unwrap_or(source);
    name.split('@').next().unwrap_or(name).to_string()
}

impl Offer {
    /// Reads one of a plan's options or extras.
    fn read(value: &Value) -> Self {
        Self {
            entry: text(value, "entry"),
            name: short(&text(value, "package")),
            about: value
                .get("about")
                .and_then(Value::as_str)
                .map(str::to_string),
            picked: value
                .get("picked")
                .and_then(Value::as_bool)
                .unwrap_or_default()
        }
    }
}

impl Planned {
    /// Reads the plan of `action` that Zoi printed, `None` when it printed
    /// none.
    #[must_use]
    pub fn read(action: &Action, printed: &[String]) -> Option<Self> {
        let plan = asks::read_plan(printed)?;
        let number = |name: &str| {
            plan.get("totals")
                .and_then(|totals| totals.get(name))
                .and_then(Value::as_u64)
                .unwrap_or_default()
        };
        let removes = matches!(
            action,
            Action::Remove { .. } | Action::Several { removes: true, .. }
        );
        let asked_for = match action {
            Action::Install { source, .. } | Action::Remove { source, .. } => {
                vec![short(source)]
            }
            Action::Several { sources, .. } => {
                sources.iter().map(|source| short(source)).collect()
            }
            _ => Vec::new()
        };
        // A split package is asked for by its name alone.
        let whole = |name: &str| {
            let package = name.split(':').next().unwrap_or(name);
            asked_for
                .iter()
                .any(|asked| asked == package || asked == name)
        };
        let from_file = matches!(action, Action::Run(task)
            if task.archive().is_some());
        let mut others: Vec<Part> = list(&plan, "packages")
            // What the file has is what was asked for.
            .filter(|one| !(from_file && text(one, "action") == "archive"))
            .map(|package| {
                let mut name = text(package, "name");
                let sub = text(package, "sub_package");
                if !sub.is_empty() {
                    name = format!("{name}:{sub}");
                }
                Part {
                    name,
                    version: text(package, "version")
                }
            })
            .filter(|part| !whole(&part.name))
            .collect();
        others.sort_by(|a, b| a.name.cmp(&b.name));
        let mut kept_by: Vec<String> = list(&plan, "packages")
            .flat_map(|package| list(package, "external_dependents"))
            .filter_map(Value::as_str)
            .map(short)
            .collect();
        kept_by.sort();
        kept_by.dedup();
        let short_of = list(&plan, "disk_space").find_map(|place| {
            let needed = place.get("required_bytes")?.as_u64()?;
            let free = place.get("available_bytes")?.as_u64()?;
            (needed > free).then_some((needed, free))
        });
        Some(Self {
            others,
            download: number("download_bytes"),
            disk: number(if removes {
                "freed_bytes"
            } else {
                "installed_bytes"
            }),
            short: short_of,
            foreign: list(&plan, "non_zoi_dependencies")
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect(),
            choices: list(&plan, "choices")
                .map(|choice| Choice {
                    question: text(choice, "question"),
                    many: choice
                        .get("many")
                        .and_then(Value::as_bool)
                        .unwrap_or_default(),
                    options: list(choice, "options").map(Offer::read).collect()
                })
                // One without another is no choice.
                .filter(|choice| choice.many || choice.options.len() > 1)
                .collect(),
            extras: list(&plan, "extras").map(Offer::read).collect(),
            kept_by,
            asked: asks::of_plan(action, printed)
        })
    }

    /// What is picked in it.
    #[must_use]
    pub fn picked(&self) -> Choices {
        let picked = |offers: &[Offer]| -> Vec<String> {
            offers
                .iter()
                .filter(|offer| offer.picked)
                .map(|offer| offer.entry.clone())
                .collect()
        };
        Choices {
            choose: self
                .choices
                .iter()
                .flat_map(|c| picked(&c.options))
                .collect(),
            with: picked(&self.extras),
            ..Choices::default()
        }
    }

    /// What going on means for one who saw it: what is picked, and that
    /// they read what Zoi would warn of.
    #[must_use]
    pub fn decided(&self) -> Choices {
        let mut decided = self.picked();
        if let Some(asked) = &self.asked {
            decided.warned = true;
            decided.accepted.clone_from(&asked.advisories);
        }
        decided
    }

    /// Picks option `option` of choice `choice`, or leaves it out again
    /// where any number can be picked.
    pub fn pick(&mut self, choice: usize, option: usize) {
        let Some(choice) = self.choices.get_mut(choice) else {
            return;
        };
        for (index, offer) in choice.options.iter_mut().enumerate() {
            if choice.many {
                offer.picked ^= index == option;
            } else {
                offer.picked = index == option;
            }
        }
    }

    /// Adds the optional package `index`, or leaves it out again.
    pub fn toggle_extra(&mut self, index: usize) {
        if let Some(extra) = self.extras.get_mut(index) {
            extra.picked = !extra.picked;
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use zoi_core::types::Scope;

    use super::*;

    /// `plan` as Zoi prints it.
    fn printed(plan: &Value) -> Vec<String> {
        vec![plan.to_string()]
    }

    /// Installing gimp.
    fn install() -> Action {
        Action::Install {
            source: "#nowhere@main/gimp".to_string(),
            scope: Scope::User,
            declare: true
        }
    }

    #[test]
    fn a_file_is_not_among_what_comes_with_it() {
        let plan = json!({"packages": [
            {"name": "hello", "version": "1.2.0", "action": "archive"},
            {"name": "gettext", "version": "0.26", "action": "download"}
        ]});
        let file = crate::testing::archive(&json!({}));
        let action = file.action(Scope::User);
        let read = Planned::read(&action, &printed(&plan)).expect("a plan");
        let names: Vec<_> =
            read.others.iter().map(|part| part.name.as_str()).collect();
        assert_eq!(names, ["gettext"]);
        let args = arguments(&action, &Choices::default()).expect("it has one");
        let end = args.get(args.len() - 3..).expect("the end");
        assert_eq!(
            end,
            ["/tmp/it's a \"file\".zpa", "--dry-run", "--plan-json"]
        );
    }

    #[test]
    fn an_install_is_told_with_its_choices() {
        let plan = json!({
            "totals": {"download_bytes": 10, "installed_bytes": 30},
            "disk_space": [
                {"path": "/", "required_bytes": 5, "available_bytes": 9},
                {"path": "/home", "required_bytes": 30, "available_bytes": 20}
            ],
            "packages": [
                {"name": "gimp", "sub_package": "main", "version": "3.2"},
                {"name": "gegl", "sub_package": null, "version": "0.5"}
            ],
            "choices": [{
                "question": "Which sound server?", "many": false,
                "options": [
                    {"entry": "zoi:@main/pipewire: the usual one",
                     "package": "@main/pipewire", "about": "the usual one",
                     "picked": true},
                    {"entry": "zoi:@main/pulse", "package": "@main/pulse",
                     "about": null, "picked": false}
                ]
            }],
            "extras": [{"entry": "zoi:@main/gmic", "package": "@main/gmic",
                        "about": "Filters", "picked": false}],
            "non_zoi_dependencies": []
        });
        let mut plan =
            Planned::read(&install(), &printed(&plan)).expect("a plan");
        assert_eq!(
            plan.others,
            [Part {
                name: "gegl".to_string(),
                version: "0.5".to_string()
            }]
        );
        assert_eq!((plan.download, plan.disk), (10, 30));
        assert_eq!(plan.short, Some((30, 20)));
        plan.pick(0, 1);
        plan.toggle_extra(0);
        let decided = plan.decided();
        assert_eq!(
            decided.arguments(),
            ["--choose", "zoi:@main/pulse", "--with", "zoi:@main/gmic"]
        );
        assert!(!decided.warned);
        assert_eq!(
            arguments(&install(), &decided)
                .expect("arguments")
                .join(" "),
            "--choose zoi:@main/pulse --with zoi:@main/gmic --yes install \
             --scope user #nowhere@main/gimp --dry-run --plan-json"
        );
    }

    #[test]
    fn what_is_warned_of_is_accepted_by_going_on() {
        let plan = Planned {
            asked: Some(Asked {
                about: "Zoi knows of something.".to_string(),
                lines: vec!["curl has a problem".to_string()],
                advisories: vec!["ZSA-1".to_string()]
            }),
            ..Planned::default()
        };
        let decided = plan.decided();
        assert!(decided.warned);
        assert_eq!(decided.accepted, ["ZSA-1"]);
    }

    #[test]
    fn a_removal_tells_what_goes_and_what_keeps_it() {
        let remove = Action::Remove {
            source: "#z@core/curl".to_string(),
            scope: Scope::System,
            declare: true
        };
        let args = arguments(&remove, &Choices::default()).expect("arguments");
        assert_eq!(
            args.join(" "),
            "--yes uninstall --scope system #z@core/curl --dry-run --plan-json"
        );
        let plan = json!({
            "totals": {"freed_bytes": 7},
            "packages": [
                {"name": "curl", "version": "8.1", "external_dependents":
                    ["#z@main/kate@26.4", "#z@core/git:main@2.1"]},
                {"name": "nghttp2", "version": "1.6",
                 "external_dependents": []}
            ]
        });
        let plan = Planned::read(&remove, &printed(&plan)).expect("a plan");
        assert_eq!(plan.kept_by, ["git:main", "kate"]);
        assert_eq!(plan.disk, 7);
        assert_eq!(plan.others.len(), 1);
        assert_eq!(Planned::read(&remove, &["Nothing".to_string()]), None);
    }
}
