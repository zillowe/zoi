//! The installation running: the stages as a checklist, the overall
//! progress, and the log as it is written.

use std::path::PathBuf;
use std::sync::mpsc::Receiver;
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, InteractiveElement, IntoElement, ParentElement,
    ScrollHandle, SharedString, StatefulInteractiveElement, Styled,
    TestSupportExt as _, div, px
};

use crate::app::{Installer, Screen};
use crate::theme;
use crate::widgets::{
    any, button, column, findings_box, icon, label, meter, panel, row
};
use crate::worker::{self, Job, LineKind, Message};

/// The most log lines kept on screen.
const LOG_LINES: usize = 2000;

/// The installation's progress.
pub struct Progress {
    /// The stages it goes through.
    pub expected: Vec<String>,
    /// The stages begun so far.
    pub seen: Vec<String>,
    /// The log.
    pub log: Vec<(LineKind, String)>,
    /// How it ended, once it has: the recovery key it made, if any, or why
    /// it failed.
    pub result: Option<Result<Option<String>, String>>,
    /// Where the log is.
    pub log_path: Option<PathBuf>,
    /// The log view's scrolling.
    pub scroll: ScrollHandle,
    /// The installation thread's messages.
    pub messages: Option<Receiver<Message>>
}

impl Progress {
    /// Progress with nothing yet.
    #[must_use]
    pub fn new(messages: Option<Receiver<Message>>) -> Self {
        Self {
            expected: Vec::new(),
            seen: Vec::new(),
            log: Vec::new(),
            result: None,
            log_path: None,
            scroll: ScrollHandle::new(),
            messages
        }
    }

    /// The recovery key to show, once it is installed.
    #[must_use]
    pub fn recovery_key(&self) -> Option<&str> {
        match &self.result {
            Some(Ok(key)) => key.as_deref(),
            _ => None
        }
    }

    /// Takes in `message`.
    pub fn apply(&mut self, message: Message) {
        match message {
            Message::Expected(stages) => self.expected = stages,
            Message::Stage(stage) => self.seen.push(stage),
            Message::Line(kind, line) => {
                self.log.push((kind, line));
                if self.log.len() > LOG_LINES {
                    self.log.drain(..self.log.len() - LOG_LINES);
                }
            }
            Message::Done(path, result) => {
                self.log_path = path;
                self.result = Some(result);
            }
        }
    }

    /// The checklist: every stage expected or begun, in order, without
    /// the final "is installed".
    #[must_use]
    pub fn stages(&self) -> Vec<String> {
        let mut list: Vec<String> = self.expected.clone();
        let mut at = 0;
        for stage in &self.seen {
            if let Some(i) = list.iter().skip(at).position(|s| s == stage) {
                at += i + 1;
            } else {
                list.insert(at.min(list.len()), stage.clone());
                at += 1;
            }
        }
        list.retain(|s| !s.ends_with(" is installed"));
        list
    }

    /// How many stages are finished.
    #[must_use]
    pub fn finished(&self) -> usize {
        let stages = self.stages();
        if let Some(Ok(_)) = &self.result {
            stages.len()
        } else {
            let current = self.seen.last();
            current
                .and_then(|c| stages.iter().position(|s| s == c))
                .unwrap_or(0)
        }
    }
}

impl Installer {
    /// Starts the installation.
    pub fn start_install(&mut self, cx: &mut Context<Self>) {
        let job = Job {
            distro: self.options.distro.clone(),
            distro_source: self.options.distro_source.clone(),
            config: self.config.clone(),
            credentials: self.credentials.clone(),
            options: zoios_installer::install::Options {
                target: self.options.target.clone(),
                zoi: self.options.zoi.clone(),
                uefi: self.facts.uefi,
                secure_boot: self.facts.secure_boot
            },
            dry_run: self.options.dry_run
        };
        self.progress = Some(Progress::new(Some(worker::start(job))));
        self.form = crate::app::Form::default();
        self.screen = Screen::Install;
        cx.notify();
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(100))
                    .await;
                let Ok(running) = this
                    .update(cx, super::super::app::Installer::drain_progress)
                else {
                    break;
                };
                if !running {
                    break;
                }
            }
        })
        .detach();
    }

    /// Takes in what the installation said; `false` once it is over.
    pub fn drain_progress(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(progress) = &mut self.progress else {
            return false;
        };
        let received: Vec<Message> = progress
            .messages
            .as_ref()
            .map(|messages| messages.try_iter().collect())
            .unwrap_or_default();
        let changed = !received.is_empty();
        for message in received {
            progress.apply(message);
        }
        if changed {
            progress.scroll.scroll_to_bottom();
            cx.notify();
        }
        match &progress.result {
            Some(Ok(_)) => {
                self.screen = Screen::Finish;
                cx.notify();
                false
            }
            Some(Err(_)) => false,
            None => true
        }
    }

    /// The progress screen.
    pub fn render_progress(
        &mut self,
        cx: &mut Context<Self>
    ) -> (AnyElement, AnyElement) {
        let name = self.distro().name.clone();
        let target = self.options.target.display().to_string();
        let Some(progress) = &self.progress else {
            return (div().into_any_element(), div().into_any_element());
        };
        let stages = progress.stages();
        let finished = progress.finished();
        let failed = matches!(progress.result, Some(Err(_)));
        let rows = stages.iter().enumerate().map(|(i, stage)| {
            let done = i < finished;
            let running = i == finished
                && !failed
                && progress.result.is_none()
                && !progress.seen.is_empty();
            let broken = i == finished && failed;
            let mark = div()
                .size(px(22.))
                .flex_shrink_0()
                .rounded_full()
                .flex()
                .items_center()
                .justify_center()
                .map(|m| {
                    if done {
                        m.bg(theme::success_tint(0.15)).child(icon(
                            IconName::Check,
                            13.,
                            theme::success()
                        ))
                    } else if running {
                        m.bg(theme::primary()).child(icon(
                            IconName::LoaderCircle,
                            13.,
                            theme::on_primary()
                        ))
                    } else if broken {
                        m.bg(theme::destructive_tint(0.2)).child(icon(
                            IconName::X,
                            13.,
                            theme::error_text()
                        ))
                    } else {
                        m.border(px(1.5)).border_color(theme::border())
                    }
                });
            row()
                .id(SharedString::from(format!("stage-{i}")))
                .gap(px(12.))
                .items_center()
                .py(px(7.))
                .text_size(px(13.5))
                .text_color(if done || running || broken {
                    theme::foreground()
                } else {
                    theme::placeholder()
                })
                .child(mark)
                .child(stage.clone())
        });
        let total = stages.len().max(1);
        #[allow(clippy::cast_precision_loss)]
        let fraction = finished as f32 / total as f32;
        let step = if progress.result.is_some() {
            format!("{finished} of {} steps", stages.len())
        } else {
            format!("Step {} of {}", (finished + 1).min(total), stages.len())
        };
        let log_lines = progress
            .log
            .iter()
            .rev()
            .take(400)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .map(|(kind, line)| {
                div()
                    .whitespace_nowrap()
                    .text_color(match kind {
                        LineKind::Stage => theme::link(),
                        LineKind::Command => theme::faint(),
                        LineKind::Note | LineKind::Output => theme::log_text()
                    })
                    .when(*kind == LineKind::Stage, |d| {
                        d.font_weight(gpui_kit::FontWeight::BOLD)
                    })
                    .child(line.clone())
            });
        let log_path = progress.log_path.as_ref().map_or_else(
            || format!("{}/install.log", zoios_installer::run::LOG_DIR),
            |p| p.display().to_string()
        );
        let error = match &progress.result {
            Some(Err(e)) => Some(e.clone()),
            _ => None
        };
        let scroll = progress.scroll.clone();
        let content = column()
            .size_full()
            .child(Self::heading(
                if failed {
                    format!("Installing {name} stopped")
                } else {
                    format!("Installing {name}")
                },
                if failed {
                    format!("{target} is left mounted to look at.")
                } else {
                    "This takes a while. You can keep using the live system \
                     meanwhile."
                        .to_string()
                }
            ))
            .child(
                row()
                    .mt(px(18.))
                    .gap(px(16.))
                    .items_start()
                    .flex_1()
                    .min_h_0()
                    .child(
                        panel()
                            .w(px(330.))
                            .flex_shrink_0()
                            .px(px(16.))
                            .py(px(10.))
                            .children(rows)
                    )
                    .child(
                        column()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .gap(px(12.))
                            .child(
                                panel()
                                    .px(px(16.))
                                    .py(px(14.))
                                    .child(
                                        row()
                                            .justify_between()
                                            .child(
                                                div()
                                                    .font_weight(
                                                        theme::semibold()
                                                    )
                                                    .child(format!(
                                                        "Installing {name}"
                                                    ))
                                            )
                                            .child(
                                                div()
                                                    .id("progress-step")
                                                    .aria_label(
                                                        SharedString::from(
                                                            step.clone()
                                                        )
                                                    )
                                                    .text_size(px(12.5))
                                                    .text_color(
                                                        theme::muted_foreground(
                                                        )
                                                    )
                                                    .child(step)
                                                    .test_support()
                                            )
                                    )
                                    .child(div().mt(px(10.)).child(meter(
                                        fraction,
                                        if failed {
                                            theme::destructive()
                                        } else {
                                            theme::primary()
                                        },
                                        8.
                                    )))
                            )
                            .when_some(error, |c, e| {
                                c.child(findings_box(
                                    "install-error",
                                    "The installation stopped",
                                    &[e],
                                    true
                                ))
                            })
                            .child(
                                row()
                                    .justify_between()
                                    .items_center()
                                    .child(label("Log"))
                                    .child(
                                        div()
                                            .text_size(px(12.5))
                                            .text_color(
                                                theme::muted_foreground()
                                            )
                                            .child(log_path)
                                    )
                            )
                            .child(
                                div()
                                    .id("log")
                                    .flex_1()
                                    .min_h(px(160.))
                                    .overflow_y_scroll()
                                    .track_scroll(&scroll)
                                    .bg(theme::log_background())
                                    .rounded(theme::radius())
                                    .border_1()
                                    .border_color(theme::outline())
                                    .px(px(12.))
                                    .py(px(10.))
                                    .font_family(theme::mono())
                                    .text_size(px(11.5))
                                    .line_height(px(18.))
                                    .children(log_lines)
                            )
                    )
            )
            .into_any_element();
        let mut buttons = vec![any(button("open-log", "Open the log")
            .icon(IconName::SquareTerminal)
            .on_click(cx.listener(|this, _, _, cx| this.open_log(cx))))];
        if failed {
            buttons.push(any(button("save-log", "Save the log")
                .icon(IconName::HardDrive)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.open_save_log(cx);
                }))));
            buttons.push(any(button("quit", "Quit")
                .on_click(cx.listener(|_, _, _, cx| cx.quit()))));
        }
        let footer = Self::footer(
            Self::footer_note(
                IconName::Info,
                theme::muted_foreground(),
                "Secrets are never shown or written to the log."
            ),
            buttons
        );
        (content, footer)
    }

    /// Opens the log in a terminal window.
    pub fn open_log(&mut self, cx: &mut Context<Self>) {
        let path = self
            .progress
            .as_ref()
            .and_then(|p| p.log_path.clone())
            .unwrap_or_else(|| {
                PathBuf::from(zoios_installer::run::LOG_DIR).join("install.log")
            });
        let path = path.to_string_lossy().into_owned();
        cx.background_executor()
            .spawn(async move {
                let _ = crate::system::run_in_terminal(
                    "less",
                    &["+F", path.as_str()]
                );
            })
            .detach();
    }
}
