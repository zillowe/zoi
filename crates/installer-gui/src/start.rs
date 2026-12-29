//! The window from its start: the answers are read, drivers loaded and the
//! machine looked at while it already shows, and what goes wrong is said in
//! it. Started from a menu there is no terminal to say it in.

use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::TitleBar;
use gpui_kit::{
    AnyElement, AppContext, Context, Decorations, Entity, InteractiveElement,
    IntoElement, ParentElement, Render, StatefulInteractiveElement, Styled,
    TestSupportExt as _, Window, div, px
};
use napled::prelude::{ButtonVariant, IconWell};
use zoios_installer::config::{Credentials, InstallConfig};

use crate::app::{Installer, Options};
use crate::facts::Facts;
use crate::theme;
use crate::widgets::{any, button, column, row};

/// What the installer starts with.
pub struct Loaded {
    /// How it was started.
    pub options: Options,
    /// The machine.
    pub facts: Facts,
    /// The configuration to start from.
    pub config: InstallConfig,
    /// The credentials to start from.
    pub credentials: Credentials,
    /// An encrypted credentials file whose password is asked for.
    pub sealed: Option<String>
}

/// Reads what the installer starts with, with or without the answers given
/// to it.
pub type LoadFn = dyn Fn(bool) -> Result<Loaded, String> + Send + Sync;

/// How far the start is.
enum State {
    /// It is being read.
    Loading,
    /// It could not be read, and why.
    Failed(String),
    /// The installer.
    Ready(Entity<Installer>)
}

/// The window's content: the installer, once there is what it starts with.
pub struct Start {
    /// Reads what it starts with.
    load: Arc<LoadFn>,
    /// How far it is.
    state: State
}

impl Start {
    /// Starts with what `load` reads.
    pub fn new(
        load: Arc<LoadFn>,
        window: &mut Window,
        cx: &mut Context<Self>
    ) -> Self {
        let mut start = Self {
            load,
            state: State::Loading
        };
        start.begin(true, window, cx);
        start
    }

    /// The installer, once it is there.
    #[must_use]
    pub fn installer(&self) -> Option<&Entity<Installer>> {
        match &self.state {
            State::Ready(installer) => Some(installer),
            _ => None
        }
    }

    /// Reads what the installer starts with, in the background.
    fn begin(
        &mut self,
        answers: bool,
        window: &mut Window,
        cx: &mut Context<Self>
    ) {
        self.state = State::Loading;
        cx.notify();
        let load = self.load.clone();
        let work = cx.background_executor().spawn(async move { load(answers) });
        cx.spawn_in(window, async move |this, cx| {
            let loaded = work.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.take(loaded, window, cx);
            });
        })
        .detach();
    }

    /// Opens the installer with what was read, or says why it was not.
    fn take(
        &mut self,
        loaded: Result<Loaded, String>,
        window: &mut Window,
        cx: &mut Context<Self>
    ) {
        self.state = match loaded {
            Err(e) => State::Failed(e),
            Ok(loaded) => {
                window.set_window_title(&format!(
                    "Install {}",
                    loaded.options.distro.name
                ));
                State::Ready(cx.new(|cx| {
                    let mut installer = Installer::new(
                        loaded.options,
                        loaded.facts,
                        loaded.config,
                        loaded.credentials,
                        window,
                        cx
                    );
                    match loaded.sealed {
                        // They may have the disks' password: attached after.
                        Some(source) => installer
                            .ask_credentials_password(source, window, cx),
                        None => installer.attach_configured(cx)
                    }
                    installer
                }))
            }
        };
        cx.notify();
    }

    /// The window's title and buttons, unless the desktop draws them.
    fn render_title_bar(
        &self,
        window: &Window,
        cx: &mut Context<Self>
    ) -> Option<AnyElement> {
        if !matches!(window.window_decorations(), Decorations::Client { .. }) {
            return None;
        }
        let title = self.installer().map_or_else(
            || "Installer".to_string(),
            |installer| format!("Install {}", installer.read(cx).distro().name)
        );
        Some(
            TitleBar::new()
                // Its button closes the window without asking otherwise.
                .on_close_window(cx.listener(|this, _, window, cx| {
                    let may_close =
                        this.installer().cloned().is_none_or(|installer| {
                            installer.update(cx, Installer::may_close)
                        });
                    if may_close {
                        window.remove_window();
                    }
                }))
                .h(px(40.))
                .pl(px(18.))
                .pr(px(6.))
                .bg(theme::sidebar())
                .border_color(theme::border())
                .child(
                    div()
                        .text_size(px(13.5))
                        .text_color(theme::secondary_foreground())
                        .child(title)
                )
                .into_any_element()
        )
    }

    /// What is shown when it could not start.
    fn render_failed(error: &str, cx: &mut Context<Self>) -> AnyElement {
        column()
            .size_full()
            .items_center()
            .justify_center()
            .gap(px(12.))
            .child(
                IconWell::new(IconName::TriangleAlert)
                    .color(theme::warning())
                    .size(px(64.))
            )
            .child(
                div()
                    .text_size(px(23.))
                    .font_weight(theme::heading())
                    .text_color(theme::strong())
                    .child("The installer could not start")
            )
            .child(
                div()
                    .id("start-error")
                    .aria_label(error.to_string())
                    .max_w(px(640.))
                    .text_center()
                    .text_size(px(13.5))
                    .text_color(theme::muted_foreground())
                    .child(error.to_string())
                    .test_support()
            )
            .child(
                row()
                    .mt(px(10.))
                    .gap(px(10.))
                    .child(
                        button("quit", "Quit")
                            .on_click(cx.listener(|_, _, _, cx| cx.quit()))
                    )
                    .child(
                        button("start-fresh", "Start without the answers")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.begin(false, window, cx);
                            }))
                    )
                    .child(any(button("try-again", "Try again")
                        .variant(ButtonVariant::Default)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.begin(true, window, cx);
                        }))))
            )
            .into_any_element()
    }
}

impl Render for Start {
    fn render(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>
    ) -> impl IntoElement {
        let title_bar = self.render_title_bar(window, cx);
        let content = match &self.state {
            State::Ready(installer) => installer.clone().into_any_element(),
            State::Failed(error) => Self::render_failed(error, cx),
            State::Loading => div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .text_color(theme::muted_foreground())
                .child("Looking at this computer…")
                .into_any_element()
        };
        div()
            .size_full()
            .bg(theme::background())
            .text_color(theme::foreground())
            .text_size(px(14.))
            .flex()
            .flex_col()
            .children(title_bar)
            .child(div().flex_1().min_h_0().child(content))
    }
}
