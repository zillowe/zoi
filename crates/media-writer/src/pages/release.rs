//! Which release and edition of a distribution.

use gpui_kit::prelude::*;
use gpui_kit::{Context, px};
use jiff::civil::Date;
use napled::prelude::{
    AlertVariant, Badge, BadgeVariant, Button, Link, RadioGroup, RadioItem,
    Spinner
};
use zoi_media::release::{Offers, Release};

use crate::app::{Load, MediaWriter};
use crate::pace::size;
use crate::pages::Page;
use crate::pages::start::picture;
use crate::widgets::{
    alert, column, found, label, muted, notice, row, text, trouble
};
use crate::{theme, words};

/// The age in days from which on a release is said to be old.
const OLD: i32 = 120;

/// How long ago `days` days are.
fn ago(days: i32) -> String {
    match days {
        0 => "today".to_string(),
        1 => "yesterday".to_string(),
        days => format!("{days} days ago")
    }
}

/// What `release` is called: its version, if it has one besides its name.
#[must_use]
pub fn version_of(release: &Release) -> &str {
    if release.version.is_empty() {
        release.id.as_str()
    } else {
        &release.version
    }
}

/// When `release` was made, in words.
fn when(release: &Release, today: Date) -> String {
    match (release.date, release.age(today)) {
        (Some(date), Some(days)) => format!("{date} ({})", ago(days)),
        _ => release.id.to_string()
    }
}

/// The word for the channel of `release`, unless it is a stable one or its
/// version says it.
fn channel(release: &Release) -> Option<String> {
    let version = release.version.to_lowercase();
    if release.channel == "stable" || version.contains(&release.channel) {
        return None;
    }
    let mut letters = release.channel.chars();
    let first = letters.next()?.to_uppercase();
    Some(first.chain(letters).collect())
}

impl MediaWriter {
    /// Which release and edition of the chosen distribution.
    pub(super) fn release_page(&self, cx: &mut Context<Self>) -> Page {
        let Some(distribution) = self.chosen_distribution() else {
            return Page::new("Nothing to choose from", "");
        };
        let name = distribution.name.clone();
        let page = Page::new(name.clone(), distribution.description.clone())
            .button(Self::back_button(cx));
        match &self.offers {
            Load::Loading => page.with(
                row()
                    .gap(px(12.))
                    .py(px(20.))
                    .child(Spinner::new())
                    .child(muted("Looking for the newest release"))
            ),
            Load::Failed(error) => {
                let trouble_is = words::of_image(
                    error,
                    &name,
                    &distribution.signatures.signer
                );
                let page = page.with(trouble("trouble", &trouble_is));
                match trouble_is.again {
                    Some(again) => {
                        page.button(Button::new("again").label(again).on_click(
                            cx.listener(|this, _, _, cx| {
                                this.look_for_releases(cx);
                            })
                        ))
                    }
                    None => page
                }
            }
            Load::Ready(offers) => self.offers_page(page, offers, cx)
        }
    }

    /// `page` with what can be chosen of `offers`.
    fn offers_page(
        &self,
        page: Page,
        offers: &Offers,
        cx: &mut Context<Self>
    ) -> Page {
        let Some(release) = self.chosen_release() else {
            return page;
        };
        let today = self.options.today;
        let is_best = release.id == offers.best.id;
        let older = !offers.others.is_empty();
        let p = theme::palette();
        let mut page = page.with(
            row()
                .gap(px(14.))
                .children(self.chosen_distribution().map(|d| picture(d, 44.)))
                .child(
                    column()
                        .flex_1()
                        .child(
                            row()
                                .gap(px(8.))
                                .child(label(format!(
                                    "Version {}",
                                    version_of(release)
                                )))
                                .children(channel(release).map(|channel| {
                                    Badge::new(channel)
                                        .variant(BadgeVariant::Secondary)
                                }))
                        )
                        .child(muted(format!(
                            "{}: {}",
                            if is_best { "Newest release" } else { "Release" },
                            when(release, today)
                        )))
                )
                .when(older, |r| {
                    r.child(
                        Link::new(
                            "others",
                            if self.lists_others {
                                "Hide other versions"
                            } else {
                                "Other versions"
                            }
                        )
                        .on_click(cx.listener(
                            |this, _, _, cx| {
                                this.lists_others = !this.lists_others;
                                cx.notify();
                            }
                        ))
                    )
                })
        );
        if let Some(newer) = &self.newer {
            page = page.with(found(
                "older",
                alert(
                    "older",
                    "This is older than what you were offered before",
                    format!(
                        "The release {newer} is gone. It may have been taken \
                         back, or somebody wants you to use an old one."
                    ),
                    AlertVariant::Warning
                )
                .action(
                    Button::new("accept-older")
                        .outline()
                        .label("Use an older one")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.accept_older(cx);
                        }))
                )
            ));
        }
        if self.lists_others {
            page = page.with(self.others(offers, cx));
        }
        if release.age(today).is_some_and(|days| days > OLD) {
            page = page.with(notice(
                "old",
                "This release is some months old",
                "It still works. After you install it, there is a lot to \
                 update.",
                AlertVariant::Info
            ));
        }
        let Some(image) = self.chosen_image() else {
            return page.with(muted("This release has no image for a drive."));
        };
        let had = self.has_image();
        let bytes = image.size.map(size);
        page.with(self.editions(cx))
            .with(self.computers(cx))
            .with(
                column()
                    .gap(px(2.))
                    .child(
                        text(image.file.clone(), 13., p.muted_foreground)
                            .font_family(theme::mono())
                    )
                    .child(muted(match (bytes, had) {
                        (Some(bytes), true) => format!(
                            "{bytes}, downloaded before. Needs a USB drive of \
                             {} or more.",
                            size(image.min_drive)
                        ),
                        (Some(bytes), false) => format!(
                            "{bytes} to download. Needs a USB drive of {} or \
                             more.",
                            size(image.min_drive)
                        ),
                        (None, _) => format!(
                            "Needs a USB drive of {} or more.",
                            size(image.min_drive)
                        )
                    }))
            )
            .button(
                Button::new("get")
                    .label(if had { "Next" } else { "Download" })
                    .disabled(self.newer.is_some())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.get_image(cx);
                    }))
            )
    }

    /// All releases to choose from.
    fn others(
        &self,
        offers: &Offers,
        cx: &mut Context<Self>
    ) -> impl IntoElement + use<> {
        let ids: Vec<_> = offers.all().map(|r| r.id.clone()).collect();
        let selected =
            ids.iter().position(|id| Some(id) == self.release.as_ref());
        offers
            .all()
            .fold(RadioGroup::new("releases"), |group, release| {
                let mut name = version_of(release).to_string();
                if let Some(channel) = channel(release) {
                    name = format!("{name} {channel}");
                }
                group.item(
                    RadioItem::new(name)
                        .description(when(release, self.options.today))
                )
            })
            .aria_label("Version")
            .selected(selected)
            .on_change(cx.listener(move |this, at: &usize, _, cx| {
                if let Some(id) = ids.get(*at) {
                    this.choose_release(id.clone(), cx);
                }
            }))
    }

    /// The editions of the chosen release.
    fn editions(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let all = self.profiles();
        let ids: Vec<_> = all.iter().map(|(id, ..)| id.clone()).collect();
        let selected = ids.iter().position(|id| *id == self.profile);
        column().gap(px(8.)).child(label("Desktop")).child(
            all.into_iter()
                .fold(RadioGroup::new("profiles"), |group, (_, name, about)| {
                    let item = RadioItem::new(name);
                    group.item(if about.is_empty() {
                        item
                    } else {
                        item.description(about)
                    })
                })
                .cards()
                .aria_label("Desktop")
                .selected(selected)
                .on_change(cx.listener(move |this, at: &usize, _, cx| {
                    if let Some(id) = ids.get(*at) {
                        this.choose_profile(id.clone(), cx);
                    }
                }))
        )
    }

    /// The computers there are images for: a choice only where there is one.
    fn computers(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let all = self.archs();
        let ids: Vec<_> = all.iter().map(|(id, _)| id.clone()).collect();
        let selected = ids.iter().position(|id| *id == self.arch);
        let one = if let [(_, name)] = all.as_slice() {
            Some(name.clone())
        } else {
            None
        };
        column()
            .gap(px(8.))
            .child(label("Computer"))
            .map(|c| match one {
                Some(name) => c.child(muted(name)),
                None => c.child(
                    all.into_iter()
                        .fold(RadioGroup::new("archs"), |group, (_, name)| {
                            group.item(name)
                        })
                        .aria_label("Computer")
                        .selected(selected)
                        .on_change(cx.listener(
                            move |this, at: &usize, _, cx| {
                                if let Some(id) = ids.get(*at) {
                                    this.arch.clone_from(id);
                                    cx.notify();
                                }
                            }
                        ))
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::ago;

    #[test]
    fn days_are_said_shortly() {
        assert_eq!(ago(0), "today");
        assert_eq!(ago(1), "yesterday");
        assert_eq!(ago(3), "3 days ago");
    }
}
