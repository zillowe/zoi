//! Where software comes from, and what is trusted: a tab for the registries,
//! one for the keys, and one for Zoi's extensions.

use gpui_kit::assets::IconName;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, IntoElement, ParentElement,
    StatefulInteractiveElement, Styled, TestSupportExt as _, px
};
use zoi_core::types::Scope;

use crate::app::{Dialog, SoftwareCenter, View};
use crate::model::{Action, Purpose, Task};
use crate::pages::chores::{Chore, Does};
use crate::pages::terminal::Topic;
use crate::pages::{page_title, tabs};
use crate::questions::Question;
use crate::theme;
use crate::widgets::{Look, button, column, link, panel, row, text, well};

/// The tabs of the page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Tab {
    /// The registries, and their repositories in use.
    #[default]
    Registries,
    /// The keys packages are signed with.
    Keys,
    /// Extensions of Zoi.
    Extensions
}

impl Tab {
    /// Every tab with its name, in the order they are shown.
    pub const ALL: [(Self, &'static str); 3] = [
        (Self::Registries, "Registries"),
        (Self::Keys, "Keys"),
        (Self::Extensions, "Extensions")
    ];
}

/// What can be done with keys.
#[rustfmt::skip]
const KEYS: &[Chore] = &[
    Chore { title: "Keys you trust", about: "Packages signed with one of them are accepted.",
        buttons: &[("keys", "Show", Does::Show(&["pgp", "list"])), ("key", "Add", Does::Ask(Question::Key))] },
];

/// What can be done with extensions.
#[rustfmt::skip]
const EXTENSIONS: &[Chore] = &[
    Chore { title: "Extensions of Zoi", about: "They change how Zoi is set up.",
        buttons: &[("extension", "Add", Does::Ask(Question::AddExtension)), ("extension-remove", "Remove", Does::Ask(Question::RemoveExtension))] },
];

impl SoftwareCenter {
    /// The registries in use.
    fn render_registries(&self, cx: &mut Context<Self>) -> AnyElement {
        let sources: Vec<_> = self
            .sources
            .iter()
            .map(|source| {
                let handle = source.handle.clone();
                let name = source.name.clone();
                let remove = (!source.main).then(|| {
                    link(format!("drop-{handle}"), "Remove")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open_dialog(
                                Dialog::Confirm {
                                    title: format!("Stop using {name}?"),
                                    text: "What you installed from it stays, \
                                           but gets no more updates."
                                        .to_string(),
                                    yes: "Remove".to_string(),
                                    action: Action::Run(Task::new(
                                        format!("Removing {name}"),
                                        &["sync", "remove", &handle],
                                        Scope::User,
                                        Purpose::Change
                                    ))
                                },
                                window,
                                cx
                            );
                        }))
                        .test_support()
                });
                panel()
                    .p(px(18.))
                    .flex()
                    .flex_row()
                    .items_start()
                    .gap(px(16.))
                    .child(well(IconName::Package, 44., theme::primary()))
                    .child(
                        column()
                            .flex_1()
                            .min_w_0()
                            .child(
                                text(source.name.clone(), 17., theme::strong())
                                    .font_weight(theme::semibold())
                            )
                            .when(!source.description.is_empty(), |c| {
                                c.child(text(
                                    source.description.clone(),
                                    14.,
                                    theme::muted_foreground()
                                ))
                            })
                            .child(
                                text(
                                    source.url.clone(),
                                    13.,
                                    theme::muted_foreground()
                                )
                                .font_family(theme::mono())
                                .truncate()
                            )
                            .child(
                                row()
                                    .gap(px(7.))
                                    .mt(px(10.))
                                    .flex_wrap()
                                    .children(source.repos.iter().map(
                                        |repo| {
                                            text(
                                                repo.clone(),
                                                13.,
                                                theme::secondary_foreground()
                                            )
                                            .px(px(10.))
                                            .py(px(2.))
                                            .rounded_full()
                                            .bg(theme::ink(0.07))
                                        }
                                    ))
                            )
                    )
                    .child(
                        text(
                            format!("{} packages", source.count),
                            14.,
                            theme::muted_foreground()
                        )
                        .flex_shrink_0()
                    )
                    .children(remove)
            })
            .collect();
        column()
            .gap(px(10.))
            .children(sources)
            .child(Topic::Registry.note().mt(px(14.)))
            .into_any_element()
    }

    /// The page's heading, with what can be done with registries on their
    /// tab.
    fn sources_title(&self, tab: Tab, cx: &mut Context<Self>) -> AnyElement {
        let title = page_title(
            "Sources",
            "Where software comes from, and what Zoi trusts."
        );
        if tab != Tab::Registries {
            return title.into_any_element();
        }
        let checking = self
            .jobs
            .iter()
            .any(|j| matches!(j.action, Action::Refresh { .. }));
        title
            .child(
                button("add-repo", "Add a repository", Look::Plain).on_click(
                    cx.listener(|this, _, window, cx| {
                        this.open_dialog(
                            Dialog::Ask(Question::Repository),
                            window,
                            cx
                        );
                    })
                )
            )
            .child(
                button("add-registry", "Add a registry", Look::Plain).on_click(
                    cx.listener(|this, _, window, cx| {
                        this.open_dialog(
                            Dialog::Ask(Question::Registry),
                            window,
                            cx
                        );
                    })
                )
            )
            .child(
                button("check", "Fetch again", Look::Plain)
                    .disabled(checking)
                    .on_click(
                        cx.listener(|this, _, _, cx| this.check_again(cx))
                    )
            )
            .into_any_element()
    }

    /// The page, at `tab`.
    pub fn render_sources(
        &self,
        tab: Tab,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let all = Tab::ALL.to_vec();
        let content = match tab {
            Tab::Registries => self.render_registries(cx),
            Tab::Keys => Self::render_chores(None, KEYS, cx),
            Tab::Extensions => Self::render_chores(None, EXTENSIONS, cx)
        };
        column()
            .child(self.sources_title(tab, cx))
            .child(tabs("sources-tabs", all, tab, View::Sources, cx))
            .child(content)
            .into_any_element()
    }
}
