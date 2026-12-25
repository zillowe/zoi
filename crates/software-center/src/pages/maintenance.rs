//! Looking after the computer and Zoi: checks, space, snapshots, starting,
//! and what is trusted.

use gpui_kit::{AnyElement, Context, IntoElement, ParentElement, Styled, px};
use zoi_core::types::Scope;

use crate::app::{Dialog, SoftwareCenter};
use crate::model::{Action, Purpose, Task};
use crate::pages::page_title;
use crate::pages::setup::setting;
use crate::questions::Question;
use crate::theme;
use crate::widgets::{Look, button, column, heading, list, row, text};

/// What a button of a chore does.
#[derive(Clone, Copy)]
enum Does {
    /// Runs a command for the user and shows what it prints.
    Show(&'static [&'static str]),
    /// The same as the administrator: only root can read it.
    ShowSystem(&'static [&'static str]),
    /// Runs a command after asking the question.
    Change(Scope, &'static [&'static str], &'static str),
    /// Asks for a line first.
    Ask(Question)
}

/// Something to do.
struct Chore {
    /// What it is.
    title: &'static str,
    /// A line about it.
    about: &'static str,
    /// Its buttons: an id, a text, and what each does.
    buttons: &'static [(&'static str, &'static str, Does)]
}

/// Chores about one thing.
struct Part {
    /// What they are about.
    title: &'static str,
    /// Whether they are for `ZoiOS` only.
    managed: bool,
    /// Whether they need snapshots of the system.
    snapshots: bool,
    /// The chores.
    chores: &'static [Chore]
}

/// Everything there is to do.
#[rustfmt::skip]
const PARTS: &[Part] = &[
    Part { title: "Health", managed: false, snapshots: false, chores: &[
        Chore { title: "Check Zoi", about: "Looks for problems with its set-up and with what is installed.",
            buttons: &[("doctor", "Check", Does::Show(&["doctor"]))] },
        Chore { title: "Known security problems", about: "Compares what is installed with the registries' advisories.",
            buttons: &[("audit", "Check", Does::Show(&["audit"]))] },
        Chore { title: "Record of changes", about: "Checks that nobody changed Zoi's history afterwards.",
            buttons: &[("verify", "Check", Does::Show(&["history", "--verify"]))] },
    ] },
    Part { title: "Space", managed: false, snapshots: false, chores: &[
        Chore { title: "Packages nothing needs", about: "They came with something that is gone.",
            buttons: &[
                ("unused", "Show", Does::Show(&["autoremove", "--dry-run"])),
                ("autoremove", "Remove", Does::Change(Scope::User, &["autoremove", "--scope", "user"], "Packages of yours that nothing needs any more are removed.")),
                ("autoremove-system", "For everyone", Does::Change(Scope::System, &["autoremove", "--scope", "system"], "Packages of the system that nothing needs any more are removed.")),
            ] },
        Chore { title: "Downloads kept", about: "Packages that were downloaded once, to install them again without the network.",
            buttons: &[
                ("cache", "Show", Does::Show(&["cache", "list"])),
                ("cache-clear", "Delete", Does::Change(Scope::User, &["cache", "clear"], "Your downloads are deleted. They are fetched again when they are needed.")),
                ("cache-clear-system", "For everyone", Does::Change(Scope::System, &["cache", "clear"], "The system's downloads are deleted. They are fetched again when they are needed.")),
            ] },
    ] },
    Part { title: "Snapshots", managed: false, snapshots: true, chores: &[
        Chore { title: "Snapshots of the system", about: "One is taken before each change. History goes back to them.",
            buttons: &[
                ("snapshots", "Show", Does::ShowSystem(&["system", "snapshot", "list"])),
                ("snapshot", "Take one", Does::Ask(Question::Snapshot)),
            ] },
    ] },
    Part { title: "This system", managed: true, snapshots: false, chores: &[
        Chore { title: "Generations", about: "The system after each time system.lua was applied.",
            buttons: &[
                ("generations", "Show", Does::ShowSystem(&["system", "list"])),
                ("generation", "Go back", Does::Ask(Question::Generation)),
            ] },
        Chore { title: "Startup files", about: "Makes them again, when an update could not finish them.",
            buttons: &[("boot", "Make again", Does::Change(Scope::System, &["system", "boot", "regenerate"], "The files this computer starts with are made again. Do not switch it off meanwhile."))] },
        Chore { title: "Secure Boot", about: "Whether it is on, and which files are signed.",
            buttons: &[
                ("secure-boot", "Show", Does::ShowSystem(&["system", "secure-boot", "status"])),
                ("secure-boot-sign", "Sign again", Does::Change(Scope::System, &["system", "secure-boot", "sign"], "The files this computer starts with are signed again with its key.")),
            ] },
    ] },
    Part { title: "Find out", managed: false, snapshots: false, chores: &[
        Chore { title: "Which package has it?", about: "A file on this computer, or a command you do not have.",
            buttons: &[("owner", "A file", Does::Ask(Question::Owner)), ("provides", "A command", Does::Ask(Question::Provider))] },
        Chore { title: "Services", about: "What installed packages run in the background.",
            buttons: &[("services", "Show", Does::Show(&["service", "list"]))] },
        Chore { title: "Alternatives", about: "Commands that several packages have, and which one is used.",
            buttons: &[("alternatives", "Show", Does::Show(&["alt", "list", "--verbose"]))] },
        Chore { title: "Versions held", about: "Packages that updates leave alone. Each package's page can hold it.",
            buttons: &[("pins", "Show", Does::Show(&["pin", "list"]))] },
    ] },
    Part { title: "Trust and extensions", managed: false, snapshots: false, chores: &[
        Chore { title: "Keys", about: "Packages signed with one of them are accepted.",
            buttons: &[("keys", "Show", Does::Show(&["pgp", "list"])), ("key", "Add", Does::Ask(Question::Key))] },
        Chore { title: "Extensions of Zoi", about: "They change how Zoi is set up.",
            buttons: &[("extension", "Add", Does::Ask(Question::AddExtension)), ("extension-remove", "Remove", Does::Ask(Question::RemoveExtension))] },
        Chore { title: "Crash reports", about: "Kept on this computer. They are sent only when you do it.",
            buttons: &[
                ("crashes", "Show", Does::Show(&["telemetry", "crash", "list"])),
                ("crashes-clear", "Delete", Does::Change(Scope::User, &["telemetry", "crash", "clear"], "Every crash report on this computer is deleted.")),
            ] },
    ] },
];

impl SoftwareCenter {
    /// Does what a button of `chore` is for.
    fn chore(
        &mut self,
        chore: &'static Chore,
        yes: &'static str,
        does: Does,
        window: &mut gpui_kit::Window,
        cx: &mut Context<Self>
    ) {
        let show = |args: &[&str], scope| {
            Action::Run(Task::new(chore.title, args, scope, Purpose::Show))
        };
        match does {
            Does::Show(args) => self.start(show(args, Scope::User), cx),
            Does::ShowSystem(args) => {
                self.start(show(args, Scope::System), cx);
            }
            Does::Change(scope, args, question) => {
                let dialog = Dialog::Confirm {
                    title: format!("{}?", chore.title),
                    text: question.to_string(),
                    yes: match yes {
                        "For everyone" => "Do it for everyone".to_string(),
                        yes => yes.to_string()
                    },
                    action: Action::Run(Task::new(
                        chore.title,
                        args,
                        scope,
                        Purpose::Change
                    ))
                };
                self.open_dialog(dialog, window, cx);
            }
            Does::Ask(question) => {
                self.open_dialog(Dialog::Ask(question), window, cx);
            }
        }
    }

    /// The page.
    pub fn render_maintenance(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let parts: Vec<_> = PARTS
            .iter()
            .filter(|part| {
                (!part.managed || self.personal.managed)
                    && (!part.snapshots || self.options.snapshots)
            })
            .map(|part| {
                let rows = part
                    .chores
                    .iter()
                    .map(|chore| {
                        let buttons =
                            chore.buttons.iter().map(|(id, label, does)| {
                                button(*id, *label, Look::Open)
                                    .aria_label(format!(
                                        "{}: {label}",
                                        chore.title
                                    ))
                                    .on_click(cx.listener(
                                        move |this, _, window, cx| {
                                            this.chore(
                                                chore, label, *does, window, cx
                                            );
                                        }
                                    ))
                            });
                        setting(
                            chore.title,
                            chore.about,
                            row()
                                .gap(px(7.))
                                .flex_shrink_0()
                                .children(buttons)
                                .into_any_element()
                        )
                    })
                    .collect();
                column()
                    .gap(px(10.))
                    .child(heading(part.title, 18.))
                    .child(list(rows))
            })
            .collect();
        column()
            .child(page_title(
                "Maintenance",
                "Looking after this computer and Zoi itself."
            ))
            .child(column().gap(px(26.)).children(parts))
            .child(
                text(
                    "Projects, making packages and running registries stay in \
                     the terminal: see zoi --help.",
                    13.5,
                    theme::muted_foreground()
                )
                .mt(px(22.))
            )
            .into_any_element()
    }
}
