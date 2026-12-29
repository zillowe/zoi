//! The front page: today's application, the categories, and rows of
//! software.

use gpui_kit::assets::IconName;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, InteractiveElement, IntoElement, ParentElement, Role,
    SharedString, StatefulInteractiveElement, Styled, TestSupportExt as _,
    Window, div, img, linear_color_stop, linear_gradient, px
};
use napled::ThemeMode;

use crate::app::{SoftwareCenter, View};
use crate::catalogue::{Filter, List, Order, is_for_others};
use crate::flatpak::{Found, Known};
use crate::model::{Category, Kind, Origin, Software};
use crate::pages::{empty, loading, sources};
use crate::palette::Palette;
use crate::theme;
use crate::widgets::{
    Look, button, category_color, category_icon, column, grid, heading, link,
    panel, row, text, well
};

/// What to say when nothing is on offer, as a title and a line. When Flatpak
/// itself failed, nobody knows whether it has sources.
fn why_nothing(flatpak: &Known) -> (&'static str, String) {
    let why = match &flatpak.found {
        Found::Failing(why) => Some(why),
        // The first is enough: the others mostly fail for the same reason.
        Found::Ready(_) => flatpak.state.unread.first(),
        Found::NoLibrary => {
            return (
                "Flatpak's library is missing",
                "What Flatpak offers is not known without it, and nothing \
                 else is on offer. Sources, Flatpak says how to get it."
                    .to_string()
            );
        }
        Found::Absent | Found::TooOld(_) => None
    };
    match why {
        Some(why) => (
            "Flatpak failed or took too long",
            format!(
                "What it offers is not known, and nothing else is on offer. \
                 {why}"
            )
        ),
        None => (
            "Nothing is on offer",
            "Your sources could not be reached, or there are none yet. Look \
             whether this computer is online, then check again."
                .to_string()
        )
    }
}

/// How tall today's application is.
const HERO: f32 = 256.;

impl SoftwareCenter {
    /// Today's application, tinted with the colours of its first screenshot.
    fn render_featured(
        &self,
        software: &Software,
        window: &Window,
        cx: &mut Context<Self>
    ) -> Option<AnyElement> {
        let shot = &software.screenshots.first()?.picture;
        self.pictures
            .update(cx, |pictures, cx| pictures.want(shot, true, cx));
        let pictures = self.pictures.read(cx);
        let file = pictures.path(shot);
        let palette = pictures.palette(shot).unwrap_or(Palette::NEUTRAL);
        let mode = theme::mode();
        let (start, end) = palette.card(mode);
        let (button_color, label_color) = palette.button(mode);
        let source = software.source.clone();
        let width = Self::page_width(window);
        let words = (width * 0.43).min(470.);
        let label = if software.is_from_zoi() {
            "Today's app".to_string()
        } else {
            let from = self.sources_of(software).into_iter().next();
            format!("Today's app, from {}", from.unwrap_or_default())
        };
        Some(
            div()
                .id("featured")
                .relative()
                .w_full()
                .h(px(HERO))
                .overflow_hidden()
                .rounded(px(14.))
                // Night's gradient ends in the black of the window.
                .when(mode == ThemeMode::Night, |hero| {
                    hero.border_1().border_color(theme::popover_border())
                })
                .bg(linear_gradient(
                    100.,
                    linear_color_stop(start, 0.),
                    linear_color_stop(end, 0.8)
                ))
                .child(
                    column()
                        .w(px(words))
                        .h_full()
                        .pl(px(32.))
                        .justify_center()
                        .child(
                            text(label, 14., palette.accent(mode))
                                .font_weight(theme::medium())
                                .mb(px(10.))
                        )
                        .child(
                            row()
                                .gap(px(13.))
                                .child(self.icon_of(software, 42., cx))
                                .child(
                                    heading(software.title.clone(), 29.)
                                        .min_w_0()
                                        .truncate()
                                )
                        )
                        .child(
                            text(
                                software.summary.clone(),
                                15.5,
                                theme::hero_text(mode)
                            )
                            .mt(px(11.))
                            .mb(px(20.))
                            .line_clamp(2)
                            .text_ellipsis()
                        )
                        .child(
                            row().child(
                                button(
                                    "featured-view",
                                    format!("View {}", software.title),
                                    Look::Tinted(button_color, label_color)
                                )
                                .on_click(
                                    cx.listener(move |this, _, _, cx| {
                                        this.go(
                                            View::Details(source.clone()),
                                            cx
                                        );
                                    })
                                )
                            )
                        )
                )
                .when_some(file, |hero, file| {
                    hero.child(
                        img(file)
                            .absolute()
                            .left(px(words + 34.))
                            .top(px(28.))
                            .w(px((width - words - 34.) * 1.12))
                            .rounded(px(10.))
                            .shadow_xl()
                    )
                })
                .test_support()
                .into_any_element()
        )
    }

    /// The categories with anything in them, as many as fit.
    fn render_categories(
        &self,
        window: &Window,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let Some(catalogue) = self.catalogue.ready() else {
            return div().into_any_element();
        };
        let columns = match Self::page_width(window) {
            w if w < 700. => 4,
            w if w < 1150. => 6,
            _ => 9
        };
        let present: Vec<Category> = catalogue
            .categories()
            .iter()
            .copied()
            .take(columns)
            .collect();
        let items = present
            .iter()
            .map(|category| {
                let category = *category;
                panel()
                    .id(SharedString::from(format!(
                        "category-{}",
                        category.id()
                    )))
                    .role(Role::Link)
                    .aria_label(category.title())
                    .h(px(50.))
                    .px(px(9.))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(9.))
                    .rounded(px(10.))
                    .text_size(px(13.5))
                    .cursor_pointer()
                    .hover(|s| s.border_color(theme::muted_foreground()))
                    .tab_index(0)
                    .focus_visible(|s| s.border_color(theme::link()))
                    .child(well(
                        category_icon(category),
                        32.,
                        category_color(category)
                    ))
                    .child(div().min_w_0().truncate().child(category.title()))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.go(View::Category(category), cx);
                    }))
                    .test_support()
                    .into_any_element()
            })
            .collect();
        grid(present.len().max(1), 10., items).into_any_element()
    }

    /// A heading over cards, with a link to `more`: everything of a kind,
    /// from one source if that is given.
    fn render_row(
        &self,
        title: &str,
        software: &[&Software],
        more: Option<(Kind, Option<Origin>)>,
        window: &Window,
        cx: &mut Context<Self>
    ) -> Option<AnyElement> {
        if software.is_empty() {
            return None;
        }
        let cards = software.iter().map(|s| self.card(s, cx)).collect();
        Some(
            column()
                .gap(px(11.))
                .child(
                    row()
                        .child(
                            div()
                                .flex_1()
                                .child(heading(title.to_string(), 18.))
                        )
                        .when_some(more, |r, (kind, from)| {
                            r.child(
                                link(
                                    SharedString::from(format!("all-{title}")),
                                    "See all"
                                )
                                .on_click(
                                    cx.listener(move |this, _, _, cx| {
                                        this.go(View::Browse(kind), cx);
                                        this.filter.from = from;
                                    })
                                )
                            )
                        })
                )
                .child(grid(Self::card_columns(window), 10., cards))
                .into_any_element()
        )
    }

    /// The rows the distribution chose, or the first of each kind.
    fn render_rows(
        &self,
        window: &Window,
        cx: &mut Context<Self>
    ) -> Vec<AnyElement> {
        let Some(catalogue) = self.catalogue.ready() else {
            return Vec::new();
        };
        let columns = Self::card_columns(window);
        let chosen: Vec<(String, Vec<&Software>)> = self
            .options
            .config
            .sections
            .iter()
            .map(|section| {
                let packages = section
                    .packages
                    .iter()
                    .filter_map(|name| catalogue.named(name))
                    .collect();
                (section.title.clone(), packages)
            })
            .collect();
        if chosen.iter().any(|(_, packages)| !packages.is_empty()) {
            return chosen
                .iter()
                .filter_map(|(title, packages)| {
                    let kind = packages.first()?.kind;
                    let more = packages
                        .iter()
                        .all(|s| s.kind == kind)
                        .then_some((kind, None));
                    self.render_row(title, packages, more, window, cx)
                })
                .collect();
        }
        [("Apps", Kind::App, 2), ("For your terminal", Kind::Tool, 3)]
            .into_iter()
            .filter_map(|(title, kind, lines)| {
                let mut found = catalogue.list(&List {
                    query: String::new(),
                    filter: Filter {
                        kind: Some(kind),
                        ..Filter::default()
                    },
                    order: Order::Popular
                });
                found.truncate(columns * lines);
                self.render_row(title, &found, Some((kind, None)), window, cx)
            })
            .collect()
    }

    /// Some of what only Flatpak has, which is another selection every day.
    fn render_more_flatpaks(
        &self,
        window: &Window,
        cx: &mut Context<Self>
    ) -> Option<AnyElement> {
        let featured = self.featured().map(|s| &s.source);
        let found: Vec<&Software> = self
            .catalogue
            .ready()?
            .suggested(self.options.day)
            .into_iter()
            .filter(|s| {
                s.is_flatpak() && !s.is_here() && Some(&s.source) != featured
            })
            .take(Self::card_columns(window) * 2)
            .collect();
        self.render_row(
            "More from Flatpak",
            &found,
            Some((Kind::App, Some(Origin::Flatpak))),
            window,
            cx
        )
    }

    /// Whether it is not known yet what is featured today: it can be one of
    /// Flatpak's, which is looked at after what Zoi has. Showing another one
    /// until then would be wrong.
    fn awaits_featured(&self) -> bool {
        self.options.live
            && !self.knows_flatpak()
            && self.options.config.featured.is_empty()
            && is_for_others(self.options.day)
    }

    /// What the front page says when no source offers anything.
    fn render_nothing(&self, cx: &mut Context<Self>) -> AnyElement {
        if self.checking || self.listing || !self.knows_flatpak() {
            return loading("Fetching what is on offer…");
        }
        let (title, line) = why_nothing(&self.flatpak);
        column()
            .child(empty(
                IconName::Compass,
                title,
                &line,
                Some(
                    button("discover-check", "Check again", Look::Primary)
                        .on_click(
                            cx.listener(|this, _, _, cx| this.check_again(cx))
                        )
                )
            ))
            .child(row().mt(px(14.)).justify_center().child(
                link("discover-sources", "See your sources").on_click(
                    cx.listener(|this, _, window, cx| {
                        let tab = sources::Tab::Registries;
                        this.go_top(View::Sources(tab), window, cx);
                    })
                )
            ))
            .into_any_element()
    }

    /// The front page.
    pub fn render_discover(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>
    ) -> AnyElement {
        if self.catalogue.ready().is_none() {
            return loading("Reading what is on offer…");
        }
        let featured = if self.awaits_featured() {
            Some(
                div()
                    .w_full()
                    .h(px(HERO))
                    .rounded(px(14.))
                    .bg(theme::card())
                    .into_any_element()
            )
        } else {
            self.featured()
                .cloned()
                .and_then(|s| self.render_featured(&s, window, cx))
        };
        let mut rows = self.render_rows(window, cx);
        rows.extend(self.render_more_flatpaks(window, cx));
        if rows.is_empty() && (featured.is_none() || self.awaits_featured()) {
            return self.render_nothing(cx);
        }
        column()
            .gap(px(20.))
            .map(|page| match featured {
                Some(card) => page.child(card),
                None => page.child(heading("Discover", 29.).mt(px(4.)))
            })
            .child(self.render_categories(window, cx))
            .children(rows)
            .into_any_element()
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn a_flatpak_that_fails_is_not_taken_for_no_sources() {
        let slow = "Flatpak could not be asked: There was no answer in time.";
        let failing = Known {
            found: Found::Failing(slow.to_string()),
            ..Known::default()
        };
        let mut unlisted = crate::testing::flatpak_with(|_| false);
        assert_eq!(why_nothing(&unlisted).0, "Nothing is on offer");
        unlisted.state.unread = vec![slow.to_string(); 2];
        for known in [failing, unlisted] {
            let (title, line) = why_nothing(&known);
            assert_eq!(title, "Flatpak failed or took too long");
            assert_eq!(line.matches(slow).count(), 1, "{line}");
            assert!(!line.contains("online"), "{line}");
        }
        let without = Known {
            found: Found::NoLibrary,
            ..Known::default()
        };
        assert_eq!(why_nothing(&without).0, "Flatpak's library is missing");
        // Without Flatpak it is about the other sources.
        assert_eq!(why_nothing(&Known::default()).0, "Nothing is on offer");
        // A remote that cannot be reached is no fault of Flatpak's.
        let mut offline = crate::testing::flatpak_with(|_| true);
        offline.unread = vec!["Flathub: no network".to_string()];
        assert_eq!(why_nothing(&offline).0, "Nothing is on offer");
    }
}
