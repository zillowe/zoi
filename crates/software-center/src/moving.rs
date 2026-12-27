//! This user's setup, to and from another computer: a `home.lua`, or a
//! `zoi.lock`, the list of what is installed.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use gpui_kit::{Context, PathPromptOptions, Window};
use serde_json::{Map, Value};
use zoi_core::types::Scope;

use crate::app::{Dialog, SoftwareCenter};
use crate::failure::Failure;
use crate::form::Target;
use crate::model::{Action, Purpose, Task};
use crate::pages::review::listed;
use crate::{machine, zoi};

/// What a file of another computer has.
#[derive(Debug, Clone, PartialEq)]
pub enum Brought {
    /// What its `home.lua` declares.
    Setup {
        /// That.
        theirs: Value,
        /// The folder the file is in.
        folder: PathBuf
    },
    /// The packages somebody installed there, by source.
    Packages(Vec<String>)
}

/// Reads a `home.lua` or a `zoi.lock` of another computer.
///
/// # Errors
///
/// Returns an error if the file cannot be read or is neither.
pub fn read(path: &Path) -> Result<Brought> {
    let is_lock = path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("lock"));
    if !is_lock {
        let folder = zoi_system::home::real_path(path);
        return Ok(Brought::Setup {
            theirs: machine::read_home(path)?,
            folder: folder.parent().unwrap_or(&folder).to_path_buf()
        });
    }
    let text = std::fs::read_to_string(path)?;
    let lock: Value =
        serde_json::from_str(&text).context("it is not a zoi.lock")?;
    let packages = recorded(&lock).context("it is not a zoi.lock")?;
    let text = |package: &Value, key: &str| {
        package.get(key).and_then(Value::as_str).map(str::to_string)
    };
    Ok(Brought::Packages(
        packages
            .values()
            .filter(|package| is_chosen(package))
            .filter_map(|package| {
                let sub = text(package, "sub_package")
                    .map_or_else(String::new, |sub| format!(":{sub}"));
                Some(format!(
                    "#{}@{}/{}{sub}",
                    text(package, "registry")?,
                    text(package, "repo")?,
                    text(package, "name")?
                ))
            })
            .collect()
    ))
}

/// Whether a text in `value` is one that `is_it`.
fn has_text(value: &Value, is_it: &dyn Fn(&str) -> bool) -> bool {
    match value {
        Value::String(text) => is_it(text),
        Value::Array(all) => all.iter().any(|one| has_text(one, is_it)),
        Value::Object(all) => all.values().any(|one| has_text(one, is_it)),
        _ => false
    }
}

/// Whether a path in `text` is one in `folder`.
fn leads_into(text: &str, folder: &Path) -> bool {
    let folder = folder.to_string_lossy();
    text.match_indices(&*folder).any(|(at, _)| {
        text.get(at + folder.len()..).is_some_and(|rest| {
            rest.is_empty() || rest.starts_with(['/', '\\'])
        })
    })
}

/// The entries `all` of the block at `path`, each with its own path. Those of
/// `desktop` are single settings, further in.
fn entries(
    path: &[String],
    all: Vec<(String, Value)>
) -> Vec<(Vec<String>, Value)> {
    let is_desktop = path.first().is_some_and(|block| block == "desktop");
    all.into_iter()
        .flat_map(|(name, value)| {
            let mut path = path.to_vec();
            path.push(name);
            match value {
                Value::Object(inner)
                    if is_desktop
                        && !inner.is_empty()
                        && !inner.contains_key("raw") =>
                {
                    entries(&path, inner.into_iter().collect())
                }
                value => vec![(path, value)]
            }
        })
        .collect()
}

/// What `zoi home apply --dry-run --json` prints.
#[derive(Debug, serde::Deserialize)]
struct Preview {
    /// The changes, by what they are to.
    sections: Vec<Section>,
    /// What should be known.
    warnings: Vec<String>,
    /// What cannot be done.
    problems: Vec<String>
}

/// The changes to one kind of thing.
#[derive(Debug, serde::Deserialize)]
struct Section {
    /// What it is.
    title: String,
    /// The changes.
    changes: Vec<Planned>
}

/// One change.
#[derive(Debug, serde::Deserialize)]
struct Planned {
    /// Whether something is added, removed or changed, or only explained.
    kind: String,
    /// It in words.
    text: String
}

/// What applying the setup does, by the plan `printed` that Zoi made of it:
/// a question, or `None` when it does nothing.
///
/// # Errors
///
/// Returns an error if it is not such a plan.
pub fn planned(printed: &str) -> Result<Option<String>> {
    let plan: Preview =
        serde_json::from_str(printed).context("Zoi's plan was not read")?;
    let mut parts = Vec::new();
    for section in &plan.sections {
        for (kind, word) in
            [("add", "new"), ("change", "changed"), ("remove", "removed")]
        {
            let texts: Vec<String> = section
                .changes
                .iter()
                .filter(|change| change.kind == kind)
                .map(|change| change.text.clone())
                .collect();
            if !texts.is_empty() {
                parts.push(format!(
                    "{}, {word}: {}.",
                    section.title,
                    listed(&texts)
                ));
            }
        }
    }
    if parts.is_empty() && plan.problems.is_empty() {
        return Ok(None);
    }
    parts.extend(plan.warnings);
    if !plan.problems.is_empty() {
        parts.push(format!(
            "This cannot be done, and the rest is:\n{}",
            plan.problems.join("\n")
        ));
    }
    Ok(Some(parts.join("\n\n")))
}

/// Something that is done with the user's setup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// It is applied.
    Apply,
    /// It is applied, and this file, which the user changed, is replaced.
    Replace(String),
    /// What it was then comes back.
    GoBack(u32)
}

impl Step {
    /// The arguments Zoi does it with.
    fn arguments(&self) -> Vec<String> {
        match self {
            Self::Apply => vec!["home".to_string(), "apply".to_string()],
            Self::Replace(file) => vec![
                "home".to_string(),
                "apply".to_string(),
                format!("--replace={file}"),
            ],
            Self::GoBack(id) => {
                vec!["home".to_string(), "rollback".to_string(), id.to_string()]
            }
        }
    }

    /// What is asked about it, and the button that does it.
    fn question(&self) -> (String, &'static str) {
        match self {
            Self::Apply => ("Apply your setup?".to_string(), "Apply"),
            Self::Replace(file) => (format!("Replace {file}?"), "Replace"),
            Self::GoBack(_) => ("Go back to this setup?".to_string(), "Go back")
        }
    }
}

/// The packages a `zoi.lock` records.
fn recorded(lock: &Value) -> Option<&Map<String, Value>> {
    lock.get("installed_packages")?.as_object()
}

/// Whether somebody chose a package, which did not only come with another.
fn is_chosen(package: &Value) -> bool {
    package.get("why").and_then(Value::as_str) != Some("dependency")
}

/// The `zoi.lock` that names what was installed for the user and for
/// everyone, without what only came with it: that comes with it again.
///
/// # Errors
///
/// Returns an error if a file is not valid, or nothing is installed.
fn all_packages(files: &[PathBuf]) -> Result<Value> {
    let mut all: Option<Value> = None;
    let mut chosen = Map::new();
    for file in files.iter().filter(|file| file.exists()) {
        let text = std::fs::read_to_string(file)?;
        let lock: Value = serde_json::from_str(&text)
            .with_context(|| format!("{} is damaged", file.display()))?;
        for (name, package) in recorded(&lock).into_iter().flatten() {
            if is_chosen(package) {
                chosen.insert(name.clone(), package.clone());
            }
        }
        all.get_or_insert(lock);
    }
    let Some(mut all) = all.filter(|_| !chosen.is_empty()) else {
        bail!("Zoi installed nothing here yet.");
    };
    if let Some(all) = all.as_object_mut() {
        all.insert("installed_packages".to_string(), chosen.into());
    }
    Ok(all)
}

/// What is saved for another computer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Saved {
    /// The user's `home.lua`.
    Setup,
    /// The list of what is installed.
    Packages
}

impl Saved {
    /// The name the file is given.
    fn file_name(self) -> &'static str {
        match self {
            Self::Setup => "home.lua",
            Self::Packages => "zoi.lock"
        }
    }

    /// Writes it to `path`.
    fn write(self, path: &Path) -> Result<()> {
        let text = match self {
            Self::Setup => {
                let file = machine::home_file()
                    .context("the home folder was not found")?;
                std::fs::read_to_string(file)?
            }
            Self::Packages => {
                let mine = zoi_core::utils::get_user_state_dir()?;
                let everyones = zoi_core::utils::get_system_data_dir();
                let files =
                    [everyones, mine].map(|dir| dir.join("pkgs/zoi.lock"));
                serde_json::to_string_pretty(&all_packages(&files)?)?
            }
        };
        Ok(std::fs::write(path, text)?)
    }
}

impl SoftwareCenter {
    /// Lets the file of another computer be chosen, and takes it in.
    pub fn choose_setup(&mut self, window: &Window, cx: &mut Context<Self>) {
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Use this one".into())
        });
        cx.spawn_in(window, async move |this, cx| {
            let read = match chosen.await {
                Ok(Ok(Some(paths))) => {
                    let Some(path) = paths.into_iter().next() else {
                        return;
                    };
                    cx.background_executor()
                        .spawn(async move { read(&path) })
                        .await
                }
                Ok(Err(error)) => Err(error),
                Ok(Ok(None)) | Err(_) => return
            };
            let _ = this.update_in(cx, |this, window, cx| match read {
                Ok(brought) => this.bring(brought, window, cx),
                Err(error) => this.show_over(
                    Dialog::Failure(Failure::new(
                        "The file could not be used",
                        format!("{error:#}")
                    )),
                    cx
                )
            });
        })
        .detach();
    }

    /// Has Zoi look at what `step` would do, and asks about it.
    pub fn preview_setup(
        &mut self,
        step: Step,
        window: &Window,
        cx: &mut Context<Self>
    ) {
        cx.spawn_in(window, async move |this, cx| {
            let mut args = step.arguments();
            args.extend(["--dry-run", "--json"].map(str::to_string));
            let printed = cx
                .background_executor()
                .spawn(async move {
                    let args: Vec<&str> =
                        args.iter().map(String::as_str).collect();
                    zoi::ask(&args)
                })
                .await;
            let _ = this.update_in(cx, |this, _, cx| {
                this.ask_about_setup(&step, printed, cx);
            });
        })
        .detach();
    }

    /// Asks whether to do `step`, by what Zoi `printed` about it.
    pub fn ask_about_setup(
        &mut self,
        step: &Step,
        printed: Result<String>,
        cx: &mut Context<Self>
    ) {
        let (title, yes) = step.question();
        let dialog = match printed.and_then(|printed| planned(&printed)) {
            Ok(Some(mut text)) => {
                if matches!(step, Step::GoBack(_)) {
                    text.push_str(
                        "\n\nYour home.lua stays as it is, so applying it \
                         brings the newer setup back."
                    );
                }
                let args = step.arguments();
                let args: Vec<&str> = args.iter().map(String::as_str).collect();
                Dialog::Confirm {
                    title,
                    text,
                    yes: yes.to_string(),
                    action: Action::Run(Task::new(
                        "Changing your setup",
                        &args,
                        Scope::User,
                        Purpose::Change
                    ))
                }
            }
            Ok(None) => Dialog::Output {
                title: "Your setup".to_string(),
                log: vec!["Everything is like that already.".to_string()]
            },
            Err(error) => Dialog::Failure(Failure::new(
                "Zoi could not tell what this would do",
                format!("{error:#}")
            ))
        };
        self.show_over(dialog, cx);
    }

    /// Takes in what another computer has: its setup as changes to this
    /// one's, to be looked at and applied, and its packages as a question.
    pub fn bring(
        &mut self,
        brought: Brought,
        window: &mut Window,
        cx: &mut Context<Self>
    ) {
        match brought {
            Brought::Setup { theirs, folder } => {
                self.bring_setup(&theirs, &folder, cx);
            }
            Brought::Packages(theirs) => {
                self.bring_packages(&theirs, window, cx);
            }
        }
    }

    /// Changes the setup to have what `theirs`, which is from a file in
    /// `folder`, has too.
    fn bring_setup(
        &mut self,
        theirs: &Value,
        folder: &Path,
        cx: &mut Context<Self>
    ) {
        let mine = self.personal.home.clone();
        let before = self.drafts.count(Target::Home);
        let names = |block: &str| -> Vec<(String, Value)> {
            theirs
                .get(block)
                .and_then(Value::as_object)
                .into_iter()
                .flatten()
                .map(|(name, value)| (name.clone(), value.clone()))
                .collect()
        };
        for package in theirs
            .get("packages")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            self.drafts.list(Target::Home, &mine, package, true);
        }
        let mut secrets = Vec::new();
        let mut beside = Vec::new();
        for block in ["dotfiles", "env", "services", "desktop"] {
            for (path, value) in entries(&[block.to_string()], names(block)) {
                let name = path.get(1..).unwrap_or_default().join(" ");
                // Only the computer it was encrypted on can read it.
                if has_text(&value, &|text| text.starts_with("ZOISEC")) {
                    secrets.push(name);
                    continue;
                }
                // `HERE`, which is not where this computer's file is.
                if folder.parent().is_some()
                    && has_text(&value, &|text| leads_into(text, folder))
                {
                    beside.push(name);
                    continue;
                }
                self.drafts.set(Target::Home, &mine, &path, Some(value));
            }
        }
        let options: Vec<String> = names("packages_v2")
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        let mut log = Vec::new();
        if self.drafts.count(Target::Home) == before {
            log.push("Your setup has all of it already.".to_string());
        }
        if !secrets.is_empty() {
            log.push(format!(
                "Left out, because only the other computer can read these \
                 secrets: {}",
                listed(&secrets)
            ));
        }
        if !beside.is_empty() {
            log.push(format!(
                "Left out, because they lead to files next to the other file: \
                 {}. To have them, keep that folder here and make \
                 ~/.config/zoi/home.lua a link to its home.lua.",
                listed(&beside)
            ));
        }
        if !options.is_empty() {
            log.push(format!(
                "Without the options the other file gives them: {}",
                listed(&options)
            ));
        }
        if !log.is_empty() {
            self.show_over(
                Dialog::Output {
                    title: "The other computer's setup".to_string(),
                    log
                },
                cx
            );
        }
        cx.notify();
    }

    /// Asks whether to install those of `theirs` that are missing here.
    fn bring_packages(
        &mut self,
        theirs: &[String],
        window: &mut Window,
        cx: &mut Context<Self>
    ) {
        let (known, unknown): (Vec<_>, Vec<_>) = theirs
            .iter()
            .cloned()
            .partition(|source| self.software(source).is_some());
        let missing: Vec<String> = known
            .into_iter()
            .filter(|source| {
                self.software(source).is_some_and(|s| !s.is_installed())
            })
            .collect();
        if missing.is_empty() && unknown.is_empty() {
            self.show_over(
                Dialog::Output {
                    title: "The other computer's packages".to_string(),
                    log: vec!["All of them are installed here.".to_string()]
                },
                cx
            );
            return;
        }
        if !missing.is_empty() {
            self.chosen = Some(missing);
            self.ask_about_chosen(false, window, cx);
        }
        if !unknown.is_empty() {
            self.show_over(
                Dialog::Output {
                    title: "Not offered by the sources used here".to_string(),
                    log: unknown
                },
                cx
            );
        }
    }

    /// Lets a place be chosen, and saves `what` there.
    pub fn save_setup(&mut self, what: Saved, cx: &mut Context<Self>) {
        let home = dirs::home_dir().unwrap_or_default();
        let chosen = cx.prompt_for_new_path(&home, Some(what.file_name()));
        cx.spawn(async move |this, cx| {
            let saved = match chosen.await {
                Ok(Ok(Some(path))) => {
                    cx.background_executor()
                        .spawn(async move { what.write(&path).map(|()| path) })
                        .await
                }
                Ok(Err(error)) => Err(error),
                Ok(Ok(None)) | Err(_) => return
            };
            let dialog = match saved {
                Ok(path) => Dialog::Output {
                    title: "Saved".to_string(),
                    log: vec![
                        path.display().to_string(),
                        "Choose it in My setup on the other computer."
                            .to_string(),
                    ]
                },
                Err(error) => Dialog::Failure(Failure::new(
                    "It was not saved",
                    format!("{error:#}")
                ))
            };
            let _ = this.update(cx, |this, cx| this.show_over(dialog, cx));
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_plan_is_told_in_words() {
        let plan = |changes: Value, problems: Value| {
            let sections = json!([{"title": "Files", "changes": changes}]);
            let plan = json!({
                "sections": sections, "warnings": [], "problems": problems
            });
            planned(&plan.to_string()).expect("a plan")
        };
        let change = |kind: &str, text: &str| json!({"kind": kind, "text": text, "lines": []});
        assert_eq!(plan(json!([change("note", "x stays")]), json!([])), None);
        let text = plan(
            json!([
                change("add", ".zshrc"),
                change("remove", ".vimrc"),
                change("add", ".bashrc")
            ]),
            json!(["'a' does not exist"])
        )
        .expect("a question");
        assert_eq!(
            text,
            "Files, new: .zshrc and .bashrc.\n\nFiles, removed: \
             .vimrc.\n\nThis cannot be done, and the rest is:\n'a' does not \
             exist"
        );
        assert!(planned("{}").is_err());
    }

    #[test]
    fn files_next_to_the_other_file_are_known() {
        let folder = Path::new("/home/a/dots");
        assert!(leads_into("/home/a/dots/zshrc", folder));
        assert!(leads_into("sh /home/a/dots", folder));
        assert!(!leads_into("/home/a/dotsold/x", folder));
        assert!(!leads_into("~/dots/zshrc", folder));
    }

    #[test]
    fn a_list_of_packages_goes_to_another_computer() {
        let dir = tempfile::tempdir().expect("a directory");
        let package = |name: &str, why: &str, sub: Option<&str>| {
            json!({
                "name": name, "repo": "main", "registry": "zoidberg",
                "why": why, "sub_package": sub
            })
        };
        let write = |name: &str, packages: Value| {
            let lock = json!({"version": "2", "installed_packages": packages});
            let path = dir.path().join(name);
            std::fs::write(&path, lock.to_string()).expect("a file");
            path
        };
        let mine = write(
            "mine",
            json!({
                "@main/btop": package("btop", "direct", None),
                "@main/pcre": package("pcre", "dependency", None)
            })
        );
        let everyones = write(
            "everyones",
            json!({"@main/qt:qml": package("qt", "direct", Some("qml"))})
        );
        let missing = dir.path().join("missing");
        let all =
            all_packages(&[missing.clone(), mine, everyones]).expect("a list");
        let saved = dir.path().join("zoi.lock");
        std::fs::write(&saved, all.to_string()).expect("a file");
        // Zoi reads it too.
        serde_json::from_value::<zoi_core::types::ZoiLockV2>(json!({
            "version": all.get("version")
        }))
        .expect("a lock");
        assert_eq!(
            read(&saved).expect("read"),
            Brought::Packages(vec![
                "#zoidberg@main/btop".to_string(),
                "#zoidberg@main/qt:qml".to_string(),
            ])
        );
        assert!(all_packages(&[missing]).is_err());
        std::fs::write(&saved, "{}").expect("a file");
        assert!(read(&saved).is_err());
    }
}
