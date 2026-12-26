//! Which drive.

use gpui_kit::assets::IconName;
use gpui_kit::prelude::*;
use gpui_kit::{Context, px};
use napled::prelude::{
    AlertVariant, Button, Empty, RadioGroup, RadioItem, Spinner, Switch
};
use zoi_media::drive::{Bus, Drive, is_large_or_external};

use crate::app::{Load, MediaWriter, Purpose};
use crate::pace::size;
use crate::pages::Page;
use crate::widgets::{muted, notice, row, trouble};
use crate::words;

/// The labels of what is on `drive`, as `"A" and "B"`.
#[must_use]
pub fn contents(drive: &Drive) -> Option<String> {
    let labels: Vec<_> = drive
        .contents
        .iter()
        .map(|label| format!("\"{label}\""))
        .collect();
    let (last, others) = labels.split_last()?;
    Some(if others.is_empty() {
        last.clone()
    } else {
        format!("{} and {last}", others.join(", "))
    })
}

impl MediaWriter {
    /// What is said about `drive` in the list.
    fn about(&self, drive: &Drive) -> String {
        let mut about = size(drive.identity.size);
        if !self.fits(drive) {
            about.push_str(", too small");
        }
        if let Some(contents) = contents(drive) {
            about.push_str(", holds ");
            about.push_str(&contents);
        }
        // Two of the same kind are told apart by this.
        about.push_str(", ");
        about.push_str(&drive.identity.path);
        about
    }

    /// Which drive.
    pub(super) fn drive_page(&self, cx: &mut Context<Self>) -> Page {
        let writes = self.purpose == Purpose::Write;
        let mut page = if writes {
            Page::new(
                "Choose the USB drive",
                format!(
                    "Everything on it will be deleted. It has to hold {}.",
                    size(self.needs())
                )
            )
        } else {
            Page::new(
                "Which drive do you want to make normal again?",
                "Everything on it will be deleted. Then you can use it for \
                 your files."
            )
        }
        .button(Self::back_button(cx));
        if !writes && self.needs_replug() {
            page = page.with(notice(
                "replug",
                "Unplug the drive and plug it in again",
                "It was ejected after it was written, and shows up here then.",
                AlertVariant::Info
            ));
        }
        match &self.drives {
            Load::Loading => page.with(
                row()
                    .gap(px(12.))
                    .py(px(20.))
                    .child(Spinner::new())
                    .child(muted("Looking for USB drives"))
            ),
            Load::Failed(error) => page
                .with(trouble("trouble", &words::of_drives(error)))
                .button(Button::new("again").label("Try again").on_click(
                    cx.listener(|this, _, _, cx| {
                        this.look_for_drives(cx);
                    })
                )),
            Load::Ready(_) => self.drives_page(page, cx)
        }
    }

    /// `page` with the drives to choose from.
    fn drives_page(&self, page: Page, cx: &mut Context<Self>) -> Page {
        let choices = self.choices();
        let mut page = if self.drive_gone {
            page.with(notice(
                "gone",
                "The drive you chose is gone",
                "Plug it in again, or choose another one.",
                AlertVariant::Warning
            ))
        } else {
            page
        };
        page = if choices.drives.is_empty() {
            page.with(
                Empty::new("Plug in a USB drive")
                    .icon(IconName::Usb)
                    .description("It shows up here by itself.")
            )
        } else {
            page.with(self.list(&choices.drives, cx))
        };
        for name in choices.read_only {
            page = page.with(notice(
                format!("read-only-{name}"),
                format!("{name} is write protected"),
                "Look for a small switch on it.",
                AlertVariant::Info
            ));
        }
        if self.all_drives || choices.hidden > 0 {
            page = page.with(
                Switch::new("all-drives")
                    .label("Show large and external hard drives")
                    .checked(self.all_drives)
                    .on_change(cx.listener(|this, on: &bool, _, cx| {
                        this.show_all_drives(*on, cx);
                    }))
            );
        }
        page.button(
            Button::new("write")
                .label(if self.purpose == Purpose::Write {
                    "Write"
                } else {
                    "Erase"
                })
                .disabled(self.drive.is_none())
                .on_click(cx.listener(|this, _, _, cx| {
                    this.ask_to_erase(cx);
                }))
        )
    }

    /// The `drives` to choose from. None is chosen at first, also when there
    /// is only one.
    fn list(
        &self,
        drives: &[Drive],
        cx: &mut Context<Self>
    ) -> impl IntoElement + use<> {
        drives
            .iter()
            .fold(RadioGroup::new("drives"), |group, drive| {
                let icon = if drive.identity.bus == Bus::Card {
                    IconName::MemoryStick
                } else if is_large_or_external(drive) {
                    IconName::HardDrive
                } else {
                    IconName::Usb
                };
                group.item(
                    RadioItem::new(drive.identity.name())
                        .icon(icon)
                        .description(self.about(drive))
                        .disabled(!self.fits(drive))
                )
            })
            .cards()
            .aria_label("USB drives")
            .selected(
                drives
                    .iter()
                    .position(|d| Some(&d.identity) == self.drive.as_ref())
            )
            .on_change(cx.listener(|this, at: &usize, _, cx| {
                this.choose_drive(*at, cx);
            }))
    }
}
