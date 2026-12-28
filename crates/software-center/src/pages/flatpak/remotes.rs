//! Flatpak's sources: the remotes, adding one, and what to do without
//! Flatpak.

use gpui_kit::assets::IconName;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, InteractiveElement, IntoElement, ParentElement, Role,
    SharedString, StatefulInteractiveElement, Styled, TestSupportExt as _, px
};
use napled::prelude::{Button, RadioGroup};
use zoi_core::types::Scope;

use super::review::{grave, place_item, told};
use crate::app::{Dialog, SoftwareCenter, View};
use crate::flatpak::asking::library_package;
use crate::flatpak::repo::Repo;
use crate::flatpak::{Change, Found, Installation, Remote};
use crate::model::Action;
use crate::opening::Purpose;
use crate::pages::dialogs::{buttons, sheet};
use crate::pages::setup::setting;
use crate::pages::{empty, loading};
use crate::theme;
use crate::widgets::{
    Look, button, column, heading, list, notice, row, scrolling, terminal_note,
    text
};

/// A program that has software of its own, and is not installed.
pub(in crate::pages) struct Missing {
    /// Its name, for people.
    pub(in crate::pages) title: &'static str,
    /// What it is good for.
    pub(in crate::pages) why: &'static str,
    /// Zoi's package of it.
    pub(in crate::pages) package: &'static str,
    /// The command that installs it on a distribution of this family.
    pub(in crate::pages) command: fn(&str) -> Option<String>
}

/// The command that installs `package` on a distribution of `family`.
pub(in crate::pages) fn install_command(
    family: &str,
    package: &str
) -> Option<String> {
    let manager = match family {
        "debian" => "sudo apt install",
        "fedora" => "sudo dnf install",
        "arch" => "sudo pacman -S",
        "suse" => "sudo zypper install",
        "alpine" => "doas apk add",
        "void" => "sudo xbps-install",
        "gentoo" => "sudo emerge",
        "solus" => "sudo eopkg install",
        _ => return None
    };
    Some(format!("{manager} {package}"))
}

/// The command that installs Flatpak on a distribution of `family`.
fn flatpak_command(family: &str) -> Option<String> {
    let package = if family == "gentoo" {
        "sys-apps/flatpak"
    } else {
        "flatpak"
    };
    install_command(family, package)
}

/// What to do about Flatpak's library, which is missing on a distribution of
/// `family`, and the command for that.
fn library_help(family: Option<&str>) -> (String, Option<String>) {
    let package = family.and_then(library_package);
    let text = match package {
        Some(package) => format!(
            "The command is here, but not its library (libflatpak), which the \
             Software Center needs. Install the package {package}, then check \
             again."
        ),
        None => "The command is here, but not its library (libflatpak), which \
                 the Software Center needs. Install it with the package \
                 manager of your distribution, then check again."
            .to_string()
    };
    let command = family
        .zip(package)
        .and_then(|(family, package)| install_command(family, package));
    (text, command)
}

/// A fingerprint in groups of four, as people compare it.
pub(super) fn grouped(fingerprint: &str) -> String {
    let letters: Vec<char> = fingerprint.chars().collect();
    let groups: Vec<String> = letters
        .chunks(4)
        .map(|four| four.iter().collect())
        .collect();
    groups.join(" ")
}

/// What there is to say of `remote`, which `installed` applications are
/// from.
fn about(remote: &Remote, installed: usize) -> String {
    let whose = match &remote.installation {
        Installation::User => "For you".to_string(),
        Installation::System => "For everyone on this PC".to_string(),
        Installation::Named(name) => format!("For everyone, in {name}")
    };
    let mut says = vec![match installed {
        0 => format!("{whose}."),
        1 => format!("{whose}, 1 thing is installed from it."),
        n => format!("{whose}, {n} things are installed from it.")
    }];
    if !remote.enabled {
        says.push("Turned off: nothing from it is on offer or updated.".into());
    }
    if !remote.signed {
        says.push(
            "Not signed: nobody can tell whether somebody else changed what \
             it offers."
                .into()
        );
    }
    says.join(" ")
}

impl SoftwareCenter {
    /// Asks whether the remote `repo` tells of is to be used, or says why it
    /// cannot be.
    pub fn ask_about_remote(&mut self, repo: Repo, cx: &mut Context<Self>) {
        self.ask_about_remote_for(repo, None, cx);
    }

    /// The same, for the `purpose` of something that needs it.
    pub fn ask_about_remote_for(
        &mut self,
        repo: Repo,
        purpose: Option<Purpose>,
        cx: &mut Context<Self>
    ) {
        let places = self.places_for(&repo, purpose.as_ref());
        let preferred = places
            .iter()
            .find(|place| place.scope() == self.settings.scope)
            .or_else(|| places.first());
        let dialog = match preferred.cloned() {
            Some(to) => {
                let names: Vec<&str> = self
                    .flatpak
                    .state
                    .remotes
                    .iter()
                    .filter(|remote| !repo.is_at(&remote.url))
                    .map(|remote| remote.name.as_str())
                    .collect();
                Dialog::Remote {
                    name: repo.name(&names),
                    repo: Box::new(repo),
                    to,
                    purpose
                }
            }
            None => Dialog::Failure(crate::failure::Failure::new(
                format!("{} is here already", repo.title),
                "It is in the list. If it is turned off, turn it on there."
            ))
        };
        self.show_over(dialog, cx);
    }

    /// Where the remote that `repo` tells of is not set up yet, and would be
    /// of use for `purpose`.
    fn places_for(
        &self,
        repo: &Repo,
        purpose: Option<&Purpose>
    ) -> Vec<Installation> {
        let only = purpose.and_then(|purpose| purpose.runtime.as_ref());
        let Some(flatpak) = self.flatpak.found.ready() else {
            return Vec::new();
        };
        flatpak
            .installations()
            .filter(|place| only.is_none_or(|only| only == *place))
            .filter(|place| {
                !self.flatpak.state.remotes.iter().any(|remote| {
                    remote.installation == **place && repo.is_at(&remote.url)
                })
            })
            .cloned()
            .collect()
    }

    /// Asks whether to use Flathub.
    fn ask_about_flathub(&mut self, cx: &mut Context<Self>) {
        match Repo::flathub() {
            Ok(repo) => self.ask_about_remote(repo, cx),
            Err(e) => self.show_over(
                Dialog::Failure(crate::failure::Failure::new(
                    "Flathub cannot be added",
                    format!("{e:#}")
                )),
                cx
            )
        }
    }

    /// The question whether to use the remote `repo` tells of as `name`.
    pub(in crate::pages) fn render_remote(
        &self,
        repo: &Repo,
        name: &str,
        to: &Installation,
        purpose: Option<&Purpose>,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let title = format!("Use {}?", repo.title);
        let places = self.places_for(repo, purpose);
        let choices = places.clone();
        let radios = places
            .iter()
            .map(place_item)
            .fold(RadioGroup::new("scope"), RadioGroup::item)
            .aria_label("Whom to add it for")
            .cards()
            .selected(places.iter().position(|place| place == to))
            .on_change(cx.listener(move |this, at: &usize, _, cx| {
                if let (Some(place), Some(Dialog::Remote { to, .. })) =
                    (choices.get(*at), &mut this.dialog)
                {
                    *to = place.clone();
                    cx.notify();
                }
            }))
            .mb(px(12.));
        let who = if repo.is_flathub() {
            told(
                IconName::ShieldCheck,
                true,
                "This is Flathub, with the key Zoi knows it by".to_string()
            )
        } else {
            grave(
                "Zoi does not know this source. Only use it if you trust who \
                 runs it"
                    .to_string()
            )
        };
        let change = Change::AddRemote {
            name: name.to_string(),
            repo: Box::new(repo.clone()),
            to: to.clone()
        };
        // Flatpak has no command for the remote in an application's file.
        let command = repo.has_file().then(|| change.command_line());
        let spaced = command.is_none();
        let why = purpose.map(|purpose| {
            let title = &purpose.title;
            let says = if purpose.runtime.is_some() {
                format!(
                    "{title} may need a runtime from this source, unless that \
                     is here already"
                )
            } else {
                format!(
                    "{title} is from this source. You are asked about {title} \
                     next"
                )
            };
            told(IconName::Package, false, says)
        });
        let can_skip = purpose.is_some_and(|p| p.runtime.is_some());
        let keys = repo.keys.iter().map(|key| {
            told(
                IconName::KeyRound,
                false,
                format!("Signed with {}", grouped(key))
            )
        });
        sheet(510.)
            .id("remote-sheet")
            .role(Role::Dialog)
            .aria_label(SharedString::from(title.clone()))
            .child(heading(title, 19.).mb(px(12.)))
            .when(!repo.about.is_empty(), |sheet| {
                sheet.child(
                    text(repo.about.clone(), 14.5, theme::muted_foreground())
                        .mt(px(-4.))
                        .mb(px(12.))
                        .line_clamp(3)
                )
            })
            .child(radios)
            .child(
                scrolling("remote-facts", 220.)
                    .children(why)
                    .child(who)
                    .child(told(IconName::Globe, false, repo.url.clone()))
                    .children(keys)
                    .child(told(
                        IconName::Info,
                        false,
                        "Each application says what it may do before you \
                         install it"
                            .to_string()
                    ))
            )
            .children(command.map(|line| Self::render_command(line, cx)))
            .child(
                buttons()
                    .when(spaced, |buttons| buttons.mt(px(20.)))
                    .child(button("cancel", "Cancel", Look::Plain).on_click(
                        cx.listener(|this, _, _, cx| this.close_dialog(cx))
                    ))
                    .when(can_skip, |buttons| {
                        buttons.child(
                            button("without", "Go on without it", Look::Plain)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.go_without_remote(cx);
                                }))
                        )
                    })
                    .child(
                        button("confirm", "Use it", Look::Primary).on_click(
                            cx.listener(move |this, _, _, cx| {
                                this.use_remote(change.clone(), cx);
                            })
                        )
                    )
            )
            .test_support()
            .into_any_element()
    }

    /// The row of `remote`.
    fn remote_row(
        &self,
        remote: &Remote,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let installed = self
            .flatpak
            .state
            .installed
            .iter()
            .filter(|one| {
                one.origin == remote.name
                    && one.installation == remote.installation
            })
            .count();
        let key = format!("{}{}", remote.name, remote.installation.option());
        let turn = Action::Flatpak(
            Change::TurnRemote {
                name: remote.name.clone(),
                at: remote.installation.clone(),
                on: !remote.enabled
            }
            .into()
        );
        let is_turning = self.jobs.iter().any(|job| job.action == turn);
        let turn = button(
            SharedString::from(format!("remote-turn-{key}")),
            if remote.enabled {
                "Turn off"
            } else {
                "Turn on"
            },
            Look::Open
        )
        .aria_label(format!(
            "Turn {} {}",
            remote.title,
            if remote.enabled { "off" } else { "on" }
        ))
        .disabled(is_turning)
        .on_click(
            cx.listener(move |this, _, _, cx| this.start(turn.clone(), cx))
        );
        let of = View::Source {
            name: remote.name.clone(),
            at: remote.installation.clone()
        };
        let more = button(
            SharedString::from(format!("remote-more-{key}")),
            "Settings",
            Look::Open
        )
        .aria_label(format!("Settings of {}", remote.title))
        .on_click(cx.listener(move |this, _, _, cx| {
            this.go(of.clone(), cx);
        }));
        // Flatpak would take away what is from it too.
        let take_away = (installed == 0).then(|| {
            let dialog = Dialog::Confirm {
                title: format!("Stop using {}?", remote.title),
                text: "Nothing is installed from it. You can add it again."
                    .to_string(),
                yes: "Remove".to_string(),
                action: Action::Flatpak(
                    Change::RemoveRemote {
                        name: remote.name.clone(),
                        from: remote.installation.clone()
                    }
                    .into()
                )
            };
            button(
                SharedString::from(format!("remote-remove-{key}")),
                "Remove",
                Look::Open
            )
            .aria_label(format!("Remove {}", remote.title))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.open_dialog(dialog.clone(), window, cx);
            }))
        });
        setting(
            &remote.title,
            &format!("{}\n{}", about(remote, installed), remote.url),
            row()
                .gap(px(8.))
                .flex_shrink_0()
                .child(more)
                .child(turn)
                .children(take_away)
                .into_any_element()
        )
    }

    /// What there is to do where Flatpak is missing.
    fn render_no_flatpak(&self, cx: &mut Context<Self>) -> AnyElement {
        /// What it is good for.
        const WHY: &str = "With Flatpak you can also install applications \
                           from Flathub and others, most of them in a sandbox.";
        let missing = Missing {
            title: "Flatpak",
            why: WHY,
            package: "flatpak",
            command: flatpak_command
        };
        self.render_missing(&missing, cx)
    }

    /// What there is to do where a program that has software of its own is
    /// missing.
    pub(in crate::pages) fn render_missing(
        &self,
        missing: &Missing,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let Missing {
            title,
            why,
            package,
            command
        } = *missing;
        let id = SharedString::from(format!("get-{package}"));
        let is_missing = format!("{title} is not installed");
        // It needs files of the system that Zoi only looks after there.
        let own = self
            .catalogue
            .ready()
            .filter(|_| self.personal.managed)
            .and_then(|all| all.named(package))
            .map(|software| software.source.clone());
        if let Some(source) = own {
            return empty(
                IconName::Blocks,
                &is_missing,
                why,
                Some(
                    button(id, format!("Show {title}"), Look::Primary)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.go(View::Details(source.clone()), cx);
                        }))
                )
            );
        }
        let family = zoi_core::utils::get_linux_distro_family();
        let command = family.as_deref().and_then(command);
        column()
            .items_center()
            .gap(px(18.))
            .child(empty(
                IconName::Blocks,
                &is_missing,
                &format!(
                    "{why} Install it with the package manager of your \
                     distribution, then start the computer again."
                ),
                None
            ))
            .children(command.map(|command| {
                terminal_note(id, "Install it in a terminal:", command)
                    .items_center()
            }))
            .into_any_element()
    }

    /// The button that looks for Flatpak again.
    fn flatpak_check(cx: &mut Context<Self>) -> Button {
        button("flatpak-check", "Check again", Look::Primary).on_click(
            cx.listener(|this, _, _, cx| {
                this.check_again(cx);
            })
        )
    }

    /// What there is to do where only Flatpak's library is missing.
    fn render_no_library(cx: &mut Context<Self>) -> AnyElement {
        let family = zoi_core::utils::get_linux_distro_family();
        let (text, command) = library_help(family.as_deref());
        column()
            .items_center()
            .gap(px(18.))
            .child(empty(
                IconName::Blocks,
                "Flatpak's library is missing",
                &text,
                Some(Self::flatpak_check(cx))
            ))
            .children(command.map(|command| {
                terminal_note(
                    "get-library",
                    "Install it in a terminal:",
                    command
                )
                .items_center()
            }))
            .into_any_element()
    }

    /// The remotes, or why there are none.
    pub(in crate::pages) fn render_remotes(
        &self,
        cx: &mut Context<Self>
    ) -> AnyElement {
        if !self.knows_flatpak() {
            return loading("Looking for Flatpak…");
        }
        match &self.flatpak.found {
            Found::Absent => return self.render_no_flatpak(cx),
            Found::NoLibrary => return Self::render_no_library(cx),
            Found::Failing(why) => {
                return empty(
                    IconName::TriangleAlert,
                    "Flatpak did not answer",
                    &format!("It is installed, but cannot be used now. {why}"),
                    Some(Self::flatpak_check(cx))
                );
            }
            Found::TooOld(version) => {
                return empty(
                    IconName::Blocks,
                    "Flatpak is too old",
                    &format!(
                        "It is version {version}. The Software Center needs \
                         1.12 or newer."
                    ),
                    None
                );
            }
            Found::Ready(_) => {}
        }
        let remotes = &self.flatpak.state.remotes;
        let has_flathub = remotes.iter().any(Remote::is_flathub);
        let flathub = (!has_flathub).then(|| {
            list(vec![setting(
                "Flathub",
                "Where most applications for Flatpak are.",
                button("use-flathub", "Use Flathub", Look::Primary)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.ask_about_flathub(cx);
                    }))
                    .into_any_element()
            )])
        });
        let unread = &self.flatpak.unread;
        let unread = (!unread.is_empty()).then(|| {
            notice(
                "flatpak-unread",
                IconName::TriangleAlert,
                "Not everything could be read",
                unread.join("\n"),
                true
            )
        });
        let mut shown: Vec<&Remote> =
            remotes.iter().filter(|remote| !remote.hidden).collect();
        shown.sort_by_key(|remote| {
            (remote.installation.scope() != Scope::User, !remote.enabled)
        });
        let rows: Vec<AnyElement> = shown
            .into_iter()
            .map(|remote| self.remote_row(remote, cx))
            .collect();
        column()
            .gap(px(14.))
            .children(flathub)
            .children(unread)
            .when(!rows.is_empty(), |c| c.child(list(rows)))
            .child(text(
                "What you installed from a source you turn off stays, but \
                 gets no more updates. A source can be removed once nothing \
                 is installed from it.",
                13.5,
                theme::muted_foreground()
            ))
            .into_any_element()
    }

    /// The buttons over the remotes.
    pub(in crate::pages) fn remote_buttons(
        &self,
        cx: &mut Context<Self>
    ) -> Vec<AnyElement> {
        if self.flatpak.found.ready().is_none() {
            return Vec::new();
        }
        let label = if self.fetching {
            "Looking at it…"
        } else {
            "Add a source"
        };
        vec![
            button("remote-file", "Add from a file", Look::Plain)
                .on_click(cx.listener(|this, _, _, cx| this.choose_remote(cx)))
                .into_any_element(),
            button("remote", label, Look::Plain)
                .disabled(self.fetching)
                .on_click(cx.listener(|this, _, window, cx| {
                    let question = crate::questions::Question::Remote;
                    this.open_dialog(Dialog::Ask(question), window, cx);
                }))
                .into_any_element(),
        ]
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn a_fingerprint_can_be_compared() {
        assert_eq!(grouped("6E5C05D979C7"), "6E5C 05D9 79C7");
    }

    #[test]
    fn a_missing_library_is_named_with_its_package() {
        let (text, command) = library_help(Some("debian"));
        assert!(text.contains("the package libflatpak0"), "{text}");
        assert_eq!(command.as_deref(), Some("sudo apt install libflatpak0"));
        for unknown in [Some("other"), None] {
            let (text, command) = library_help(unknown);
            assert!(text.contains("libflatpak"), "{text}");
            assert_eq!(command, None);
        }
        assert_eq!(
            flatpak_command("gentoo").as_deref(),
            Some("sudo emerge sys-apps/flatpak")
        );
    }

    #[test]
    fn a_remote_says_what_is_odd_about_it() {
        let known = crate::testing::flatpaks(None);
        let mut remote = known.state.remotes.first().expect("one").clone();
        assert_eq!(
            about(&remote, 2),
            "For you, 2 things are installed from it."
        );
        remote.enabled = false;
        remote.signed = false;
        let says = about(&remote, 0);
        assert!(says.starts_with("For you. Turned off: "), "{says}");
        assert!(says.contains(" Not signed: "), "{says}");
    }
}
