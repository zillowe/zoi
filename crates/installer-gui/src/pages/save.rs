//! Saving the configuration: `zoios-install.json` and
//! `zoios-credentials.json`, on a USB drive or in a directory, the
//! credentials readable by root only and optionally encrypted with a
//! password.

use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, IntoElement, ParentElement, SharedString, Styled, div,
    px
};
use napled::prelude::ButtonVariant;
use zoios_installer::report::{Drive, Place, save_config};

use crate::app::{Dialog, Installer};
use crate::theme;
use crate::widgets::{
    any, button, column, error_line, field, hint, radio_card
};

impl Installer {
    /// The save dialog.
    pub fn render_save_dialog(
        &self,
        drives: &[Drive],
        drive: Option<usize>,
        encrypt: bool,
        saving: bool,
        result: Option<Result<String, String>>,
        cx: &mut Context<Self>
    ) -> AnyElement {
        if let Some(Ok(text)) = &result {
            return self.dialog_card(
                "Configuration saved",
                column()
                    .gap(px(6.))
                    .children(text.lines().map(|l| {
                        div()
                            .text_size(px(13.))
                            .text_color(theme::muted_foreground())
                            .when(l.starts_with("  "), |d| {
                                d.font_family(theme::mono())
                                    .text_color(theme::foreground())
                            })
                            .child(l.to_string())
                    }))
                    .into_any_element(),
                vec![any(button("dialog-ok", "OK")
                    .variant(ButtonVariant::Default)
                    .on_click(
                        cx.listener(|this, _, _, cx| this.close_dialog(cx))
                    ))]
            );
        }
        let places = drives
            .iter()
            .enumerate()
            .map(|(i, found)| {
                radio_card(
                    SharedString::from(format!("save-drive-{i}")),
                    found.describe(),
                    "A USB drive. Other files on it stay.",
                    drive == Some(i)
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.set_save_drive(Some(i), cx);
                }))
                .into_any_element()
            })
            .collect::<Vec<_>>();
        let body =
            column()
                .gap(px(12.))
                .when(!drives.is_empty(), |c| {
                    c.children(places).child(
                        radio_card(
                            "save-directory",
                            "A directory",
                            "The live system forgets it when it restarts.",
                            drive.is_none()
                        )
                        .on_click(cx.listener(
                            |this, _, _, cx| this.set_save_drive(None, cx)
                        ))
                    )
                })
                .when(drive.is_none(), |c| {
                    c.child(field("Directory", self.text_field("save-dir")))
                })
                .child(hint(
                    "zoios-install.json and zoios-credentials.json are \
                     written there."
                ))
                .child(
                    radio_card(
                        "save-plain",
                        if drive.is_some() {
                            "Not encrypted"
                        } else {
                            "Readable by root only"
                        },
                        if drive.is_some() {
                            "Whoever has the drive can read the password \
                             hashes and the disk encryption passphrase."
                        } else {
                            "The credentials file holds the password hashes \
                             and the disk encryption passphrase."
                        },
                        !encrypt
                    )
                    .on_click(cx.listener(
                        |this, _, _, cx| this.set_save_encrypt(false, cx)
                    ))
                )
                .child(
                    radio_card(
                        "save-encrypted",
                        "Encrypted with a password",
                        "Argon2id and AES-256-GCM; asked for when it is used.",
                        encrypt
                    )
                    .on_click(cx.listener(
                        |this, _, _, cx| this.set_save_encrypt(true, cx)
                    ))
                )
                .when(encrypt, |c| {
                    c.child(
                        div()
                            .flex()
                            .flex_row()
                            .gap(px(10.))
                            .child(
                                div()
                                    .flex_1()
                                    .child(self.text_field("save-password"))
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .child(self.text_field("save-password2"))
                            )
                    )
                })
                .when_some(result.and_then(Result::err), |c, e| {
                    c.child(error_line("save-error", e))
                })
                .into_any_element();
        let buttons = if saving {
            Vec::new()
        } else {
            vec![
                any(button("dialog-cancel", "Cancel").on_click(
                    cx.listener(|this, _, _, cx| this.close_dialog(cx))
                )),
                any(button("dialog-save", "Save")
                    .variant(ButtonVariant::Default)
                    .on_click(cx.listener(|this, _, _, cx| this.save(cx)))),
            ]
        };
        self.dialog_card("Save configuration", body, buttons)
    }

    /// Whether the credentials file gets a password.
    fn set_save_encrypt(&mut self, on: bool, cx: &mut Context<Self>) {
        if let Some(Dialog::Save {
            encrypt, result, ..
        }) = &mut self.dialog
        {
            *encrypt = on;
            *result = None;
        }
        cx.notify();
    }

    /// Where the files go: drive `index`, or the directory.
    fn set_save_drive(&mut self, index: Option<usize>, cx: &mut Context<Self>) {
        if let Some(Dialog::Save { drive, result, .. }) = &mut self.dialog {
            *drive = index;
            *result = None;
        }
        cx.notify();
    }

    /// Saves the configuration as the dialog says, in the background: a USB
    /// drive is slow.
    pub fn save(&mut self, cx: &mut Context<Self>) {
        let dir = self.value("save-dir", cx).trim().to_string();
        let first = self.value("save-password", cx);
        let second = self.value("save-password2", cx);
        let Some(Dialog::Save {
            drives,
            drive,
            encrypt,
            saving,
            result
        }) = &mut self.dialog
        else {
            return;
        };
        if *saving {
            return;
        }
        let drive = drive.and_then(|i| drives.get(i).cloned());
        let wrong = if drive.is_none() && dir.is_empty() {
            Some("Type the directory to save in.")
        } else if *encrypt && first.is_empty() {
            Some("Type the password, twice.")
        } else if *encrypt && first != second {
            Some("The two passwords differ.")
        } else {
            None
        };
        *result = wrong.map(|e| Err(e.to_string()));
        *saving = wrong.is_none();
        cx.notify();
        if wrong.is_some() {
            return;
        }
        let password = encrypt.then_some(first);
        let place =
            drive.map_or_else(|| Place::Directory(dir.into()), Place::Drive);
        let config = self.config.clone();
        let credentials = self.credentials.clone();
        let task = cx.background_executor().spawn(async move {
            save_config(&place, &config, &credentials, password.as_deref())
                .map_err(|e| format!("Could not save: {e:#}"))
        });
        cx.spawn(async move |this, cx| {
            let saved = task.await;
            let _ = this.update(cx, |this, cx| {
                if let Some(Dialog::Save { saving, result, .. }) =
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
