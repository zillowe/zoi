//! The installation summary: every choice as a tile, grouped as Anaconda's
//! hub groups them, with the ones still needed marked Required.

use gpui_kit::assets::IconName;
use gpui_kit::{
    AnyElement, Context, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, TestSupportExt as _, div, px
};
use napled::prelude::ButtonVariant;

use crate::app::Installer;
use crate::pages::{grid, section};
use crate::summary::{self, Page};
use crate::theme;
use crate::widgets::{any, button, column, tile};

/// The icon of `page`'s tile.
fn page_icon(page: Page) -> IconName {
    match page {
        Page::Keyboard => IconName::Keyboard,
        Page::Language => IconName::Languages,
        Page::Time => IconName::Clock,
        Page::Profile => IconName::LayoutDashboard,
        Page::Kernel => IconName::Cpu,
        Page::Packages => IconName::Package,
        Page::Source => IconName::Download,
        Page::Registries => IconName::Boxes,
        Page::Firmware => IconName::MemoryStick,
        Page::Destination | Page::Manual => IconName::HardDrive,
        Page::Encryption => IconName::Lock,
        Page::Swap => IconName::Layers,
        Page::Bootloader => IconName::Power,
        Page::SecureBoot => IconName::ShieldCheck,
        Page::AccessControl => IconName::Shield,
        Page::Hardening => IconName::EyeOff,
        Page::BootScreen => IconName::Monitor,
        Page::Firewall => IconName::BrickWallShield,
        Page::Tailscale => IconName::Globe,
        Page::Battery => IconName::BatteryMedium,
        Page::Network => IconName::Network,
        Page::Root => IconName::KeyRound,
        Page::Users => IconName::UserPlus,
        Page::Commands => IconName::Terminal
    }
}

impl Installer {
    /// The summary.
    pub fn render_hub(
        &mut self,
        cx: &mut Context<Self>
    ) -> (AnyElement, AnyElement) {
        let name = self.distro().name.clone();
        let groups = summary::groups(
            &self.config,
            self.distro(),
            &self.facts,
            self.advanced
        );
        let mut any_required = false;
        let mut content = column().child(Self::heading(
            "Installation summary",
            format!(
                "Choose how {name} is installed. Items marked “Required” need \
                 your attention before you can continue."
            )
        ));
        if let Some(warning) = self.options.warning.clone() {
            content = content.child(div().mt(px(10.)).child(
                crate::widgets::note_line(
                    IconName::TriangleAlert,
                    theme::warning_text(),
                    warning
                )
            ));
        }
        for group in groups {
            let tiles: Vec<AnyElement> = group
                .pages
                .iter()
                .map(|&page| {
                    let required = summary::required(
                        page,
                        &self.config,
                        &self.credentials,
                        self.distro()
                    );
                    any_required |= required;
                    let value = summary::value(
                        page,
                        &self.config,
                        &self.credentials,
                        self.distro(),
                        &self.facts
                    );
                    tile(
                        page.id(),
                        page_icon(page),
                        page.title(),
                        value,
                        required
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_page(page, window, cx);
                    }))
                    .test_support()
                    .into_any_element()
                })
                .collect();
            content = content.child(section(group.title, grid(3, 8., tiles)));
        }
        let problems = self.problems();
        let left = if problems.is_empty() {
            Self::footer_note(
                IconName::CircleCheck,
                theme::success(),
                "Ready: review the installation before it starts."
            )
        } else if any_required {
            Self::footer_note(
                IconName::CircleAlert,
                theme::warning_text(),
                "Complete the items marked Required to continue."
            )
        } else {
            Self::footer_note(
                IconName::CircleAlert,
                theme::warning_text(),
                format!("Still to do: {}", problems.join("; "))
            )
        };
        let mut buttons = Vec::new();
        if self.fits_simple() {
            buttons.push(any(button("simple", "Simple installation")
                .ghost()
                .icon(IconName::ArrowLeft)
                .on_click(cx.listener(|this, _, window, cx| {
                    this.to_simple(window, cx);
                }))));
        }
        buttons.extend([
            any(button("save", "Save configuration")
                .ghost()
                .icon(IconName::Save)
                .on_click(cx.listener(|this, _, window, cx| {
                    this.open_save(window, cx);
                }))),
            any(button("quit", "Quit")
                .on_click(cx.listener(|this, _, _, cx| this.ask_quit(cx)))),
            any(button("review", "Review installation")
                .variant(ButtonVariant::Default)
                .icon_end(IconName::ChevronRight)
                .disabled(!problems.is_empty())
                .on_click(cx.listener(|this, _, window, cx| {
                    this.open_review(window, cx);
                })))
        ]);
        let footer = Self::footer(left, buttons);
        (content.into_any_element(), footer)
    }
}

/// The tile id of `page`, as an element id.
#[must_use]
pub fn tile_id(page: Page) -> SharedString {
    SharedString::from(page.id())
}
