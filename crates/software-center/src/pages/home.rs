//! The user's own set-up as `home.lua` describes it.

use gpui_kit::assets::IconName;
use gpui_kit::{AnyElement, Context, IntoElement, ParentElement, Styled, px};
use serde_json::Value;
use zoi_core::types::Scope;
use zoi_system::edit::same_package;

use crate::app::SoftwareCenter;
use crate::form::Target;
use crate::machine;
use crate::model::{Purpose, Task};
use crate::moving::Saved;
use crate::pages::chores::Press;
use crate::pages::page_title;
use crate::pages::review::listed;
use crate::pages::setup::setting;
use crate::widgets::{Look, button, column, heading, list, notice, row};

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
        let moving = self.render_moving(cx);
        column()
            .child(title)
            .child(
                column()
                    .gap(px(26.))
                    .children(apply)
                    .child(self.render_groups(Target::Home, &groups, cx))
                    .child(self.render_packages(&now, cx))
                    .child(moving)
            )
            .into_any_element()
    }

    /// The names in `block` of the user's `home.lua`.
    fn declared(&self, block: &str) -> Vec<String> {
        match self.personal.home.get(block) {
            Some(Value::Array(all)) => all
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect(),
            Some(Value::Object(all)) => all.keys().cloned().collect(),
            _ => Vec::new()
        }
    }

    /// The row that carries out what `home.lua` says, as after it was copied
    /// here. Changes made on this page have a bar of their own.
    fn render_apply(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (packages, dotfiles, env) = (
            self.declared("packages"),
            self.declared("dotfiles"),
            self.declared("env")
        );
        if self.drafts.count(Target::Home) > 0
            || !self.personal.has_home
            || packages.is_empty() && dotfiles.is_empty() && env.is_empty()
        {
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
            "All its packages are installed. Applying it puts the dotfiles and \
             variables in place again."
                .to_string()
        } else {
            format!("Not installed yet: {}.", listed(&missing))
        };
        let mut does = Vec::new();
        if !missing.is_empty() {
            does.push(format!("It installs {} for you.", listed(&missing)));
        }
        if !dotfiles.is_empty() {
            does.push(format!(
                "It puts {} in your home folder. A file already there is kept \
                 beside it, ending in .zoi-bak.",
                listed(&dotfiles)
            ));
        }
        if !env.is_empty() {
            does.push(format!("It sets {} for your shell.", listed(&env)));
        }
        let press = Press::ask(
            "Apply your setup?".to_string(),
            does.join("\n\n"),
            "Apply",
            Task::new(
                "Applying your setup",
                &["home", "apply"],
                Scope::User,
                Purpose::Change
            )
        );
        let title = "Apply your setup";
        let button = self.press_button(
            "home-apply".to_string(),
            "Apply",
            title,
            press,
            cx
        );
        Some(
            list(vec![setting(title, &line, button.into_any_element())])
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
