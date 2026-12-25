//! What runs in the background, and which of several commands is used.

use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, IntoElement, ParentElement, SharedString, Styled, px
};
use napled::prelude::{Accordion, AccordionItem, Spinner, Switch};
use zoi_core::alternatives::AlternativeStatus;
use zoi_core::service::{AtBoot, State};
use zoi_core::types::Scope;

use crate::app::{Dialog, Load, SoftwareCenter};
use crate::inside::linked;
use crate::model::{Action, Purpose, Task, scope_name};
use crate::pages::chores::{Chore, Does};
use crate::pages::setup::setting;
use crate::theme;
use crate::upkeep::Service;
use crate::widgets::{Look, button, column, heading, list, row, text};

/// How many lines of a log are shown.
const LINES: &str = "200";

/// The services that no installed package brought.
#[rustfmt::skip]
const OTHERS: &[Chore] = &[
    Chore { title: "Every service of this PC", about: "Those that came with the system too, as Zoi lists them.",
        buttons: &[
            ("services-failed", "Those that failed", Does::Show(&["service", "list", "--failed"])),
            ("services-all", "All", Does::Show(&["service", "list", "--all"])),
        ] },
];

/// Text in the colour of what is not important.
fn quiet(content: impl Into<SharedString>) -> gpui_kit::Div {
    text(content, 14., theme::muted_foreground())
}

/// The command of `zoi service` that does `what` with `service`.
fn command(
    title: String,
    what: &[&str],
    service: &Service,
    purpose: Purpose
) -> Task {
    let mut args = vec!["service"];
    args.extend(what);
    if service.scope == Scope::User {
        args.push("--user");
    }
    args.push(&service.unit);
    Task::new(title, &args, service.scope, purpose)
}

/// `service` as people read it: `sshd.service` is `sshd`.
fn name_of(service: &Service) -> &str {
    service
        .unit
        .strip_suffix(".service")
        .unwrap_or(&service.unit)
}

/// What `service` does now, in words.
fn state_of(service: &Service) -> &'static str {
    match (service.state, service.at_boot) {
        (State::Failed, _) => "failed",
        (State::Running, _) => "running",
        (State::Starting, _) => "starting",
        (State::Stopping, _) => "stopping",
        (_, AtBoot::Blocked) => "blocked",
        (State::Stopped, _) => "not running",
        (State::Unknown, _) => "not known"
    }
}

impl SoftwareCenter {
    /// Whether something is being done with `service`.
    fn is_serving(&self, service: &Service) -> bool {
        self.jobs.iter().filter(|job| job.changes()).any(|job| {
            matches!(&job.action, Action::Run(task)
                if task.scope == service.scope
                    && task.args.first().is_some_and(|arg| arg == "service")
                    && task.args.last() == Some(&service.unit))
        })
    }

    /// What can be done with `service`.
    fn service_buttons(
        &self,
        service: &Service,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let name = name_of(service);
        let busy = self.is_serving(service);
        let change = |doing: &str, what: &[&str]| {
            command(format!("{doing} {name}"), what, service, Purpose::Change)
        };
        let blocked = service.at_boot == AtBoot::Blocked;
        let mut tasks: Vec<(&str, &'static str, Task)> = Vec::new();
        match service.state {
            State::Running | State::Starting => {
                tasks.push(("stop", "Stop", change("Stopping", &["stop"])));
                tasks.push((
                    "restart",
                    "Restart",
                    change("Restarting", &["restart"])
                ));
                tasks.push((
                    "reload",
                    "Read settings again",
                    change("Reading the settings of", &["reload"])
                ));
            }
            State::Stopped | State::Failed if !blocked => {
                tasks.push(("start", "Start", change("Starting", &["start"])));
            }
            _ => {}
        }
        if service.state != State::Unknown {
            tasks.push((
                "log",
                "Log",
                command(
                    format!("The log of {name}"),
                    &["logs", "--lines", LINES],
                    service,
                    Purpose::Show
                )
            ));
        }
        if blocked {
            tasks.push((
                "unblock",
                "Allow it again",
                change("Allowing", &["unblock"])
            ));
        }
        let id = |what: &str| {
            SharedString::from(format!(
                "{what}-{}-{}",
                scope_name(service.scope),
                service.unit
            ))
        };
        let block = Dialog::Confirm {
            title: format!("Block {name}?"),
            text: "It is not stopped, but nothing can start it any more: \
                   neither you, nor the computer, nor another service that \
                   needs it. You can allow it again here."
                .to_string(),
            yes: "Block".to_string(),
            action: Action::Run(change("Blocking", &["block"]))
        };
        row()
            .flex_wrap()
            .gap(px(7.))
            .children(tasks.into_iter().map(|(what, label, task)| {
                let reads = task.purpose == Purpose::Show;
                button(id(what), label, Look::Open)
                    .aria_label(format!("{name}: {label}"))
                    .disabled(busy && !reads)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.start(Action::Run(task.clone()), cx);
                    }))
            }))
            // Only a service manager that runs can block one.
            .when(!blocked && service.state != State::Unknown, |r| {
                r.child(
                    button(id("block"), "Block", Look::Open)
                        .aria_label(format!("{name}: Block"))
                        .disabled(busy)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open_dialog(block.clone(), window, cx);
                        }))
                )
            })
            .into_any_element()
    }

    /// Whether `service` starts by itself.
    fn at_boot(
        &self,
        service: &Service,
        cx: &mut Context<Self>
    ) -> Option<AnyElement> {
        let on = match service.at_boot {
            AtBoot::Enabled => true,
            AtBoot::Disabled => false,
            AtBoot::OnDemand => {
                return Some(
                    quiet("It starts when something needs it.")
                        .into_any_element()
                );
            }
            AtBoot::Blocked => {
                return Some(
                    quiet("It is blocked: nothing can start it.")
                        .into_any_element()
                );
            }
            AtBoot::Unknown => return None
        };
        let name = name_of(service);
        let own = service.scope == Scope::User;
        let title = if own {
            "Start when you log in"
        } else {
            "Start with the computer"
        };
        // Whether it runs now is what the buttons are for.
        let task = command(
            format!("Changing when {name} starts"),
            if on {
                &["disable", "--no-stop"]
            } else {
                &["enable", "--no-start"]
            },
            service,
            Purpose::Change
        );
        let line = if self.personal.managed && !own {
            "Where system.lua names it, that counts once it is applied again."
        } else {
            ""
        };
        let switch = Switch::new(SharedString::from(format!(
            "at-boot-{}-{}",
            scope_name(service.scope),
            service.unit
        )))
        .aria_label(format!("{name}: {title}"))
        .checked(on)
        .disabled(self.is_serving(service))
        .on_change(cx.listener(move |this, _: &bool, _, cx| {
            this.start(Action::Run(task.clone()), cx);
        }));
        Some(
            list(vec![setting(title, line, switch.into_any_element())])
                .into_any_element()
        )
    }

    /// The services of `scope`, each a part that opens.
    fn service_list(
        &self,
        all: &[Service],
        scope: Scope,
        cx: &mut Context<Self>
    ) -> Option<AnyElement> {
        let mut parts = Accordion::new(SharedString::from(format!(
            "services-{}",
            scope_name(scope)
        )))
        .multiple();
        let mut any = false;
        for service in all.iter().filter(|service| service.scope == scope) {
            any = true;
            let from = match (service.about.as_str(), service.package.as_str())
            {
                ("", package) => format!("It belongs to {package}."),
                (about, "") => about.to_string(),
                (about, package) => format!("{about}. It belongs to {package}.")
            };
            parts = parts.item(
                AccordionItem::new(format!(
                    "{}: {}",
                    name_of(service),
                    state_of(service)
                ))
                .child(
                    column()
                        .gap(px(12.))
                        .child(quiet(from))
                        .children(self.at_boot(service, cx))
                        .child(self.service_buttons(service, cx))
                )
            );
        }
        any.then(|| {
            column()
                .gap(px(4.))
                .child(heading(
                    if scope == Scope::System {
                        "Services for everyone"
                    } else {
                        "Your services"
                    },
                    18.
                ))
                .child(parts)
                .into_any_element()
        })
    }

    /// The services of installed packages.
    fn package_services(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        match &self.upkeep.services {
            None | Some(Load::Loading) => vec![
                row()
                    .gap(px(10.))
                    .py(px(14.))
                    .child(Spinner::new())
                    .child(quiet("Looking at what runs…"))
                    .into_any_element(),
            ],
            Some(Load::Failed(why)) => vec![
                column()
                    .items_start()
                    .gap(px(10.))
                    .child(heading("Services", 18.))
                    .child(quiet(why.clone()))
                    .child(
                        button("services-again", "Try again", Look::Open)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.upkeep.services = None;
                                this.look_after(cx);
                                cx.notify();
                            }))
                    )
                    .into_any_element(),
            ],
            Some(Load::Ready(all)) if all.is_empty() => vec![
                column()
                    .gap(px(4.))
                    .child(heading("Services", 18.))
                    .child(quiet(
                        "Nothing you installed with Zoi runs in the \
                         background."
                    ))
                    .into_any_element(),
            ],
            Some(Load::Ready(all)) => [Scope::User, Scope::System]
                .into_iter()
                .filter_map(|scope| self.service_list(all, scope, cx))
                .collect()
        }
    }

    /// The programs that can be the command `group`.
    fn alternative(
        &self,
        group: &AlternativeStatus,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let name = &group.name;
        let doing = format!("Changing what {name} starts");
        let busy = self.jobs.iter().any(|job| job.title == doing);
        let task = |args: &[&str]| {
            Task::new(doing.clone(), args, Scope::System, Purpose::Change)
        };
        let mut all = group.alternatives.clone();
        all.sort_by_key(|one| std::cmp::Reverse(one.priority));
        let rows = all
            .iter()
            .enumerate()
            .map(|(index, one)| {
                let used = group.current.as_ref() == Some(&one.path);
                let set = task(&["alt", "set", name, &one.path]);
                let control = if used {
                    quiet("In use").into_any_element()
                } else {
                    button(
                        SharedString::from(format!("use-{name}-{index}")),
                        "Use it",
                        Look::Open
                    )
                    .aria_label(format!("Use {} for {name}", one.path))
                    .disabled(busy)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.start(Action::Run(set.clone()), cx);
                    }))
                    .into_any_element()
                };
                setting(
                    &one.path,
                    &format!("From {}", linked(&one.package).name),
                    control
                )
            })
            .collect();
        let auto = task(&["alt", "auto", name]);
        column()
            .items_start()
            .gap(px(10.))
            .child(list(rows).w_full())
            .child(if group.manual {
                row()
                    .gap(px(12.))
                    .child(
                        button(
                            SharedString::from(format!("auto-{name}")),
                            "Let Zoi choose",
                            Look::Open
                        )
                        .aria_label(format!("Let Zoi choose {name}"))
                        .disabled(busy)
                        .on_click(cx.listener(
                            move |this, _, _, cx| {
                                this.start(Action::Run(auto.clone()), cx);
                            }
                        ))
                    )
                    .child(quiet("You chose it, so it stays that way."))
            } else {
                row().child(quiet(
                    "Zoi chose the one packages say is best. One you choose \
                     stays, whatever is installed later."
                ))
            })
            .into_any_element()
    }

    /// The commands that several packages have.
    fn alternatives(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let groups = &self.reads.alternatives;
        if groups.is_empty() {
            return None;
        }
        let mut parts = Accordion::new("alternatives").multiple();
        for group in groups {
            let current = group
                .current
                .as_deref()
                .and_then(|path| path.rsplit('/').next())
                .unwrap_or("nothing");
            parts = parts.item(
                AccordionItem::new(format!("{}: {current}", group.name))
                    .child(self.alternative(group, cx))
            );
        }
        Some(
            column()
                .gap(px(4.))
                .child(heading("Default commands", 18.))
                .child(quiet(
                    "Commands that several packages have, and which one is \
                     used."
                ))
                .child(parts)
                .into_any_element()
        )
    }

    /// The tab.
    pub(super) fn render_services(&self, cx: &mut Context<Self>) -> AnyElement {
        column()
            .gap(px(26.))
            .children(self.package_services(cx))
            .child(Self::render_chores(None, OTHERS, cx))
            .children(self.alternatives(cx))
            .into_any_element()
    }
}
