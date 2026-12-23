//! Saving the log to a USB drive when the installation stopped: the live
//! system forgets it at the next boot.

use std::path::PathBuf;

use gpui_kit::assets::IconName;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, IntoElement, ParentElement, SharedString, Styled,
    TestSupportExt as _, div, px
};
use napled::prelude::ButtonVariant;
use zoios_installer::report::{self, Drive};

use crate::app::{Dialog, Installer};
use crate::theme;
use crate::widgets::{any, button, column, error_line, hint};

impl Installer {
    /// Opens the dialog, with the drives attached now.
    pub fn open_save_log(&mut self, cx: &mut Context<Self>) {
        let (drives, result) = match (self.facts.drives)() {
            Ok(drives) => (drives, None),
            Err(e) => (Vec::new(), Some(Err(e)))
        };
        self.dialog = Some(Dialog::SaveLog {
            drives,
            saving: false,
            result
        });
        cx.notify();
    }

    /// The dialog: the drives to choose from, then where the log is.
    pub fn render_save_log_dialog(
        &self,
        drives: &[Drive],
        saving: bool,
        result: Option<Result<String, String>>,
        cx: &mut Context<Self>
    ) -> AnyElement {
        if let Some(Ok(text)) = result {
            return self.dialog_card(
                "The log is saved",
                div()
                    .id("log-saved")
                    .aria_label(SharedString::from(text.clone()))
                    .text_size(px(13.))
                    .text_color(theme::muted_foreground())
                    .child(text)
                    .test_support()
                    .into_any_element(),
                vec![any(button("dialog-ok", "OK")
                    .variant(ButtonVariant::Default)
                    .on_click(
                        cx.listener(|this, _, _, cx| this.close_dialog(cx))
                    ))]
            );
        }
        let choices = drives.iter().enumerate().map(|(i, drive)| {
            let drive = drive.clone();
            button(
                SharedString::from(format!("log-drive-{i}")),
                drive.describe()
            )
            .icon(IconName::HardDrive)
            .w_full()
            .on_click(cx.listener(move |this, _, _, cx| {
                this.save_log(drive.clone(), cx);
            }))
        });
        let body = column()
            .gap(px(10.))
            .child(hint(
                "The live system forgets the log when it restarts. Save it to \
                 a USB drive to read it later or to report the problem. It \
                 holds no passwords."
            ))
            .when(!saving, |c| c.children(choices))
            .when(saving, |c| {
                c.child(hint("Writing it; leave the drive plugged in."))
            })
            .when(!saving && drives.is_empty(), |c| {
                c.child(hint(
                    "No USB drive to save to was found. Plug one in that is \
                     not the live medium, then look again."
                ))
            })
            .when_some(result.and_then(Result::err), |c, e| {
                c.child(error_line("save-log-error", e))
            })
            .into_any_element();
        let buttons = if saving {
            Vec::new()
        } else {
            vec![
                any(button("dialog-cancel", "Cancel").on_click(
                    cx.listener(|this, _, _, cx| this.close_dialog(cx))
                )),
                any(button("log-look-again", "Look again").on_click(
                    cx.listener(|this, _, _, cx| this.open_save_log(cx))
                )),
            ]
        };
        self.dialog_card("Save the log", body, buttons)
    }

    /// Saves the log on `drive`, in the background.
    fn save_log(&mut self, drive: Drive, cx: &mut Context<Self>) {
        let Some(progress) = &self.progress else {
            return;
        };
        let error = match &progress.result {
            Some(Err(e)) => e.clone(),
            _ => String::new()
        };
        let log = progress.log_path.clone().unwrap_or_else(|| {
            PathBuf::from(zoios_installer::run::LOG_DIR).join("install.log")
        });
        // With what the commands printed, which the log does not have.
        let output: Vec<String> =
            progress.log.iter().map(|(_, line)| line.clone()).collect();
        if let Some(Dialog::SaveLog { saving, result, .. }) = &mut self.dialog {
            *saving = true;
            *result = None;
        }
        cx.notify();
        let task = cx.background_executor().spawn(async move {
            let text = report::text(&log, &error, &output);
            report::save(&drive, &text)
                .map(|name| {
                    format!(
                        "It is {name} on {}. You can unplug the drive.",
                        drive.describe()
                    )
                })
                .map_err(|e| format!("{e:#}"))
        });
        cx.spawn(async move |this, cx| {
            let saved = task.await;
            let _ = this.update(cx, |this, cx| {
                if let Some(Dialog::SaveLog { saving, result, .. }) =
                    &mut this.dialog
                {
                    *saving = false;
                    *result = Some(saved);
                }
                cx.notify();
            });
        })
        .detach();
    }
}
