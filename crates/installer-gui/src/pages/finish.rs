//! Finish: the system is installed; reboot, power off, open a shell in it,
//! or stay in the live system (the TUI's "after install" choices).

use gpui_kit::assets::IconName;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, IntoElement, ParentElement,
    StatefulInteractiveElement, Styled, TestSupportExt as _, div, px
};
use napled::prelude::ButtonVariant;
use zoios_installer::secureboot::Plan;

use crate::app::Installer;
use crate::pages::grid;
use crate::theme;
use crate::widgets::{any, button, column, icon, icon_well, radio_card};

/// What to do once the system is installed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum After {
    /// Unmount the new system and restart into it.
    Reboot,
    /// Unmount the new system and power off.
    PowerOff,
    /// Open a shell inside the new system.
    Chroot,
    /// Leave the installer; the new system stays mounted.
    Stay
}

impl Installer {
    /// The finish screen.
    pub fn render_finish(
        &mut self,
        cx: &mut Context<Self>
    ) -> (AnyElement, AnyElement) {
        let name = self.distro().name.clone();
        let target = self.options.target.display().to_string();
        let log = self
            .progress
            .as_ref()
            .and_then(|p| p.log_path.clone())
            .map_or_else(
                || format!("{}/install.log", zoios_installer::run::LOG_DIR),
                |p| p.display().to_string()
            );
        let dry_run = self.options.dry_run;
        let enrolled =
            Plan::new(self.config.secure_boot.as_ref(), self.facts.secure_boot)
                == Plan::CreateAndEnroll;
        let after = self.after;
        let card = |id: &'static str,
                    choice: After,
                    title: &'static str,
                    description: String,
                    cx: &mut Context<Self>| {
            radio_card(id, title, description, after == choice)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.after = choice;
                    cx.notify();
                }))
                .into_any_element()
        };
        let mut content = column()
            .size_full()
            .items_center()
            .justify_center()
            .gap(px(6.))
            .child(
                icon_well(
                    IconName::CircleCheck,
                    64.,
                    theme::success_tint(0.14),
                    theme::success()
                )
                .rounded_full()
            )
            .child(
                div()
                    .id("finished")
                    .aria_label(if dry_run {
                        "Dry run finished"
                    } else {
                        "Installed"
                    })
                    .mt(px(10.))
                    .text_size(px(23.))
                    .font_weight(theme::heading())
                    .text_color(theme::white())
                    .child(if dry_run {
                        "That is what an installation would do".to_string()
                    } else {
                        format!("{name} is installed")
                    })
                    .test_support()
            )
            .child(
                div()
                    .max_w(px(520.))
                    .text_center()
                    .text_size(px(13.5))
                    .text_color(theme::muted_foreground())
                    .child(if dry_run {
                        format!("Nothing was changed. The log is {log}.")
                    } else {
                        format!(
                            "Remove the installation media, then restart into \
                             your new system. The log is at {} in the new \
                             system.",
                            zoios_installer::run::LOG_DIR.to_string()
                                + "/install.log"
                        )
                    })
            );
        if enrolled && !dry_run {
            content = content.child(
                div()
                    .mt(px(6.))
                    .max_w(px(520.))
                    .flex()
                    .flex_row()
                    .gap(px(6.))
                    .justify_center()
                    .text_size(px(12.5))
                    .text_color(theme::muted_foreground())
                    .child(icon(
                        IconName::ShieldCheck,
                        13.,
                        theme::muted_foreground()
                    ))
                    .child(
                        "Secure Boot keys were enrolled: turn Secure Boot on \
                         in the firmware settings if it does not turn on by \
                         itself."
                    )
            );
        }
        if !dry_run {
            content = content.child(div().mt(px(24.)).w(px(610.)).child(grid(
                2,
                10.,
                vec![
                    card(
                        "after-reboot",
                        After::Reboot,
                        "Reboot into the new system",
                        format!("Unmounts {target}, then restarts."),
                        cx
                    ),
                    card(
                        "after-poweroff",
                        After::PowerOff,
                        "Power off",
                        format!("Unmounts {target}, then shuts down."),
                        cx
                    ),
                    card(
                        "after-chroot",
                        After::Chroot,
                        "Open a shell in the new system",
                        "To change anything first (chroot).".to_string(),
                        cx
                    ),
                    card(
                        "after-stay",
                        After::Stay,
                        "Stay in the live system",
                        format!("The new system stays mounted at {target}."),
                        cx
                    ),
                ]
            )));
        }
        let (label, name) = match (dry_run, after) {
            (true, _) => ("Quit", IconName::X),
            (false, After::Reboot) => ("Reboot now", IconName::RotateCcw),
            (false, After::PowerOff) => ("Power off now", IconName::Power),
            (false, After::Chroot) => {
                ("Open a shell", IconName::SquareTerminal)
            }
            (false, After::Stay) => ("Leave the installer", IconName::LogOut)
        };
        let footer = Self::footer(
            div().into_any_element(),
            vec![any(button("finish", label)
                .variant(ButtonVariant::Default)
                .icon(name)
                .disabled(self.terminal_open)
                .on_click(cx.listener(|this, _, _, cx| this.finish(cx))))]
        );
        (content.into_any_element(), footer)
    }

    /// Does what was chosen after installing.
    pub fn finish(&mut self, cx: &mut Context<Self>) {
        if self.options.dry_run {
            cx.quit();
            return;
        }
        let target = self.options.target.to_string_lossy().into_owned();
        match self.after {
            After::Chroot => {
                let zoi = self.options.zoi.clone();
                self.terminal_open = true;
                cx.notify();
                let task = cx.background_executor().spawn(async move {
                    crate::system::run_in_terminal(
                        &zoi,
                        &["system", "distro", "chroot", target.as_str()]
                    )
                });
                cx.spawn(async move |this, cx| {
                    let result = task.await;
                    let _ = this.update(cx, |this, cx| {
                        this.terminal_open = false;
                        if let Err(e) = result {
                            this.message("Open a shell", &e, cx);
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
            After::Stay => {
                println!(
                    "\n  Change anything inside it first: zoi system distro \
                     chroot {target}\n  Then unmount it and restart:      \
                     umount -R {target} && reboot"
                );
                cx.quit();
            }
            After::Reboot | After::PowerOff => {
                let action = if self.after == After::Reboot {
                    "reboot"
                } else {
                    "poweroff"
                };
                if let Err(e) = crate::system::unmount_and(&target, action) {
                    self.message("Not yet", &e, cx);
                }
            }
        }
    }
}
