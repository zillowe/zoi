//! Finish: the system is installed; reboot, power off, open a shell in it,
//! or stay in the live system (the TUI's "after install" choices).

use gpui_kit::assets::IconName;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, IntoElement, ParentElement,
    StatefulInteractiveElement, Styled, TestSupportExt as _, div, px
};
use napled::prelude::{ButtonVariant, IconWell};
use zoios_installer::secureboot::Plan;

use crate::app::{Installer, Screen};
use crate::theme;
use crate::widgets::{
    any, button, check_row, choice, choices, column, columns, findings_box,
    hint, icon, panel
};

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
        let mut content = column()
            .size_full()
            .items_center()
            .justify_center()
            .gap(px(6.))
            .child(
                IconWell::new(IconName::CircleCheck)
                    .color(theme::success())
                    .size(px(64.))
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
                    .text_color(theme::strong())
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
                        "Remove the installation media, then restart into your \
                         new system."
                            .to_string()
                    })
            )
            // On a line of its own, where the path is not broken.
            .when(!dry_run, |content| {
                content.child(
                    div()
                        .text_size(px(12.5))
                        .text_color(theme::muted_foreground())
                        .child(format!(
                            "The new system has the log: {}/install.log",
                            zoios_installer::run::LOG_DIR
                        ))
                )
            });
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
        let key = self
            .progress
            .as_ref()
            .and_then(|p| p.recovery_key())
            .map(str::to_string);
        // The key first, by itself: it is not shown again.
        let waiting = key.is_some() && !self.key_kept;
        if let Some(key) = key.filter(|_| waiting) {
            content = content.child(Self::recovery_key(&key, cx));
        } else if !dry_run {
            if let Some(progress) =
                self.progress.as_ref().filter(|p| !p.warnings.is_empty())
            {
                content = content.child(div().mt(px(16.)).w(px(610.)).child(
                    findings_box(
                        "finish-warnings",
                        "Warnings",
                        &progress.warnings,
                        false
                    )
                ));
            }
            let cards = vec![
                (
                    After::Reboot,
                    choice(
                        "Reboot into the new system",
                        format!("Unmounts {target}, then restarts.")
                    )
                ),
                (
                    After::PowerOff,
                    choice(
                        "Power off",
                        format!("Unmounts {target}, then shuts down.")
                    )
                ),
                (
                    After::Chroot,
                    choice(
                        "Open a shell in the new system",
                        "To change anything first (chroot)."
                    )
                ),
                (
                    After::Stay,
                    choice(
                        "Stay in the live system",
                        format!("The new system stays mounted at {target}.")
                    )
                ),
            ];
            content = content.child(
                columns(
                    choices(
                        "after",
                        "What happens next",
                        cards,
                        |choice| *choice == after,
                        |this, choice, cx| {
                            this.after = choice;
                            cx.notify();
                        },
                        cx
                    ),
                    2
                )
                .mt(px(24.))
                .w(px(690.))
            );
        }
        let (label, name) = match (dry_run, after) {
            _ if self.leaving => ("Unmounting…", IconName::LoaderCircle),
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
                .disabled(self.terminal_open || self.leaving || waiting)
                .on_click(cx.listener(|this, _, _, cx| this.finish(cx))))]
        );
        (content.into_any_element(), footer)
    }

    /// The recovery key and its QR code, with the check box that says it is
    /// kept.
    fn recovery_key(key: &str, cx: &mut Context<Self>) -> AnyElement {
        /// The width of a module of the code.
        const MODULE: f32 = 4.;
        let code = zoios_installer::recovery::qr(key).unwrap_or_default();
        let picture = column()
            .flex_none()
            // Not as tall as the words beside it.
            .self_start()
            .bg(gpui_kit::white())
            .children(code.into_iter().map(|line| {
                div().flex().flex_row().h(px(MODULE)).children(
                    line.into_iter().map(|dark| {
                        div()
                            .w(px(MODULE))
                            .h(px(MODULE))
                            .when(dark, |m| m.bg(gpui_kit::black()))
                    })
                )
            }));
        let words = column()
            .flex_1()
            .min_w_0()
            .gap(px(10.))
            .child(
                div()
                    .text_size(px(15.))
                    .font_weight(theme::semibold())
                    .child("Your recovery key")
            )
            .child(
                column()
                    .id("recovery-key-text")
                    .aria_label(key.to_string())
                    .font_family(theme::mono())
                    .text_size(px(13.5))
                    .text_color(theme::strong())
                    .children(zoios_installer::recovery::in_lines(key))
                    .test_support()
            )
            .child(hint(
                "It opens the encrypted disk when the passphrase is \
                 forgotten. Write it down, dashes included, or scan the code, \
                 and keep it away from this computer. It is not shown again."
            ))
            .child(
                check_row(
                    "key-kept",
                    "I have kept the recovery key",
                    "",
                    false
                )
                .on_change(cx.listener(|this, on, _, cx| {
                    this.key_kept = *on;
                    cx.notify();
                }))
            );
        panel()
            .mt(px(20.))
            .w(px(610.))
            .p(px(16.))
            .flex()
            .flex_row()
            .gap(px(18.))
            .child(picture)
            .child(words)
            .into_any_element()
    }

    /// Whether the recovery key is shown and not yet kept.
    #[must_use]
    pub fn key_waits(&self) -> bool {
        self.screen == Screen::Finish
            && !self.key_kept
            && self
                .progress
                .as_ref()
                .is_some_and(|p| p.recovery_key().is_some())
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
                if self.leaving {
                    return;
                }
                self.leaving = true;
                cx.notify();
                // Unmounting writes what is left to the disk: that takes a
                // while on a slow one.
                let task = cx.background_executor().spawn(async move {
                    crate::system::unmount_and(&target, action)
                });
                cx.spawn(async move |this, cx| {
                    let result = task.await;
                    let _ = this.update(cx, |this, cx| {
                        this.leaving = false;
                        if let Err(e) = result {
                            this.message("Not yet", &e, cx);
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
        }
    }
}
