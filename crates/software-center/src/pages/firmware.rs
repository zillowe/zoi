//! Newer firmware on the Updates page: which devices have some, and what is
//! read before it is installed.

use gpui_kit::assets::IconName;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, InteractiveElement, IntoElement, ParentElement, Role,
    SharedString, Styled, TestSupportExt as _, div, px
};

use crate::app::{Dialog, SoftwareCenter};
use crate::firmware::{self, Finish, Found, MEANWHILE, Offer};
use crate::model::Action;
use crate::pages::dialogs::{buttons, sheet};
use crate::pages::flatpak::{grave, told};
use crate::pages::setup::setting;
use crate::theme;
use crate::widgets::{
    Look, button, column, heading, icon, link, list, notice, row, scrolling,
    size, text
};

/// What the window knows of firmware.
#[derive(Debug, Default)]
pub struct Firmware {
    /// What fwupd said last.
    pub found: Found,
    /// What finishes what was installed from this window.
    finish: Option<Finish>,
    /// Whether fwupd is being asked.
    asking: bool,
    /// Whether its lists were renewed since the user asked for that.
    renewed: bool,
    /// How often it was asked: only the last counts.
    round: usize
}

/// The versions of `offer`, as far as they are known.
fn versions(offer: &Offer) -> String {
    if offer.from.is_empty() {
        format!("Version {}", offer.to)
    } else {
        format!("From version {} to {}", offer.from, offer.to)
    }
}

/// What the row of `offer` says.
fn in_short(offer: &Offer) -> String {
    let mut parts = vec![versions(offer)];
    if !offer.fixes.is_empty() {
        parts.push("Fixes known security problems".to_string());
    }
    if let Some(why) = &offer.blocked {
        parts.push(format!("Not now: {}", why.trim_end_matches('.')));
    } else {
        if offer.charger {
            parts.push("Needs the charger".to_string());
        }
        match offer.finish {
            Some(Finish::Restart) => {
                parts.push("Needs a restart".to_string());
            }
            Some(Finish::ShutDown) => {
                parts.push("Needs the computer shut down".to_string());
            }
            None => {}
        }
    }
    format!("{}.", parts.join(". "))
}

/// Who `offer` is from, its versions, and how much and how long it is.
fn in_full(offer: &Offer) -> String {
    let mut parts = Vec::new();
    if !offer.vendor.is_empty() {
        parts.push(offer.vendor.clone());
    }
    parts.push(versions(offer));
    if offer.bytes > 0 {
        parts.push(format!("{} to download", size(offer.bytes)));
    }
    if offer.seconds > 0 {
        parts.push(match offer.seconds.div_ceil(60) {
            1 => "Takes about a minute".to_string(),
            minutes => format!("Takes about {minutes} minutes")
        });
    }
    format!("{}.", parts.join(". "))
}

impl SoftwareCenter {
    /// Whether newer firmware is being installed, for the device `id` or for
    /// any.
    fn updates_firmware(&self, id: Option<&str>) -> bool {
        self.jobs.iter().any(|job| {
            matches!(&job.action, Action::Firmware(order)
                if id.is_none_or(|id| order.id == id))
        })
    }

    /// Has fwupd's lists renewed the next time it is asked.
    pub(crate) fn renew_firmware(&mut self) {
        self.firmware.renewed = false;
    }

    /// Asks fwupd what there is, when its lists are to be renewed, or in any
    /// case with `now`: much can have changed, such as the charger. It is
    /// asked again once the lists were renewed, which can take a while.
    pub(crate) fn look_at_firmware(
        &mut self,
        now: bool,
        cx: &mut Context<Self>
    ) {
        let renew = !self.firmware.renewed;
        let wanted = renew || (now && !self.firmware.asking);
        if !self.options.live || !wanted || self.updates_firmware(None) {
            return;
        }
        self.firmware.renewed = true;
        self.firmware.asking = true;
        self.firmware.round += 1;
        let round = self.firmware.round;
        cx.notify();
        cx.spawn(async move |this, cx| {
            for renews in [false, true] {
                if renews && !renew {
                    return;
                }
                let found = cx
                    .background_spawn(async move { firmware::read(renews) })
                    .await;
                let goes_on = this.update(cx, |this, cx| {
                    if this.firmware.round != round {
                        return false;
                    }
                    this.firmware.asking = renew && !renews;
                    this.learn_firmware(found, cx);
                    true
                });
                if !goes_on.unwrap_or_default() {
                    return;
                }
            }
        })
        .detach();
    }

    /// Takes in what fwupd has.
    pub fn learn_firmware(&mut self, found: Found, cx: &mut Context<Self>) {
        self.firmware.found = found;
        let is_gone = matches!(&self.dialog, Some(Dialog::Firmware(id))
            if self.firmware.found.offer(id).is_none());
        if is_gone {
            self.close_dialog(cx);
        }
        cx.notify();
    }

    /// Notes that firmware was installed, up to what `finish` says.
    pub(crate) fn note_firmware(&mut self, finish: Option<Finish>) {
        self.firmware.finish = self.firmware.finish.max(finish);
    }

    /// What finishes the firmware that was installed, if anything has to.
    pub(super) fn render_firmware_finish(&self) -> Option<AnyElement> {
        let finish = self.firmware.finish.max(self.firmware.found.finish)?;
        Some(
            div()
                .id("firmware-finish")
                .child(notice(
                    "firmware-finish-notice",
                    IconName::Power,
                    finish.line(),
                    format!("You choose when. {MEANWHILE}"),
                    true
                ))
                .test_support()
                .into_any_element()
        )
    }

    /// The devices with newer firmware. Each is asked about by itself.
    pub(super) fn render_firmware_offers(
        &self,
        cx: &mut Context<Self>
    ) -> Option<AnyElement> {
        let offers = &self.firmware.found.offers;
        if offers.is_empty() {
            return None;
        }
        let rows = offers
            .iter()
            .map(|offer| {
                let id = offer.id.clone();
                let busy = self.updates_firmware(Some(&id));
                let look = button(
                    SharedString::from(format!("firmware-{id}")),
                    if busy { "Working…" } else { "Look at it" },
                    Look::Open
                )
                .aria_label(format!("Newer firmware of {}", offer.title))
                .disabled(busy)
                .on_click(cx.listener(
                    move |this, _, window, cx| {
                        this.open_dialog(
                            Dialog::Firmware(id.clone()),
                            window,
                            cx
                        );
                    }
                ));
                setting(&offer.title, &in_short(offer), look.into_any_element())
            })
            .collect();
        Some(
            column()
                .id("firmware")
                .gap(px(9.))
                .child(
                    row()
                        .gap(px(9.))
                        .px(px(2.))
                        .child(icon(IconName::Cpu, 16., theme::strong()))
                        .child(
                            text("Firmware", 15., theme::strong())
                                .font_weight(theme::medium())
                        )
                        .child(text(
                            "Software inside the computer and its devices. \
                             Installed one by one",
                            13.5,
                            theme::muted_foreground()
                        ))
                )
                .child(list(rows))
                .test_support()
                .into_any_element()
        )
    }

    /// What there is to know before the newer firmware of the device `id` is
    /// installed.
    pub(super) fn render_firmware_question(
        &self,
        id: &str,
        cx: &mut Context<Self>
    ) -> Option<AnyElement> {
        let offer = self.firmware.found.offer(id)?;
        let title = format!("Update the firmware of {}?", offer.title);
        let mut news = Vec::new();
        if !offer.fixes.is_empty() {
            news.push(format!(
                "Fixes known security problems: {}.",
                offer.fixes.join(", ")
            ));
        }
        news.push(if offer.news.is_empty() {
            "Its maker does not say what is new.".to_string()
        } else {
            offer.news.clone()
        });
        let news = news.into_iter().map(|part| {
            text(part, 14., theme::foreground())
                .pb(px(8.))
                .into_any_element()
        });
        let url = Some(offer.details.clone())
            .filter(|url| url.starts_with("https://"));
        let confirm = if offer.blocked.is_some() {
            let asking = self.firmware.asking;
            button(
                "look-again",
                if asking { "Checking…" } else { "Check again" },
                Look::Primary
            )
            .disabled(asking)
            .on_click(cx.listener(|this, _, _, cx| {
                this.look_at_firmware(true, cx);
            }))
        } else {
            let order = offer.order();
            button("confirm", "Install", Look::Primary).on_click(cx.listener(
                move |this, _, _, cx| {
                    this.start(Action::Firmware(order.clone()), cx);
                }
            ))
        };
        Some(
            sheet(600.)
                .id("firmware-question")
                .role(Role::AlertDialog)
                .aria_label(SharedString::from(title.clone()))
                .child(heading(title, 19.))
                .child(
                    text(in_full(offer), 14.5, theme::muted_foreground())
                        .mt(px(8.))
                        .mb(px(12.))
                )
                .children(offer.blocked.clone().map(|why| {
                    div().mb(px(12.)).child(notice(
                        "firmware-blocked",
                        IconName::TriangleAlert,
                        "It cannot be installed now",
                        why,
                        true
                    ))
                }))
                .child(scrolling("firmware-news", 150.).children(news))
                .children(url.map(|url| {
                    row().mt(px(4.)).child(
                        link("firmware-more", "More about it")
                            .on_click(move |_, _, cx| cx.open_url(&url))
                    )
                }))
                .child(
                    scrolling("firmware-warnings", 260.).children(
                        offer
                            .grave
                            .iter()
                            .map(|line| grave(line.clone()))
                            .chain(offer.notes.iter().map(|line| {
                                told(IconName::Check, false, line.clone())
                            }))
                            .map(IntoElement::into_any_element)
                    )
                )
                .child(
                    buttons()
                        .mt(px(18.))
                        .child(
                            button("cancel", "Cancel", Look::Plain).on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.close_dialog(cx);
                                })
                            )
                        )
                        .child(confirm)
                )
                .test_support()
                .into_any_element()
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_row_says_what_it_takes() {
        let mut offer = Offer {
            title: "System Firmware".to_string(),
            from: "1.2.3".to_string(),
            to: "1.4.0".to_string(),
            charger: true,
            finish: Some(Finish::Restart),
            ..Offer::default()
        };
        assert_eq!(
            in_short(&offer),
            "From version 1.2.3 to 1.4.0. Needs the charger. Needs a restart."
        );
        offer.blocked = Some("The power has to be plugged in.".to_string());
        assert_eq!(
            in_short(&offer),
            "From version 1.2.3 to 1.4.0. Not now: The power has to be \
             plugged in."
        );
        offer.bytes = 12_000_000;
        offer.seconds = 90;
        offer.vendor = "Example".to_string();
        assert_eq!(
            in_full(&offer),
            "Example. From version 1.2.3 to 1.4.0. 12 MB to download. Takes \
             about 2 minutes."
        );
    }
}
