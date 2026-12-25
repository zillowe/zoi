//! What stays in the terminal, each with a command to copy: all of it on one
//! page, which the search finds, and single notes where people look for them.

use gpui_kit::assets::IconName;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, IntoElement, ParentElement, SharedString, Styled,
    TestSupportExt as _, px
};

use crate::app::{SoftwareCenter, View};
use crate::pages::page_title;
use crate::theme;
use crate::widgets::{
    column, heading, icon, link, panel, row, terminal_note, text
};

/// The guide to making packages.
const GUIDE: &str = "https://zillowe.qzz.io/docs/zds/zoi/creating-packages";

/// Something Zoi does in a terminal only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Topic {
    /// Running a tool without installing it.
    Try,
    /// A project's own shell.
    Shell,
    /// Starting a project.
    Project,
    /// Installing from a Git repository.
    Git,
    /// Making packages.
    Packages,
    /// Running a registry.
    Registry,
    /// Packages for a computer without a connection.
    Offline,
    /// Building an image of `ZoiOS`.
    Image,
    /// Moving the secrets in `system.lua` to another computer.
    Secrets,
    /// Another version of Zoi.
    Version,
    /// Everything else.
    Other
}

impl Topic {
    /// All of them, in the order they are shown.
    pub const ALL: [Self; 11] = [
        Self::Try,
        Self::Project,
        Self::Shell,
        Self::Git,
        Self::Packages,
        Self::Registry,
        Self::Offline,
        Self::Image,
        Self::Secrets,
        Self::Version,
        Self::Other
    ];

    /// What it is, in a few words.
    #[must_use]
    pub fn title(self) -> &'static str {
        match self {
            Self::Try => "Try a tool",
            Self::Shell => "A project's shell",
            Self::Project => "Start a project",
            Self::Git => "Install from Git",
            Self::Packages => "Make packages",
            Self::Registry => "Run a registry",
            Self::Offline => "Prepare packages for offline",
            Self::Image => "Build a ZoiOS image",
            Self::Secrets => "Move secrets",
            Self::Version => "Another version of Zoi",
            Self::Other => "Everything else"
        }
    }

    /// The line before its command.
    #[must_use]
    pub fn line(self) -> &'static str {
        match self {
            Self::Try => "Try it without installing it, in a terminal:",
            Self::Shell => "Open this project's shell in a terminal:",
            Self::Project => "Start a project in a folder of yours:",
            Self::Git => "Install straight from a Git repository:",
            Self::Packages => {
                "Packages are made in a terminal. The guide shows how."
            }
            Self::Registry => "Run a registry of your own:",
            Self::Offline => {
                "Prepare packages for a computer without a connection:"
            }
            Self::Image => "Build a ZoiOS image:",
            Self::Secrets => "Move this computer's secrets to another one:",
            Self::Version => "Use another version of Zoi:",
            Self::Other => "Everything else Zoi can do:"
        }
    }

    /// Its command. What the person fills in is in capitals.
    #[must_use]
    pub fn command(self) -> &'static str {
        match self {
            Self::Try => "zoi shell -p main/btop",
            Self::Shell => "cd FOLDER && zoi dev",
            Self::Project => "zoi init",
            Self::Git => "zoi install --repo gh:OWNER/NAME",
            Self::Packages => "zoi package build NAME.pkg.lua",
            Self::Registry => "zoi registry init",
            Self::Offline => "zoi sync --output DIR",
            Self::Image => "sudo zoi system distro build --help",
            Self::Secrets => "sudo zoi system secret export-key",
            Self::Version => "zoi upgrade --tag TAG",
            Self::Other => "zoi --help"
        }
    }

    /// The words a search finds it by.
    fn words(self) -> &'static [&'static str] {
        match self {
            Self::Try => &["exec", "run", "try", "shell", "temporary"],
            Self::Shell => {
                &["dev", "develop", "environment", "project", "shell"]
            }
            Self::Project => &["create", "init", "project", "template"],
            Self::Git => &["git", "github", "gitlab", "repository"],
            Self::Packages => {
                &["build", "package", "packaging", "recipe", "sign"]
            }
            Self::Registry => &["registry"],
            Self::Offline => &["archives", "offline"],
            Self::Image => &["build", "chroot", "distro", "image", "iso"],
            Self::Secrets => &["key", "secret", "secrets"],
            Self::Version => &["branch", "upgrade", "version"],
            Self::Other => {
                &["advisories", "cli", "command", "help", "plugin", "terminal"]
            }
        }
    }

    /// Whether it can be done on this computer.
    fn is_here(self, center: &SoftwareCenter) -> bool {
        match self {
            Self::Image => cfg!(target_os = "linux"),
            Self::Secrets => center.personal.managed,
            _ => true
        }
    }

    /// Whether a search for `query` is for it: one of its words is typed as a
    /// whole.
    #[must_use]
    pub fn matches(self, query: &str) -> bool {
        query
            .split_whitespace()
            .any(|word| self.words().contains(&word.to_lowercase().as_str()))
    }

    /// The line and the command.
    #[must_use]
    pub fn note(self) -> gpui_kit::Div {
        terminal_note(
            SharedString::from(format!("terminal-{self:?}")),
            self.line(),
            self.command()
        )
    }
}

/// A link to the page.
pub fn to_terminal(cx: &mut Context<SoftwareCenter>) -> AnyElement {
    link("in-the-terminal", "What Zoi does in the terminal only")
        .on_click(cx.listener(|this, _, _, cx| this.go(View::Terminal, cx)))
        .test_support()
        .into_any_element()
}

impl SoftwareCenter {
    /// The page.
    pub fn render_terminal(&self) -> AnyElement {
        let topics = Topic::ALL
            .into_iter()
            .filter(|topic| topic.is_here(self))
            .map(|topic| {
                panel()
                    .p(px(18.))
                    .flex()
                    .flex_col()
                    .gap(px(5.))
                    .child(heading(topic.title(), 16.))
                    .child(topic.note())
                    .when(topic == Topic::Packages, |p| {
                        p.child(
                            link("guide", "Open the guide")
                                .mt(px(4.))
                                .on_click(|_, _, cx| cx.open_url(GUIDE))
                                .test_support()
                        )
                    })
            });
        column()
            .child(page_title(
                "In the terminal",
                "What needs a terminal, an editor or another computer. Copy a \
                 command, and replace what is in capitals."
            ))
            .child(column().gap(px(10.)).children(topics))
            .into_any_element()
    }

    /// A row above what the search finds, when it is also for something that
    /// stays in the terminal.
    pub fn render_terminal_hint(
        &self,
        cx: &mut Context<Self>
    ) -> Option<AnyElement> {
        if self.view != View::Search {
            return None;
        }
        let found: Vec<&str> = Topic::ALL
            .into_iter()
            .filter(|t| t.is_here(self) && t.matches(&self.query))
            .map(Topic::title)
            .collect();
        (!found.is_empty()).then(|| {
            panel()
                .flex()
                .items_center()
                .gap(px(12.))
                .px(px(16.))
                .py(px(11.))
                .mb(px(12.))
                .child(icon(
                    IconName::Terminal,
                    17.,
                    theme::secondary_foreground()
                ))
                .child(
                    row().flex_1().min_w_0().child(
                        text(
                            format!("In the terminal: {}", found.join(", ")),
                            14.,
                            theme::foreground()
                        )
                        .min_w_0()
                        .truncate()
                    )
                )
                .child(
                    link("terminal-hint", "Show")
                        .aria_label("Show what Zoi does in the terminal only")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.go(View::Terminal, cx);
                        }))
                        .test_support()
                )
                .into_any_element()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_search_finds_what_stays_in_the_terminal() {
        let found = |query: &str| -> Vec<Topic> {
            Topic::ALL
                .into_iter()
                .filter(|topic| topic.matches(query))
                .collect()
        };
        assert_eq!(found("build"), [Topic::Packages, Topic::Image]);
        assert_eq!(found("Shell"), [Topic::Try, Topic::Shell]);
        assert_eq!(found("my registry"), [Topic::Registry]);
        assert_eq!(found("inkscape"), [] as [Topic; 0]);
        // Not while something longer is typed.
        assert_eq!(found("reg"), [] as [Topic; 0]);
    }
}
