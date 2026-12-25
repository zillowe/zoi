//! The whole system as `system.lua` describes it, on `ZoiOS`.

use gpui_kit::assets::IconName;
use gpui_kit::{AnyElement, Context, IntoElement, ParentElement, Styled, px};

use crate::app::SoftwareCenter;
use crate::form::Target;
use crate::machine;
use crate::pages::chores::{Chore, Does};
use crate::pages::terminal::Topic;
use crate::pages::{empty, page_title};
use crate::questions::Question;
use crate::widgets::{Look, button, column};

/// Going back to what the file described before.
#[rustfmt::skip]
const EARLIER: &[Chore] = &[
    Chore { title: "Earlier states", about: "The system after each time system.lua was applied.",
        buttons: &[
            ("generations", "Show", Does::ShowSystem(&["system", "list"])),
            ("generation", "Go back", Does::Ask(Question::Generation)),
        ] },
];

impl SoftwareCenter {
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
                .child(Self::render_chores(None, EARLIER, cx))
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
                    .child(Self::render_chores(None, EARLIER, cx))
                    .child(Topic::Secrets.note())
            )
            .into_any_element()
    }
}
