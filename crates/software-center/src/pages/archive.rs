//! Packages in files: getting there, and what is read before one is
//! installed.

use std::path::PathBuf;

use gpui_kit::assets::IconName;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, InteractiveElement, IntoElement, ParentElement, Role,
    SharedString, StatefulInteractiveElement, Styled, TestSupportExt as _, div,
    px
};
use napled::prelude::Checkbox;
use zoi_core::types::Scope;

use crate::app::{Dialog, Load, Reviewed, SoftwareCenter, View};
use crate::archive::{Archive, Compared, Room, Trust, shown};
use crate::flatpak::links::Link;
use crate::pages::dialogs::sheet;
use crate::pages::flatpak::{grave, told};
use crate::pages::setup::setting;
use crate::plan::Planned;
use crate::theme;
use crate::widgets::{
    Look, button, column, heading, row, scrolling, size, text
};

impl SoftwareCenter {
    /// Has Zoi look into the file at `path`, and asks about it.
    pub(crate) fn look_into_archive(
        &mut self,
        path: PathBuf,
        cx: &mut Context<Self>
    ) {
        if !self.options.live {
            return;
        }
        self.fetching = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let read = cx
                .background_spawn(async move { Archive::read(&path) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.fetching = false;
                match read {
                    Ok(file) => this.show_archive(file, cx),
                    Err(e) => {
                        this.fail("This file cannot be installed", &e, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Asks whether to install the package in `file`.
    pub fn show_archive(&mut self, file: Archive, cx: &mut Context<Self>) {
        let offered = file.offered();
        // Where it can go now, as the settings have it if they can.
        let scope = offered
            .iter()
            .find(|scope| **scope == self.settings.scope)
            .into_iter()
            .chain(&offered)
            .find(|scope| file.may_go(**scope, true))
            .or_else(|| offered.first())
            .copied();
        let Some(scope) = scope else {
            self.fail(
                format!("{} is for a project", file.name),
                &"It can only be installed into the folder of a project, in a \
                  terminal: zoi install --local, then the file.",
                cx
            );
            return;
        };
        let source = file.source();
        let is_here = self.software(&source).is_some();
        self.go(
            if is_here {
                View::Details(source)
            } else {
                View::Installed
            },
            cx
        );
        let is_first = self.dialog.is_none();
        let dialog = Dialog::Archive {
            file: Box::new(file),
            scope,
            trusted: false
        };
        self.show_over(dialog, cx);
        if is_first {
            self.look_at(cx);
        }
    }

    /// The row that installs a package from a file.
    pub(super) fn archive_row(cx: &mut Context<Self>) -> AnyElement {
        setting(
            "Install a package from a file",
            "One that ends in .zpa. You see what it is and who signed it \
             before anything is done with it.",
            button("archive-file", "Choose a file", Look::Open)
                .on_click(cx.listener(|_, _, _, cx| {
                    Self::choose_file(
                        |this, path, cx| this.open_file(Link::File(path), cx),
                        cx
                    );
                }))
                .into_any_element()
        )
    }

    /// Whether what `review` is about can be installed from `file` now.
    pub(crate) fn may_install_archive(
        file: &Archive,
        scope: Scope,
        trusted: bool,
        review: &Reviewed
    ) -> bool {
        file.may_go(scope, trusted) && matches!(review.plan, Load::Ready(_))
    }

    /// Who `file` is from.
    fn render_trust(&self, file: &Archive, scope: Scope) -> gpui_kit::Div {
        match &file.signature {
            Trust::Signed {
                registry: Some(registry)
            } => told(
                IconName::ShieldCheck,
                true,
                format!(
                    "Signed by {}, one of your sources, and not changed since",
                    self.source_name(registry)
                )
            ),
            Trust::Signed { registry: None } => told(
                IconName::ShieldCheck,
                true,
                "Signed with a key that this computer is set up to trust, and \
                 not changed since"
                    .to_string()
            ),
            Trust::Unproven { reason } => {
                let does = if scope == Scope::System {
                    "Once installed it can change everything on this computer, \
                     and it can run commands as the administrator while it is \
                     installed"
                } else {
                    "Once installed it can read and change everything that you \
                     can, and it can run commands while it is installed"
                };
                grave(format!(
                    "{}. Nothing proves who made it, and its name is only \
                     what it says itself. {does}. Only install it if you \
                     trust where you got it",
                    reason.words()
                ))
            }
        }
    }

    /// What installing `file` in `scope` does to what is there.
    fn render_room(&self, file: &Archive, scope: Scope) -> Option<AnyElement> {
        let words = match file.room(scope) {
            Room::Free => return None,
            Room::Same => {
                return Some(
                    told(
                        IconName::Info,
                        false,
                        "You have this version already".to_string()
                    )
                    .into_any_element()
                );
            }
            Room::Taken(copy) => {
                return Some(
                    grave(format!(
                        "You have version {} from {}. Remove that first, then \
                         open this file again",
                        shown(&copy.version),
                        self.source_name(&copy.registry)
                    ))
                    .into_any_element()
                );
            }
            Room::Replaces(copy) if copy.file_is == Compared::Older => {
                format!(
                    "It is older than version {}, which you have, and takes \
                     its place",
                    shown(&copy.version)
                )
            }
            Room::Replaces(copy) => format!(
                "It takes the place of version {}, which you have",
                shown(&copy.version)
            )
        };
        Some(told(IconName::Info, false, words).into_any_element())
    }

    /// The question whether to install the package in `file` in `scope`.
    pub(super) fn render_archive(
        &self,
        file: &Archive,
        scope: Scope,
        trusted: bool,
        review: &Reviewed,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let plan = review.plan.ready().and_then(Option::as_ref);
        let choices = plan.map(Planned::decided).unwrap_or_default();
        // Only with a signature is it the one that is on offer.
        let known = file.on_offer().and_then(|source| self.software(&source));
        let title = known.map_or(&file.name, |known| &known.title);
        let title = format!("Install {title}?");
        let part = file
            .sub_package
            .as_ref()
            .map_or_else(String::new, |sub| format!(":{sub}"));
        let build = format!("{}{part} {}", file.name, shown(&file.version));
        let trust = (!file.is_signed()).then(|| {
            Checkbox::new("archive-trust")
                .checked(trusted)
                .label("I trust where this file is from")
                .on_change(cx.listener(|this, on: &bool, _, cx| {
                    if let Some(Dialog::Archive { trusted, .. }) =
                        &mut this.dialog
                    {
                        *trusted = *on;
                    }
                    cx.notify();
                }))
        });
        let updates = match known {
            Some(known) => format!(
                "It will not be updated: a newer version needs a newer file. \
                 Install it from {} to get updates",
                self.source_name(&known.registry)
            ),
            None => "It will not be updated: a newer version needs a newer file"
                .to_string()
        };
        let about = match &file.platform {
            Some(platform) => {
                format!("A file of {}, for {platform}", size(file.size))
            }
            None => format!("A file of {}", size(file.size))
        };
        let warns = plan.is_some_and(|plan| plan.asked.is_some());
        let (yes, look) = if warns {
            ("Install anyway", Look::Danger)
        } else {
            ("Install", Look::Primary)
        };
        let is_open =
            matches!(file.room(scope), Room::Free | Room::Replaces(_));
        sheet(510.)
            .id("archive-sheet")
            .role(Role::Dialog)
            .aria_label(SharedString::from(title.clone()))
            .child(
                row()
                    .gap(px(14.))
                    .mb(px(12.))
                    .children(known.map(|known| self.icon_of(known, 46., cx)))
                    .child(
                        column()
                            .flex_1()
                            .min_w_0()
                            .child(heading(title, 19.).truncate())
                            .child(
                                text(build, 14., theme::muted_foreground())
                                    .truncate()
                            )
                    )
            )
            .when(!file.description.is_empty(), |sheet| {
                sheet.child(
                    text(file.description.clone(), 14.5, theme::foreground())
                        .mb(px(12.))
                        .line_clamp(2)
                )
            })
            .child(self.scope_choices(file.offered(), scope, cx))
            .child(
                scrolling("review", 250.)
                    .child(self.render_trust(file, scope))
                    .children(self.render_room(file, scope))
                    .children(plan.into_iter().flat_map(Self::render_warnings))
                    .child(told(IconName::RefreshCw, false, updates))
                    .child(told(IconName::Package, false, about))
                    .when(is_open, |parts| {
                        parts
                            .children(Self::render_no_plan(&review.plan))
                            .children(plan.into_iter().flat_map(|plan| {
                                Self::render_plan(plan, review.listed, cx)
                            }))
                    })
            )
            .children(trust.map(|t| div().px(px(3.)).mt(px(6.)).child(t)))
            .children(review.refused.clone().map(Self::render_refused))
            .when(!is_open, |sheet| sheet.child(div().h(px(14.))))
            // In a terminal it would not be stopped.
            .children(is_open.then(|| {
                Self::render_command(
                    review.action.command_line_with(&choices),
                    cx
                )
            }))
            .child(Self::render_go_on(
                yes,
                look,
                review.is_open()
                    || !Self::may_install_archive(file, scope, trusted, review),
                cx
            ))
            .test_support()
            .into_any_element()
    }
}
