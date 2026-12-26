//! Lists of software: of one kind, for one purpose, what is installed, and
//! what a search finds.

use gpui_kit::assets::IconName;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, InteractiveElement, IntoElement, ParentElement, Role,
    SharedString, StatefulInteractiveElement, Styled, TestSupportExt as _,
    Window, div, px
};
use napled::prelude::{Checkbox, Toggle};
use zoi_core::types::Scope;

use crate::app::{PAGE, SoftwareCenter, View};
use crate::catalogue::{Filter, List, Order};
use crate::model::{Kind, Software};
use crate::pages::{empty, loading, page_title};
use crate::theme;
use crate::widgets::{
    Look, button, column, grid, icon, list, pill, pills, row, text
};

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
        let ticked = self.chosen.as_ref().map(|c| c.contains(&source));
        let picked = source.clone();
        // What there is to do about it: remove it, or install it.
        let can = software.is_installed() == (self.view == View::Installed)
            && (software.is_installed()
                || !software.offered_scopes().is_empty())
            && !self.is_busy(&source);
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
            .when_some(ticked, |r, on| {
                r.child(
                    Checkbox::new(SharedString::from(format!(
                        "choose-{}",
                        software.short_source()
                    )))
                    .aria_label(format!("Select {}", software.title))
                    .checked(on)
                    .disabled(!can)
                    .on_change(cx.listener(
                        move |this, on: &bool, _, cx| {
                            this.choose(&picked, *on, cx);
                        }
                    ))
                )
            })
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
            .when(software.orphan, |r| {
                r.child(scope_tag(IconName::Unlink, "From no source"))
            })
            .child(scope_tag(place, label))
            // While some are chosen, only that is done here.
            .when(ticked.is_none(), |r| {
                r.child(self.state_button(software, cx))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.go(View::Details(source.clone()), cx);
                    }))
            })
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
    ) -> Toggle {
        pill(id, label, self.filter == filter).on_change(cx.listener(
            move |this, _: &bool, _, cx| {
                this.filter = filter;
                this.shown = PAGE;
                cx.notify();
            }
        ))
    }

    /// The buttons that choose several.
    fn render_select(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let Some(chosen) = &self.chosen else {
            return vec![
                button("select", "Select", Look::Open)
                    .aria_label("Select several")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.chosen = Some(Vec::new());
                        cx.notify();
                    }))
                    .into_any_element(),
            ];
        };
        let removes = self.view == View::Installed;
        let (does, look) = if removes {
            ("Remove", Look::Danger)
        } else {
            ("Install", Look::Primary)
        };
        vec![
            button("stop-selecting", "Cancel", Look::Plain)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.chosen = None;
                    cx.notify();
                }))
                .into_any_element(),
            button("chosen", format!("{does} {}", chosen.len()), look)
                .disabled(chosen.is_empty())
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.ask_about_chosen(removes, window, cx);
                }))
                .into_any_element(),
        ]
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
                r.child(pills([
                    self.filter_pill("kind-all", "Everything", of(None), cx),
                    self.filter_pill(
                        "kind-app",
                        "Apps",
                        of(Some(Kind::App)),
                        cx
                    ),
                    self.filter_pill(
                        "kind-tool",
                        "Terminal tools",
                        of(Some(Kind::Tool)),
                        cx
                    ),
                    self.filter_pill(
                        "kind-library",
                        "Libraries",
                        of(Some(Kind::Library)),
                        cx
                    )
                ]))
                .child(div().flex_1())
            })
            .child(pill("user-scope", "No password needed", user).on_change(
                cx.listener(|this, on: &bool, _, cx| {
                    this.filter.user_scope = *on;
                    this.shown = PAGE;
                    cx.notify();
                })
            ))
            .when(!kinds, |r| r.child(div().flex_1()))
            .children(self.render_select(cx))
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
        let mut query = String::new();
        let mut order = Order::Best;
        match &self.view {
            View::Search => query.clone_from(&self.query),
            View::Category(category) => {
                filter.category = Some(*category);
                order = Order::Kind;
            }
            View::Installed => {
                filter.installed = true;
                order = Order::Asked;
            }
            View::Browse(kind) => filter.kind = Some(*kind),
            _ => {}
        }
        let mut found = catalogue.list(&List {
            query,
            filter,
            order
        });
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
        // A list has room for the ticks.
        let cards = matches!(self.view, View::Browse(Kind::App))
            && self.chosen.is_none();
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
            .children(self.render_terminal_hint(cx))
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
