//! This user's setup, to and from another computer: a `home.lua`, or a
//! `zoi.lock`, the list of what is installed.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use gpui_kit::{Context, PathPromptOptions, Window};
use serde_json::{Map, Value};

use crate::app::{Dialog, SoftwareCenter};
use crate::failure::Failure;
use crate::form::Target;
use crate::machine;
use crate::pages::review::listed;

/// What a file of another computer has.
#[derive(Debug, Clone, PartialEq)]
pub enum Brought {
    /// What its `home.lua` declares.
    Setup(Value),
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
        return machine::read_home(path).map(Brought::Setup);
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

    /// Takes in what another computer has: its setup as changes to this
    /// one's, to be looked at and applied, and its packages as a question.
    pub fn bring(
        &mut self,
        brought: Brought,
        window: &mut Window,
        cx: &mut Context<Self>
    ) {
        match brought {
            Brought::Setup(theirs) => self.bring_setup(&theirs, cx),
            Brought::Packages(theirs) => {
                self.bring_packages(&theirs, window, cx);
            }
        }
    }

    /// Changes the setup to have what `theirs` has too.
    fn bring_setup(&mut self, theirs: &Value, cx: &mut Context<Self>) {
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
        for block in ["dotfiles", "env"] {
            for (name, value) in names(block) {
                // Only the computer it was encrypted on can read it.
                if value.as_str().is_some_and(|v| v.starts_with("ZOISEC")) {
                    secrets.push(name);
                    continue;
                }
                self.drafts.set(
                    Target::Home,
                    &mine,
                    &[block.to_string(), name],
                    Some(value)
                );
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
