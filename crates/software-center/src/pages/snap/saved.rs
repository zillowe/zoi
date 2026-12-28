//! The copies that Snap keeps of the settings and files of snaps: the list
//! of them, restoring one and deleting one.

use gpui_kit::assets::IconName;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, InteractiveElement, IntoElement, ParentElement, Role,
    SharedString, Styled, TestSupportExt as _, px
};

use super::quiet;
use crate::app::{Dialog, SoftwareCenter};
use crate::pages::dialogs::sheet;
use crate::pages::flatpak::{grave, group, told};
use crate::pages::history::said;
use crate::pages::setup::setting;
use crate::snap::{self, Order, Saved};
use crate::theme;
use crate::widgets::{Look, button, column, heading, row, size, text};

/// When `copy` was made, for the start of a line.
fn made(copy: &Saved) -> String {
    copy.made.map_or_else(|| "Some time ago".to_string(), said)
}

impl SoftwareCenter {
    /// The name people know the snap `name` by, as far as that is known.
    fn title_of_snap<'a>(&'a self, name: &'a str) -> &'a str {
        self.snaps
            .installed()
            .iter()
            .find(|snap| snap.name == name)
            .map_or(name, |snap| &snap.title)
    }

    /// The copies there are, those of the snap `of` alone if that is given.
    /// Nothing where there are none.
    pub(super) fn render_saved(
        &self,
        of: Option<&str>,
        cx: &mut Context<Self>
    ) -> Option<AnyElement> {
        /// The heading.
        const TITLE: &str = "Saved copies";
        let Some(saved) = &self.snaps.known.as_ref()?.saved else {
            return Some(
                column()
                    .gap(px(10.))
                    .child(group(TITLE, "", Vec::new()))
                    .child(quiet("Snap did not say which there are."))
                    .into_any_element()
            );
        };
        let rows: Vec<AnyElement> = saved
            .iter()
            .filter(|copy| of.is_none_or(|name| copy.name == name))
            .map(|copy| self.saved_row(copy, cx))
            .collect();
        (!rows.is_empty()).then(|| {
            group(
                TITLE,
                "Of the settings and files that snaps keep. Snap makes one \
                 when a snap is removed, and usually deletes it after 31 days.",
                rows
            )
        })
    }

    /// The row of `copy`.
    fn saved_row(&self, copy: &Saved, cx: &mut Context<Self>) -> AnyElement {
        let is_here = self
            .snaps
            .installed()
            .iter()
            .any(|snap| snap.name == copy.name);
        let title =
            format!("{} {}", self.title_of_snap(&copy.name), copy.version);
        let mut says = vec![format!("{}, {}.", made(copy), size(copy.size))];
        if copy.removed {
            says.push("Made when it was removed.".to_string());
        }
        if copy.broken {
            says.push("It is damaged, so it cannot be restored.".to_string());
        } else if !is_here {
            // snapd would put it where the next version does not look.
            says.push("Install the snap to restore it.".to_string());
        }
        let busy = self.is_busy(&snap::source_of(&copy.name));
        let act = |id: &str, label: &'static str, order: Order| {
            let dialog = Dialog::Snap {
                source: snap::source_of(&copy.name),
                order
            };
            button(
                SharedString::from(format!("{id}-{}-{}", copy.set, copy.name)),
                label,
                Look::Open
            )
            .aria_label(format!("{label} the copy of {title}"))
            .disabled(busy)
            .on_click(cx.listener(move |this, _, window, cx| {
                this.open_dialog(dialog.clone(), window, cx);
            }))
        };
        let restore = (is_here && !copy.broken).then(|| {
            act(
                "saved-restore",
                "Restore",
                Order::Restore { copy: copy.clone() }
            )
        });
        let delete = act(
            "saved-delete",
            "Delete",
            Order::Forget { copy: copy.clone() }
        );
        setting(
            &title,
            &says.join(" "),
            row()
                .gap(px(8.))
                .flex_shrink_0()
                .children(restore)
                .child(delete)
                .into_any_element()
        )
    }

    /// The question whether to restore the copy that `order` is about, or to
    /// delete it.
    pub(super) fn render_saved_question(
        &self,
        order: &Order,
        cx: &mut Context<Self>
    ) -> Option<AnyElement> {
        let (copy, restores) = match order {
            Order::Restore { copy } => (copy, true),
            Order::Forget { copy } => (copy, false),
            _ => return None
        };
        let name = self.title_of_snap(&copy.name);
        let (title, yes, look) = if restores {
            (
                format!("Restore the copy of {name}?"),
                "Restore",
                Look::Primary
            )
        } else {
            (
                format!("Delete the copy of {name}?"),
                "Delete",
                Look::Danger
            )
        };
        let facts = if restores {
            vec![
                grave(
                    "It takes the place of the settings and files that Snap \
                     keeps for it now, for everyone on this PC. What was \
                     saved there since the copy was made is lost"
                        .to_string()
                ),
                told(
                    IconName::Info,
                    false,
                    "Close the application first. Files in other places, such \
                     as your documents, stay as they are"
                        .to_string()
                ),
                told(IconName::Info, false, "The copy is kept".to_string()),
            ]
        } else {
            vec![grave(
                "Nothing can bring it back. What is installed stays as it is"
                    .to_string()
            )]
        };
        Some(
            sheet(490.)
                .id("question")
                .role(Role::AlertDialog)
                .aria_label(SharedString::from(title.clone()))
                .child(heading(title, 19.))
                .child(
                    text(
                        format!(
                            "{}, of version {}, {}.",
                            made(copy),
                            copy.version,
                            size(copy.size)
                        ),
                        14.5,
                        theme::muted_foreground()
                    )
                    .mt(px(8.))
                    .mb(px(6.))
                )
                .children(facts)
                .child(Self::render_command(order.command_line(), cx))
                .child(Self::render_go_on(yes, look, false, cx))
                .test_support()
                .into_any_element()
        )
    }
}
