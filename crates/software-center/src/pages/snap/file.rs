//! Links to snaps, and snaps in files: getting there, and what is read
//! before one from a file is installed.

use std::path::PathBuf;

use gpui_kit::assets::IconName;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, InteractiveElement, IntoElement, ParentElement, Role,
    SharedString, StatefulInteractiveElement, Styled, TestSupportExt as _, div,
    px
};
use napled::prelude::Checkbox;

use super::change::sandbox;
use crate::app::{Dialog, SoftwareCenter, View};
use crate::pages::dialogs::sheet;
use crate::pages::flatpak::{grave, told};
use crate::pages::setup::setting;
use crate::pages::sources;
use crate::snap::{self, Confinement, Order, Packed};
use crate::theme;
use crate::widgets::{Look, button, heading, scrolling, size, text};

/// What the window was asked to show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Sought {
    /// The page of the snap with this name.
    Page(String),
    /// What there is to say of this file.
    File(PathBuf)
}

impl SoftwareCenter {
    /// Shows `sought`, as soon as it is known what there is.
    pub fn seek_snap(&mut self, sought: Sought, cx: &mut Context<Self>) {
        if self.snaps.place.is_none() {
            return;
        }
        self.snaps.sought = Some(sought);
        self.go_on_to_snap(cx);
    }

    /// Shows what was asked for, unless something has to be read before.
    pub(crate) fn go_on_to_snap(&mut self, cx: &mut Context<Self>) {
        let Some(known) = self.snaps.known.clone() else {
            return;
        };
        if self.catalogue.ready().is_none() {
            return;
        }
        let Some(sought) = self.snaps.sought.take() else {
            return;
        };
        if known.found.ready().is_none() {
            self.go(View::Sources(sources::Tab::Snap), cx);
            self.fail(
                "This needs Snap",
                &"Snap is not here, or cannot be used now. Open this again \
                  once it can.",
                cx
            );
            return;
        }
        match sought {
            Sought::Page(name) => {
                self.go(View::Details(snap::source_of(&name)), cx);
            }
            Sought::File(path) => self.look_into_snap(path, cx)
        }
    }

    /// Reads the snap in the file at `path`, and asks about it.
    fn look_into_snap(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let Some(place) = self.snaps.place.clone() else {
            return;
        };
        self.fetching = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let read =
                cx.background_spawn(async move { place.open(&path) }).await;
            let _ = this.update(cx, |this, cx| {
                this.fetching = false;
                match read {
                    Ok(file) => this.show_snap_file(file, cx),
                    Err(e) => this.fail("This cannot be opened", &e, cx)
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Asks whether to install the snap in `file`.
    pub fn show_snap_file(&mut self, file: Packed, cx: &mut Context<Self>) {
        let source = snap::source_of(&file.name);
        let is_here = self
            .snaps
            .installed()
            .iter()
            .any(|one| one.name == file.name);
        let view = if is_here {
            View::Details(source.clone())
        } else {
            View::Installed
        };
        self.go(view, cx);
        let order = Order::File {
            file: Box::new(file),
            agreed: Confinement::Strict,
            trusted: false
        };
        self.show_over(Dialog::Snap { source, order }, cx);
    }

    /// The row that installs a snap from a file.
    pub(super) fn snap_file_row(cx: &mut Context<Self>) -> AnyElement {
        setting(
            "Install a snap from a file",
            "One that ends in .snap. Nobody has signed it, so you are asked \
             before anything is done with it.",
            button("snap-file", "Choose a file", Look::Open)
                .on_click(cx.listener(|_, _, _, cx| {
                    Self::choose_file(
                        |this, path, cx| {
                            this.seek_snap(Sought::File(path), cx);
                        },
                        cx
                    );
                }))
                .into_any_element()
        )
    }

    /// The question whether to install the snap in the file that `order` is
    /// about.
    pub(in crate::pages) fn render_snap_file(
        &self,
        order: &Order,
        cx: &mut Context<Self>
    ) -> Option<AnyElement> {
        let Order::File { file, trusted, .. } = order else {
            return None;
        };
        let title = format!("Install {}?", file.title);
        let words = self
            .snaps
            .system()
            .map(|system| system.sandbox)
            .unwrap_or_default()
            .words(file.confinement);
        let here = self
            .snaps
            .installed()
            .iter()
            .find(|one| one.name == file.name);
        let replaces = here.map(|one| {
            told(
                IconName::Info,
                false,
                format!(
                    "It takes the place of version {}, which you have. The \
                     settings and files of that stay",
                    one.version
                )
            )
        });
        let trust = {
            let order = order.clone();
            Checkbox::new("snap-trust")
                .checked(*trusted)
                .label("I trust where this file is from")
                .on_change(cx.listener(move |this, on: &bool, _, cx| {
                    let mut order = order.clone();
                    if let Order::File { trusted, .. } = &mut order {
                        *trusted = *on;
                    }
                    this.change_snap(order, cx);
                }))
        };
        Some(
            sheet(510.)
                .id("snap-file-sheet")
                .role(Role::Dialog)
                .aria_label(SharedString::from(title.clone()))
                .child(heading(title, 19.))
                .child(
                    text(
                        format!("{} {}", file.name, file.version),
                        14.,
                        theme::muted_foreground()
                    )
                    .mt(px(4.))
                    .mb(px(12.))
                )
                .when(!file.summary.is_empty(), |sheet| {
                    sheet.child(
                        text(file.summary.clone(), 14.5, theme::foreground())
                            .mt(px(-4.))
                            .mb(px(12.))
                            .line_clamp(2)
                    )
                })
                .child(
                    scrolling("review", 330.)
                        .child(grave(format!(
                            "This is from the file {}, not from the Snap \
                             Store. It is not signed, and nothing proves who \
                             made it: only install it if you trust where you \
                             got it",
                            file.file_name()
                        )))
                        .child(sandbox(words))
                        .children(replaces)
                        .child(told(
                            IconName::RefreshCw,
                            false,
                            "It will not be updated: a newer version needs a \
                             newer file"
                                .to_string()
                        ))
                        .child(told(
                            IconName::Users,
                            false,
                            "For everyone on this PC. Asks for your password"
                                .to_string()
                        ))
                        .child(told(
                            IconName::HardDrive,
                            false,
                            format!(
                                "Takes about {} on the disk",
                                size(file.stamp.size)
                            )
                        ))
                )
                .child(div().px(px(3.)).mt(px(6.)).child(trust))
                .children(Self::render_agree(order, file.confinement, cx))
                .child(Self::render_command(order.command_line(), cx))
                .child(Self::render_go_on(
                    "Install",
                    Look::Primary,
                    !self.is_agreed(order),
                    cx
                ))
                .test_support()
                .into_any_element()
        )
    }
}
