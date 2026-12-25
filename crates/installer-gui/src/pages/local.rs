//! Localization: the keyboard layout, the language and the time.

use gpui_kit::{
    AnyElement, Context, IntoElement, ParentElement, Styled, Window, div, px
};

use crate::app::Installer;
use crate::summary::Page;
use crate::widgets::{button, column, field, hint, radio_card, row};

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
                let current = self.config.timezone.clone();
                self.zone_choice(&current, window, cx);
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
                    "The keyboard layout of the new system."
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
                    .children(self.render_find_zone(cx))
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

    /// The button asking the network for the time zone, when the
    /// distribution names a service, and what that tells it.
    fn render_find_zone(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let url = self.distro().geoip_url.as_deref()?;
        let finding = self.draft.as_ref().is_some_and(|d| d.finding_zone);
        Some(
            row()
                .mt(px(10.))
                .w(px(560.))
                .gap(px(10.))
                .items_center()
                .child(
                    button(
                        "find-zone",
                        if finding {
                            "Finding…"
                        } else {
                            "Find it from the network"
                        }
                    )
                    .on_click(cx.listener(
                        |this, _, window, cx| this.find_zone(window, cx)
                    ))
                )
                .child(div().flex_1().child(hint(format!(
                    "Asks {}, which sees this machine's network address.",
                    zoios_installer::geo::host(url)
                ))))
                .into_any_element()
        )
    }

    /// Asks the network for the time zone, in the background.
    fn find_zone(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(url) = self.distro().geoip_url.clone() else {
            return;
        };
        let zones = self.facts.timezones.clone();
        let Some(draft) = &mut self.draft else {
            return;
        };
        if std::mem::replace(&mut draft.finding_zone, true) {
            return;
        }
        let proxy = draft.config.proxy.clone();
        self.notice = None;
        cx.notify();
        let asked = cx.background_executor().spawn(async move {
            zoios_installer::geo::time_zone_through(
                &url,
                &zones,
                proxy.as_deref()
            )
            .map_err(|e| format!("{e:#}"))
        });
        cx.spawn_in(window, async move |this, cx| {
            let found = asked.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.take_zone(found, window, cx);
            });
        })
        .detach();
    }

    /// Takes in the time zone found, if the page still waits for it.
    fn take_zone(
        &mut self,
        found: Result<String, String>,
        window: &mut Window,
        cx: &mut Context<Self>
    ) {
        let Some(draft) = &mut self.draft else {
            return;
        };
        if !std::mem::take(&mut draft.finding_zone) {
            return;
        }
        match found {
            Ok(zone) => {
                draft.config.timezone.clone_from(&zone);
                self.zone_choice(&zone, window, cx);
            }
            Err(e) => {
                self.notice =
                    Some(format!("The time zone could not be found: {e}"));
            }
        }
        cx.notify();
    }

    /// Adds the time zone select, on `current`.
    pub fn zone_choice(
        &mut self,
        current: &str,
        window: &mut Window,
        cx: &mut Context<Self>
    ) {
        let options = self
            .facts
            .timezones
            .iter()
            .map(|t| (t.clone(), t.replace('_', " ")))
            .collect();
        self.choice("timezone", options, current, true, window, cx);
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
