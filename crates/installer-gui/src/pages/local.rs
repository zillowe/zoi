//! Localization: the keyboard layout, the language and the time.

use gpui_kit::{
    AnyElement, Context, IntoElement, ParentElement, Styled, Window, div, px
};

use crate::app::Installer;
use crate::summary::Page;
use crate::widgets::{column, field, radio_card};

impl Installer {
    /// Sets up a localization page.
    pub fn setup_local(
        &mut self,
        page: Page,
        window: &mut Window,
        cx: &mut Context<Self>
    ) {
        match page {
            Page::Keyboard => {
                let keymap = self.config.keymap.clone();
                self.keymap_choice(&keymap, window, cx);
                self.input(
                    "try",
                    "",
                    "Type here to test the layout",
                    false,
                    window,
                    cx
                );
            }
            Page::Language => self.setup_language_form(window, cx),
            _ => {
                let options = self
                    .facts
                    .timezones
                    .iter()
                    .map(|t| (t.clone(), t.replace('_', " ")))
                    .collect();
                let current = self.config.timezone.clone();
                self.choice("timezone", options, &current, true, window, cx);
            }
        }
    }

    /// Draws a localization page.
    pub fn render_local(
        &mut self,
        page: Page,
        _window: &mut Window,
        cx: &mut Context<Self>
    ) -> AnyElement {
        match page {
            Page::Keyboard => column()
                .child(Self::heading(
                    "Keyboard",
                    "The keyboard layout of the new system's consoles, and of \
                     this installer from now on."
                ))
                .child(
                    column()
                        .mt(px(18.))
                        .w(px(460.))
                        .gap(px(14.))
                        .child(field(
                            "Keyboard layout",
                            self.select_field("keymap")
                        ))
                        .child(field(
                            "Try your keyboard",
                            self.text_field("try")
                        ))
                )
                .into_any_element(),
            Page::Language => column()
                .child(Self::heading(
                    "Language",
                    "The language and formats (dates, numbers, currency) of \
                     the new system."
                ))
                .child(
                    div()
                        .mt(px(18.))
                        .child(self.render_language_lists(430., cx))
                )
                .into_any_element(),
            _ => {
                let ntp = self.draft.as_ref().is_some_and(|d| d.config.ntp);
                column()
                    .child(Self::heading(
                        "Time & date",
                        "The new system's time zone, and how it keeps the \
                         time."
                    ))
                    .child(div().mt(px(18.)).w(px(460.)).child(field(
                        "Time zone",
                        self.select_field("timezone")
                    )))
                    .child(
                        column()
                            .mt(px(16.))
                            .gap(px(8.))
                            .child(
                                radio_card(
                                    "ntp-on",
                                    "Synchronise the clock over the network \
                                     (NTP)",
                                    "The time is kept right from time servers.",
                                    ntp
                                )
                                .on_click(
                                    cx.listener(|this, _, _, cx| {
                                        if let Some(draft) = &mut this.draft {
                                            draft.config.ntp = true;
                                        }
                                        cx.notify();
                                    })
                                )
                            )
                            .child(
                                radio_card(
                                    "ntp-off",
                                    "Keep the clock as it is",
                                    "The time is the hardware clock's, set by \
                                     hand.",
                                    !ntp
                                )
                                .on_click(
                                    cx.listener(|this, _, _, cx| {
                                        if let Some(draft) = &mut this.draft {
                                            draft.config.ntp = false;
                                        }
                                        cx.notify();
                                    })
                                )
                            )
                    )
                    .into_any_element()
            }
        }
    }

    /// Keeps a localization page.
    ///
    /// # Errors
    ///
    /// Returns what is wrong with the page's values, for its footer.
    pub fn commit_local(
        &mut self,
        page: Page,
        cx: &mut Context<Self>
    ) -> Result<(), String> {
        if page == Page::Keyboard
            && let Some(keymap) = self.chosen("keymap", cx)
            && let Some(draft) = &mut self.draft
        {
            draft.config.keymap = keymap;
        }
        if page == Page::Time
            && let Some(zone) = self.chosen("timezone", cx)
            && let Some(draft) = &mut self.draft
        {
            draft.config.timezone = zone;
        }
        Ok(())
    }
}
