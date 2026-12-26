//! What the window shows: where one is, a page, its buttons, and a question
//! over all of it.

pub mod check;
pub mod drive;
pub mod question;
pub mod release;
pub mod settings;
pub mod start;
pub mod work;

use std::path::PathBuf;

use gpui_kit::assets::IconName;
use gpui_kit::component::TitleBar;
use gpui_kit::component::live_region::LiveRegion;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, ExternalPaths, IntoElement, ParentElement, Render,
    SharedString, Styled, Window, div, px
};
use napled::prelude::{Button, Size, Stepper};

use crate::app::{MediaWriter, Purpose, Screen};
use crate::theme;
use crate::widgets::{column, heading, icon, muted, row, text};

/// How wide a page is at most.
const WIDTH: f32 = 680.;

/// What a page shows.
pub struct Page {
    /// Its heading.
    title: SharedString,
    /// A line under it.
    line: SharedString,
    /// What is on it.
    body: Vec<AnyElement>,
    /// The buttons under it, the main one last.
    buttons: Vec<AnyElement>
}

impl Page {
    /// An empty page with a heading.
    fn new(
        title: impl Into<SharedString>,
        line: impl Into<SharedString>
    ) -> Self {
        Self {
            title: title.into(),
            line: line.into(),
            body: Vec::new(),
            buttons: Vec::new()
        }
    }

    /// With one more thing on it.
    fn with(mut self, thing: impl IntoElement) -> Self {
        self.body.push(thing.into_any_element());
        self
    }

    /// With one more button.
    fn button(mut self, button: impl IntoElement) -> Self {
        self.buttons.push(button.into_any_element());
        self
    }
}

impl MediaWriter {
    /// The button that goes back.
    fn back_button(cx: &mut Context<Self>) -> Button {
        Button::new("back")
            .outline()
            .label("Back")
            .on_click(cx.listener(|this, _, _, cx| this.back(cx)))
    }

    /// The window's title and buttons.
    fn render_header(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = theme::palette();
        let settings = !self.is_writing() && self.screen != Screen::Settings;
        TitleBar::new()
            // Its button closes the window without asking otherwise.
            .on_close_window(cx.listener(|this, _, window, cx| {
                if this.may_close(cx) {
                    window.remove_window();
                }
            }))
            .h(px(52.))
            .pl(px(18.))
            .pr(px(10.))
            .bg(gpui_kit::transparent_black())
            .border_color(gpui_kit::transparent_black())
            .child(
                row()
                    .flex_1()
                    .gap(px(10.))
                    .child(icon(IconName::Usb, 18., p.primary_text))
                    .child(text(crate::NAME, 14.5, p.foreground))
                    .child(div().flex_1())
                    .when(settings, |r| {
                        r.child(
                            Button::new("settings")
                                .ghost()
                                .size(Size::Sm)
                                .icon(IconName::Settings)
                                .aria_label("Settings")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.open_settings(cx);
                                }))
                        )
                    })
            )
            .into_any_element()
    }

    /// Where one is on the way to a written drive.
    fn render_steps(&self) -> Option<AnyElement> {
        let step = match self.screen {
            Screen::Settings => return None,
            _ if self.purpose == Purpose::Restore => return None,
            Screen::Start | Screen::Release | Screen::Check => 1,
            Screen::Drive => 2,
            Screen::End if self.outcome.is_ok() => 4,
            Screen::Work | Screen::End => 3
        };
        Some(
            div()
                .w_full()
                .max_w(px(WIDTH))
                .child(
                    Stepper::new(step)
                        .item("Image")
                        .item("Drive")
                        .item("Write")
                )
                .into_any_element()
        )
    }

    /// The page that is shown.
    fn page(&self, cx: &mut Context<Self>) -> Page {
        match self.screen {
            Screen::Start => self.start_page(cx),
            Screen::Release => self.release_page(cx),
            Screen::Check => self.check_page(cx),
            Screen::Drive => self.drive_page(cx),
            Screen::Work => self.work_page(cx),
            Screen::End => self.end_page(cx),
            Screen::Settings => self.settings_page(cx)
        }
    }
}

impl Render for MediaWriter {
    fn render(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>
    ) -> impl IntoElement {
        self.keep_focus(window, cx);
        let p = theme::palette();
        let page = self.page(cx);
        // What changed is said: the page, and how far a job is.
        let said = self.said();
        let said = if said.is_empty() {
            page.title.clone()
        } else {
            said.into()
        };
        let question = self.render_question(cx);
        let title = heading("title", page.title, 26.);
        let writing = self.is_writing();
        let body = column()
            .w_full()
            .max_w(px(WIDTH))
            .gap(px(18.))
            .child(
                column()
                    .gap(px(6.))
                    .child(title)
                    .when(!page.line.is_empty(), |c| c.child(muted(page.line)))
            )
            .children(page.body);
        div()
            .id("media-writer")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, event, _, cx| {
                this.on_key(event, cx);
            }))
            .on_key_up(cx.listener(|this, event, _, _| {
                this.on_key_up(event);
            }))
            .when(!writing && self.question.is_none(), |el| {
                el.on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                    let first: Option<PathBuf> = paths.paths().first().cloned();
                    if let Some(path) = first {
                        this.take_file(path, cx);
                    }
                }))
            })
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .bg(p.background)
            .text_color(p.foreground)
            .text_size(px(15.))
            .line_height(gpui_kit::relative(1.45))
            .child(
                div()
                    .absolute()
                    .size(px(1.))
                    .overflow_hidden()
                    .child(LiveRegion::new("said", said))
            )
            .child(self.render_header(cx))
            .children(self.render_steps().map(|steps| {
                row()
                    .flex_shrink_0()
                    .justify_center()
                    .px(px(28.))
                    .pt(px(8.))
                    .pb(px(6.))
                    .child(steps)
            }))
            .child(
                div()
                    .id("content")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .px(px(28.))
                    .pt(px(18.))
                    .pb(px(24.))
                    .flex()
                    .flex_col()
                    .items_center()
                    .child(body)
            )
            .when(!page.buttons.is_empty(), |el| {
                el.child(
                    row()
                        .flex_shrink_0()
                        .justify_center()
                        .px(px(28.))
                        .py(px(16.))
                        .border_t_1()
                        .border_color(p.hairline)
                        .child(
                            row()
                                .w_full()
                                .max_w(px(WIDTH))
                                .justify_end()
                                .gap(px(10.))
                                .children(page.buttons)
                        )
                )
            })
            .children(question)
    }
}
