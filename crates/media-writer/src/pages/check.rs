//! Getting an image, and what was found out about it.

use gpui_kit::prelude::*;
use gpui_kit::{Context, px};
use napled::prelude::{AlertVariant, Button, Progress};
use zoi_media::job::Step;
use zoi_media::own_file::{OwnFile, Verdict};
use zoi_media::{Fallback, SignedBy};

use crate::app::{
    Checked, Load, MediaWriter, NoImage, Purpose, Subject, step_name
};
use crate::pace::{left, percent, size};
use crate::pages::Page;
use crate::widgets::{checksum, column, good, muted, notice, trouble};
use crate::words::{self, Trouble};

/// What is said of a good signature of `signer`, and a notice when it is only
/// the older kind.
fn signature(page: Page, signed_by: SignedBy, signer: &str) -> Page {
    match signed_by {
        SignedBy::PostQuantum => page.with(good(
            "signed",
            format!("Signed by {signer} (post-quantum signature)")
        )),
        SignedBy::Pgp(None) => {
            page.with(good("signed", format!("Signed by {signer}")))
        }
        SignedBy::Pgp(Some(why)) => page
            .with(good(
                "signed",
                format!("Signed by {signer} (PGP signature)")
            ))
            .with(notice(
                "fallback",
                "Signed with the older kind of signature",
                match why {
                    Fallback::Missing => {
                        "The newer, post-quantum signature is missing from \
                         this release. The older one (PGP) is good."
                    }
                    Fallback::CannotCheck => {
                        "The newer, post-quantum signature cannot be checked \
                         by this version of the app. The older one (PGP) is \
                         good."
                    }
                },
                AlertVariant::Warning
            ))
    }
}

/// What is said of a file that is no image.
fn other_file() -> Trouble {
    Trouble {
        title: "This is not an image for a USB drive".to_string(),
        text: "Choose an ISO or IMG file. If it is packed (.xz, .zst, .gz or \
               .zip), unpack it first."
            .to_string(),
        again: None,
        detail: None
    }
}

impl MediaWriter {
    /// The name of the file or release that is got.
    #[must_use]
    pub fn subject_name(&self) -> String {
        match &self.subject {
            Some(Subject::Release { image, .. }) => image.file.clone(),
            Some(Subject::Own(path)) => path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default(),
            None => String::new()
        }
    }

    /// Who signs the releases of the chosen distribution.
    fn signer(&self) -> String {
        self.chosen_distribution()
            .map(|d| d.signatures.signer.clone())
            .unwrap_or_default()
    }

    /// Getting and checking the image.
    pub(super) fn check_page(&self, cx: &mut Context<Self>) -> Page {
        match &self.checked {
            Load::Loading => self.getting_page(cx),
            Load::Failed(why) => self.no_image_page(why, cx),
            Load::Ready(checked) => self.checked_page(checked, cx)
        }
    }

    /// The image is being got or checked.
    fn getting_page(&self, cx: &mut Context<Self>) -> Page {
        let progress = self.pace.progress();
        let title = match (&self.subject, progress.step) {
            (Some(Subject::Own(_)), _) => "Checking the file",
            (_, Step::Checking) => "Checking the download",
            _ => "Downloading"
        };
        let about = if progress.total == 0 {
            step_name(progress.step).to_string()
        } else {
            let so_far =
                format!("{} of {}", size(progress.done), size(progress.total));
            match self.pace.left() {
                Some(time) => format!("{so_far}, {}", left(time)),
                None => so_far
            }
        };
        let bar = Progress::new("progress").label(step_name(progress.step));
        let page = Page::new(title, self.subject_name()).with(
            column()
                .gap(px(8.))
                .child(match percent(progress) {
                    Some(percent) => bar.value(f32::from(percent)).show_value(),
                    None => bar
                })
                .child(muted(about))
        );
        let page = match &self.subject {
            Some(Subject::Release { signed_by, .. }) => {
                signature(page, *signed_by, &self.signer())
            }
            _ => page
        };
        page.button(
            Button::new("cancel")
                .outline()
                .label("Cancel")
                .on_click(cx.listener(|this, _, _, cx| this.back(cx)))
        )
    }

    /// The image cannot be had.
    fn no_image_page(&self, why: &NoImage, cx: &mut Context<Self>) -> Page {
        let (name, signer) = self
            .chosen_distribution()
            .map_or_else(Default::default, |d| {
                (d.name.clone(), d.signatures.signer.clone())
            });
        let trouble_is = match why {
            NoImage::Error(error) => words::of_image(error, &name, &signer),
            NoImage::OtherFile => other_file()
        };
        let page = Page::new("This did not work", self.subject_name())
            .with(trouble("trouble", &trouble_is))
            .button(Self::back_button(cx));
        match trouble_is.again {
            Some(again) => page.button(
                Button::new("again")
                    .label(again)
                    .on_click(cx.listener(|this, _, _, cx| this.check(cx)))
            ),
            None => page
        }
    }

    /// The image is here, and what was found out about it.
    fn checked_page(&self, checked: &Checked, cx: &mut Context<Self>) -> Page {
        let line = format!("{}, {}", self.subject_name(), size(checked.size));
        let mut next = "Next";
        let page = match (&checked.own, &self.subject) {
            (Some(own), _) => {
                if !matches!(own.verdict, Verdict::Known { .. }) {
                    next = "Use it anyway";
                }
                self.verdict_page(own, line)
            }
            (None, Some(Subject::Release { signed_by, .. })) => signature(
                Page::new("The image is ready", line)
                    .with(good("checksum", "Checksum matches")),
                *signed_by,
                &self.signer()
            ),
            (None, _) => Page::new("The image is ready", line)
        };
        page.button(Self::back_button(cx)).button(
            Button::new("next").label(next).on_click(cx.listener(
                |this, _, _, cx| {
                    this.choose_drive_for(Purpose::Write, cx);
                }
            ))
        )
    }

    /// What is known of the user's own file.
    fn verdict_page(&self, own: &OwnFile, line: String) -> Page {
        let sums = |page: Page| {
            page.with(
                column()
                    .gap(px(10.))
                    .child(checksum("SHA-256", &own.digests.sha256))
                    .child(checksum("SHA-512", &own.digests.sha512))
            )
        };
        let page = match &own.verdict {
            Verdict::Known {
                distribution,
                release,
                profile,
                signed_by
            } => {
                let signer = self
                    .options
                    .sources
                    .iter()
                    .map(|source| &source.distribution)
                    .find(|d| d.name == *distribution)
                    .map(|d| d.signatures.signer.clone())
                    .unwrap_or_default();
                let edition = profile
                    .as_ref()
                    .map(|profile| format!(", {profile}"))
                    .unwrap_or_default();
                signature(
                    Page::new("The file is good", line).with(good(
                        "known",
                        format!("This is {distribution} {release}{edition}")
                    )),
                    *signed_by,
                    &signer
                )
            }
            Verdict::Pretends { distribution } => {
                sums(Page::new("Be careful with this file", line).with(notice(
                    "pretends",
                    format!("This is no known release of {distribution}"),
                    format!(
                        "It calls itself {distribution}, but it is in none of \
                         its signed lists. It may be damaged, changed or very \
                         old."
                    ),
                    AlertVariant::Warning
                )))
            }
            Verdict::Unknown => {
                sums(Page::new("This file was not checked", line).with(notice(
                    "unknown",
                    "We do not know who made it",
                    "Compare one of these checksums with the one on the \
                     website of its makers.",
                    AlertVariant::Info
                )))
            }
            Verdict::NotCompared(error) => {
                sums(Page::new("This file was not checked", line).with(notice(
                    "not-compared",
                    "The lists of known releases could not be read",
                    format!(
                        "Compare one of these checksums with the one on the \
                         website of its makers. ({error})"
                    ),
                    AlertVariant::Warning
                )))
            }
        };
        if own.looks.disk {
            return page;
        }
        page.with(notice(
            "no-disk",
            "A computer may not start from it",
            "This image is made for discs, not for USB drives.",
            AlertVariant::Warning
        ))
    }
}
