//! The simple installation: a few questions one after the other (what to
//! install, on which disk, for whom), then the review, with good defaults
//! for everything else. "Advanced" opens the summary of every choice at any
//! step, with the answers so far.
//!
//! A step is a detail page with fewer choices: it has the page's draft and
//! checks, and is drawn here.

use gpui_kit::assets::IconName;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, IntoElement, ParentElement, Styled, Window, div, px
};
use napled::prelude::{ButtonVariant, RadioGroup};
use zoios_installer::autologin::DisplayManager;
use zoios_installer::beside::other_loaders;
use zoios_installer::config::{DiskConfig, Filesystem, valid_hostname};
use zoios_installer::distro::Profile;
use zoios_installer::guess;

use crate::app::{Installer, Screen};
use crate::pages::destination::{DiskMode, DiskUi, reinstall_plan};
use crate::pages::section;
use crate::pages::users::{addable, password_feedback};
use crate::summary::{self, Page};
use crate::theme;
use crate::widgets::{
    any, button, check_row, choice, choices, column, columns, error_line,
    field, hint, panel, row
};

/// What was typed and chosen on a step left before it was complete.
#[derive(Debug, Clone)]
pub struct KeptStep {
    /// The text of its inputs, by key.
    inputs: Vec<(String, String)>,
    /// The choices of the disk.
    disk: DiskUi,
    /// The user is logged in at every start.
    autologin: bool
}

/// The inputs whose text is an answer, and not a suggestion.
const ANSWERS: [&str; 6] = [
    "pass1",
    "pass2",
    "user-full-name",
    "user-name",
    "user-pass1",
    "user-pass2"
];

/// The steps between the welcome screen and the review, in order.
pub const STEPS: [Page; 3] = [Page::Profile, Page::Destination, Page::Users];

/// The step before `page` (`None`: the welcome screen).
fn step_before(page: Page) -> Option<Page> {
    let index = STEPS.iter().position(|p| *p == page)?;
    STEPS.get(index.checked_sub(1)?).copied()
}

/// The step after `page` (`None`: the review).
fn step_after(page: Page) -> Option<Page> {
    let index = STEPS.iter().position(|p| *p == page)?;
    STEPS.get(index + 1).copied()
}

impl Installer {
    /// The stages the sidebar lists, and which one is shown.
    #[must_use]
    pub fn stages(&self) -> (Vec<&'static str>, usize) {
        if !self.simple {
            return (
                vec!["Welcome", "Configure", "Review", "Install", "Finish"],
                self.screen.stage()
            );
        }
        let desktops = self.distro().suggested_desktop(None).is_some();
        let names = vec![
            "Welcome",
            if desktops { "Desktop" } else { "Software" },
            "Disk",
            "Account",
            "Review",
            "Install",
            "Finish",
        ];
        let stage = match self.screen {
            Screen::NotRoot | Screen::Welcome | Screen::Requirements => 0,
            Screen::Detail(page) => {
                1 + STEPS.iter().position(|p| *p == page).unwrap_or(0)
            }
            Screen::Hub => 1,
            Screen::Review => 4,
            Screen::Install => 5,
            Screen::Finish => 6
        };
        (names, stage)
    }

    /// Goes on from the welcome screen: to the first step, or the summary.
    pub fn configure(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.simple {
            self.open_hub(cx);
            return;
        }
        if !self.desktop_suggested {
            self.desktop_suggested = true;
            let options = self.options.clone();
            let running = self.facts.desktop.as_deref();
            if let Some(profile) = options.distro.suggested_desktop(running) {
                self.config.choose_profile(&options.distro, &profile.name);
            }
        }
        self.changing = false;
        self.open_page(Page::Profile, window, cx);
    }

    /// Goes on from the step `page`, whose draft was kept: to the next one,
    /// or the review.
    pub fn next_step(
        &mut self,
        page: Page,
        window: &mut Window,
        cx: &mut Context<Self>
    ) {
        if !self.changing
            && let Some(next) = step_after(page)
        {
            self.open_page(next, window, cx);
            return;
        }
        let problems = self.problems();
        if problems.is_empty() {
            self.open_review(window, cx);
            return;
        }
        // Something is missing: its step, else the last one, says what.
        self.changing = false;
        let missing = STEPS.into_iter().find(|p| {
            summary::required(
                *p,
                &self.config,
                &self.credentials,
                self.distro()
            )
        });
        self.open_page(missing.unwrap_or(page), window, cx);
        self.notice = Some(format!("Still to do: {}.", problems.join("; ")));
    }

    /// Back on a step: to the one before it, the welcome screen, or the
    /// review it was opened from.
    pub fn step_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Screen::Detail(page) = self.screen else {
            return;
        };
        if self.changing {
            self.draft = None;
            self.next_step(page, window, cx);
            return;
        }
        // Without its reason: going back is not finishing the step.
        let _ = self.keep_if_accepted(page, window, cx);
        match step_before(page) {
            Some(before) => self.open_page(before, window, cx),
            None => self.open_welcome(window, cx)
        }
    }

    /// Shows the last step, from the review.
    pub fn open_last_step(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>
    ) {
        self.review = None;
        self.reviewing = None;
        if let Some(last) = STEPS.last() {
            self.open_page(*last, window, cx);
        }
    }

    /// Keeps the draft of `page` when it is complete, and otherwise only
    /// remembers what was typed, to show it again. Replacing a system is
    /// only kept with Next, which looks at the old one.
    ///
    /// # Errors
    ///
    /// Returns why it is not complete, when something was answered.
    fn keep_if_accepted(
        &mut self,
        page: Page,
        window: &mut Window,
        cx: &mut Context<Self>
    ) -> Result<(), String> {
        let reinstall = self
            .draft
            .as_ref()
            .is_some_and(|d| d.disk.mode == DiskMode::Reinstall);
        let step = self.draft.as_ref().map(|d| KeptStep {
            inputs: self
                .form
                .inputs
                .iter()
                .map(|(key, state)| {
                    (key.clone(), state.read(cx).value().to_string())
                })
                .collect(),
            disk: d.disk.clone(),
            autologin: d.autologin
        });
        let result = if reinstall {
            Err("Installing again is only chosen with Next.".to_string())
        } else {
            self.commit_page(page, window, cx).map(|_| ())
        };
        let answered = match (&result, step) {
            (Ok(()), _) => {
                self.keep_draft(page);
                false
            }
            (Err(_), Some(step)) => {
                let answered = reinstall
                    || step.inputs.iter().any(|(key, text)| {
                        ANSWERS.contains(&key.as_str()) && !text.is_empty()
                    });
                self.kept_steps.insert(page, step);
                answered
            }
            (Err(_), None) => false
        };
        self.draft = None;
        self.notice = None;
        if answered { result } else { Ok(()) }
    }

    /// Shows again what was typed on `page` before it was left incomplete.
    pub fn restore_step(
        &mut self,
        page: Page,
        window: &mut Window,
        cx: &mut Context<Self>
    ) {
        let Some(step) = self.kept_steps.remove(&page) else {
            return;
        };
        for (key, text) in &step.inputs {
            self.set_value(key, text, window, cx);
        }
        if let Some(draft) = &mut self.draft {
            draft.autologin = step.autologin;
            draft.disk = step.disk;
            // Whatever was reading the disk told the draft of then.
            draft.disk.reading = false;
        }
        if page == Page::Destination {
            self.suggest_disk(cx);
        }
    }

    /// Advanced: every choice, with the answers so far.
    pub fn to_advanced(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // The step's own checks, before they are the summary's.
        let kept = match self.screen {
            Screen::Detail(page) => self.keep_if_accepted(page, window, cx),
            _ => Ok(())
        };
        self.kept_steps.clear();
        self.simple = false;
        self.advanced = true;
        self.changing = false;
        if self.screen == Screen::Welcome {
            self.leave_welcome(window, cx);
        } else {
            self.open_hub(cx);
        }
        if let Err(e) = kept {
            self.message(
                "Not everything was kept",
                &format!(
                    "The step was not complete, so the summary does not have \
                     what you entered on it. {e}"
                ),
                cx
            );
        }
    }

    /// Back from the summary to the simple installation.
    pub fn to_simple(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.simple = true;
        self.advanced = false;
        // The profile chosen in the summary stays.
        self.desktop_suggested = true;
        self.configure(window, cx);
    }

    /// Whether the disk's configuration is one the simple installation can
    /// show, so that going back to it loses nothing.
    #[must_use]
    pub fn fits_simple(&self) -> bool {
        match &self.config.disk {
            None => true,
            Some(DiskConfig::PreMounted) => false,
            Some(DiskConfig::Manual(m)) => m.keep_home,
            Some(DiskConfig::WholeDisk(d) | DiskConfig::Beside(d)) => {
                d.filesystem == Filesystem::Btrfs
                    && d.raid.is_none()
                    && d.home_disk.is_none()
                    && d.opal.is_none()
                    && !d.lvm
            }
        }
    }

    /// The button opening the summary of every choice.
    pub fn advanced_button(cx: &mut Context<Self>) -> AnyElement {
        any(button("advanced", "Advanced")
            .ghost()
            .icon(IconName::Settings)
            .on_click(cx.listener(|this, _, window, cx| {
                this.to_advanced(window, cx);
            })))
    }

    /// The step `page` and its footer.
    pub fn render_step(
        &mut self,
        page: Page,
        cx: &mut Context<Self>
    ) -> (AnyElement, AnyElement) {
        let content = match page {
            Page::Profile => self.render_simple_desktop(cx),
            Page::Destination => self.render_simple_disk(cx),
            _ => self.render_simple_account(cx)
        };
        let left = match &self.notice {
            Some(text) => Self::footer_note(
                IconName::CircleAlert,
                theme::error_text(),
                text.clone()
            ),
            None if page == Page::Destination => self.destination_note(cx),
            None => div().into_any_element()
        };
        let next = if self.changing {
            "Done"
        } else if step_after(page).is_none() {
            "Review"
        } else {
            "Next"
        };
        let footer = Self::footer(
            left,
            vec![
                Self::advanced_button(cx),
                any(button("back", "Back").icon(IconName::ArrowLeft).on_click(
                    cx.listener(|this, _, window, cx| {
                        this.step_back(window, cx);
                    })
                )),
                any(button("next", next)
                    .variant(ButtonVariant::Default)
                    .icon_end(IconName::ChevronRight)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.page_done(window, cx);
                    }))),
            ]
        );
        (content, footer)
    }

    /// What to install: a desktop, or a system without one.
    fn render_simple_desktop(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let Some(draft) = &self.draft else {
            return div().into_any_element();
        };
        let chosen = draft.config.profile.clone();
        let (desktops, others): (Vec<_>, Vec<_>) = self
            .distro()
            .profiles
            .iter()
            .partition(|p| p.desktop.is_some());
        let none = desktops.is_empty();
        let cards = |id, about, profiles: Vec<&Profile>, count| {
            let items = profiles
                .into_iter()
                .map(|profile| {
                    (
                        profile.name.clone(),
                        choice(
                            profile.title().to_string(),
                            profile.description.clone()
                        )
                    )
                })
                .collect();
            columns(
                choices(
                    id,
                    about,
                    items,
                    |name| *name == chosen,
                    |this, name, cx| {
                        let options = this.options.clone();
                        this.change_draft(
                            |d| {
                                d.config.choose_profile(&options.distro, &name);
                            },
                            cx
                        );
                    },
                    cx
                ),
                count
            )
        };
        let more = !others.is_empty();
        let desktops = cards("desktop", "Desktop", desktops, 2);
        let others = cards("without-desktop", "Without a desktop", others, 3);
        let (title, subtitle) = if none {
            ("What do you want to install?", "You can add more later.")
        } else {
            (
                "Choose your desktop",
                "How the system looks and works. If you are not sure, keep \
                 the one that is chosen."
            )
        };
        let heading = if none {
            "Systems"
        } else {
            "Without a desktop, for servers and experts"
        };
        let screenshots = self.render_screenshots(&chosen, cx);
        let apps = self.app_groups(cx);
        column()
            .child(Self::heading(title, subtitle))
            .when(!none, |c| c.child(desktops.mt(px(18.))))
            .children(screenshots)
            .children(apps)
            .when(more, |c| c.child(section(heading, others)))
            .into_any_element()
    }

    /// Chooses the only disk there is that is not a USB stick, unless one
    /// is chosen.
    pub fn suggest_disk(&mut self, cx: &mut Context<Self>) {
        if self.draft.as_ref().is_none_or(|d| d.disk.device.is_some()) {
            // What is offered depends on what the disk holds.
            if self
                .draft
                .as_ref()
                .is_some_and(|d| d.disk.details.is_none() && !d.disk.reading)
            {
                self.read_details(cx);
            }
            return;
        }
        let mut fixed = self
            .facts
            .disks
            .iter()
            .filter(|d| !d.disk.removable && d.disk.transport != "usb");
        if let (Some(only), None) = (fixed.next(), fixed.next()) {
            let path = only.disk.path.clone();
            self.pick_simple_disk(path, cx);
        }
    }

    /// Chooses the disk `path`. With other systems on it, installing beside
    /// them is chosen too: erasing them is never the default.
    pub fn pick_simple_disk(&mut self, path: String, cx: &mut Context<Self>) {
        let Some(draft) = &self.draft else {
            return;
        };
        if draft.disk.device.as_ref() == Some(&path) {
            return;
        }
        self.change_disk(
            |ui| {
                ui.device = Some(path);
                ui.mode = DiskMode::Whole;
                // Once it is read (see `take_details`).
                ui.suggest_beside = true;
            },
            cx
        );
        self.read_details(cx);
    }

    /// Where to install: the disk, and what becomes of what is on it.
    fn render_simple_disk(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let Some(draft) = &self.draft else {
            return div().into_any_element();
        };
        let ui = draft.disk.clone();
        let name = self.distro().name.clone();
        let mut content = column()
            .child(Self::heading(
                format!("Where should {name} be installed?"),
                "Choose a disk. Nothing is written to it until you confirm \
                 the review."
            ))
            .child(section("Disk", self.disk_section(cx)));
        if ui.device.is_none() {
            return content.into_any_element();
        }
        let holds = self.facts.disks.iter().any(|d| {
            Some(&d.disk.path) == ui.device.as_ref() && !d.holds.is_empty()
        });
        if holds {
            content =
                content.children(self.simple_modes(&name, cx).map(|modes| {
                    section("What is already on it", columns(modes, 2))
                }));
        }
        content = match ui.mode {
            DiskMode::Beside => content.child(
                div().mt(px(12.)).child(self.render_beside_info(&ui, cx))
            ),
            DiskMode::Reinstall => content
                .child(div().mt(px(12.)).child(self.render_reinstall(&ui, cx))),
            _ => content
        };
        if matches!(ui.mode, DiskMode::Whole | DiskMode::Beside) {
            content = content.child(section(
                "Protection",
                panel().px(px(14.)).py(px(12.)).max_w(px(720.)).child(
                    self.passphrase_panel(
                        "Encrypt the disk",
                        "Nobody can read your files without the passphrase, \
                         even with the disk in their hands. You type it at \
                         every start, and a forgotten one cannot be reset.",
                        cx
                    )
                )
            ));
        }
        content.into_any_element()
    }

    /// What can become of what the chosen disk holds.
    fn simple_modes(
        &self,
        name: &str,
        cx: &mut Context<Self>
    ) -> Option<RadioGroup> {
        let ui = self.draft.as_ref().map(|d| &d.disk)?;
        let mut modes = Vec::new();
        if self.facts.uefi {
            let others = match &ui.details {
                Some(Ok(details)) => {
                    other_loaders(&details.esp_files, &self.distro().id)
                        .into_iter()
                        .map(|o| o.system().to_string())
                        .collect()
                }
                _ => Vec::new()
            };
            modes.push((
                DiskMode::Beside,
                if others.is_empty() {
                    "Keep it, and install beside it".to_string()
                } else {
                    format!("Keep {}, and install beside it", others.join(", "))
                },
                "Uses the disk's free space. You choose which system to use \
                 at each start."
                    .to_string()
            ));
        }
        if ui.mode == DiskMode::Reinstall || reinstall_plan(ui).is_ok() {
            modes.push((
                DiskMode::Reinstall,
                "Install again, and keep my files".to_string(),
                format!("Replaces the {name} on the disk, but not /home.")
            ));
        }
        modes.push((
            DiskMode::Whole,
            "Erase the disk".to_string(),
            "Deletes everything on it: systems, programs and files."
                .to_string()
        ));
        let modes = modes
            .into_iter()
            .map(|(mode, title, description)| {
                (mode, choice(title, description))
            })
            .collect();
        Some(choices(
            "mode",
            "What is already on it",
            modes,
            |mode| *mode == ui.mode,
            |this, mode, cx| {
                this.change_disk(
                    |ui| {
                        ui.mode = mode;
                        ui.suggest_beside = false;
                    },
                    cx
                );
            },
            cx
        ))
    }

    /// Fills in a user name made of the full name, until another is typed.
    pub fn suggest_username(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>
    ) {
        let current = self.value("user-name", cx);
        if !current.is_empty() && current != self.suggested_name {
            return;
        }
        let name = guess::username(&self.value("user-full-name", cx))
            .unwrap_or_default();
        self.suggested_name.clone_from(&name);
        self.set_value("user-name", &name, window, cx);
    }

    /// Checks what the users page would accept, but the account step does
    /// not, and keeps the computer's name.
    ///
    /// # Errors
    ///
    /// Returns what is missing, for the step's footer.
    pub fn check_simple_account(
        &mut self,
        cx: &mut Context<Self>
    ) -> Result<(), String> {
        let hostname = self.value("hostname", cx).trim().to_string();
        // Of a user without a password too: it is the only administrator.
        if self.value("user-name", cx).trim().is_empty()
            || (self.value("user-pass1", cx).is_empty()
                && self.value("user-pass2", cx).is_empty()
                && !self.has_kept_password())
        {
            return Err("Type a user name and a password.".to_string());
        }
        if !valid_hostname(&hostname) {
            return Err(format!(
                "'{hostname}' is not a computer name: it holds only letters, \
                 digits and -."
            ));
        }
        if let Some(draft) = &mut self.draft {
            draft.config.hostname = hostname;
            draft.admin = true;
        }
        Ok(())
    }

    /// Who uses the computer: one account, and the computer's name.
    fn render_simple_account(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let Some(draft) = &self.draft else {
            return div().into_any_element();
        };
        let autologin = draft.autologin;
        let known = self.has_kept_password();
        let graphical =
            DisplayManager::installed(self.distro(), &draft.config).is_some();
        let first = self.value("user-pass1", cx);
        let second = self.value("user-pass2", cx);
        let name = self.value("user-name", cx).trim().to_string();
        let name_ok = name.is_empty() || addable(&name);
        column()
            .child(Self::heading(
                "Create your account",
                "You log in with it, and its password also lets you install \
                 programs and change the system."
            ))
            .child(
                panel()
                    .mt(px(18.))
                    .max_w(px(620.))
                    .p(px(18.))
                    .flex()
                    .flex_col()
                    .gap(px(14.))
                    .child(field(
                        "Your name",
                        self.text_field("user-full-name")
                    ))
                    .child(
                        column()
                            .gap(px(6.))
                            .child(field(
                                "User name",
                                self.text_field("user-name")
                            ))
                            .child(if name_ok {
                                hint(
                                    "Names your folder. Lowercase letters, \
                                     digits, _ and -."
                                )
                                .into_any_element()
                            } else {
                                error_line(
                                    "user-name-error",
                                    format!(
                                        "'{name}' is not a user name to add."
                                    )
                                )
                                .into_any_element()
                            })
                    )
                    .child(
                        row()
                            .gap(px(12.))
                            .child(div().flex_1().child(field(
                                "Password",
                                self.text_field("user-pass1")
                            )))
                            .child(div().flex_1().child(field(
                                "Confirm password",
                                self.text_field("user-pass2")
                            )))
                    )
                    .child(password_feedback(
                        &self.distro().passwords,
                        "user",
                        &first,
                        &second,
                        Some(&name)
                    ))
                    .when(known && first.is_empty(), |c| {
                        c.child(hint(
                            "A password is set; leave these empty to keep it."
                        ))
                    })
                    .when(graphical, |c| {
                        c.child(
                            check_row(
                                "autologin",
                                "Log in automatically",
                                "Whoever starts the computer can use it. Best \
                                 with an encrypted disk, or not at all.",
                                autologin
                            )
                            .on_change(
                                cx.listener(|this, _, _, cx| {
                                    this.change_draft(
                                        |d| d.autologin = !d.autologin,
                                        cx
                                    );
                                })
                            )
                        )
                    })
                    .child(
                        column()
                            .gap(px(6.))
                            .child(field(
                                "Computer name",
                                self.text_field("hostname")
                            ))
                            .child(hint(
                                "Other devices on your network see it."
                            ))
                    )
            )
            .into_any_element()
    }
}
