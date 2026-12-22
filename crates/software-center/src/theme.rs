//! The look: Napled's, which is Zillowe's, light and dark as on its website.
//!
//! The colours and fonts of the theme that is on are kept here as well, for
//! what is drawn by functions that have no `cx`.

use std::cell::{Cell, RefCell};

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::{App, FontWeight, Hsla, Pixels, SharedString, px};
use napled::{ActiveNapled as _, Napled, Palette, ThemeMode};

thread_local! {
    /// Whether the dark theme is on.
    static DARK: Cell<bool> = const { Cell::new(true) };
    /// The colours of the theme that is on.
    static PALETTE: Cell<Palette> = Cell::new(Palette::dark());
    /// The font of headings, when there is one, and that of commands.
    static FONTS: RefCell<(Option<SharedString>, SharedString)> =
        const { RefCell::new((None, SharedString::new_static("monospace"))) };
}

/// Sets Napled up, and turns the dark theme on or off.
pub fn install(dark: bool, cx: &mut App) {
    napled::init(cx);
    set_dark(dark, cx);
}

/// Turns the dark theme on or off.
pub fn set_dark(dark: bool, cx: &mut App) {
    let mode = if dark {
        ThemeMode::Dark
    } else {
        ThemeMode::Light
    };
    Napled::set_mode(mode, cx);
    DARK.set(dark);
    PALETTE.set(*cx.palette());
    let display = Napled::global(cx).fonts.display.clone();
    let mono = cx.theme().mono_font_family.clone();
    FONTS.set((display, mono));
}

/// Whether the dark theme is on.
pub fn is_dark() -> bool {
    DARK.get()
}

/// The colours of the theme that is on.
pub fn palette() -> Palette {
    PALETTE.get()
}

/// `color` at `alpha` opacity.
pub fn alpha(mut color: Hsla, alpha: f32) -> Hsla {
    color.a = alpha;
    color
}

/// Black on light, white on dark, at `opacity`: for hairlines and hovers.
pub fn ink(opacity: f32) -> Hsla {
    if is_dark() {
        gpui_kit::white().opacity(opacity)
    } else {
        gpui_kit::black().opacity(opacity)
    }
}

/// The primary colour.
pub fn primary() -> Hsla {
    palette().primary
}

/// Text on the primary colour.
pub fn on_primary() -> Hsla {
    palette().primary_foreground
}

/// A tint of the primary colour.
pub fn tint(opacity: f32) -> Hsla {
    alpha(primary(), opacity)
}

/// The text of the featured card, in the light or the dark theme.
pub fn hero_text(dark: bool) -> Hsla {
    if dark {
        Palette::dark().foreground
    } else {
        Palette::light().foreground
    }
}

/// What a dialog covers.
pub fn backdrop() -> Hsla {
    palette().overlay
}

/// The window.
pub fn background() -> Hsla {
    palette().background
}

/// Text.
pub fn foreground() -> Hsla {
    palette().foreground
}

/// Headings.
pub fn strong() -> Hsla {
    palette().accent_foreground
}

/// Cards, lists and the sidebar.
pub fn card() -> Hsla {
    palette().card
}

/// Dialogs.
pub fn popover() -> Hsla {
    palette().popover
}

/// Text on wells, and choices not made.
pub fn secondary_foreground() -> Hsla {
    palette().secondary_foreground
}

/// Text beside a heading.
pub fn muted_foreground() -> Hsla {
    palette().muted_foreground
}

/// Borders.
pub fn border() -> Hsla {
    palette().border
}

/// Links, and text on a tint of the primary colour.
pub fn link() -> Hsla {
    palette().primary_text
}

/// Good news.
pub fn success() -> Hsla {
    palette().success_text
}

/// A warning's text.
pub fn warning_text() -> Hsla {
    palette().warning_text
}

/// An error's text.
pub fn error_text() -> Hsla {
    palette().destructive_text
}

/// A command's background.
pub fn code() -> Hsla {
    palette().muted
}

/// The ring of a choice not made.
pub fn ring_off() -> Hsla {
    muted_foreground().opacity(0.6)
}

/// The corner radius of controls.
pub fn radius() -> Pixels {
    px(8.)
}

/// The weight of names and buttons.
pub fn medium() -> FontWeight {
    FontWeight::MEDIUM
}

/// The weight of headings.
pub fn semibold() -> FontWeight {
    FontWeight::SEMIBOLD
}

/// The typeface of headings, when Zillowe's is installed.
pub fn display() -> Option<SharedString> {
    FONTS.with_borrow(|(display, _)| display.clone())
}

/// The typeface of commands.
pub fn mono() -> SharedString {
    FONTS.with_borrow(|(_, mono)| mono.clone())
}
