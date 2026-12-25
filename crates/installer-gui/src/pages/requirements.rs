//! What the machine lacks for an installation: shown after the welcome
//! screen, and only when there is something to say.

use gpui_kit::assets::IconName;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, InteractiveElement, IntoElement, ParentElement,
    SharedString, Styled, TestSupportExt as _, Window, div, px
};
use napled::prelude::ButtonVariant;
use zoios_installer::requirements::{Check, Found, checks, met};

use crate::app::{Installer, Screen};
use crate::theme;
use crate::widgets::{any, button, column, hint, icon, panel, row};

impl Installer {
    /// The requirements, with the network and power as they are now.
    #[must_use]
    pub fn requirements(&self) -> Vec<Check> {
        checks(&Found::new(
            self.facts.memory_kib,
            self.facts.disks.iter().map(|d| &d.disk),
            self.status.clone(),
            self.package_set
        ))
    }

    /// Continues from the welcome screen: to the choices, or first to what
    /// the machine lacks.
    pub fn leave_welcome(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>
    ) {
        if self.leaving_welcome {
            return;
        }
        if self.status.online {
            self.package_set = false;
            self.left_welcome(window, cx);
            return;
        }
        // Looking for a package set mounts volumes.
        self.leaving_welcome = true;
        cx.notify();
        let look = self.facts.offline.clone();
        let work = cx
            .background_executor()
            .spawn(async move { !look().is_empty() });
        cx.spawn_in(window, async move |this, cx| {
            let found = work.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.leaving_welcome = false;
                this.package_set = found;
                cx.notify();
                if this.screen == Screen::Welcome {
                    this.left_welcome(window, cx);
                }
            });
        })
        .detach();
    }

    /// Goes on from the welcome screen, once what the machine has is known.
    fn left_welcome(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if met(&self.requirements()) {
            self.configure(window, cx);
            return;
        }
        self.form = crate::app::Form::default();
        self.screen = Screen::Requirements;
        self.rescan(cx);
        cx.notify();
    }

    /// The requirements screen.
    pub fn render_requirements(
        &mut self,
        cx: &mut Context<Self>
    ) -> (AnyElement, AnyElement) {
        let name = self.distro().name.clone();
        let list = self.requirements();
        let ready = met(&list);
        let count = list.len();
        let rows = list.into_iter().enumerate().map(|(i, check)| {
            let ok = check.advice.is_none();
            let (sign, color) = if ok {
                (IconName::Check, theme::success())
            } else {
                (IconName::TriangleAlert, theme::warning_text())
            };
            row()
                .id(SharedString::from(format!("requirement-{}", check.id)))
                .aria_label(SharedString::from(format!(
                    "{}: {}, {}",
                    check.name,
                    check.value,
                    if ok { "met" } else { "not met" }
                )))
                .items_start()
                .gap(px(14.))
                .px(px(18.))
                .py(px(14.))
                .when(i + 1 < count, |r| {
                    r.border_b_1().border_color(theme::separator())
                })
                .child(div().mt(px(1.)).child(icon(sign, 18., color)))
                .child(
                    column()
                        .flex_1()
                        .min_w_0()
                        .gap(px(4.))
                        .child(
                            row()
                                .justify_between()
                                .gap(px(12.))
                                .text_size(px(14.))
                                .child(
                                    div()
                                        .font_weight(theme::semibold())
                                        .child(check.name)
                                )
                                .child(
                                    div()
                                        .text_color(theme::muted_foreground())
                                        .child(check.value)
                                )
                        )
                        .when_some(check.advice, |c, advice| {
                            c.child(hint(advice))
                        })
                )
                .test_support()
        });
        let content = column()
            .child(Self::heading(
                "Before installing",
                format!("What this computer has for installing {name}.")
            ))
            .child(panel().mt(px(18.)).children(rows))
            .child(
                row()
                    .mt(px(10.))
                    .gap(px(10.))
                    .items_center()
                    .child(
                        button(
                            "rescan-disks",
                            if self.scanning {
                                "Looking…"
                            } else {
                                "Look for disks again"
                            }
                        )
                        .ghost()
                        .icon(IconName::RotateCcw)
                        .disabled(self.scanning)
                        .on_click(cx.listener(
                            |this, _, _, cx| {
                                this.rescan(cx);
                            }
                        ))
                    )
                    .children(self.drivers_offer(cx))
            )
            .into_any_element();
        let note = if ready {
            Self::footer_note(
                IconName::Check,
                theme::success(),
                "Everything needed is there now."
            )
        } else {
            Self::footer_note(
                IconName::Info,
                theme::muted_foreground(),
                "The network and power are checked again as they change, the \
                 disks when you look again."
            )
        };
        let footer = Self::footer(
            note,
            vec![
                any(button("back", "Back").on_click(cx.listener(
                    |this, _, window, cx| this.open_welcome(window, cx)
                ))),
                any(button(
                    "continue",
                    if ready { "Continue" } else { "Continue anyway" }
                )
                .variant(ButtonVariant::Default)
                .icon_end(IconName::ChevronRight)
                .on_click(cx.listener(
                    |this, _, window, cx| {
                        this.configure(window, cx);
                    }
                ))),
            ]
        );
        (content, footer)
    }
}
