//! Review: what the installation will do, part by part ([`review::review`]),
//! the machine's checks ([`review::preflight`]), the disk's name typed to
//! confirm, and the countdown before the disks are written.

use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, TestSupportExt as _, Window, div, px
};
use napled::prelude::{ButtonVariant, IconWell};
use zoios_installer::review::{
    self, Destruction, Machine, Review, Section, Severity
};
use zoios_installer::security::{self, SecurityCheck};

use crate::app::{Dialog, Installer, Screen};
use crate::summary::Page;
use crate::theme;
use crate::widgets::{
    Tone, any, button, column, findings_box, icon, info_box, kbd, meter, panel,
    reachable_text, row, tag
};

/// The review shown, and what the checks found.
#[derive(Debug, Clone)]
pub struct ReviewState {
    /// What the installation will do.
    pub review: Review,
    /// What keeps it from starting.
    pub errors: Vec<String>,
    /// What the user should know.
    pub warnings: Vec<String>,
    /// The name typed was not the disk's.
    pub wrong: bool
}

/// Splits `line` into a key and a value at its first `": "` outside
/// parentheses, when the key is short.
#[must_use]
pub fn key_value(line: &str) -> Option<(String, String)> {
    if line.starts_with(' ') {
        return None;
    }
    let mut depth = 0usize;
    for (i, c) in line.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            ':' if depth == 0 && line.get(i + 1..i + 2) == Some(" ") => {
                let key = line.get(..i)?;
                let value = line.get(i + 2..)?;
                // `Secure Boot (firmware: ...)`: the aside goes after the
                // value, so the key stays short.
                if let Some((short, aside)) = key.split_once(" (")
                    && let Some(aside) = aside.strip_suffix(')')
                {
                    return Some((
                        short.to_string(),
                        format!("{value} ({aside})")
                    ));
                }
                return (key.chars().count() <= 24)
                    .then(|| (key.to_string(), value.to_string()));
            }
            _ => {}
        }
    }
    None
}

/// The icon and the page to change of a review section.
fn section_look(title: &str) -> (IconName, Option<Page>) {
    match title {
        "Disk" => (IconName::HardDrive, Some(Page::Destination)),
        "Boot" => (IconName::Power, Some(Page::Bootloader)),
        "System" => (IconName::Settings, Some(Page::Network)),
        "Accounts" | "System and accounts" => {
            (IconName::User, Some(Page::Users))
        }
        "Software" => (IconName::Package, Some(Page::Profile)),
        _ => (IconName::SquareTerminal, Some(Page::Commands))
    }
}

/// The step of the simple installation that changes what `page` does.
fn simple_page(page: Page) -> Option<Page> {
    match page {
        Page::Destination | Page::Profile | Page::Users => Some(page),
        Page::Network => Some(Page::Users),
        _ => None
    }
}

/// A line of the review.
fn review_line(line: &str) -> AnyElement {
    for word in ["ERASE", "CHANGE", "FORMAT"] {
        if let Some(rest) =
            line.strip_prefix(word).and_then(|r| r.strip_prefix(' '))
        {
            return row()
                .items_center()
                .gap(px(6.))
                .text_size(px(13.))
                .child(tag(word, Tone::Danger))
                .child(rest.to_string())
                .into_any_element();
        }
    }
    if line.starts_with(' ') || line.starts_with("$ ") {
        return div()
            .font_family(theme::mono())
            .text_size(px(12.))
            .text_color(theme::foreground())
            .w_full()
            .min_w_0()
            .child(line.to_string())
            .into_any_element();
    }
    match key_value(line) {
        Some((key, value)) => row()
            .gap(px(10.))
            .py(px(2.))
            .text_size(px(13.))
            .child(
                div()
                    .w(px(120.))
                    .flex_shrink_0()
                    .text_color(theme::muted_foreground())
                    .child(key)
            )
            .child(div().flex_1().min_w_0().child(value))
            .into_any_element(),
        None => div()
            .text_size(px(12.5))
            .text_color(theme::muted_foreground())
            .child(line.to_string())
            .into_any_element()
    }
}

impl Installer {
    /// Checks the machine, in the background, and shows the review.
    pub fn open_review(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.problems().is_empty() {
            return;
        }
        // A disk plugged in since may be named by its link.
        zoios_installer::diskname::find(&mut self.config);
        self.form = crate::app::Form::default();
        self.review = None;
        self.notice = None;
        self.changing = false;
        self.screen = Screen::Review;
        cx.notify();
        let look = self.facts.machine.clone();
        let config = self.config.clone();
        let distro = self.options.distro.clone();
        let audit = self.facts.security.clone();
        let credentials = self.credentials.clone();
        let options = self.install_options();
        let work = cx.background_executor().spawn(async move {
            Machine {
                security: Some(audit(&config, &credentials, &options)),
                ..look(&config).with_unknown_services(
                    &config,
                    &distro,
                    &options.zoi
                )
            }
        });
        self.reviewing = Some(cx.spawn_in(window, async move |this, cx| {
            let machine = work.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.show_review(&machine, window, cx);
            });
        }));
    }

    /// Shows the review for `machine`.
    pub fn show_review(
        &mut self,
        machine: &Machine,
        window: &mut Window,
        cx: &mut Context<Self>
    ) {
        let mut findings = review::preflight(&self.config, machine);
        findings.extend(review::credential_findings(
            &self.config,
            &self.credentials
        ));
        let errors = findings
            .iter()
            .filter(|f| f.severity == Severity::Error)
            .map(|f| f.text.clone())
            .collect();
        let warnings = findings
            .iter()
            .filter(|f| f.severity == Severity::Warning)
            .map(|f| f.text.clone())
            .collect();
        let review = review::review(
            &self.config,
            &self.credentials,
            self.distro(),
            machine
        );
        self.form = crate::app::Form::default();
        let placeholder = review
            .confirm_device()
            .map(|(d, _)| review::confirmation_word(d).to_string())
            .unwrap_or_default();
        self.input("confirm-disk", "", &placeholder, false, window, cx);
        self.review = Some(ReviewState {
            review,
            errors,
            warnings,
            wrong: false
        });
        self.notice = None;
        self.changing = false;
        self.screen = Screen::Review;
        cx.notify();
    }

    /// One section of the review as a card.
    fn review_card(
        title: &str,
        sections: &[&Section],
        simple: bool,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let (name, mut page) = section_look(title);
        if simple {
            page = page.and_then(simple_page);
        }
        panel()
            .px(px(14.))
            .py(px(12.))
            .flex()
            .flex_col()
            .gap(px(2.))
            .child(
                row()
                    .items_center()
                    .gap(px(8.))
                    .mb(px(6.))
                    .text_size(px(12.))
                    .font_weight(theme::heading())
                    .text_color(theme::muted_foreground())
                    .child(icon(name, 14., theme::muted_foreground()))
                    .child(title.to_uppercase())
                    .when_some(page, |r, page| {
                        r.child(
                            reachable_text(div().id(SharedString::from(
                                format!("change-{}", page.id())
                            )))
                            .role(gpui_kit::Role::Button)
                            .aria_label(format!("Change: {title}"))
                            .ml_auto()
                            .cursor_pointer()
                            .text_color(theme::link())
                            .font_weight(theme::semibold())
                            .child("Change")
                            .on_click(
                                cx.listener(move |this, _, window, cx| {
                                    this.changing = this.simple;
                                    this.open_page(page, window, cx);
                                })
                            )
                        )
                    })
            )
            .map(|card| {
                let lines = sections
                    .iter()
                    .flat_map(|s| s.lines.iter())
                    .map(|l| review_line(l));
                // A long section of short lines goes in two columns.
                if title == "Software" {
                    card.child(
                        div()
                            .grid()
                            .grid_cols(2)
                            .gap_x(px(20.))
                            .children(lines)
                    )
                } else {
                    card.children(lines)
                }
            })
            .into_any_element()
    }

    /// The known security problems of the packages: a short line, then each.
    fn security_card(security: &SecurityCheck) -> AnyElement {
        let clean =
            security.problems.is_empty() && security.unchecked.is_empty();
        let (name, color) = if clean {
            (IconName::ShieldCheck, theme::muted_foreground())
        } else {
            (IconName::ShieldAlert, theme::warning_text())
        };
        let problems = security.problems.iter().map(|problem| {
            let tone = match problem.severity.as_str() {
                "low" => Tone::Neutral,
                "medium" => Tone::Warning,
                _ => Tone::Danger
            };
            row()
                .items_start()
                .gap(px(10.))
                .py(px(5.))
                .child(
                    div()
                        .w(px(70.))
                        .flex_shrink_0()
                        .child(tag(problem.severity.clone(), tone))
                )
                .child(
                    column()
                        .flex_1()
                        .min_w_0()
                        .child(div().text_size(px(13.)).child(format!(
                            "{} {}",
                            security::package(problem),
                            problem.version
                        )))
                        .child(
                            div()
                                .text_size(px(12.5))
                                .text_color(theme::muted_foreground())
                                .child(problem.summary.clone())
                        )
                )
                .child(
                    column()
                        .flex_shrink_0()
                        .items_end()
                        .text_size(px(12.5))
                        .child(security::fixed(problem))
                        .child(
                            div()
                                .font_family(theme::mono())
                                .text_size(px(12.))
                                .text_color(theme::muted_foreground())
                                .child(problem.id.clone())
                        )
                )
        });
        panel()
            .id("review-security")
            .aria_label(SharedString::from(security.headline()))
            .aria_description(SharedString::from(security.lines().join("\n")))
            .px(px(14.))
            .py(px(12.))
            .flex()
            .flex_col()
            .child(
                row()
                    .items_center()
                    .gap(px(8.))
                    .text_size(px(14.))
                    .font_weight(theme::heading())
                    .child(icon(name, 16., color))
                    .child(security.headline())
            )
            .when(!security.problems.is_empty(), |card| {
                card.child(
                    div()
                        .mt(px(4.))
                        .mb(px(6.))
                        .text_size(px(12.5))
                        .text_color(theme::muted_foreground())
                        .child(security.advice())
                )
            })
            .children(problems)
            .children(security.unchecked.iter().map(|what| {
                div()
                    .mt(px(4.))
                    .text_size(px(12.5))
                    .text_color(theme::muted_foreground())
                    .child(format!("Could not check {what}"))
            }))
            .test_support()
            .into_any_element()
    }

    /// The button back from the review.
    fn review_back(cx: &mut Context<Self>) -> AnyElement {
        any(button("back", "Back").icon(IconName::ArrowLeft).on_click(
            cx.listener(|this, _, window, cx| {
                if this.simple {
                    this.open_last_step(window, cx);
                } else {
                    this.open_hub(cx);
                }
            })
        ))
    }

    /// The review screen.
    pub fn render_review(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>
    ) -> (AnyElement, AnyElement) {
        let changed = if self.stopped_before {
            "What the stopped installation changed on the disks stays changed."
        } else {
            "Nothing has been changed yet."
        };
        let Some(state) = self.review.clone() else {
            let content = column()
                .child(Self::heading("Review the installation", changed))
                .child(div().mt(px(16.)).child(info_box(
                    "Checking this computer, and the packages to install for \
                     known security problems…"
                )))
                .into_any_element();
            let footer = Self::footer(
                div().into_any_element(),
                vec![Self::review_back(cx)]
            );
            return (content, footer);
        };
        let sections = &state.review.sections;
        let find = |title: &str| sections.iter().find(|s| s.title == title);
        let disk: Vec<&Section> = find("Disk").into_iter().collect();
        let boot: Vec<&Section> = find("Boot").into_iter().collect();
        let system: Vec<&Section> =
            find("System").into_iter().chain(find("Accounts")).collect();
        let rest: Vec<&Section> = sections
            .iter()
            .filter(|s| {
                !matches!(
                    s.title.as_str(),
                    "Disk" | "Boot" | "System" | "Accounts"
                )
            })
            .collect();
        let confirm = state.review.confirm_device();
        let typed = self.value("confirm-disk", cx);
        let confirmed =
            confirm.is_none_or(|(device, _)| review::confirms(&typed, device));
        let blocked = !state.errors.is_empty();
        let simple = self.simple;
        let mut content = column()
            .child(Self::heading(
                "Review the installation",
                format!("{changed} Check everything below, then confirm.")
            ))
            .child(
                row()
                    .mt(px(16.))
                    .gap(px(10.))
                    .items_start()
                    .child(
                        div().flex_1().min_w_0().child(Self::review_card(
                            "Disk", &disk, simple, cx
                        ))
                    )
                    .child(
                        column()
                            .flex_1()
                            .min_w_0()
                            .gap(px(10.))
                            .child(Self::review_card("Boot", &boot, simple, cx))
                            .child(Self::review_card(
                                "System and accounts",
                                &system,
                                simple,
                                cx
                            ))
                    )
            );
        for section in rest {
            content = content.child(div().mt(px(10.)).child(
                Self::review_card(&section.title, &[section], simple, cx)
            ));
        }
        if let Some(security) = &state.review.security {
            content = content
                .child(div().mt(px(10.)).child(Self::security_card(security)));
        }
        if blocked {
            content = content.child(div().mt(px(12.)).child(findings_box(
                "review-errors",
                "Cannot install on this machine",
                &state.errors,
                true
            )));
        }
        if !state.warnings.is_empty() {
            content = content.child(div().mt(px(12.)).child(findings_box(
                "review-warnings",
                "Warnings",
                &state.warnings,
                false
            )));
        }
        if let Some((device, destruction)) = confirm
            && !blocked
        {
            let word = review::confirmation_word(device).to_string();
            content = content.child(
                row()
                    .id("confirm-box")
                    .mt(px(12.))
                    .gap(px(12.))
                    .items_center()
                    .rounded(theme::radius())
                    .bg(theme::destructive_tint(0.08))
                    .border_1()
                    .border_color(theme::destructive_tint(0.45))
                    .px(px(14.))
                    .py(px(12.))
                    .child(icon(
                        IconName::TriangleAlert,
                        20.,
                        theme::error_text()
                    ))
                    .child(
                        column()
                            .flex_1()
                            .min_w_0()
                            .child(
                                row()
                                    .items_center()
                                    .gap(px(6.))
                                    .text_size(px(14.))
                                    .font_weight(theme::heading())
                                    .child("Type")
                                    .child(kbd(word.clone()))
                                    .child(format!(
                                        "to {} and install",
                                        destruction.verb()
                                    ))
                            )
                            .child(if state.wrong {
                                crate::widgets::error_line(
                                    "confirm-wrong",
                                    "That is not the disk's name."
                                )
                                .into_any_element()
                            } else {
                                div()
                                    .text_size(px(12.5))
                                    .text_color(theme::muted_foreground())
                                    .child(match destruction {
                                        Destruction::Erase => {
                                            "Everything on the disk is erased; \
                                             this cannot be undone."
                                        }
                                        Destruction::AddPartitions => {
                                            "The new partitions are added; the \
                                             others are kept."
                                        }
                                        Destruction::Shrink => {
                                            "A partition is made smaller. Have \
                                             a backup, and do not turn the \
                                             computer off meanwhile."
                                        }
                                        Destruction::Replace => {
                                            "The old system is replaced; /home \
                                             is kept. This cannot be undone."
                                        }
                                        Destruction::Format => {
                                            "The partitions marked FORMAT are \
                                             erased; this cannot be undone."
                                        }
                                    })
                                    .into_any_element()
                            })
                    )
                    .child(
                        div()
                            .w(px(200.))
                            .child(self.text_field("confirm-disk"))
                    )
            );
        }
        let (label, danger) = match confirm.map(|(_, d)| d) {
            Some(Destruction::Erase) => ("Erase and install", true),
            Some(Destruction::AddPartitions) => {
                ("Add partitions and install", true)
            }
            Some(Destruction::Shrink) => ("Shrink and install", true),
            Some(Destruction::Format) => ("Format and install", true),
            Some(Destruction::Replace) => ("Replace and install", true),
            None => ("Install", false)
        };
        let mut install = button("install", label)
            .icon(IconName::HardDriveDownload)
            .disabled(blocked || !confirmed)
            .on_click(cx.listener(|this, _, window, cx| {
                this.confirm_review(window, cx);
            }));
        install = if danger {
            install.destructive()
        } else {
            install.variant(ButtonVariant::Default)
        };
        let left = match &self.notice {
            Some(text) => Self::footer_note(
                IconName::Info,
                theme::muted_foreground(),
                text.clone()
            ),
            None if self.options.dry_run => Self::footer_note(
                IconName::Info,
                theme::muted_foreground(),
                "Dry run: every step is shown, nothing is changed."
            ),
            None => div().into_any_element()
        };
        let mut buttons = vec![Self::review_back(cx), any(install)];
        if simple {
            buttons.insert(0, Self::advanced_button(cx));
        }
        let footer = Self::footer(left, buttons);
        (content.into_any_element(), footer)
    }

    /// Whether the disk's name was typed, or none is asked for; says so below
    /// the field when it is wrong. Enter in the field does only this: just the
    /// button installs.
    pub fn check_disk_name(&mut self, cx: &mut Context<Self>) -> bool {
        let typed = self.value("confirm-disk", cx);
        let Some(state) = &mut self.review else {
            return false;
        };
        let right = state
            .review
            .confirm_device()
            .is_none_or(|(device, _)| review::confirms(&typed, device));
        state.wrong = !right;
        cx.notify();
        right
    }

    /// The Install button: checks the name typed, then counts down.
    pub fn confirm_review(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>
    ) {
        // Enter held on the button does not start another countdown.
        if self.dialog.is_some() {
            return;
        }
        if self.review.as_ref().is_none_or(|s| !s.errors.is_empty())
            || !self.check_disk_name(cx)
        {
            return;
        }
        let distro = self.distro().name.clone();
        let Some(state) = &self.review else {
            return;
        };
        let confirm = state
            .review
            .confirm_device()
            .map(|(d, k)| (d.to_string(), k));
        let what = match &confirm {
            Some((device, Destruction::Erase)) => format!(
                "Erasing {} and installing",
                review::confirmation_word(device)
            ),
            Some((device, Destruction::AddPartitions)) => {
                format!(
                    "Adding partitions to {} and installing",
                    review::confirmation_word(device)
                )
            }
            Some((device, Destruction::Shrink)) => {
                format!(
                    "Shrinking a partition of {} and installing",
                    review::confirmation_word(device)
                )
            }
            Some((device, Destruction::Replace)) => {
                format!(
                    "Replacing the system on {}",
                    review::confirmation_word(device)
                )
            }
            Some((device, Destruction::Format)) => {
                format!(
                    "Formatting partitions of {} and installing",
                    review::confirmation_word(device)
                )
            }
            None => format!("Installing {distro}")
        };
        self.start_countdown(what, confirm.is_some(), cx);
    }

    /// Counts down before installing; Cancel stops it.
    pub fn start_countdown(
        &mut self,
        what: String,
        destructive: bool,
        cx: &mut Context<Self>
    ) {
        self.dialog = Some(Dialog::Countdown {
            what,
            tenths: review::COUNTDOWN_SECS * 10,
            destructive
        });
        cx.notify();
        // Kept to stop it: one that was cancelled must not count for the
        // next.
        self.countdown = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(100))
                    .await;
                let Ok(go_on) = this
                    .update(cx, super::super::app::Installer::tick_countdown)
                else {
                    break;
                };
                if !go_on {
                    break;
                }
            }
        }));
    }

    /// One tenth of a second of the countdown; `false` when it is over.
    pub fn tick_countdown(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(Dialog::Countdown { tenths, .. }) = &mut self.dialog else {
            return false;
        };
        *tenths = tenths.saturating_sub(1);
        if *tenths == 0 {
            self.dialog = None;
            self.start_install(cx);
            return false;
        }
        cx.notify();
        true
    }

    /// Cancels the countdown.
    pub fn cancel_countdown(&mut self, cx: &mut Context<Self>) {
        self.countdown = None;
        self.dialog = None;
        self.notice = Some("Cancelled. Nothing was changed.".to_string());
        cx.notify();
    }

    /// The countdown dialog.
    pub fn render_countdown(
        &self,
        what: &str,
        tenths: u64,
        destructive: bool,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let left = tenths.div_ceil(10);
        let total = review::COUNTDOWN_SECS * 10;
        #[allow(clippy::cast_precision_loss)]
        let fraction = (total - tenths) as f32 / total as f32;
        let color = if destructive {
            theme::error_text()
        } else {
            theme::link()
        };
        column()
            .id("countdown")
            .w(px(440.))
            .bg(theme::popover())
            .rounded(px(12.))
            .border_1()
            .border_color(theme::popover_outline())
            .shadow_lg()
            .p(px(22.))
            .child(
                row()
                    .gap(px(12.))
                    .items_center()
                    .child(
                        IconWell::new(IconName::HardDrive)
                            .size(px(40.))
                            .when(destructive, |well| {
                                well.color(theme::destructive())
                            })
                    )
                    .child(
                        column()
                            .child(
                                div()
                                    .text_size(px(16.))
                                    .font_weight(theme::heading())
                                    .child(what.to_string())
                            )
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .text_color(theme::muted_foreground())
                                    .child(format!(
                                        "Starting in {left} second{}…",
                                        if left == 1 { "" } else { "s" }
                                    ))
                            )
                    )
                    .child(
                        div()
                            .id("countdown-seconds")
                            .aria_label(SharedString::from(left.to_string()))
                            .ml_auto()
                            .text_size(px(30.))
                            .font_weight(gpui_kit::FontWeight::BOLD)
                            .text_color(color)
                            .child(left.to_string())
                            .test_support()
                    )
            )
            .child(div().mt(px(16.)).child(meter(
                fraction,
                if destructive {
                    theme::destructive()
                } else {
                    theme::primary()
                },
                8.
            )))
            .child(row().mt(px(18.)).justify_end().child(
                button("countdown-cancel", "Cancel").on_click(
                    cx.listener(|this, _, _, cx| this.cancel_countdown(cx))
                )
            ))
            .into_any_element()
    }
}
