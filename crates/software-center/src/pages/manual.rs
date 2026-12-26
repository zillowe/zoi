//! The manual of a package.

use gpui_kit::assets::IconName;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, TestSupportExt as _, div, px
};

use crate::app::{Load, SoftwareCenter};
use crate::pages::{empty, loading, page_title};
use crate::theme;
use crate::widgets::{column, panel, pill, row, text};

/// The most pages that are listed.
const PAGES: usize = 300;

impl SoftwareCenter {
    /// The manual that is open.
    pub fn render_manual(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(manual) = &self.manual else {
            return loading("Looking for its manual…");
        };
        let name = self
            .software(&manual.source)
            .map_or_else(|| manual.source.clone(), |s| s.title.clone());
        let pages = match &manual.pages {
            Load::Loading => return loading("Looking for its manual…"),
            Load::Ready(pages) => pages,
            // Mostly that there is none.
            Load::Failed(error) => {
                return empty(IconName::FileText, "No manual", error, None);
            }
        };
        let choices: Vec<_> = pages
            .iter()
            .take(PAGES)
            .map(|page| {
                let to = page.clone();
                pill(
                    SharedString::from(format!("page-{page}")),
                    page.clone(),
                    *page == manual.page
                )
                .on_change(cx.listener(
                    move |this, _: &bool, _, cx| {
                        this.turn_page(to.clone(), cx);
                    }
                ))
            })
            .collect();
        let content = match &manual.text {
            Load::Loading => loading("Reading it…"),
            Load::Failed(error) => empty(
                IconName::FileText,
                "The page could not be shown",
                error,
                None
            ),
            Load::Ready(content) => panel()
                .id("manual-text")
                .p(px(20.))
                .overflow_x_scroll()
                .child(
                    text(
                        content.trim_end().to_string(),
                        13.,
                        theme::foreground()
                    )
                    .font_family(theme::mono())
                    .whitespace_nowrap()
                )
                .test_support()
                .into_any_element()
        };
        column()
            .child(page_title(&format!("Manual of {name}"), ""))
            .when(choices.len() > 1, |c| {
                c.child(
                    div()
                        .id("manual-pages")
                        .mb(px(16.))
                        .max_h(px(150.))
                        .overflow_y_scroll()
                        .child(row().flex_wrap().gap(px(7.)).children(choices))
                )
            })
            .child(content)
            .into_any_element()
    }
}
