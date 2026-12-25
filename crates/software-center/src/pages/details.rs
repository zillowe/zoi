//! The page of one piece of software.

use gpui_kit::assets::IconName;
use gpui_kit::component::text::markdown;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, InteractiveElement, IntoElement, ParentElement, Role,
    SharedString, StatefulInteractiveElement, Styled, TestSupportExt as _,
    Window, div, img, px
};
use napled::Size;
use zoi_core::pin::PinnedPackage;
use zoi_core::types::Scope;
use zoi_core::utils::shell_quote;

use crate::app::{Dialog, SoftwareCenter, View};
use crate::model::{Action, Kind, Purpose, Software, Task};
use crate::pages::terminal::Topic;
use crate::pages::{empty, loading};
use crate::theme;
use crate::widgets::{
    Look, button, column, heading, icon, link, panel, row, size, terminal_note,
    text
};

/// How tall the screenshots are.
const SHOTS: f32 = 290.;

/// A licence, short enough for a line.
fn license(expression: &str) -> String {
    let mut names: Vec<&str> = expression
        .split(|c: char| c.is_whitespace() || c == '(' || c == ')')
        .filter(|w| !w.is_empty() && !matches!(*w, "AND" | "OR" | "WITH"))
        .collect();
    names.dedup();
    match names.as_slice() {
        [] => "Not stated".to_string(),
        [one] => (*one).to_string(),
        [one, rest @ ..] => format!("{one} and {} more", rest.len())
    }
}

/// The page of `software`'s recipe, when its registry's website is known.
fn recipe_url(registry: &str, software: &Software) -> Option<String> {
    let base = registry.trim_end_matches('/').trim_end_matches(".git");
    let path = format!("{0}/{1}/{1}.pkg.lua", software.repo, software.name);
    if base.starts_with("https://gitlab.com/") {
        Some(format!("{base}/-/blob/HEAD/{path}"))
    } else if base.starts_with("https://github.com/") {
        Some(format!("{base}/blob/HEAD/{path}"))
    } else {
        None
    }
}

impl SoftwareCenter {
    /// The buttons beside the name.
    fn render_actions(
        &self,
        software: &Software,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let source = software.source.clone();
        if self.is_busy(&source) {
            return button("working", "Working…", Look::Plain)
                .size(Size::Lg)
                .disabled(true)
                .into_any_element();
        }
        let Some(copy) = software.installed.first() else {
            let note = match software.offered_scopes().as_slice() {
                [] => "Only for projects, with the zoi command",
                [Scope::System] => "For everyone on this PC",
                [_] => "Only for you",
                _ => "For you, or for everyone on this PC"
            };
            return column()
                .items_center()
                .gap(px(7.))
                .child(
                    button("install", "Install", Look::Primary)
                        .size(Size::Lg)
                        .disabled(software.offered_scopes().is_empty())
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.press_get(&source, window, cx);
                        }))
                )
                .child(text(note, 13., theme::muted_foreground()))
                .into_any_element();
        };
        let scope = copy.scope;
        let title = software.title.clone();
        let everyone = scope == Scope::System;
        let update =
            self.update_of(&source).map(|u| (u.source.clone(), u.scope));
        let outdated = update.is_some();
        let removed = source.clone();
        column()
            .items_end()
            .gap(px(7.))
            .child(
                row()
                    .gap(px(9.))
                    .when_some(update, |r, (source, scope)| {
                        r.child(
                            button("update", "Update", Look::Primary).on_click(
                                cx.listener(move |this, _, _, cx| {
                                    this.start(
                                        Action::Update {
                                            source: Some(source.clone()),
                                            scope
                                        },
                                        cx
                                    );
                                })
                            )
                        )
                    })
                    .when_some(software.launch.clone(), |r, launch| {
                        let look =
                            if outdated { Look::Plain } else { Look::Primary };
                        r.child(button("open", "Open", look).on_click(
                            cx.listener(move |this, _, window, cx| {
                                this.launch(&launch, window, cx);
                            })
                        ))
                    })
                    .child(button("remove", "Remove", Look::Danger).on_click(
                        cx.listener(move |this, _, window, cx| {
                            let who = if everyone {
                                "It is removed for everyone on this PC. "
                            } else {
                                ""
                            };
                            this.open_dialog(
                                Dialog::Confirm {
                                    title: format!("Remove {title}?"),
                                    text: format!(
                                        "{who}Packages nothing else needs go \
                                         with it. Your own files stay, and \
                                         History can bring it back."
                                    ),
                                    yes: "Remove".to_string(),
                                    action: Action::Remove {
                                        source: removed.clone(),
                                        scope,
                                        declare: this
                                            .declares(&removed, scope, true)
                                    }
                                },
                                window,
                                cx
                            );
                        })
                    ))
            )
            .child(text(
                if everyone {
                    "Installed for everyone"
                } else {
                    "Installed for you"
                },
                13.,
                theme::muted_foreground()
            ))
            .into_any_element()
    }

    /// The name, the icon and the buttons.
    fn render_top(
        &self,
        software: &Software,
        cx: &mut Context<Self>
    ) -> AnyElement {
        row()
            .gap(px(22.))
            .mt(px(8.))
            .mb(px(24.))
            .child(self.icon_of(software, 92., cx))
            .child(
                column()
                    .flex_1()
                    .min_w_0()
                    .child(heading(software.title.clone(), 33.))
                    .child(
                        text(
                            software.summary.clone(),
                            16.,
                            theme::foreground()
                        )
                        .mt(px(4.))
                        .mb(px(8.))
                        .line_clamp(2)
                        .text_ellipsis()
                    )
                    .child(
                        row()
                            .gap(px(14.))
                            .children(software.author.clone().map(|author| {
                                text(author, 14., theme::muted_foreground())
                                    .min_w_0()
                                    .truncate()
                            }))
                            .child(
                                row()
                                    .gap(px(6.))
                                    .flex_shrink_0()
                                    .child(icon(
                                        IconName::ShieldCheck,
                                        15.,
                                        theme::success()
                                    ))
                                    .child(text(
                                        format!(
                                            "From {}",
                                            self.source_name(
                                                &software.registry
                                            )
                                        ),
                                        14.,
                                        theme::success()
                                    ))
                            )
                    )
            )
            .child(self.render_actions(software, cx))
            .into_any_element()
    }

    /// The name of the registry `handle`.
    pub fn source_name(&self, handle: &str) -> String {
        self.sources
            .iter()
            .find(|s| s.handle == handle)
            .map_or_else(|| handle.to_string(), |s| s.name.clone())
    }

    /// The screenshots, side by side.
    fn render_shots(
        &self,
        software: &Software,
        cx: &mut Context<Self>
    ) -> Option<AnyElement> {
        if software.screenshots.is_empty() {
            return None;
        }
        let mut shots = Vec::new();
        for (index, shot) in software.screenshots.iter().enumerate() {
            // The page is tinted with the first one's colours.
            self.pictures.update(cx, |pictures, cx| {
                pictures.want(&shot.picture, index == 0, cx);
            });
            let state = self.pictures.read(cx).state(&shot.picture).clone();
            let name = if shot.caption.is_empty() {
                format!("Screenshot {}", index + 1)
            } else {
                shot.caption.clone()
            };
            let source = software.source.clone();
            shots.push(
                div()
                    .id(SharedString::from(format!("shot-{index}")))
                    .role(Role::Button)
                    .aria_label(SharedString::from(format!("Enlarge: {name}")))
                    .h(px(SHOTS))
                    .flex_shrink_0()
                    .rounded(px(10.))
                    .overflow_hidden()
                    .cursor_pointer()
                    .tab_index(0)
                    .focus_visible(|s| s.border_2().border_color(theme::link()))
                    .map(|frame| match state {
                        crate::pictures::State::Ready { path, .. } => {
                            frame.child(img(path).h(px(SHOTS)).rounded(px(10.)))
                        }
                        crate::pictures::State::Loading => {
                            frame.w(px(SHOTS * 1.6)).bg(theme::card())
                        }
                        crate::pictures::State::Failed => frame
                            .w(px(SHOTS * 1.6))
                            .bg(theme::card())
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(text(
                                "This picture is not available",
                                14.,
                                theme::muted_foreground()
                            ))
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_dialog(
                            Dialog::Shot {
                                source: source.clone(),
                                index
                            },
                            window,
                            cx
                        );
                    }))
                    .test_support()
                    .into_any_element()
            );
        }
        Some(
            div()
                .id("shots")
                .flex()
                .flex_row()
                .gap(px(14.))
                .mb(px(26.))
                // To the window's edge, so there is more to scroll to.
                .mr(px(-crate::pages::MARGIN))
                .pr(px(crate::pages::MARGIN))
                .overflow_x_scroll()
                .children(shots)
                .into_any_element()
        )
    }

    /// A line of the facts beside the description.
    fn fact(label: &'static str, value: AnyElement) -> AnyElement {
        row()
            .justify_between()
            .gap(px(14.))
            .py(px(8.))
            .border_b_1()
            .border_color(theme::outline(0.07))
            .child(text(label, 14., theme::muted_foreground()).flex_shrink_0())
            .child(div().min_w_0().truncate().child(value))
            .into_any_element()
    }

    /// The facts beside the description.
    fn render_facts(
        &self,
        software: &Software,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let plain = |value: String| {
            text(value, 14., theme::foreground())
                .truncate()
                .into_any_element()
        };
        let web = |id: &'static str, label: &'static str, url: String| {
            link(id, label)
                .on_click(cx.listener(move |_, _, _, cx| {
                    // Nothing but a website is opened.
                    if url.starts_with("https://") || url.starts_with("http://")
                    {
                        cx.open_url(&url);
                    }
                }))
                .test_support()
                .into_any_element()
        };
        let mut facts =
            vec![Self::fact("Version", plain(software.version.clone()))];
        for copy in &software.installed {
            if copy.version != software.version {
                facts.push(Self::fact(
                    "Installed version",
                    plain(copy.version.clone())
                ));
            }
        }
        if let Some(bytes) = software.download_size {
            facts.push(Self::fact("Download", plain(size(bytes))));
        }
        if let Some(bytes) = software.installed_size {
            facts.push(Self::fact("Size on disk", plain(size(bytes))));
        }
        if let Some((pin, _)) = self.held(software) {
            facts.push(Self::fact("Updates", plain(pin.describe())));
        }
        facts.push(Self::fact("License", plain(license(&software.license))));
        facts.push(Self::fact("Package", plain(software.short_source())));
        if let Some(url) = software.website.clone() {
            facts.push(Self::fact("Website", web("website", "Open", url)));
        }
        if let Some(url) = software
            .code
            .clone()
            .filter(|url| Some(url) != software.website.as_ref())
        {
            facts.push(Self::fact("Source code", web("code", "Open", url)));
        }
        let recipe = self
            .sources
            .iter()
            .find(|s| s.handle == software.registry)
            .and_then(|s| recipe_url(&s.url, software));
        if let Some(url) = recipe {
            facts.push(Self::fact("Built from", web("recipe", "Recipe", url)));
        }
        column()
            .w(px(262.))
            .flex_shrink_0()
            .children(facts)
            .children(self.try_note(software))
            .child(self.render_more(software, cx))
            .into_any_element()
    }

    /// How to use a tool in a terminal once, without installing it.
    fn try_note(&self, software: &Software) -> Option<AnyElement> {
        if software.kind != Kind::Tool || software.is_installed() {
            return None;
        }
        // Zoi looks for a name in its main registry first.
        let is_main = self
            .sources
            .iter()
            .any(|s| s.main && s.handle == software.registry);
        let name = if is_main {
            software.short_source()
        } else {
            software.source.clone()
        };
        let command = format!("zoi shell -p {}", shell_quote(&name));
        Some(
            terminal_note("try-it", Topic::Try.line(), command)
                .mt(px(16.))
                .into_any_element()
        )
    }

    /// What holds the version of `software`, and who lets it go.
    fn held(&self, software: &Software) -> Option<(&PinnedPackage, Scope)> {
        software
            .installed
            .iter()
            .find_map(|copy| self.reads.held.of(&software.name, copy.scope))
    }

    /// What else Zoi can say about `software`, and do with it.
    fn render_more(
        &self,
        software: &Software,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let source = software.source.as_str();
        let title = &software.title;
        let show = |id: &'static str, label: &'static str, args: &[&str]| {
            (
                id,
                label,
                None,
                Task::new(
                    format!("{title}: {}", label.to_lowercase()),
                    args,
                    Scope::User,
                    Purpose::Show
                )
            )
        };
        let mut more = vec![show("tree", "What it needs", &["tree", source])];
        if let Some(copy) = software.installed.first() {
            let change = |id: &'static str,
                          label: &'static str,
                          about: &str,
                          args: &[&str],
                          scope: Scope| {
                (
                    id,
                    label,
                    Some(about.to_string()),
                    Task::new(
                        format!("{title}: {}", label.to_lowercase()),
                        args,
                        scope,
                        Purpose::Change
                    )
                )
            };
            more.extend([
                show("files", "Its files", &["files", source]),
                show("why", "Why it is installed", &["why", source]),
                match self.held(software) {
                    None => change(
                        "hold",
                        "Hold this version",
                        "Updates leave it as it is until you let it go again.",
                        &["pin", source],
                        copy.scope
                    ),
                    Some((pin, scope)) => change(
                        "release",
                        "Let it update again",
                        &format!("It is {} now.", pin.describe()),
                        &["unpin", source],
                        scope
                    )
                },
                change(
                    "previous",
                    "Go back a version",
                    "The version installed before this one comes back, if Zoi \
                     still has it.",
                    &["rollback", source],
                    copy.scope
                )
            ]);
            if !copy.direct {
                more.push(change(
                    "keep",
                    "Keep it",
                    "It came with something else. Kept, it stays when that is \
                     removed.",
                    &["mark", "--as-explicit", source],
                    copy.scope
                ));
            }
        }
        let links: Vec<_> = more
            .into_iter()
            .map(|(id, label, about, task)| {
                let name = title.clone();
                link(id, label)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let action = Action::Run(task.clone());
                        match &about {
                            None => this.start(action, cx),
                            Some(about) => this.open_dialog(
                                Dialog::Confirm {
                                    title: format!("{name}: {label}?"),
                                    text: about.clone(),
                                    yes: label.to_string(),
                                    action
                                },
                                window,
                                cx
                            )
                        }
                    }))
                    .test_support()
            })
            .collect();
        column()
            .items_start()
            .gap(px(7.))
            .mt(px(16.))
            .children(links)
            .into_any_element()
    }

    /// The page of the software `source`.
    pub fn render_details(
        &mut self,
        source: &str,
        window: &mut Window,
        cx: &mut Context<Self>
    ) -> AnyElement {
        if self.catalogue.ready().is_none() {
            return loading("Reading what is on offer…");
        }
        let Some(software) = self.software(source).cloned() else {
            return empty(
                IconName::Package,
                "No longer on offer",
                "The sources in use do not have this package any more.",
                Some(button("home", "Discover", Look::Plain).on_click(
                    cx.listener(|this, _, window, cx| {
                        this.go_top(View::Discover, window, cx);
                    })
                ))
            );
        };
        let beside = Self::page_width(window) > 620.;
        let about = column()
            .flex_1()
            .min_w_0()
            .gap(px(9.))
            // The summary is above already.
            .when(software.description != software.summary, |about| {
                about.child(heading("About", 18.)).child(
                    div()
                        .max_w(px(720.))
                        .text_size(px(15.))
                        .text_color(theme::foreground())
                        .child(markdown(software.description.clone()))
                )
            });
        let tags: Vec<_> = software
            .categories
            .iter()
            .map(|category| {
                let category = *category;
                panel()
                    .id(SharedString::from(format!("in-{}", category.id())))
                    .role(Role::Link)
                    .aria_label(category.title())
                    .px(px(12.))
                    .py(px(4.))
                    .rounded_full()
                    .text_size(px(13.5))
                    .cursor_pointer()
                    .hover(|s| s.border_color(theme::ink(0.16)))
                    .tab_index(0)
                    .focus_visible(|s| s.border_color(theme::link()))
                    .child(category.title())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.go(View::Category(category), cx);
                    }))
                    .test_support()
            })
            .collect();
        let facts = self.render_facts(&software, cx);
        column()
            .child(self.render_top(&software, cx))
            .children(self.render_shots(&software, cx))
            .child(
                div()
                    .flex()
                    .map(|d| {
                        if beside {
                            d.flex_row().items_start().gap(px(40.))
                        } else {
                            d.flex_col().gap(px(24.))
                        }
                    })
                    .child(about.child(
                        row().flex_wrap().gap(px(8.)).mt(px(8.)).children(tags)
                    ))
                    .child(facts)
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_licence_fits_a_line() {
        assert_eq!(license("GPL-2.0-or-later"), "GPL-2.0-or-later");
        assert_eq!(
            license("GPL-3.0-or-later AND (LGPL-2.1-only OR MIT)"),
            "GPL-3.0-or-later and 2 more"
        );
        assert_eq!(license(""), "Not stated");
    }

    #[test]
    fn a_recipe_is_linked_where_the_registry_is() {
        let catalogue = crate::testing::catalogue();
        let btop = catalogue.named("btop").expect("btop");
        assert_eq!(
            recipe_url("https://gitlab.com/a/b.git", btop).as_deref(),
            Some("https://gitlab.com/a/b/-/blob/HEAD/main/btop/btop.pkg.lua")
        );
        assert_eq!(recipe_url("/srv/registry", btop), None);
    }
}
