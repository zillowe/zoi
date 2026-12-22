//! Lists of software: of one kind, for one purpose, what is installed, and
//! what a search finds.

use gpui_kit::assets::IconName;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, InteractiveElement, IntoElement, ParentElement, Role,
    SharedString, StatefulInteractiveElement, Styled, TestSupportExt as _,
    Window, div, px
};
use zoi_core::types::Scope;

use crate::app::{PAGE, SoftwareCenter, View};
use crate::catalogue::Filter;
use crate::model::{Kind, Software};
use crate::pages::{empty, loading, page_title};
use crate::theme;
use crate::widgets::{Look, button, column, grid, icon, list, pill, row, text};

/// Where `software` can go, or is.
fn place_of(software: &Software) -> (IconName, &'static str) {
    let scopes: Vec<Scope> = if software.is_installed() {
        software.installed.iter().map(|i| i.scope).collect()
    } else {
        software.offered_scopes()
    };
    match (
        scopes.contains(&Scope::User),
        scopes.contains(&Scope::System)
    ) {
        (true, true) if software.is_installed() => {
            (IconName::Users, "System and user")
        }
        (true, true) => (IconName::User, "System or user"),
        (true, false) => (IconName::User, "User"),
        _ => (IconName::Users, "System")
    }
}

/// `scope` with its icon, small.
pub fn scope_tag(name: IconName, label: &'static str) -> AnyElement {
    row()
        .gap(px(6.))
        .flex_shrink_0()
        .child(icon(name, 13., theme::muted_foreground()))
        .child(text(label, 13., theme::muted_foreground()))
        .into_any_element()
}

impl SoftwareCenter {
    /// A row of a list.
    fn software_row(
        &self,
        software: &Software,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let source = software.source.clone();
        let (place, label) = place_of(software);
        row()
            .id(SharedString::from(format!(
                "row-{}",
                software.short_source()
            )))
            .role(Role::Link)
            .aria_label(SharedString::from(software.title.clone()))
            .aria_description(SharedString::from(software.summary.clone()))
            .gap(px(15.))
            .px(px(16.))
            .py(px(12.))
            .cursor_pointer()
            .hover(|s| s.bg(theme::ink(0.035)))
            .tab_index(0)
            .focus_visible(|s| s.bg(theme::tint(0.14)))
            .child(self.icon_of(software, 40., cx))
            .child(
                column()
                    .flex_1()
                    .min_w_0()
                    .child(
                        row()
                            .gap(px(10.))
                            .items_baseline()
                            .child(
                                text(
                                    software.title.clone(),
                                    15.5,
                                    theme::strong()
                                )
                                .font_weight(theme::medium())
                                .flex_shrink_0()
                            )
                            .child(
                                text(
                                    software.short_source(),
                                    13.,
                                    theme::muted_foreground()
                                )
                                .font_family(theme::mono())
                                .min_w_0()
                                .truncate()
                            )
                    )
                    .child(
                        text(
                            software.summary.clone(),
                            13.5,
                            theme::muted_foreground()
                        )
                        .truncate()
                    )
            )
            .child(scope_tag(place, label))
            .child(self.state_button(software, cx))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.go(View::Details(source.clone()), cx);
            }))
            .test_support()
            .into_any_element()
    }

    /// A choice that limits the list.
    fn filter_pill(
        &self,
        id: &'static str,
        label: &'static str,
        filter: Filter,
        cx: &mut Context<Self>
    ) -> AnyElement {
        pill(id, label, self.filter == filter)
            .on_click(cx.listener(move |this, _, _, cx| {
                this.filter = filter;
                this.shown = PAGE;
                cx.notify();
            }))
            .into_any_element()
    }

    /// The choices above a list.
    fn render_filters(&self, cx: &mut Context<Self>) -> AnyElement {
        let user = self.filter.user_scope;
        let of = |kind: Option<Kind>| Filter {
            kind,
            ..self.filter
        };
        let kinds = !matches!(self.view, View::Browse(_));
        row()
            .gap(px(8.))
            .flex_wrap()
            .mb(px(16.))
            .when(kinds, |r| {
                r.child(self.filter_pill(
                    "kind-all",
                    "Everything",
                    of(None),
                    cx
                ))
                .child(self.filter_pill(
                    "kind-app",
                    "Apps",
                    of(Some(Kind::App)),
                    cx
                ))
                .child(self.filter_pill(
                    "kind-tool",
                    "Terminal tools",
                    of(Some(Kind::Tool)),
                    cx
                ))
                .child(self.filter_pill(
                    "kind-library",
                    "Libraries",
                    of(Some(Kind::Library)),
                    cx
                ))
                .child(div().flex_1())
            })
            .child(pill("user-scope", "No password needed", user).on_click(
                cx.listener(|this, _, _, cx| {
                    this.filter.user_scope = !this.filter.user_scope;
                    this.shown = PAGE;
                    cx.notify();
                })
            ))
            .into_any_element()
    }

    /// The list the window is at.
    pub fn render_browse(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let Some(catalogue) = self.catalogue.ready() else {
            return loading("Reading what is on offer…");
        };
        let mut filter = self.filter;
        let mut found: Vec<Software> = match &self.view {
            View::Search => catalogue.search(&self.query, filter),
            View::Category(category) => {
                filter.category = Some(*category);
                let mut found = catalogue.browse(filter);
                found.sort_by_key(|s| s.kind);
                found
            }
            View::Installed => {
                filter.installed = true;
                let mut found = catalogue.browse(filter);
                // What was asked for before what only came with it.
                found.sort_by_key(|s| {
                    (!s.installed.iter().any(|i| i.direct), s.kind)
                });
                found
            }
            View::Browse(kind) => {
                filter.kind = Some(*kind);
                catalogue.browse(filter)
            }
            _ => Vec::new()
        }
        .into_iter()
        .cloned()
        .collect();
        let count = found.len();
        found.truncate(self.shown);

        let counted = |what: &str| match count {
            1 => format!("1 {what}"),
            n => format!("{n} {what}s")
        };
        let title = match &self.view {
            View::Category(category) => {
                Some(page_title(category.title(), &counted("package")))
            }
            View::Installed => {
                Some(page_title("Installed", &counted("package")))
            }
            View::Browse(Kind::App) => {
                Some(page_title("Apps", &counted("app")))
            }
            View::Browse(_) => {
                Some(page_title("Terminal tools", &counted("tool")))
            }
            _ => None
        };
        let cards = matches!(self.view, View::Browse(Kind::App));
        let nothing = found.is_empty();
        let content = if nothing {
            match &self.view {
                View::Search => empty(
                    IconName::Search,
                    "Nothing found",
                    "Try fewer or other words, or look in Everything.",
                    None
                ),
                View::Installed => empty(
                    IconName::Package,
                    "Nothing installed by Zoi",
                    "What you install here or with the zoi command is listed \
                     here.",
                    None
                ),
                _ => empty(
                    IconName::Package,
                    "Nothing here yet",
                    "The sources in use offer nothing of this kind.",
                    None
                )
            }
        } else if cards {
            let items = found.iter().map(|s| self.card(s, cx)).collect();
            grid(Self::card_columns(window), 10., items).into_any_element()
        } else {
            list(found.iter().map(|s| self.software_row(s, cx)).collect())
                .into_any_element()
        };
        column()
            .children(title)
            .child(self.render_filters(cx))
            .child(content)
            .when(count > found.len(), |page| {
                page.child(
                    row().mt(px(16.)).justify_center().child(
                        button(
                            "more",
                            format!("Show more of {count}"),
                            Look::Plain
                        )
                        .on_click(cx.listener(
                            |this, _, _, cx| {
                                this.shown += PAGE;
                                cx.notify();
                            }
                        ))
                    )
                )
            })
            .into_any_element()
    }
}
