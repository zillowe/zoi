//! Looking after the computer and Zoi: a tab for each thing to look after,
//! each in a file of its own.

pub mod flatpak;
pub mod health;
pub mod services;
pub mod snapshots;
pub mod space;
pub mod startup;

use gpui_kit::{
    AnyElement, Context, IntoElement, ParentElement, Styled, div, px
};

use crate::app::{SoftwareCenter, View};
use crate::pages::terminal::to_terminal;
use crate::pages::{page_title, tabs};
use crate::widgets::column;

/// The tabs of the page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Tab {
    /// Whether Zoi and what it installed are in order.
    #[default]
    Health,
    /// What takes up the disk.
    Space,
    /// What runs in the background, and which command is used.
    Services,
    /// Copies of the system to go back to.
    Snapshots,
    /// What the computer starts with.
    Startup,
    /// Flatpak and what it installed.
    Flatpak
}

impl Tab {
    /// Every tab, in the order they are shown.
    pub const ALL: [Self; 6] = [
        Self::Health,
        Self::Space,
        Self::Services,
        Self::Snapshots,
        Self::Startup,
        Self::Flatpak
    ];

    /// Its name.
    #[must_use]
    pub fn title(self) -> &'static str {
        match self {
            Self::Health => "Health",
            Self::Space => "Space",
            Self::Services => "Services",
            Self::Snapshots => "Snapshots",
            Self::Startup => "Startup",
            Self::Flatpak => "Flatpak"
        }
    }

    /// Whether there is anything on it on this computer.
    #[must_use]
    pub fn is_here(self, center: &SoftwareCenter) -> bool {
        match self {
            Self::Health | Self::Space | Self::Services => true,
            Self::Snapshots => center.options.snapshots,
            Self::Startup => center.personal.managed,
            Self::Flatpak => center.flatpak.found.ready().is_some()
        }
    }
}

impl SoftwareCenter {
    /// The page, at `tab`.
    pub fn render_maintenance(
        &self,
        tab: Tab,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let tab = if tab.is_here(self) {
            tab
        } else {
            Tab::default()
        };
        let all: Vec<(Tab, &'static str)> = Tab::ALL
            .into_iter()
            .filter(|tab| tab.is_here(self))
            .map(|tab| (tab, tab.title()))
            .collect();
        let content = match tab {
            Tab::Health => self.render_health(cx),
            Tab::Space => self.render_space(cx),
            Tab::Services => self.render_services(cx),
            Tab::Snapshots => self.render_snapshots(cx),
            Tab::Startup => self.render_startup(cx),
            Tab::Flatpak => self.render_flatpak_care(cx)
        };
        column()
            .child(page_title(
                "Maintenance",
                "Looking after this computer and Zoi itself."
            ))
            .child(tabs("maintenance-tabs", all, tab, View::Maintenance, cx))
            .child(content)
            .child(div().mt(px(24.)).child(to_terminal(cx)))
            .into_any_element()
    }
}
