//! What the computer starts with, on `ZoiOS`.

use gpui_kit::assets::IconName;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, IntoElement, ParentElement, SharedString, Styled, px
};
use napled::prelude::{Spinner, Switch};
use zoi_core::types::Scope;
use zoi_system::kernel::KernelStatus;
use zoi_system::secure_boot::SecureBootState;

use crate::app::SoftwareCenter;
use crate::model::{Action, Purpose, Task};
use crate::pages::chores::{Chore, Does, Press};
use crate::pages::setup::setting;
use crate::theme;
use crate::upkeep::{Live, Startup};
use crate::widgets::{column, heading, list, notice, row, size, text};

/// What can be done about the startup files.
#[rustfmt::skip]
const FILES: &[Chore] = &[
    Chore { title: "Startup files", about: "Makes them again, when an update could not finish them.",
        buttons: &[("boot", "Make again", Does::Change(Scope::System, &["system", "boot", "regenerate"], "The files this computer starts with are made again. Do not switch it off meanwhile."))] },
];

/// The kernels, where only the administrator can see them.
#[rustfmt::skip]
const HIDDEN: &[Chore] = &[
    Chore { title: "Kernels", about: "Only an administrator can see which there are.",
        buttons: &[("kernels", "Show", Does::ShowSystem(&["system", "kernel", "list"]))] },
];

/// Text in the colour of what is not important.
fn quiet(content: impl Into<SharedString>) -> gpui_kit::Div {
    text(content, 14., theme::muted_foreground())
}

/// What `kernel` is, on a line.
fn about(kernel: &KernelStatus) -> String {
    let what = match (kernel.running, kernel.installed) {
        (true, true) => "Running now",
        (true, false) => "Running now, kept from an earlier update",
        (false, true) => "Installed",
        (false, false) => "Kept from an earlier update"
    };
    let mut line = format!("{what}, {}", size(kernel.size));
    if !kernel.modules {
        line.push_str(". Its drivers are gone, so it may not start");
    }
    line
}

/// What can be done with `kernel`.
fn kernel_buttons(
    kernel: &KernelStatus
) -> Vec<(&'static str, &'static str, Press)> {
    let version = &kernel.version;
    let mut buttons = Vec::new();
    if !kernel.running && kernel.modules {
        buttons.push((
            "once",
            "Start it once",
            Press::ask(
                format!("Start with {version} once?"),
                "The next start of this computer uses it, and only that one. \
                 The start after it is as usual."
                    .to_string(),
                "Start it once",
                Task::new(
                    format!("Choosing {version} for the next start"),
                    &["system", "boot", "once", version],
                    Scope::System,
                    Purpose::Change
                )
            )
        ));
    }
    if !kernel.running && !kernel.installed {
        buttons.push((
            "prune",
            "Remove",
            Press::ask(
                format!("Remove the kernel {version}?"),
                "It is there to start this computer when a newer one does \
                 not. Zoi refuses when no other is known to start it."
                    .to_string(),
                "Remove",
                Task::new(
                    format!("Removing the kernel {version}"),
                    &["system", "kernel", "prune", version],
                    Scope::System,
                    Purpose::Change
                )
            )
        ));
    }
    buttons
}

/// What the live patch does, on a line.
fn live_line(live: &Live) -> &'static str {
    if live.off {
        "Turned off. Fixes of the kernel wait for a restart."
    } else if live.used {
        "The running kernel is fixed."
    } else if live.fixes.is_empty() {
        "There is no fix for the running kernel now."
    } else {
        "A fix is there, but not in use yet."
    }
}

impl SoftwareCenter {
    /// Buttons in a row.
    fn startup_buttons(
        &self,
        what: &str,
        buttons: Vec<(&'static str, &'static str, Press)>,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let buttons: Vec<_> = buttons
            .into_iter()
            .map(|(id, label, press)| {
                self.press_button(
                    format!("{id}-{what}"),
                    label,
                    what,
                    press,
                    cx
                )
            })
            .collect();
        row()
            .gap(px(7.))
            .flex_shrink_0()
            .children(buttons)
            .into_any_element()
    }

    /// The kernels.
    fn kernels(
        &self,
        kernels: &[KernelStatus],
        cx: &mut Context<Self>
    ) -> AnyElement {
        if kernels.is_empty() {
            return Self::render_chores(None, HIDDEN, cx);
        }
        let rows = kernels
            .iter()
            .map(|kernel| {
                let buttons = self.startup_buttons(
                    &kernel.version,
                    kernel_buttons(kernel),
                    cx
                );
                setting(&kernel.version, &about(kernel), buttons)
            })
            .collect();
        column()
            .gap(px(10.))
            .child(heading("Kernels", 18.))
            .child(list(rows))
            .into_any_element()
    }

    /// Fixing the running kernel.
    fn live_patches(&self, live: &Live, cx: &mut Context<Self>) -> AnyElement {
        let task = Task::new(
            if live.off {
                "Turning live fixes on"
            } else {
                "Turning live fixes off"
            },
            &[
                "system",
                "livepatch",
                if live.off { "load" } else { "disable" }
            ],
            Scope::System,
            Purpose::Change
        );
        let waits = self.jobs.iter().any(
            |job| matches!(&job.action, Action::Run(other) if *other == task)
        );
        let switch = Switch::new("live-patches")
            .aria_label("Fix the running kernel")
            .checked(!live.off)
            .disabled(waits)
            .on_change(cx.listener(move |this, _: &bool, _, cx| {
                this.start(Action::Run(task.clone()), cx);
            }));
        let mut control = row().gap(px(12.)).flex_shrink_0();
        if !live.off && !live.used && !live.fixes.is_empty() {
            let load = Task::new(
                "Fixing the running kernel",
                &["system", "livepatch", "load"],
                Scope::System,
                Purpose::Change
            );
            control = control.child(self.press_button(
                "live-load".to_string(),
                "Fix it now",
                "Fix the running kernel",
                Press::Run(load),
                cx
            ));
        }
        let fixes = |title: &'static str, lines: &[String]| {
            (!lines.is_empty()).then(|| {
                column()
                    .gap(px(2.))
                    .child(quiet(title))
                    .children(lines.iter().cloned().map(quiet))
            })
        };
        column()
            .gap(px(10.))
            .child(list(vec![setting(
                "Fix the running kernel",
                &format!(
                    "Security fixes count at once, without a restart. {}",
                    live_line(live)
                ),
                control.child(switch).into_any_element()
            )]))
            .children(fixes("It fixes:", &live.fixes))
            .children(fixes("Only a restart fixes:", &live.restart))
            .into_any_element()
    }

    /// Secure Boot.
    fn secure_boot(
        &self,
        state: SecureBootState,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let line = match state {
            SecureBootState::Unsupported => "This computer does not have it.",
            SecureBootState::Disabled => {
                "It is off. The computer starts any system."
            }
            SecureBootState::Enabled => {
                "It is on. The computer starts only what is signed."
            }
            SecureBootState::SetupMode => {
                "It waits for keys: until it has some, nothing is checked."
            }
        };
        let mut buttons = Vec::new();
        if state != SecureBootState::Unsupported {
            let task = |title: &str, how, purpose| {
                Task::new(
                    title,
                    &["system", "secure-boot", how],
                    Scope::System,
                    purpose
                )
            };
            buttons.push((
                "secure-boot",
                "Show",
                Press::Run(task("Secure Boot", "status", Purpose::Show))
            ));
            buttons.push((
                "secure-boot-sign",
                "Sign again",
                Press::ask(
                    "Sign the startup files again?".to_string(),
                    "They are signed with this computer's own key. Do not \
                     switch it off meanwhile."
                        .to_string(),
                    "Sign again",
                    task("Signing the startup files", "sign", Purpose::Change)
                )
            ));
        }
        let buttons: Vec<_> = buttons
            .into_iter()
            .map(|(id, label, press): (&str, &str, Press)| {
                self.press_button(
                    id.to_string(),
                    label,
                    "Secure Boot",
                    press,
                    cx
                )
            })
            .collect();
        list(vec![setting(
            "Secure Boot",
            line,
            row()
                .gap(px(7.))
                .flex_shrink_0()
                .children(buttons)
                .into_any_element()
        )])
        .into_any_element()
    }

    /// The tab.
    pub(super) fn render_startup(&self, cx: &mut Context<Self>) -> AnyElement {
        let page = column().gap(px(18.));
        let Some(Startup {
            kernels,
            secure_boot,
            live,
            restart
        }) = &self.upkeep.startup
        else {
            return page
                .child(
                    row()
                        .gap(px(10.))
                        .child(Spinner::new())
                        .child(quiet("Looking at what it starts with…"))
                )
                .child(Self::render_chores(None, FILES, cx))
                .into_any_element();
        };
        page.when(*restart, |page| {
            page.child(notice(
                "restart",
                IconName::RefreshCw,
                "Restart to finish an update",
                "What it changed is in use only after that.",
                false
            ))
        })
        .child(self.kernels(kernels, cx))
        .children(live.as_ref().map(|live| self.live_patches(live, cx)))
        .child(self.secure_boot(*secure_boot, cx))
        .child(Self::render_chores(None, FILES, cx))
        .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_kernel_that_is_not_needed_can_be_removed() {
        let buttons = |running, installed, modules| -> Vec<&'static str> {
            kernel_buttons(&KernelStatus {
                version: "6.18.3-1".to_string(),
                running,
                installed,
                modules,
                size: 1
            })
            .into_iter()
            .map(|(id, ..)| id)
            .collect()
        };
        assert_eq!(buttons(true, true, true), [] as [&str; 0]);
        assert_eq!(buttons(true, false, true), [] as [&str; 0]);
        assert_eq!(buttons(false, true, true), ["once"]);
        assert_eq!(buttons(false, false, true), ["once", "prune"]);
        assert_eq!(buttons(false, false, false), ["prune"]);
    }
}
