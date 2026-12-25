//! The whole system as `system.lua` describes it, on `ZoiOS`.

use gpui_kit::assets::IconName;
use gpui_kit::{
    AnyElement, Context, IntoElement, ParentElement, SharedString, Styled, px
};
use napled::prelude::{Accordion, AccordionItem, Spinner, Switch};
use zoi_core::types::Scope;

use crate::app::{Load, SoftwareCenter};
use crate::form::Target;
use crate::model::{Action, Purpose, Task};
use crate::pages::chores::{Chore, Does, Press};
use crate::pages::history::said;
use crate::pages::setup::setting;
use crate::pages::terminal::Topic;
use crate::pages::{empty, page_title};
use crate::questions::Question;
use crate::upkeep::Earlier;
use crate::widgets::{Look, button, column, heading, list, row, text};
use crate::{machine, theme};

/// What can be done with the file as it is.
#[rustfmt::skip]
const FILE: &[Chore] = &[
    Chore { title: "Changes made in the file itself", about: "Someone edited system.lua, or the last time it was applied did not finish.",
        buttons: &[
            ("apply-preview", "What would change", Does::ShowSystem(&["system", "apply", "--dry-run"])),
            ("apply-file", "Apply it", Does::Change(Scope::System, &["system", "apply"],
                "This system becomes what /etc/zoi/system.lua says now. Changes made here that are not applied yet are not part of it.")),
        ] },
    Chore { title: "Encrypt a secret", about: "For something in system.lua that others must not read.",
        buttons: &[("secret", "Encrypt", Does::Ask(Question::Secret))] },
];

/// The most packages named of an earlier state.
const NAMES: usize = 12;

/// Text in the colour of what is not important.
fn quiet(content: impl Into<SharedString>) -> gpui_kit::Div {
    text(content, 14., theme::muted_foreground())
}

/// The title of `state`.
fn title_of(state: &Earlier) -> String {
    let more = if state.now {
        " (now)"
    } else if state.undone {
        " (undone)"
    } else if state.kept {
        " (kept)"
    } else {
        ""
    };
    format!("{}: number {}{more}", said(state.time), state.id)
}

/// More about `state`.
fn about(state: &Earlier) -> String {
    let names: Vec<&str> = state
        .packages
        .iter()
        .take(NAMES)
        .map(|source| source.rsplit('/').next().unwrap_or(source))
        .collect();
    let more = state.packages.len().saturating_sub(NAMES);
    let mut line = match (names.is_empty(), more) {
        (true, _) => "It names no packages.".to_string(),
        (false, 0) => format!("Packages: {}.", names.join(", ")),
        (false, more) => {
            format!("Packages: {} and {more} more.", names.join(", "))
        }
    };
    if state.cannot_start {
        line.push_str(
            " Its startup files could not be made, so it may not start."
        );
    }
    line
}

impl SoftwareCenter {
    /// What can be done with the earlier `state`.
    fn earlier(&self, state: &Earlier, cx: &mut Context<Self>) -> AnyElement {
        let id = state.id;
        let number = id.to_string();
        let system = |title: String, args: &[&str], purpose| {
            Task::new(title, args, Scope::System, purpose)
        };
        let back = format!("Going back to state {id}");
        let mut buttons = Vec::new();
        if state.is_before {
            buttons.push((
                "state-back",
                "Go back",
                Press::ask(
                    "Go back to this state?".to_string(),
                    "What Zoi changed in the system since then is undone, \
                     now. Your own files stay as they are."
                        .to_string(),
                    "Go back",
                    system(
                        back.clone(),
                        &["system", "rollback", &number],
                        Purpose::Change
                    )
                )
            ));
        }
        if state.is_before && state.in_snapshot {
            buttons.push((
                "state-snapshot",
                "Go back by its snapshot",
                Press::ask(
                    "Go back to the snapshot of this state?".to_string(),
                    "The whole system goes back to it when you restart, also \
                     what was changed without Zoi. Your home folder stays as \
                     it is."
                        .to_string(),
                    "Go back",
                    system(
                        back,
                        &["system", "rollback", "--snapshot", &number],
                        Purpose::Change
                    )
                )
            ));
        }
        buttons.push((
            "state-diff",
            "Compare",
            Press::Run(system(
                format!("From state {id} to system.lua"),
                &["system", "diff", &number],
                Purpose::Show
            ))
        ));
        let what = format!("State {id}");
        let buttons: Vec<_> = buttons
            .into_iter()
            .map(|(name, label, press)| {
                self.press_button(
                    format!("{name}-{id}"),
                    label,
                    &what,
                    press,
                    cx
                )
            })
            .collect();
        let keep = system(
            format!("Changing state {id}"),
            &["system", if state.kept { "unpin" } else { "pin" }, &number],
            Purpose::Change
        );
        let waits = self.jobs.iter().any(
            |job| matches!(&job.action, Action::Run(other) if *other == keep)
        );
        let switch =
            Switch::new(SharedString::from(format!("keep-state-{id}")))
                .aria_label(format!("Keep state {id}"))
                .checked(state.kept)
                .disabled(waits)
                .on_change(cx.listener(move |this, _: &bool, _, cx| {
                    this.start(Action::Run(keep.clone()), cx);
                }));
        column()
            .gap(px(12.))
            .child(quiet(about(state)))
            .child(list(vec![setting(
                "Keep it",
                "Otherwise it is deleted when there are many newer ones.",
                switch.into_any_element()
            )]))
            .child(row().flex_wrap().gap(px(7.)).children(buttons))
            .into_any_element()
    }

    /// The system after each time `system.lua` was applied.
    fn earlier_states(&self, cx: &mut Context<Self>) -> AnyElement {
        let group = column()
            .gap(px(4.))
            .child(heading("Earlier states", 18.))
            .child(quiet("The system after each time system.lua was applied."));
        match &self.upkeep.states {
            None | Some(Load::Loading) => group
                .child(row().py(px(10.)).child(Spinner::new()))
                .into_any_element(),
            Some(Load::Failed(why)) => group
                .child(quiet(format!("They cannot be read. {why}")))
                .into_any_element(),
            Some(Load::Ready(states)) if states.is_empty() => {
                group.child(quiet("There is none yet.")).into_any_element()
            }
            Some(Load::Ready(states)) => {
                let mut parts = Accordion::new("states").multiple();
                for state in states {
                    parts = parts.item(
                        AccordionItem::new(title_of(state))
                            .child(self.earlier(state, cx))
                    );
                }
                group.child(parts).into_any_element()
            }
        }
    }

    /// What `system.lua` declares.
    pub fn render_system(&mut self, cx: &mut Context<Self>) -> AnyElement {
        if !self.personal.managed {
            return empty(
                IconName::Monitor,
                "Not on this system",
                "Zoi looks after the whole system on ZoiOS only, where \
                 /etc/zoi/system.lua describes it.",
                None
            );
        }
        let Some(now) = self.now(Target::Machine) else {
            let reading = self.jobs.iter().any(|job| {
                matches!(&job.action, crate::model::Action::Run(task)
                    if task.purpose == crate::model::Purpose::Unlock)
            });
            let locked = empty(
                IconName::Monitor,
                "This system's settings are for administrators",
                "Its name, users, services, drives and how it starts are all \
                 in one file, /etc/zoi/system.lua. Your password is needed to \
                 read it.",
                Some(
                    button(
                        "unlock",
                        if reading { "Waiting…" } else { "Unlock" },
                        Look::Primary
                    )
                    .disabled(reading)
                    .on_click(cx.listener(|this, _, _, cx| this.unlock(cx)))
                )
            );
            return column()
                .gap(px(56.))
                .child(locked)
                .child(self.earlier_states(cx))
                .into_any_element();
        };
        let groups = machine::system(&now);
        column()
            .child(page_title(
                "System",
                "What /etc/zoi/system.lua describes. Nothing changes until \
                 you apply it."
            ))
            .child(
                column()
                    .gap(px(26.))
                    .child(self.render_groups(Target::Machine, &groups, cx))
                    .child(self.render_packages(&now, cx))
                    .child(Self::render_chores(None, FILE, cx))
                    .child(self.earlier_states(cx))
                    .child(Topic::Secrets.note())
            )
            .into_any_element()
    }
}
