//! The user's own set-up as `home.lua` describes it.

use gpui_kit::assets::IconName;
use gpui_kit::{AnyElement, Context, IntoElement, ParentElement, Styled, px};
use serde_json::Value;
use zoi_system::edit::same_package;

use crate::app::SoftwareCenter;
use crate::form::Target;
use crate::machine;
use crate::moving::Saved;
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
                this.preview_setup(window, cx);
            }));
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
