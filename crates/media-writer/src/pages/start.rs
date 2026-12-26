//! The first page: what to put on the drive.

use std::path::Path;
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, Image, ImageFormat, IntoElement, ObjectFit, img, px
};
use napled::prelude::{Button, IconWell, Item, ItemVariant, Link, Size};
use zoi_media::distribution::Distribution;
use zoi_media::logo;

use crate::app::{MediaWriter, Purpose};
use crate::pages::Page;
use crate::widgets::{icon, muted, row, trouble};
use crate::{theme, words};

/// The logo of `distribution` for the theme that is on.
fn logo_of(distribution: &Distribution) -> Option<Arc<Image>> {
    let name = distribution
        .logo_dark
        .as_ref()
        .filter(|_| theme::is_dark())
        .unwrap_or(&distribution.logo);
    let format = if Path::new(name).extension().is_some_and(|e| e == "svg") {
        ImageFormat::Svg
    } else {
        ImageFormat::Png
    };
    Some(Arc::new(Image::from_bytes(format, logo(name)?.to_vec())))
}

/// The logo of `distribution`, or a disc.
pub fn picture(distribution: &Distribution, size: f32) -> AnyElement {
    match logo_of(distribution) {
        Some(logo) => img(logo)
            .size(px(size))
            .flex_shrink_0()
            .object_fit(ObjectFit::Contain)
            .into_any_element(),
        None => IconWell::new(IconName::Disc3)
            .size(px(size))
            .into_any_element()
    }
}

/// The arrow at the end of a row that leads somewhere.
fn arrow() -> impl IntoElement {
    icon(
        IconName::ChevronRight,
        18.,
        theme::palette().muted_foreground
    )
}

impl MediaWriter {
    /// The first page.
    pub(super) fn start_page(&self, cx: &mut Context<Self>) -> Page {
        let distributions: Vec<_> = self
            .options
            .sources
            .iter()
            .enumerate()
            .map(|(at, source)| {
                let distribution = &source.distribution;
                Item::new(
                    format!("distribution-{}", distribution.id),
                    distribution.name.clone()
                )
                .variant(ItemVariant::Muted)
                .size(Size::Lg)
                .media(picture(distribution, 44.))
                .description(distribution.description.clone())
                .action(arrow())
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.choose_distribution(at, cx);
                }))
                .into_any_element()
            })
            .collect();
        let mut page = Page::new(
            "What do you want to put on the USB drive?",
            "A computer can then start from the drive, to try a system or to \
             install it."
        );
        page.body.extend(distributions);
        let page = page.with(
            Item::new("own-file", "An ISO file on this computer")
                .variant(ItemVariant::Muted)
                .size(Size::Lg)
                .media(IconWell::new(IconName::FileDown).size(px(44.)))
                .description("Choose it, or drop it here.")
                .action(arrow())
                .on_click(cx.listener(|this, _, _, cx| this.ask_for_file(cx)))
        );
        let page = match &self.no_file_window {
            Some(why) => page
                .with(trouble("no-file-window", &words::of_file_window(why))),
            None => page
        };
        page.with(
            row()
                .pt(px(8.))
                .gap(px(6.))
                .child(muted("Done with a drive that you wrote?"))
                .child(
                    Link::new("restore", "Make it a normal drive again")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.ejected = None;
                            this.choose_drive_for(Purpose::Restore, cx);
                        }))
                )
        )
    }

    /// A button that says `label` and goes to the first page.
    pub(super) fn restart_button(
        label: &'static str,
        cx: &mut Context<Self>
    ) -> Button {
        Button::new("restart")
            .outline()
            .label(label)
            .on_click(cx.listener(|this, _, _, cx| this.restart(cx)))
    }
}
