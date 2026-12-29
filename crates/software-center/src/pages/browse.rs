//! Lists of software: of one kind, for one purpose, what is installed, and
//! what a search finds.

use gpui_kit::assets::IconName;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, InteractiveElement, IntoElement, ParentElement, Role,
    SharedString, StatefulInteractiveElement, Styled, TestSupportExt as _,
    Window, div, px
};
use napled::prelude::{Button, Checkbox, Spinner, Toggle};
use zoi_core::types::Scope;

use crate::app::{Load, PAGE, SoftwareCenter, View};
use crate::catalogue::{Filter, List, Order, Origin};
use crate::look::{Holder, Holders};
use crate::model::{Kind, Software};
use crate::pages::{empty, loading, page_title, sources};
use crate::theme;
use crate::widgets::{
    Look, button, column, grid, heading, icon, link, list, pill, pills, row,
    text
};
use crate::zoi::whole_package;

/// Where `software` can go, or is.
fn place_of(software: &Software) -> (IconName, &'static str) {
    match (
        software.goes_to(Scope::User),
        software.goes_to(Scope::System)
    ) {
        (true, true) if software.is_here() => {
            (IconName::Users, "System and user")
        }
        (true, true) => (IconName::User, "System or user"),
        (true, false) => (IconName::User, "User"),
        _ => (IconName::Users, "System")
    }
}

/// `scope` with its icon, small.
pub fn scope_tag(name: IconName, label: impl Into<SharedString>) -> AnyElement {
    row()
        .gap(px(6.))
        .flex_shrink_0()
        .child(icon(name, 13., theme::muted_foreground()))
        .child(text(label, 13., theme::muted_foreground()))
        .into_any_element()
}

impl SoftwareCenter {
    /// A row of a list.
    pub(super) fn software_row(
        &self,
        software: &Software,
        cx: &mut Context<Self>
    ) -> AnyElement {
        self.row_to(software, &software.source, cx)
    }

    /// A row of a list for `software` that leads to the page of `target`.
    pub(super) fn row_to(
        &self,
        software: &Software,
        target: &str,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let source = software.source.clone();
        let target = target.to_string();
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
            .children(
                self.source_tag(software)
                    .map(|(name, from)| scope_tag(name, from))
            )
            .child(scope_tag(place, label))
            // While some are chosen, only that is done here.
            .when(ticked.is_none(), |r| {
                r.child(self.state_button(software, cx))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.go(View::Details(target.clone()), cx);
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
                // It may be limited to what the store is not asked for.
                this.look_in_store(cx);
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

    /// The choice of where software is from, once others than Zoi have any.
    fn render_origins(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let has_flatpaks = self.catalogue.ready()?.has_flatpaks();
        let has_snaps = self.offers_snaps();
        if !has_flatpaks && !has_snaps {
            return None;
        }
        let of = |from| Filter {
            from,
            ..self.filter
        };
        let all = [
            ("from-all", "Every source", None, true),
            ("from-zoi", "Zoi", Some(Origin::Zoi), true),
            (
                "from-flatpak",
                "Flatpak",
                Some(Origin::Flatpak),
                has_flatpaks
            ),
            ("from-snap", "Snap", Some(Origin::Snap), has_snaps)
        ]
        .into_iter()
        .filter(|(.., is_there)| *is_there)
        .map(|(id, label, from, _)| self.filter_pill(id, label, of(from), cx));
        Some(row().mb(px(16.)).child(pills(all)).into_any_element())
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
        let in_store = self.found_in_store(&found);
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
                // What is found below takes its place.
                View::Search
                    if self.looked().is_some() || self.is_only_store() =>
                {
                    div().into_any_element()
                }
                View::Search => column()
                    .child(empty(
                        IconName::Search,
                        // The store has a part of its own below.
                        if self.snaps.search.is_some() {
                            "Your other sources have nothing"
                        } else {
                            "Nothing found"
                        },
                        "Try fewer or other words, or look in Everything. A \
                         package can also have another name than its command.",
                        Some(self.look_button(cx))
                    ))
                    .child(row().mt(px(14.)).justify_center().child(
                        link("add-source", "Add a source").on_click(
                            cx.listener(|this, _, window, cx| {
                                let tab = sources::Tab::Registries;
                                this.go_top(View::Sources(tab), window, cx);
                            })
                        )
                    ))
                    .into_any_element(),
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
            .children(self.render_origins(cx))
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
            .children(self.render_within(nothing, cx))
            .children(self.render_store(&in_store, cx))
            .into_any_element()
    }

    /// What was found in packages for the search as it is now.
    fn looked(&self) -> Option<&Load<Holders>> {
        self.within
            .as_ref()
            .filter(|(term, _)| *term == self.query.trim())
            .map(|(_, found)| found)
    }

    /// Looks for a command or file named as what is searched for.
    fn look_button(&self, cx: &mut Context<Self>) -> Button {
        button(
            "look-within",
            format!("Look for a command or file called {}", self.query.trim()),
            Look::Plain
        )
        .on_click(cx.listener(|this, _, _, cx| this.look_within(false, cx)))
    }

    /// The packages that have a command or file named as what is searched
    /// for, or the button that looks for them, below what was found. When
    /// that was `nothing`, the button is there already.
    fn render_within(
        &self,
        nothing: bool,
        cx: &mut Context<Self>
    ) -> Option<AnyElement> {
        if self.view != View::Search || self.query.trim().is_empty() {
            return None;
        }
        let quiet = |line: String| text(line, 14.5, theme::muted_foreground());
        let term = self.query.trim();
        let content = match self.looked() {
            None if nothing => return None,
            None => {
                return Some(
                    row()
                        .mt(px(18.))
                        .justify_center()
                        .child(self.look_button(cx))
                        .into_any_element()
                );
            }
            Some(Load::Loading) => row()
                .gap(px(10.))
                .child(Spinner::new())
                .child(quiet("Looking into the packages…".to_string())),
            Some(Load::Failed(error)) => row().child(quiet(error.clone())),
            Some(Load::Ready(found)) => {
                let rows: Vec<_> = found
                    .packages
                    .iter()
                    .take(self.shown)
                    .enumerate()
                    .map(|(index, holder)| self.holder_row(index, holder, cx))
                    .collect();
                column()
                    .items_start()
                    .gap(px(12.))
                    .when(rows.is_empty(), |c| {
                        c.child(quiet(format!(
                            "No package has a command or file called {term}."
                        )))
                    })
                    .when(!rows.is_empty(), |c| c.child(list(rows).w_full()))
                    .when(found.packages.len() > self.shown, |c| {
                        c.child(link("more-within", "Show more").on_click(
                            cx.listener(|this, _, _, cx| {
                                this.shown += PAGE;
                                cx.notify();
                            })
                        ))
                    })
                    .when(found.partial, |c| {
                        c.child(
                            link("look-in-all", "Look in more lists of files")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.look_within(true, cx);
                                }))
                        )
                    })
            }
        };
        Some(
            column()
                .gap(px(12.))
                .mt(px(if nothing { 6. } else { 28. }))
                .child(heading("Commands and files", 18.))
                .child(content)
                .into_any_element()
        )
    }

    /// A package that has the command or file.
    fn holder_row(
        &self,
        index: usize,
        holder: &Holder,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let software = self
            .software(&holder.source)
            .or_else(|| self.software(whole_package(&holder.source)));
        let title =
            software.map_or_else(|| holder.name.clone(), |s| s.title.clone());
        // A command is recorded without the folder it goes to.
        let path = holder
            .path
            .strip_prefix("bin/")
            .map_or_else(|| holder.path.clone(), |c| format!("Command {c}"));
        let open = software.map(|s| s.source.clone());
        row()
            .id(SharedString::from(format!("holder-{index}")))
            .role(Role::Link)
            .aria_label(SharedString::from(title.clone()))
            .aria_description(SharedString::from(path.clone()))
            .gap(px(15.))
            .px(px(16.))
            .py(px(12.))
            .children(software.map(|s| self.icon_of(s, 40., cx)))
            .child(
                column()
                    .flex_1()
                    .min_w_0()
                    .child(
                        text(title, 15.5, theme::strong())
                            .font_weight(theme::medium())
                            .truncate()
                    )
                    .child(
                        text(path, 13., theme::muted_foreground())
                            .font_family(theme::mono())
                            .truncate()
                    )
            )
            .children(software.map(|s| self.state_button(s, cx)))
            .when_some(open, |r, source| {
                r.cursor_pointer()
                    .hover(|s| s.bg(theme::ink(0.035)))
                    .tab_index(0)
                    .focus_visible(|s| s.bg(theme::tint(0.14)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.go(View::Details(source.clone()), cx);
                    }))
            })
            .test_support()
            .into_any_element()
    }
}
