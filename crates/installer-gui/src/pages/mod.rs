//! The screens and detail pages.
//!
//! Each page has three parts, dispatched here: setting up its inputs when
//! it opens ([`Installer::setup_page`]), drawing it
//! ([`Installer::render_page`]), and checking and keeping its draft on Done
//! ([`Installer::commit_page`]).

pub mod destination;
pub mod finish;
pub mod hub;
pub mod local;
pub mod manual;
pub mod progress;
pub mod requirements;
pub mod review;
pub mod save;
pub mod save_log;
pub mod screenshots;
pub mod simple;
pub mod software;
pub mod system;
pub mod users;
pub mod welcome;

use gpui_kit::assets::IconName;
use gpui_kit::{AnyElement, Context, IntoElement, ParentElement, Window, div};

use crate::app::Installer;
use crate::summary::Page;
use crate::theme;

impl Installer {
    /// Sets up the inputs of `page`.
    pub fn setup_page(
        &mut self,
        page: Page,
        window: &mut Window,
        cx: &mut Context<Self>
    ) {
        match page {
            Page::Keyboard | Page::Language | Page::Time => {
                self.setup_local(page, window, cx);
            }
            Page::Profile
            | Page::Kernel
            | Page::Packages
            | Page::Source
            | Page::Registries
            | Page::Firmware => self.setup_software(page, window, cx),
            Page::Destination => self.setup_destination(window, cx),
            Page::Manual => self.setup_manual(window, cx),
            Page::Encryption => self.setup_encryption(window, cx),
            Page::Swap
            | Page::Bootloader
            | Page::SecureBoot
            | Page::AccessControl
            | Page::Hardening
            | Page::Firewall
            | Page::Network => {
                self.setup_system(page, window, cx);
            }
            Page::Root | Page::Users | Page::Commands => {
                self.setup_users(page, window, cx);
            }
        }
    }

    /// Draws `page`.
    pub fn render_page(
        &mut self,
        page: Page,
        window: &mut Window,
        cx: &mut Context<Self>
    ) -> AnyElement {
        match page {
            Page::Keyboard | Page::Language | Page::Time => {
                self.render_local(page, window, cx)
            }
            Page::Profile
            | Page::Kernel
            | Page::Packages
            | Page::Source
            | Page::Registries
            | Page::Firmware => self.render_software(page, cx),
            Page::Destination => self.render_destination(cx),
            Page::Manual => self.render_manual(cx),
            Page::Encryption => self.render_encryption(cx),
            Page::Swap
            | Page::Bootloader
            | Page::SecureBoot
            | Page::AccessControl
            | Page::Hardening
            | Page::Firewall
            | Page::Network => self.render_system(page, cx),
            Page::Root | Page::Users | Page::Commands => {
                self.render_users(page, cx)
            }
        }
    }

    /// Checks the draft of `page` on Done. `Ok(None)` keeps it and goes
    /// back to the summary; `Ok(Some(next))` keeps it and opens `next`;
    /// `Err` says why not.
    ///
    /// # Errors
    ///
    /// Returns what is wrong with the page's values, for its footer.
    pub fn commit_page(
        &mut self,
        page: Page,
        window: &mut Window,
        cx: &mut Context<Self>
    ) -> Result<Option<Page>, String> {
        match page {
            Page::Keyboard | Page::Language | Page::Time => {
                self.commit_local(page, cx).map(|()| None)
            }
            Page::Profile
            | Page::Kernel
            | Page::Packages
            | Page::Source
            | Page::Registries
            | Page::Firmware => self.commit_software(page, cx).map(|()| None),
            Page::Destination => self.commit_destination(cx),
            Page::Manual => self.commit_manual(cx).map(|()| None),
            Page::Encryption => self.commit_encryption(cx).map(|()| None),
            Page::Swap
            | Page::Bootloader
            | Page::SecureBoot
            | Page::AccessControl
            | Page::Hardening
            | Page::Firewall
            | Page::Network => self.commit_system(page, cx).map(|()| None),
            Page::Root | Page::Users | Page::Commands => {
                self.commit_users(page, window, cx).map(|()| None)
            }
        }
    }

    /// Called when `value` is chosen in select `key` of `page`.
    pub fn on_page_choice(
        &mut self,
        page: Page,
        key: &str,
        value: &str,
        window: &mut Window,
        cx: &mut Context<Self>
    ) {
        match page {
            Page::Keyboard => {
                if let Some(draft) = &mut self.draft {
                    draft.config.keymap = value.to_string();
                }
                if self.options.live {
                    crate::system::load_keymap(value);
                }
            }
            Page::Time => {
                if let Some(draft) = &mut self.draft {
                    draft.config.timezone = value.to_string();
                }
            }
            Page::Destination | Page::Encryption => {
                self.destination_choice(key, value, cx);
            }
            Page::Manual => self.manual_choice(key, value, window, cx),
            Page::Network => self.network_choice(key, value),
            Page::Swap => self.zram_choice(value),
            _ => {}
        }
    }

    /// The footer message of `page` (what Done will do).
    pub fn page_footer_note(
        &self,
        page: Page,
        cx: &mut Context<Self>
    ) -> AnyElement {
        match page {
            Page::Destination => self.destination_note(cx),
            Page::Keyboard => Self::footer_note(
                IconName::Info,
                theme::muted_foreground(),
                "The live system switches to this keyboard layout right away."
            ),
            _ => div().into_any_element()
        }
    }
}

/// A grid of `columns` columns, `gap` pixels apart.
pub fn grid(columns: u16, gap: f32, children: Vec<AnyElement>) -> AnyElement {
    use gpui_kit::Styled as _;
    div()
        .grid()
        .grid_cols(columns)
        .gap(gpui_kit::px(gap))
        .children(children)
        .into_any_element()
}

/// A section: a heading over `body`, 13 pixels below what precedes it.
pub fn section(title: &str, body: impl IntoElement) -> AnyElement {
    use gpui_kit::Styled as _;
    div()
        .mt(gpui_kit::px(13.))
        .child(crate::widgets::section_title(title))
        .child(body)
        .into_any_element()
}
