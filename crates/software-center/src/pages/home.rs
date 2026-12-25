//! The user's own set-up as `home.lua` describes it.

use gpui_kit::assets::IconName;
use gpui_kit::{AnyElement, Context, IntoElement, ParentElement, Styled, px};

use crate::app::SoftwareCenter;
use crate::form::Target;
use crate::machine;
use crate::pages::page_title;
use crate::widgets::{Look, button, column, notice, row};

impl SoftwareCenter {
    /// What `home.lua` declares.
    pub fn render_home(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let title = page_title(
            "My setup",
            "What ~/.config/zoi/home.lua describes: take it with you, and zoi \
             home apply sets up another computer the same way."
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
        column()
            .child(title)
            .child(
                column()
                    .gap(px(26.))
                    .child(self.render_groups(Target::Home, &groups, cx))
                    .child(self.render_packages(&now, cx))
            )
            .into_any_element()
    }
}
