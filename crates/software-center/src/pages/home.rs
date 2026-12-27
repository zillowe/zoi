//! The user's own set-up as `home.lua` describes it.

use gpui_kit::assets::IconName;
use gpui_kit::{
    AnyElement, Context, IntoElement, ParentElement, SharedString, Styled, px
};
use serde_json::Value;
use zoi_core::types::Scope;
use zoi_system::edit::{Change, same_package};
use zoi_system::home::generations::Generation;

use crate::app::SoftwareCenter;
use crate::form::Target;
use crate::model::{Purpose, Task};
use crate::moving::{Saved, Step};
use crate::pages::chores::Press;
use crate::pages::history::said;
use crate::pages::page_title;
use crate::pages::review::listed;
use crate::pages::setup::setting;
use crate::widgets::{Look, button, column, heading, list, notice, row, text};
use crate::{machine, theme};

/// Asks whether the changed file `file`, the dotfile `name`, is the user's
/// alone from now on.
fn keep_mine(file: &str, name: String) -> Press {
    let mut task = Task::new(
        "Changing your setup",
        &["home", "edit", "-"],
        Scope::User,
        Purpose::Change
    );
    let changes = [Change::Unset {
        path: vec!["dotfiles".to_string(), name]
    }];
    task.input = Some(serde_json::json!(changes).to_string());
    Press::ask(
        format!("Keep your {file}?"),
        "It stays as it is, and is taken out of home.lua: Zoi does not manage \
         it any more."
            .to_string(),
        "Keep mine",
        task
    )
}

/// What changed when `one` of `all` was applied, on one line.
fn what_changed(one: &Generation, all: &[Generation]) -> String {
    if let Some(id) = one.back_to {
        return all.iter().find(|other| other.id == id).map_or_else(
            || "Went back to an earlier setup".to_string(),
            |other| {
                format!("Went back to the setup of {}", said(other.created_at))
            }
        );
    }
    listed(&one.changes)
}

impl SoftwareCenter {
    /// What `home.lua` declares.
    pub fn render_home(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let title = page_title(
            "My setup",
            "What ~/.config/zoi/home.lua describes, to have the same on this \
             computer and on others."
        );
        if let Some(error) = self.personal.home_error.clone() {
            return column()
                .child(title)
                .child(notice(
                    "home-mistake",
                    IconName::TriangleAlert,
                    "home.lua has a mistake",
                    error,
                    true
                ))
                .child(
                    row()
                        .gap(px(10.))
                        .mt(px(14.))
                        .child(
                            button("home-open", "Open the file", Look::Primary)
                                .on_click(|_, _, cx| {
                                    if let Some(file) = machine::home_file() {
                                        cx.open_with_system(&file);
                                    }
                                })
                        )
                        .child(
                            button("home-check", "Check again", Look::Plain)
                                .disabled(self.checking)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.reload(cx);
                                }))
                        )
                )
                .into_any_element();
        }
        let now = self.now(Target::Home).unwrap_or_default();
        let groups = machine::home(&now);
        let apply = self.render_apply(cx);
        let changed = self.render_changed(cx);
        let earlier = self.render_earlier(cx);
        let moving = self.render_moving(cx);
        column()
            .child(title)
            .child(
                column()
                    .gap(px(26.))
                    .children(apply)
                    .children(changed)
                    .child(self.render_groups(Target::Home, &groups, cx))
                    .child(self.render_packages(&now, cx))
                    .children(earlier)
                    .child(moving)
            )
            .into_any_element()
    }

    /// The packages the user's `home.lua` lists.
    fn listed_packages(&self) -> Vec<String> {
        self.personal
            .home
            .get("packages")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            // Whether Flatpak has one is another question.
            .filter(|package| !package.starts_with("flatpak:"))
            .map(str::to_string)
            .collect()
    }

    /// The row that carries out what `home.lua` says, as after it was copied
    /// here. Changes made on this page have a bar of their own.
    fn render_apply(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let packages = self.listed_packages();
        // Also when it declares nothing: what is gone from it is removed.
        if self.drafts.count(Target::Home) > 0 || !self.personal.has_home {
            return None;
        }
        let here = self.catalogue.ready()?;
        let missing: Vec<String> = packages
            .iter()
            .filter(|package| {
                !here.all().iter().any(|software| {
                    software.is_installed()
                        && same_package(package, &software.source)
                })
            })
            .map(|package| {
                here.named(package)
                    .map_or_else(|| package.clone(), |s| s.title.clone())
            })
            .collect();
        let line = if missing.is_empty() {
            "All its packages are installed. Applying it brings the rest to \
             what the file says, and removes what you took out of it."
                .to_string()
        } else {
            format!("Not installed yet: {}.", listed(&missing))
        };
        let title = "Apply your setup";
        let button = button("home-apply", "Apply", Look::Open)
            .aria_label(format!("{title}: Apply"))
            .on_click(cx.listener(|this, _, window, cx| {
                this.preview_setup(Step::Apply, window, cx);
            }));
        Some(
            list(vec![setting(title, &line, button.into_any_element())])
                .into_any_element()
        )
    }

    /// The files that are another than Zoi put there: whether theirs or the
    /// one of `home.lua` counts.
    fn render_changed(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let changed = &self.personal.changed;
        // An edit that is not carried out yet may be about them.
        if changed.is_empty() || self.drafts.count(Target::Home) > 0 {
            return None;
        }
        let rows = changed
            .iter()
            .map(|file| {
                let keep = machine::dotfile_named(&self.personal.home, file)
                    .map(|name| {
                        let press = keep_mine(file, name);
                        self.press_button(
                            format!("keep-{file}"),
                            "Keep mine",
                            file,
                            press,
                            cx
                        )
                    });
                let named = file.clone();
                let replace = button(
                    SharedString::from(format!("replace-{file}")),
                    "Replace",
                    Look::Open
                )
                .aria_label(format!("{file}: Replace"))
                .on_click(cx.listener(
                    move |this, _, window, cx| {
                        let step = Step::Replace(named.clone());
                        this.preview_setup(step, window, cx);
                    }
                ));
                setting(
                    file,
                    "",
                    row()
                        .gap(px(7.))
                        .flex_shrink_0()
                        .children(keep)
                        .child(replace)
                        .into_any_element()
                )
            })
            .collect();
        Some(
            column()
                .gap(px(10.))
                .child(heading("Changed by you", 18.))
                .child(text(
                    "These files are not what your setup says any more, so \
                     Zoi leaves them alone. Keep yours, or replace it: yours \
                     is then kept beside it, ending in .zoi-bak.",
                    13.5,
                    theme::muted_foreground()
                ))
                .child(list(rows))
                .into_any_element()
        )
    }

    /// The times the setup was applied, to go back to one.
    fn render_earlier(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let all = &self.personal.earlier;
        if all.len() < 2 {
            return None;
        }
        let rows = all
            .iter()
            .enumerate()
            .map(|(index, one)| {
                let id = one.id;
                let control = if index == 0 {
                    text("In use", 14., theme::muted_foreground())
                        .into_any_element()
                } else {
                    button(
                        SharedString::from(format!("back-to-{id}")),
                        "Go back",
                        Look::Open
                    )
                    .aria_label(format!("{}: Go back", said(one.created_at)))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.preview_setup(Step::GoBack(id), window, cx);
                    }))
                    .into_any_element()
                };
                setting(&said(one.created_at), &what_changed(one, all), control)
            })
            .collect();
        Some(
            column()
                .gap(px(10.))
                .child(heading("Earlier setups", 18.))
                .child(text(
                    "What your setup was each time it changed, for when \
                     something looks wrong.",
                    13.5,
                    theme::muted_foreground()
                ))
                .child(list(rows))
                .into_any_element()
        )
    }

    /// What takes a setup to another computer, and one from there.
    fn render_moving(&self, cx: &mut Context<Self>) -> AnyElement {
        let bring = button("setup-choose", "Choose a file", Look::Open)
            .on_click(cx.listener(|this, _, window, cx| {
                this.choose_setup(window, cx);
            }));
        let save = |id: &'static str, label: &'static str, what: Saved| {
            button(id, label, Look::Open).on_click(cx.listener(
                move |this, _, _, cx| {
                    this.save_setup(what, cx);
                }
            ))
        };
        let setup = self
            .personal
            .has_home
            .then(|| save("setup-save", "Save my setup", Saved::Setup));
        let packages =
            save("packages-save", "Save my packages", Saved::Packages);
        column()
            .gap(px(10.))
            .child(heading("Another computer", 18.))
            .child(list(vec![
                setting(
                    "Take it with you",
                    "Save this page as a home.lua, or everything you \
                     installed as a zoi.lock.",
                    row()
                        .gap(px(7.))
                        .flex_shrink_0()
                        .children(setup)
                        .child(packages)
                        .into_any_element()
                ),
                setting(
                    "Bring it here",
                    "Choose the home.lua or zoi.lock of the other computer. \
                     You see what it changes first.",
                    bring.into_any_element()
                ),
            ]))
            .into_any_element()
    }
}
