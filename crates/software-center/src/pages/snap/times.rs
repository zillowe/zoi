//! When Snap updates the snaps by itself, and the services of one snap.

use gpui_kit::{
    AnyElement, Context, IntoElement, ParentElement, SharedString, Styled, px
};
use napled::prelude::{RadioGroup, RadioItem, Switch};

use crate::app::SoftwareCenter;
use crate::model::Action;
use crate::pages::flatpak::group;
use crate::pages::history::said;
use crate::pages::setup::setting;
use crate::snap::{self, Does, Often, Order, Service, Snap, Times, Trouble};
use crate::widgets::{Look, button, column, list, row};

/// The choice `often`.
fn choice(often: Often) -> RadioItem {
    let (title, about) = match often {
        Often::Usual => (
            "Several times a day",
            "Snap's own choice. Security problems are fixed the soonest."
        ),
        Often::Evening => ("Every evening", "Between 19:00 and 23:00."),
        Often::Week => ("Once a week", "On Saturday."),
        Often::Month => (
            "Once a month",
            "On the first Saturday. Security problems stay open for longer."
        )
    };
    RadioItem::new(title).description(about)
}

/// What there is to say of `times` besides the choice.
fn about(times: &Times) -> String {
    if times.paused {
        return "They are paused now.".to_string();
    }
    let next = times
        .next
        .map(|next| format!("The next time: {}.", said(next)));
    let set = times
        .often()
        .err()
        .map(|timer| format!("Other times were set elsewhere: {timer}."));
    set.into_iter().chain(next).collect::<Vec<_>>().join(" ")
}

impl SoftwareCenter {
    /// When Snap updates the snaps, with the choices there are.
    pub(super) fn render_times(
        &self,
        times: &Times,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let busy = self.is_busy(&snap::source_of(snap::SYSTEM));
        let now = times.often().ok();
        let radios = Often::ALL
            .into_iter()
            .map(|often| choice(often).disabled(busy))
            .fold(RadioGroup::new("snap-times"), RadioGroup::item)
            .aria_label("When Snap updates")
            .cards()
            .selected(Often::ALL.iter().position(|one| Some(*one) == now))
            .on_change(cx.listener(move |this, at: &usize, _, cx| {
                if let Some(often) = Often::ALL.get(*at)
                    && Some(*often) != now
                {
                    this.start(Action::Snap(Order::Times(*often)), cx);
                }
            }));
        let on = !times.paused;
        let pause = Switch::new("snap-pause")
            .aria_label("Pause all updates")
            .checked(times.paused)
            .disabled(busy)
            .on_change(cx.listener(move |this, _: &bool, _, cx| {
                this.start(Action::Snap(Order::Pause { on }), cx);
            }));
        column()
            .gap(px(10.))
            .mt(px(12.))
            .child(group("When Snap updates", &about(times), Vec::new()))
            .child(radios)
            .child(list(vec![setting(
                "Pause all updates",
                "Snap updates nothing by itself then, not even to fix \
                 security problems. You can still do it in Updates.",
                pause.into_any_element()
            )]))
            .into_any_element()
    }

    /// The services of `snap`. Nothing where it has none.
    pub(super) fn render_snap_services(
        &self,
        snap: &Snap,
        services: &Result<Vec<Service>, Trouble>,
        cx: &mut Context<Self>
    ) -> Option<AnyElement> {
        /// The heading.
        const TITLE: &str = "Services";
        let services = match services {
            Ok(services) if services.is_empty() => return None,
            Ok(services) => services,
            Err(why) => {
                return Some(
                    column()
                        .gap(px(10.))
                        .child(group(TITLE, "", Vec::new()))
                        .child(Self::render_uncared("services-again", why, cx))
                        .into_any_element()
                );
            }
        };
        let busy = self.is_busy(&snap::source_of(&snap.name));
        let rows = services
            .iter()
            .map(|service| Self::service_row(&snap.name, service, busy, cx))
            .collect();
        Some(group(
            TITLE,
            "Parts of it that run in the background.",
            rows
        ))
    }

    /// The row of `service` of the snap `name`. It waits while something is
    /// done with the snap, which is `busy` then.
    fn service_row(
        name: &str,
        service: &Service,
        busy: bool,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let order = |does| {
            Action::Snap(Order::Serve {
                name: name.to_string(),
                service: service.name.clone(),
                mine: service.mine,
                does
            })
        };
        let restart = service.runs.then(|| {
            let restart = order(Does::Restart);
            button(
                SharedString::from(format!("service-restart-{}", service.name)),
                "Restart",
                Look::Open
            )
            .aria_label(format!("Restart {}", service.name))
            .disabled(busy)
            .on_click(cx.listener(move |this, _, _, cx| {
                this.start(restart.clone(), cx);
            }))
        });
        let turn = order(if service.on { Does::Stop } else { Does::Start });
        let switch = Switch::new(SharedString::from(format!(
            "service-{}",
            service.name
        )))
        .aria_label(service.name.clone())
        .checked(service.on)
        .disabled(busy)
        .on_change(cx.listener(move |this, _: &bool, _, cx| {
            this.start(turn.clone(), cx);
        }));
        let whose = if service.mine { " For you alone." } else { "" };
        setting(
            &service.name,
            &format!("{}{whose}", service.state()),
            row()
                .gap(px(12.))
                .flex_shrink_0()
                .children(restart)
                .child(switch)
                .into_any_element()
        )
    }
}
