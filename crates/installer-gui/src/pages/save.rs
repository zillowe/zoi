//! Saving the configuration: `zoios-install.json` and
//! `zoios-credentials.json`, the credentials readable by root only and
//! optionally encrypted with a password.

use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, IntoElement, ParentElement, Styled, div, px
};
use napled::prelude::ButtonVariant;

use crate::app::{Dialog, Installer};
use crate::theme;
use crate::widgets::{
    any, button, column, error_line, field, hint, radio_card
};

impl Installer {
    /// The save dialog.
    pub fn render_save_dialog(
        &self,
        encrypt: bool,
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
        let body =
            column()
                .gap(px(12.))
                .child(field("Directory", self.text_field("save-dir")))
                .child(hint(
                    "zoios-install.json and zoios-credentials.json are \
                     written there."
                ))
                .child(
                    radio_card(
                        "save-plain",
                        "Readable by root only",
                        "The credentials file holds the password hashes and \
                         the disk encryption passphrase.",
                        !encrypt
                    )
                    .on_click(cx.listener(
                        |this, _, _, cx| this.set_save_encrypt(false, cx)
                    ))
                )
                .child(
                    radio_card(
                        "save-encrypted",
                        "Also encrypted with a password",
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
        self.dialog_card(
            "Save configuration",
            body,
            vec![
                any(button("dialog-cancel", "Cancel").on_click(
                    cx.listener(|this, _, _, cx| this.close_dialog(cx))
                )),
                any(button("dialog-save", "Save")
                    .variant(ButtonVariant::Default)
                    .on_click(cx.listener(|this, _, _, cx| this.save(cx)))),
            ]
        )
    }

    /// Whether the credentials file gets a password.
    fn set_save_encrypt(&mut self, encrypt: bool, cx: &mut Context<Self>) {
        if let Some(Dialog::Save { encrypt: e, result }) = &mut self.dialog {
            *e = encrypt;
            *result = None;
        }
        cx.notify();
    }

    /// Saves the configuration as the dialog says.
    pub fn save(&mut self, cx: &mut Context<Self>) {
        let Some(Dialog::Save { encrypt, .. }) = self.dialog.clone() else {
            return;
        };
        let dir = self.value("save-dir", cx).trim().to_string();
        let first = self.value("save-password", cx);
        let second = self.value("save-password2", cx);
        let result = if dir.is_empty() {
            Err("Type the directory to save in.".to_string())
        } else if encrypt && first.is_empty() {
            Err("Type the password, twice.".to_string())
        } else if encrypt && first != second {
            Err("The two passwords differ.".to_string())
        } else {
            self.config
                .save(
                    &self.credentials,
                    std::path::Path::new(&dir),
                    encrypt.then_some(first.as_str())
                )
                .map(|(config, creds)| {
                    format!(
                        "Saved {} and {}.\nInstall the same system with:\n  \
                         zoios-installer --config {} --creds {}",
                        config.display(),
                        creds.display(),
                        config.display(),
                        creds.display()
                    )
                })
                .map_err(|e| format!("Could not save: {e:#}"))
        };
        self.dialog = Some(Dialog::Save {
            encrypt,
            result: Some(result)
        });
        cx.notify();
    }
}
