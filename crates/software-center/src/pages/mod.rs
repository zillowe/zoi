//! What the window shows: the sidebar, the search field, and a page.

pub mod archive;
pub mod browse;
pub mod chores;
pub mod details;
pub mod dialogs;
pub mod discover;
pub mod firmware;
pub mod flatpak;
pub mod history;
pub mod home;
pub mod maintenance;
pub mod manual;
pub mod review;
pub mod settings;
pub mod setup;
pub mod snap;
pub mod sources;
pub mod system;
pub mod terminal;
pub mod updates;

use std::sync::{Arc, LazyLock};

use gpui_kit::assets::IconName;
use gpui_kit::component::TitleBar;
use gpui_kit::component::input::Input;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, Div, Image, ImageFormat, InteractiveElement,
    IntoElement, MouseButton, ParentElement, Render, Role, SharedString,
    Stateful, StatefulInteractiveElement, Styled, TestSupportExt as _, Window,
    div, img, linear_color_stop, linear_gradient, px
};
use napled::prelude::{Button, Kbd, Progress, Spinner, Tab, Tabs};
use zoi_core::progress::Phase;

use crate::app::{Closing, Load, SoftwareCenter, View};
use crate::form::Target;
use crate::model::{Kind, Origin, Software};
use crate::pages::flatpak::remote_of;
use crate::settings::Prefers;
use crate::theme;
use crate::widgets::{
    self, Look, button, column, heading, icon, icon_button, row, short_link,
    text
};

/// The sidebar's width.
const SIDEBAR: f32 = 222.;

/// Zoi's logo, shown where no distribution gives its own.
static ZOI_LOGO: LazyLock<Arc<Image>> = LazyLock::new(|| {
    Arc::new(Image::from_bytes(
        ImageFormat::Png,
        include_bytes!("../../data/zoi-logo.png").to_vec()
    ))
});

/// The space beside a page.
pub const MARGIN: f32 = 28.;

impl SoftwareCenter {
    /// How wide a page is.
    pub fn page_width(window: &Window) -> f32 {
        f32::from(window.viewport_size().width) - SIDEBAR - 2. * MARGIN
    }

    /// How many cards fit beside each other.
    pub fn card_columns(window: &Window) -> usize {
        match Self::page_width(window) {
            w if w < 780. => 2,
            w if w < 1080. => 3,
            w if w < 1460. => 4,
            _ => 5
        }
    }

    /// The place in the sidebar the window is at: its page, else the last
    /// one on the way to it. A search is nowhere.
    fn root(&self) -> Option<&View> {
        let is_place = |view: &&View| {
            !matches!(
                view,
                View::Search
                    | View::Details(_)
                    | View::Manual(_)
                    | View::Rights(_)
                    | View::Versions(_)
                    | View::Snap(_)
                    | View::Source { .. }
                    | View::Category(_)
                    | View::Terminal
            )
        };
        if self.view == View::Search {
            return None;
        }
        std::iter::once(&self.view)
            .chain(self.back.iter().rev())
            .find(is_place)
    }

    /// A place in the sidebar.
    fn place(
        &self,
        id: &'static str,
        name: IconName,
        label: &'static str,
        view: View,
        count: usize,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let on = self.root().is_some_and(|root| is_same_place(root, &view));
        let (fg, mark) = if on {
            (theme::strong(), theme::link())
        } else {
            (theme::secondary_foreground(), theme::secondary_foreground())
        };
        row()
            .id(id)
            .role(Role::Link)
            .aria_label(label)
            .aria_selected(on)
            .gap(px(12.))
            .h(px(39.))
            .px(px(11.))
            .rounded(theme::radius())
            .border_1()
            .border_color(gpui_kit::transparent_black())
            .text_size(px(15.))
            .text_color(fg)
            .cursor_pointer()
            .tab_index(0)
            .focus_visible(|s| s.border_color(theme::link()))
            .when(on, |r| {
                r.bg(theme::tint(if theme::is_dark() { 0.24 } else { 0.12 }))
            })
            .when(!on, |r| r.hover(|s| s.bg(theme::ink(0.05))))
            .child(icon(name, 17., mark))
            .child(div().flex_1().child(label))
            .when(count > 0, |r| {
                r.child(
                    div()
                        .px(px(7.))
                        .rounded_full()
                        .bg(theme::primary())
                        .text_color(theme::on_primary())
                        .text_size(px(12.))
                        .font_weight(theme::semibold())
                        .child(count.to_string())
                )
            })
            .on_click(cx.listener(move |this, _, window, cx| {
                this.go_top(view.clone(), window, cx);
            }))
            .test_support()
            .into_any_element()
    }

    /// The name at the top of the sidebar, which also moves the window.
    fn render_brand(&self) -> AnyElement {
        let config = &self.options.config;
        row()
            .id("brand")
            .gap(px(11.))
            .px(px(8.))
            .pt(px(18.))
            .pb(px(18.))
            .on_mouse_down(MouseButton::Left, |_, window, _| {
                window.start_window_move();
            })
            .child(match config.logo_for(theme::is_dark()) {
                Some(logo) => img(logo.to_path_buf())
                    .size(px(28.))
                    .flex_shrink_0()
                    .object_fit(gpui_kit::ObjectFit::Contain)
                    .into_any_element(),
                None => img(ZOI_LOGO.clone())
                    .size(px(28.))
                    .flex_shrink_0()
                    .into_any_element()
            })
            .child(
                column()
                    .min_w_0()
                    .child(
                        text(config.name.clone(), 16., theme::strong())
                            .font_weight(theme::semibold())
                            .line_height(px(19.))
                    )
                    .when_some(config.distribution.clone(), |c, name| {
                        c.child(text(name, 12.5, theme::muted_foreground()))
                    })
            )
            .into_any_element()
    }

    /// The sidebar.
    fn render_sidebar(&self, cx: &mut Context<Self>) -> AnyElement {
        let updates = self.count_updates();
        column()
            .w(px(SIDEBAR))
            .h_full()
            .flex_shrink_0()
            .px(px(12.))
            .pb(px(14.))
            .gap(px(3.))
            .bg(theme::card())
            .border_r_1()
            .border_color(theme::hairline())
            .child(self.render_brand())
            .child(self.place(
                "place-discover",
                IconName::Compass,
                "Discover",
                View::Discover,
                0,
                cx
            ))
            .child(self.place(
                "place-apps",
                IconName::LayoutGrid,
                "Apps",
                View::Browse(Kind::App),
                0,
                cx
            ))
            .child(self.place(
                "place-tools",
                IconName::Terminal,
                "Terminal tools",
                View::Browse(Kind::Tool),
                0,
                cx
            ))
            .child(
                column()
                    .id("places")
                    .flex_1()
                    .min_h_0()
                    .gap(px(3.))
                    .overflow_y_scroll()
                    .child(
                        text("This computer", 12.5, theme::muted_foreground())
                            .px(px(11.))
                            .pt(px(16.))
                            .pb(px(5.))
                    )
                    .child(self.place(
                        "place-installed",
                        IconName::Check,
                        "Installed",
                        View::Installed,
                        0,
                        cx
                    ))
                    .child(self.place(
                        "place-updates",
                        IconName::RefreshCw,
                        "Updates",
                        View::Updates,
                        updates,
                        cx
                    ))
                    .child(self.place(
                        "place-history",
                        IconName::RotateCcwClock,
                        "History",
                        View::History,
                        0,
                        cx
                    ))
                    .when(self.personal.managed, |c| {
                        c.child(self.place(
                            "place-system",
                            IconName::Monitor,
                            "System",
                            View::System,
                            self.drafts.count(Target::Machine),
                            cx
                        ))
                    })
                    .child(self.place(
                        "place-home",
                        IconName::House,
                        "My setup",
                        View::Home,
                        self.drafts.count(Target::Home),
                        cx
                    ))
                    .child(self.place(
                        "place-maintenance",
                        IconName::Wrench,
                        "Maintenance",
                        View::Maintenance(maintenance::Tab::default()),
                        0,
                        cx
                    ))
            )
            .children(self.render_job(cx))
            .child(self.place(
                "place-sources",
                IconName::Package,
                "Sources",
                View::Sources(sources::Tab::default()),
                0,
                cx
            ))
            .child(self.place(
                "place-settings",
                IconName::SlidersHorizontal,
                "Settings",
                View::Settings,
                0,
                cx
            ))
            .into_any_element()
    }

    /// What is being done, above the last places of the sidebar.
    fn render_job(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let job = self.jobs.front()?;
        let waiting = self.jobs.len() - 1;
        let progress = job.progress;
        let percent = progress.percent;
        // snapd takes a while to undo what it did.
        let undoes = progress.phase == Some(Phase::Undo);
        let line = if progress.cancelled && undoes {
            "Undoing what was changed…".to_string()
        } else if progress.cancelled {
            "Cancelling…".to_string()
        } else if let Some(doing) = progress.phase.and_then(doing) {
            percent.map_or_else(
                || format!("{doing}…"),
                |percent| format!("{doing} · {percent}%")
            )
        } else {
            job.log.last().map_or_else(
                || "Starting…".to_string(),
                |line| line.trim_start_matches([':', ' ']).to_string()
            )
        };
        let can_cancel = progress.can_cancel && !progress.cancelled;
        Some(
            column()
                .id("job")
                .role(Role::Status)
                .aria_label(SharedString::from(job.title.clone()))
                .aria_description(SharedString::from(line.clone()))
                .gap(px(4.))
                .p(px(12.))
                .mb(px(8.))
                .rounded(px(10.))
                .bg(theme::tint(if theme::is_dark() { 0.16 } else { 0.09 }))
                .child(
                    row().gap(px(9.)).child(Spinner::new()).child(
                        text(job.title.clone(), 13.5, theme::strong())
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_weight(theme::medium())
                    )
                )
                .child(
                    row()
                        .gap(px(9.))
                        .child(
                            text(line, 12.5, theme::muted_foreground())
                                .flex_1()
                                .min_w_0()
                                .truncate()
                        )
                        .when(can_cancel, |r| {
                            r.child(
                                short_link(
                                    "job-cancel",
                                    "Cancel",
                                    format!("Cancel: {}", job.title)
                                )
                                .on_click(
                                    cx.listener(|this, _, _, cx| {
                                        this.cancel(cx);
                                    })
                                )
                            )
                        })
                )
                .when_some(percent, |c, percent| {
                    c.child(
                        Progress::new("job-progress")
                            .value(f32::from(percent))
                            .my(px(3.))
                    )
                })
                .when(waiting > 0, |c| {
                    c.child(text(
                        format!("{waiting} more after this"),
                        12.5,
                        theme::muted_foreground()
                    ))
                })
                .when(self.closing == Closing::WhenDone, |c| {
                    c.child(text(
                        "Closes when it is done",
                        12.5,
                        theme::muted_foreground()
                    ))
                })
                .test_support()
                .into_any_element()
        )
    }

    /// The back button, the search field and the window's buttons.
    fn render_header(&self, cx: &mut Context<Self>) -> AnyElement {
        let back = !self.back.is_empty();
        TitleBar::new()
            // Its button closes the window without asking otherwise.
            .on_close_window(cx.listener(|this, _, window, cx| {
                if this.may_close(window, cx) {
                    window.remove_window();
                }
            }))
            .h(px(62.))
            .pl(px(MARGIN))
            .pr(px(10.))
            .bg(gpui_kit::transparent_black())
            .border_color(gpui_kit::transparent_black())
            .child(
                row()
                    .gap(px(12.))
                    .flex_1()
                    .min_w_0()
                    .pr(px(20.))
                    .when(back, |r| {
                        r.child(
                            icon_button("back", IconName::ArrowLeft, "Back")
                                .on_click(cx.listener(
                                    |this, _, window, cx| {
                                        this.go_back(window, cx);
                                    }
                                ))
                        )
                    })
                    .child(
                        // A press here must not move the window.
                        div()
                            .w_full()
                            .max_w(px(430.))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                cx.stop_propagation();
                            })
                            .child(
                                Styled::h(
                                    Input::new(&self.search)
                                        .id("search")
                                        .aria_label("Search")
                                        .cleanable(true)
                                        .prefix(icon(
                                            IconName::Search,
                                            16.,
                                            theme::muted_foreground()
                                        ))
                                        .when(self.query.is_empty(), |i| {
                                            i.suffix(Kbd::new().child("Ctrl K"))
                                        }),
                                    px(38.)
                                )
                                .px(px(12.))
                                .text_size(px(14.5))
                            )
                    )
            )
            .into_any_element()
    }

    /// The page the window is at.
    fn render_view(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>
    ) -> AnyElement {
        if let Load::Failed(error) = &self.catalogue
            && !matches!(
                self.view,
                View::Settings
                    | View::Sources(_)
                    | View::Source { .. }
                    | View::System
                    | View::Home
                    | View::Maintenance(_)
                    | View::Terminal
            )
        {
            let error = error.clone();
            return empty(
                IconName::Package,
                "The software on offer could not be read",
                &error,
                Some(button("sync", "Fetch it", Look::Primary).on_click(
                    cx.listener(|this, _, _, cx| {
                        this.catalogue = Load::Loading;
                        this.check_again(cx);
                    })
                ))
            );
        }
        if self.awaits_first_lists()
            && matches!(
                self.view,
                View::Discover
                    | View::Browse(_)
                    | View::Category(_)
                    | View::Search
            )
        {
            return loading("Fetching the lists of software…");
        }
        match self.view.clone() {
            View::Discover => self.render_discover(window, cx),
            View::Browse(_)
            | View::Category(_)
            | View::Search
            | View::Installed => self.render_browse(window, cx),
            View::Details(source) => self.render_details(&source, window, cx),
            View::Manual(_) => self.render_manual(cx),
            View::Rights(_) => self.render_rights(cx),
            View::Versions(copy) => self.render_versions(&copy, cx),
            View::Snap(name) => self.render_snap_care(&name, cx),
            View::Source { name, at } => self.render_source(&name, &at, cx),
            View::Updates => self.render_updates(cx),
            View::History => self.render_history(cx),
            View::Sources(tab) => self.render_sources(tab, cx),
            View::System => self.render_system(cx),
            View::Home => self.render_home(cx),
            View::Maintenance(tab) => self.render_maintenance(tab, cx),
            View::Terminal => self.render_terminal(),
            View::Settings => self.render_settings(cx)
        }
    }

    /// The tint over the top of an application's page.
    fn page_tint(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let View::Details(source) = &self.view else {
            return None;
        };
        let first = self.software(source)?.screenshots.first()?;
        let palette = self.pictures.read(cx).palette(&first.picture)?;
        let top = palette.page(theme::mode());
        Some(
            div()
                .absolute()
                .top_0()
                .left_0()
                .right_0()
                .h(px(360.))
                .bg(linear_gradient(
                    180.,
                    linear_color_stop(top, 0.),
                    linear_color_stop(theme::alpha(top, 0.), 1.)
                ))
                .into_any_element()
        )
    }

    /// The icon of `software`, asked for if it is not here yet.
    pub fn icon_of(
        &self,
        software: &Software,
        size: f32,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let file = software.icon.as_ref().and_then(|picture| {
            self.pictures
                .update(cx, |pictures, cx| pictures.want(picture, false, cx));
            self.pictures.read(cx).path(picture)
        });
        widgets::software_icon(software, file, size)
    }

    /// The small button of a card or a row: get it, update it, or look at
    /// what is installed.
    pub fn state_button(
        &self,
        software: &Software,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let source = software.source.clone();
        let id = SharedString::from(format!("get-{}", software.short_source()));
        if self.is_busy(&source) {
            return button(id, "Working…", Look::Open)
                .disabled(true)
                .into_any_element();
        }
        if let Some(update) = self.update_of(&source) {
            let scope = update.scope;
            let source = update.source.clone();
            return button(id, "Update", Look::Update)
                .aria_label(format!("Update {}", software.title))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.start(
                        crate::model::Action::update(source.clone(), scope),
                        cx
                    );
                }))
                .into_any_element();
        }
        if let Some(newer) = self.newer_of(software) {
            return self
                .update_flatpak(id, newer, Look::Update, cx)
                .aria_label(format!("Update {}", software.title))
                .into_any_element();
        }
        if let Some(newer) = self.newer_snap(software) {
            return self
                .update_snap_button(id, newer, Look::Update, cx)
                .into_any_element();
        }
        if software.is_here() {
            return match software.starts().cloned() {
                Some(launch) => button(id, "Open", Look::Open)
                    .aria_label(format!("Open {}", software.title))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.launch(&launch, window, cx);
                    }))
                    .into_any_element(),
                None => row()
                    .gap(px(6.))
                    .px(px(6.))
                    .child(icon(IconName::Check, 15., theme::success()))
                    .child(text("Installed", 13.5, theme::muted_foreground()))
                    .into_any_element()
            };
        }
        button(id, "Get", Look::Get)
            .aria_label(format!("Get {}", software.title))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.press_get(&source, window, cx);
            }))
            .into_any_element()
    }

    /// Starts an application.
    pub fn launch(
        &mut self,
        launch: &crate::model::Launch,
        window: &mut Window,
        cx: &mut Context<Self>
    ) {
        if let Err(e) = crate::launch::launch(launch) {
            self.open_dialog(
                crate::app::Dialog::Failure(crate::failure::Failure::new(
                    "It could not be opened",
                    format!("{e:#}")
                )),
                window,
                cx
            );
        }
    }

    /// A card: the icon, the name, a line about it, and its button.
    pub fn card(
        &self,
        software: &Software,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let source = software.source.clone();
        let sources = self.sources_of(software);
        // There is only room for one name.
        let from = match sources.as_slice() {
            [] => None,
            [one] => (!software.is_from_zoi()).then(|| one.clone()),
            [one, rest @ ..] => Some(format!("{one} +{}", rest.len()))
        };
        let about = if from.is_some() {
            format!("{}. From {}", software.summary, sources.join(", "))
        } else {
            software.summary.clone()
        };
        widgets::panel()
            .id(SharedString::from(format!(
                "card-{}",
                software.short_source()
            )))
            .role(Role::Link)
            .aria_label(SharedString::from(software.title.clone()))
            .aria_description(SharedString::from(about))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(13.))
            .h(px(74.))
            .px(px(13.))
            .cursor_pointer()
            .hover(|s| s.border_color(theme::muted_foreground()))
            .tab_index(0)
            .focus_visible(|s| s.border_color(theme::link()))
            .child(self.icon_of(software, 44., cx))
            .child(
                column()
                    .flex_1()
                    .min_w_0()
                    .child(
                        row()
                            .gap(px(8.))
                            .items_baseline()
                            .child(
                                text(
                                    software.title.clone(),
                                    15.5,
                                    theme::strong()
                                )
                                .font_weight(theme::medium())
                                // The name matters more than the source.
                                .flex_shrink_0()
                                .max_w_full()
                                .truncate()
                            )
                            .children(from.map(|from| {
                                text(from, 12.5, theme::muted_foreground())
                                    .min_w_0()
                                    .truncate()
                            }))
                    )
                    .child(
                        text(
                            software.summary.clone(),
                            13.,
                            theme::muted_foreground()
                        )
                        .line_height(px(17.))
                        .line_clamp(2)
                        .text_ellipsis()
                    )
            )
            .child(self.state_button(software, cx))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.go(View::Details(source.clone()), cx);
            }))
            .test_support()
            .into_any_element()
    }
}

/// The name of the store or file that `software`, a snap, is from.
fn snap_source(software: &Software) -> String {
    let snap = software.snap.as_ref();
    // Only one from a file has no publisher.
    match snap.and_then(|s| s.publisher.as_ref()) {
        Some(_) => "Snap Store",
        None => "Snap file"
    }
    .to_string()
}

impl SoftwareCenter {
    /// Where `software` can come from, for people, the source that is
    /// preferred first.
    #[must_use]
    pub fn sources_of(&self, software: &Software) -> Vec<String> {
        let mut found = Vec::new();
        let mut flatpak: Vec<String> = Vec::new();
        for offer in &software.flatpaks {
            if !flatpak.contains(&offer.title) {
                flatpak.push(offer.title.clone());
            }
        }
        if flatpak.is_empty() && !software.copies.is_empty() {
            flatpak.push(remote_of(software));
        }
        if software.is_from_zoi() {
            found.push("Zoi".to_string());
        }
        if self.settings.prefers == Prefers::Flatpak {
            found.splice(0..0, flatpak);
        } else {
            found.extend(flatpak);
        }
        if software.snap.is_some() {
            found.push(snap_source(software));
        }
        found
    }

    /// Where the copies of `software` that are installed are from.
    fn installed_from(software: &Software) -> Vec<String> {
        let mut found = Vec::new();
        if software.is_installed() {
            found.push("Zoi".to_string());
        }
        for copy in &software.copies {
            let from = copy.from.as_deref().unwrap_or("Flatpak");
            if !found.iter().any(|other| other == from) {
                found.push(from.to_string());
            }
        }
        if software.snap_here().is_some() {
            found.push(snap_source(software));
        }
        found
    }

    /// What a row says of where `software` is from, with an icon; nothing
    /// when that is only Zoi. A list of what is installed tells where that
    /// is from.
    fn source_tag(&self, software: &Software) -> Option<(IconName, String)> {
        let sources = if self.view == View::Installed {
            Self::installed_from(software)
        } else {
            self.sources_of(software)
        };
        let icon = match software.origin() {
            Origin::Zoi if sources.len() < 2 => {
                if sources.first().is_none_or(|one| one == "Zoi") {
                    return None;
                }
                IconName::Blocks
            }
            Origin::Zoi | Origin::Flatpak => IconName::Blocks,
            Origin::Snap => IconName::Package
        };
        (!sources.is_empty()).then(|| (icon, sources.join(", ")))
    }
}

/// Whether two views are of the same page, whichever tab of it.
fn is_same_place(a: &View, b: &View) -> bool {
    match (a, b) {
        (View::Maintenance(_), View::Maintenance(_))
        | (View::Sources(_), View::Sources(_)) => true,
        _ => a == b
    }
}

/// The tabs `all` of a page, each with its name, at `chosen`. Another one is
/// the view that `to` makes of it.
pub fn tabs<T: Copy + PartialEq + 'static>(
    id: &'static str,
    all: Vec<(T, &'static str)>,
    chosen: T,
    to: fn(T) -> View,
    cx: &mut Context<SoftwareCenter>
) -> Tabs {
    let at = all.iter().position(|(tab, _)| *tab == chosen);
    all.iter()
        .fold(Tabs::new(id), |tabs, (_, name)| tabs.tab(Tab::new(*name)))
        .selected(at.unwrap_or_default())
        .mb(px(18.))
        .on_change(cx.listener(move |this, at: &usize, _, cx| {
            if let Some((tab, _)) = all.get(*at) {
                this.turn_to(to(*tab), cx);
            }
        }))
}

/// What Zoi does in `phase`, in words.
fn doing(phase: Phase) -> Option<&'static str> {
    Some(match phase {
        Phase::Sync => "Fetching the lists of software",
        Phase::Resolve => "Working out what to do",
        Phase::Download => "Downloading",
        Phase::Verify => "Checking the downloads",
        Phase::Change => "Making the changes",
        Phase::Undo => "Undoing what was changed",
        Phase::Finish => "Finishing",
        Phase::Other => return None
    })
}

/// A page with nothing on it: what is missing, and what to do about it.
pub fn empty(
    name: IconName,
    title: &str,
    line: &str,
    action: Option<Button>
) -> AnyElement {
    column()
        .w_full()
        .pt(px(110.))
        .items_center()
        .gap(px(8.))
        .child(widgets::well(name, 56., theme::primary()))
        .child(heading(title.to_string(), 21.).mt(px(10.)))
        .child(
            text(line.to_string(), 14.5, theme::muted_foreground())
                .max_w(px(460.))
                .text_center()
        )
        .children(action.map(|a| div().mt(px(12.)).child(a)))
        .into_any_element()
}

/// A page that is being read.
pub fn loading(line: &str) -> AnyElement {
    row()
        .w_full()
        .pt(px(120.))
        .justify_center()
        .gap(px(12.))
        .child(Spinner::new())
        .child(text(line.to_string(), 15., theme::muted_foreground()))
        .into_any_element()
}

/// The heading of a page, with a line under it and buttons beside it.
pub fn page_title(title: &str, line: &str) -> Div {
    row().gap(px(10.)).mt(px(4.)).mb(px(18.)).child(
        column()
            .flex_1()
            .min_w_0()
            .gap(px(4.))
            .child(heading(title.to_string(), 29.))
            .when(!line.is_empty(), |c| {
                c.child(text(line.to_string(), 15., theme::muted_foreground()))
            })
    )
}

/// The page's body, which scrolls.
fn body(page: AnyElement, this: &SoftwareCenter) -> Stateful<Div> {
    div()
        .id("content")
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        // Turning a row of the page sideways does not move the page.
        .restrict_scroll_to_axis()
        .track_scroll(&this.scroll)
        .px(px(MARGIN))
        .pt(px(4.))
        .pb(px(36.))
        .child(page)
}

impl Render for SoftwareCenter {
    fn render(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>
    ) -> impl IntoElement {
        let page = self.render_view(window, cx);
        self.keep_focus(window, cx);
        let dialog = self.render_dialog(window, cx);
        div()
            .id("software-center")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, event, window, cx| {
                this.on_key(event, window, cx);
            }))
            .size_full()
            .relative()
            .flex()
            .flex_row()
            .bg(theme::background())
            .text_color(theme::foreground())
            .text_size(px(15.))
            .line_height(gpui_kit::relative(1.45))
            .child(self.render_sidebar(cx))
            .child(
                column()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .relative()
                    .children(self.page_tint(cx))
                    .child(self.render_header(cx))
                    .child(body(page, self).test_support())
                    .children(self.render_right_drafts(cx))
                    .children(self.render_drafts(cx))
            )
            .children(dialog)
    }
}
