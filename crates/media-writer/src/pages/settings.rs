//! The settings.

use gpui_kit::prelude::*;
use gpui_kit::{Context, px};
use napled::prelude::{Button, Item, ItemGroup, Link, Toggle, ToggleGroup};

use crate::app::MediaWriter;
use crate::pace::size;
use crate::pages::Page;
use crate::settings::Appearance;
use crate::widgets::{label, row};

/// The website.
const WEBSITE: &str = "https://zillowe.qzz.io/zds/zoi";

/// Where problems are reported.
const ISSUES: &str = "https://gitlab.com/zillowe/zillwen/zusty/zoi/-/issues";

impl MediaWriter {
    /// The settings.
    pub(super) fn settings_page(&self, cx: &mut Context<Self>) -> Page {
        let themes = [
            ("theme-desktop", "Like the desktop", Appearance::Desktop),
            ("theme-light", "Light", Appearance::Light),
            ("theme-dark", "Dark", Appearance::Dark),
            ("theme-night", "Night", Appearance::Night)
        ]
        .into_iter()
        .fold(ToggleGroup::new(), |group, (id, label, value)| {
            group.toggle(
                Toggle::new(id)
                    .label(label)
                    .outline()
                    .pressed(self.settings.appearance == value)
                    .on_change(cx.listener(
                        move |this, _: &bool, window, cx| {
                            this.choose_appearance(value, window, cx);
                        }
                    ))
            )
        });
        let to = |id: &'static str, label: &'static str, url: &'static str| {
            Link::new(id, label).on_click(move |_, _, cx| cx.open_url(url))
        };
        Page::new("Settings", "")
            .with(
                ItemGroup::new()
                    .lines()
                    .child(
                        Item::new("appearance", "Appearance")
                            .action(themes.gap(px(6.)))
                    )
                    .child(
                        Item::new("downloads", "Downloaded images")
                            .description(if self.cached == 0 {
                                "There are none.".to_string()
                            } else {
                                format!(
                                    "They use {}. The last one of every \
                                     desktop is kept, so that you need not \
                                     download it again.",
                                    size(self.cached)
                                )
                            })
                            .action(
                                Button::new("delete-downloads")
                                    .outline()
                                    .label("Delete")
                                    .aria_label("Delete the downloaded images")
                                    .disabled(self.cached == 0)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.delete_downloads(cx);
                                    }))
                            )
                    )
            )
            .with(label("About"))
            .with(
                ItemGroup::new().lines().child(
                    Item::new(
                        "about",
                        format!("{} {}", crate::NAME, crate::VERSION)
                    )
                    .description(
                        "By the Zillowe Foundation. Free software under the \
                         Apache License 2.0."
                    )
                )
            )
            .with(
                row()
                    .gap(px(18.))
                    .child(to("about-website", "Website", WEBSITE))
                    .child(to("about-issues", "Report a problem", ISSUES))
            )
            .button(Self::back_button(cx))
    }
}
