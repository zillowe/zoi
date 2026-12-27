//! The look: Napled's, which is Zillowe's: light, dark, and Night,
//! which is dark on pure black.
//!
//! The colours of the theme that is on are kept here as well, for what is
//! drawn by functions that have no `cx`.

use std::cell::{Cell, RefCell};

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::{App, SharedString};
use napled::{ActiveNapled as _, Napled, Palette, ThemeMode};

thread_local! {
    /// The colours of the theme that is on.
    static PALETTE: Cell<Palette> = Cell::new(Palette::dark());
    /// The font of headings, when there is one, and that of checksums.
    static FONTS: RefCell<(Option<SharedString>, SharedString)> =
        const { RefCell::new((None, SharedString::new_static("monospace"))) };
}

/// Sets Napled up, and turns the theme `mode` on.
pub fn install(mode: ThemeMode, cx: &mut App) {
    napled::init(cx);
    set_mode(mode, cx);
}

/// Turns the theme `mode` on.
pub fn set_mode(mode: ThemeMode, cx: &mut App) {
    Napled::set_mode(mode, cx);
    PALETTE.set(*cx.palette());
    let display = Napled::global(cx).fonts.display.clone();
    let mono = cx.theme().mono_font_family.clone();
    FONTS.set((display, mono));
}

/// The colours of the theme that is on.
pub fn palette() -> Palette {
    PALETTE.get()
}

/// The typeface of headings, when Zillowe's is installed.
pub fn display() -> Option<SharedString> {
    FONTS.with_borrow(|(display, _)| display.clone())
}

/// The typeface of checksums.
pub fn mono() -> SharedString {
    FONTS.with_borrow(|(_, mono)| mono.clone())
}

/// Whether a dark theme is on.
pub fn is_dark() -> bool {
    palette().background.l < 0.5
}
