//! Screenshots of what a profile installs: a row of them on the Profile
//! page, and each one large in a dialog.

use std::path::{Path, PathBuf};

use gpui_kit::assets::IconName;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, Div, InteractiveElement, IntoElement, KeyDownEvent,
    ObjectFit, ParentElement, Role, SharedString, StatefulInteractiveElement,
    Styled, TestSupportExt as _, Window, div, img, px, relative
};
use napled::prelude::ButtonVariant;
use zoios_installer::distro::{Distro, Screenshot};

use crate::app::{Dialog, Installer};
use crate::pages::{grid, section};
use crate::theme;
use crate::widgets::{any, button, column, row};

/// The most screenshots in a row.
const COLUMNS: usize = 3;

/// Drops the screenshots of `distro` whose image is not on this system, so
/// a live image without them shows no empty frames.
pub fn keep_existing(distro: &mut Distro) {
    for profile in &mut distro.profiles {
        profile
            .screenshots
            .retain(|shot| Path::new(&shot.image).is_file());
    }
}

/// The image of `shot`, filling its parent; a note when it cannot be read.
fn picture(shot: &Screenshot, fit: ObjectFit) -> impl IntoElement {
    img(PathBuf::from(&shot.image))
        .size_full()
        .object_fit(fit)
        .with_fallback(|| {
            div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(12.5))
                .text_color(theme::muted_foreground())
                .child("This image cannot be read.")
                .into_any_element()
        })
}

/// A 16:9 frame for a screenshot.
fn frame() -> Div {
    let mut frame = div()
        .w_full()
        .overflow_hidden()
        .rounded(theme::radius())
        .border_1()
        .border_color(theme::outline())
        .bg(theme::card());
    frame.style().aspect_ratio = Some(16. / 9.);
    frame
}

/// What a screenshot is called: its caption, else its number.
fn name_of(shot: &Screenshot, index: usize) -> String {
    if shot.caption.is_empty() {
        format!("Screenshot {}", index + 1)
    } else {
        shot.caption.clone()
    }
}

impl Installer {
    /// The screenshots of the profile `name`, if it has any.
    pub fn render_screenshots(
        &self,
        name: &str,
        cx: &mut Context<Self>
    ) -> Option<AnyElement> {
        let shots = &self.distro().profile(name)?.screenshots;
        if shots.is_empty() {
            return None;
        }
        let cards = shots
            .iter()
            .enumerate()
            .map(|(index, shot)| {
                let profile = name.to_string();
                column()
                    .id(SharedString::from(format!("screenshot-{index}")))
                    .role(Role::Button)
                    .aria_label(format!("Enlarge: {}", name_of(shot, index)))
                    .gap(px(5.))
                    .cursor_pointer()
                    .child(
                        frame()
                            .hover(|s| s.border_color(theme::outline_hover()))
                            .child(picture(shot, ObjectFit::Cover))
                    )
                    .child(
                        div()
                            .text_size(px(12.5))
                            .text_color(theme::muted_foreground())
                            .child(name_of(shot, index))
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_screenshot(&profile, index, window, cx);
                    }))
                    .test_support()
                    .into_any_element()
            })
            .collect();
        // One screenshot is not stretched over the whole page.
        let columns = shots.len().clamp(2, COLUMNS);
        Some(section(
            &format!("What {name} looks like"),
            grid(u16::try_from(columns).unwrap_or(2), 12., cards)
        ))
    }

    /// Shows screenshot `index` of the profile `name` large.
    pub fn open_screenshot(
        &mut self,
        name: &str,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>
    ) {
        self.dialog = Some(Dialog::Screenshot {
            profile: name.to_string(),
            index
        });
        // For its keys (see `on_dialog_key`).
        window.focus(&self.focus, cx);
        cx.notify();
    }

    /// Shows the next screenshot, or the one before; the last is followed
    /// by the first.
    pub fn turn_screenshot(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Some(Dialog::Screenshot { profile, index }) = &self.dialog else {
            return;
        };
        let count = self
            .distro()
            .profile(profile)
            .map_or(0, |p| p.screenshots.len());
        if count == 0 {
            return;
        }
        let step = if forward { 1 } else { count - 1 };
        self.dialog = Some(Dialog::Screenshot {
            profile: profile.clone(),
            index: (index + step) % count
        });
        cx.notify();
    }

    /// The keys of the large screenshot: the arrows turn it, Escape closes
    /// it.
    pub fn on_dialog_key(
        &mut self,
        event: &KeyDownEvent,
        cx: &mut Context<Self>
    ) {
        if !matches!(self.dialog, Some(Dialog::Screenshot { .. })) {
            return;
        }
        match event.keystroke.key.as_str() {
            "escape" => self.close_dialog(cx),
            "left" => self.turn_screenshot(false, cx),
            "right" => self.turn_screenshot(true, cx),
            _ => return
        }
        cx.stop_propagation();
    }

    /// The dialog showing screenshot `index` of `profile` large.
    pub fn render_screenshot_dialog(
        &self,
        profile: &str,
        index: usize,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let shots = self
            .distro()
            .profile(profile)
            .map_or(&[][..], |p| p.screenshots.as_slice());
        let Some(shot) = shots.get(index) else {
            return div().into_any_element();
        };
        let caption = name_of(shot, index);
        let title = if shots.len() > 1 {
            format!("{caption} ({} of {})", index + 1, shots.len())
        } else {
            caption
        };
        let mut buttons = Vec::new();
        if shots.len() > 1 {
            buttons.push(any(button("screenshot-previous", "Previous")
                .icon(IconName::ArrowLeft)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.turn_screenshot(false, cx);
                }))));
            buttons.push(any(button("screenshot-next", "Next")
                .icon_end(IconName::ChevronRight)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.turn_screenshot(true, cx);
                }))));
        }
        buttons.push(any(button("screenshot-close", "Close")
            .variant(ButtonVariant::Default)
            .on_click(cx.listener(|this, _, _, cx| this.close_dialog(cx)))));
        column()
            .id("screenshot")
            .aria_label(title.clone())
            // The window is at least 1100x720: the picture is as wide as
            // leaves room for its title and buttons.
            .w(relative(0.8))
            .max_w(px(1280.))
            .bg(theme::popover())
            .rounded(px(12.))
            .border_1()
            .border_color(theme::outline())
            .shadow_lg()
            .p(px(16.))
            .gap(px(12.))
            .child(frame().child(picture(shot, ObjectFit::Contain)))
            .child(
                row()
                    .items_center()
                    .gap(px(10.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(14.))
                            .font_weight(theme::semibold())
                            .text_color(theme::strong())
                            .child(title)
                    )
                    .children(buttons)
            )
            .test_support()
            .into_any_element()
    }
}
