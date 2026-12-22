//! The installer's look: Napled's dark theme, which is the Zillowe website's,
//! or its Night, which is dark on pure black.
//!
//! The colours come from Napled; the few shades it has no name for are made
//! from its own.

use std::cell::Cell;

use gpui_kit::{App, FontWeight, Hsla, Pixels, px};
use napled::{Napled, Palette, ThemeMode};

thread_local! {
    /// Whether Night is on.
    static NIGHT: Cell<bool> = const { Cell::new(false) };
}

/// Whether Night is on, not the dark theme. There is no light one.
pub fn is_night() -> bool {
    NIGHT.get()
}

/// Turns Night on, or the dark theme.
pub fn set_night(night: bool, cx: &mut App) {
    NIGHT.set(night);
    let mode = if night {
        ThemeMode::Night
    } else {
        ThemeMode::Dark
    };
    Napled::set_mode(mode, cx);
}

/// Napled's colours, of the theme that is on.
fn palette() -> Palette {
    if is_night() {
        Palette::night()
    } else {
        Palette::dark()
    }
}

/// The window's background.
pub fn background() -> Hsla {
    palette().background
}

/// Text.
pub fn foreground() -> Hsla {
    palette().foreground
}

/// Text on the primary colour, and emphasis.
pub fn white() -> Hsla {
    palette().accent_foreground
}

/// Cards and panels.
pub fn card() -> Hsla {
    palette().card
}

/// Pop-ups and dialogs.
pub fn popover() -> Hsla {
    palette().popover
}

/// The primary colour (buttons, selection).
pub fn primary() -> Hsla {
    palette().primary
}

/// The primary colour at `alpha` opacity, for tinted backgrounds.
pub fn primary_tint(alpha: f32) -> Hsla {
    palette().primary.opacity(alpha)
}

/// The secondary colour: icon wells and tracks.
pub fn secondary() -> Hsla {
    palette().secondary
}

/// Text on the secondary colour, and labels.
pub fn secondary_foreground() -> Hsla {
    palette().secondary_foreground
}

/// Muted text: values, hints.
pub fn muted_foreground() -> Hsla {
    palette().muted_foreground
}

/// The sidebar, title bar and input fields.
pub fn sidebar() -> Hsla {
    if is_night() {
        background()
    } else {
        palette().accent
    }
}

/// Borders.
pub fn border() -> Hsla {
    palette().border
}

/// The faint outline of cards.
pub fn outline() -> Hsla {
    if is_night() {
        palette().card_border
    } else {
        white().opacity(0.06)
    }
}

/// The outline of dialogs.
pub fn popover_outline() -> Hsla {
    if is_night() {
        palette().popover_border
    } else {
        white().opacity(0.08)
    }
}

/// The outline of a hovered card.
pub fn outline_hover() -> Hsla {
    white().opacity(if is_night() { 0.3 } else { 0.12 })
}

/// Row separators in lists.
pub fn separator() -> Hsla {
    white().opacity(if is_night() { 0.1 } else { 0.04 })
}

/// Destruction: erasing a disk.
pub fn destructive() -> Hsla {
    palette().destructive
}

/// Destructive colour at `alpha` opacity.
pub fn destructive_tint(alpha: f32) -> Hsla {
    palette().destructive.opacity(alpha)
}

/// Error text.
pub fn error_text() -> Hsla {
    palette().destructive_text
}

/// Warnings and items still required.
pub fn warning() -> Hsla {
    palette().warning
}

/// Warning colour at `alpha` opacity.
pub fn warning_tint(alpha: f32) -> Hsla {
    palette().warning.opacity(alpha)
}

/// Warning text.
pub fn warning_text() -> Hsla {
    palette().warning_text
}

/// Success.
pub fn success() -> Hsla {
    palette().success_text
}

/// Success colour at `alpha` opacity.
pub fn success_tint(alpha: f32) -> Hsla {
    palette().success.opacity(alpha)
}

/// Links and "Change".
pub fn link() -> Hsla {
    palette().primary_text
}

/// Icons in their wells.
pub fn icon_tint() -> Hsla {
    palette().primary_text
}

/// Placeholders and steps still to come.
pub fn placeholder() -> Hsla {
    muted_foreground().opacity(0.7)
}

/// The ring of an unchecked radio button.
pub fn control_ring() -> Hsla {
    muted_foreground().opacity(0.6)
}

/// Third lines of a card (what a disk holds).
pub fn faint() -> Hsla {
    muted_foreground().opacity(0.8)
}

/// The log's background.
pub fn log_background() -> Hsla {
    sidebar()
}

/// The log's text.
pub fn log_text() -> Hsla {
    palette().secondary_foreground
}

/// A partition the installer keeps, in the layout bar.
pub fn kept_partition() -> Hsla {
    muted_foreground().opacity(0.4)
}

/// The corner radius of controls and cards.
pub fn radius() -> Pixels {
    px(8.)
}

/// Semi-bold, as the mockups' 600.
pub fn semibold() -> FontWeight {
    FontWeight(600.)
}

/// Between semi-bold and bold, as the mockups' 650.
pub fn heading() -> FontWeight {
    FontWeight(650.)
}

/// Sets Napled up, in its dark theme.
pub fn install(cx: &mut App) {
    napled::init(cx);
    if let Some(family) = ui_font() {
        Napled::update(cx, |napled| {
            let fonts = &mut napled.fonts;
            fonts.sans.get_or_insert_with(|| family.into());
        });
    }
    set_night(false, cx);
}

/// The interface's typeface: Zeno, Parlex's own.
pub const UI_FAMILY: &str = "Zeno Sans UI";

/// The monospace face of Zeno, for the log, partition tables and commands.
pub const MONO_FAMILY: &str = "Zeno Mono Code";

/// Zeno's face for large headings.
pub const DISPLAY_FAMILY: &str = "Zeno Sans Display";

/// The family of page headings: Zeno Sans Display when it is installed,
/// else `None` (the interface family).
pub fn display() -> Option<gpui_kit::SharedString> {
    static DISPLAY: std::sync::OnceLock<Option<String>> =
        std::sync::OnceLock::new();
    DISPLAY
        .get_or_init(|| installed(DISPLAY_FAMILY))
        .clone()
        .map(Into::into)
}

/// The monospace family: Zeno Mono Code, else the desktop's monospace
/// family (`Noto Sans Mono`).
pub fn mono() -> gpui_kit::SharedString {
    static MONO: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    MONO.get_or_init(|| {
        installed(MONO_FAMILY)
            .or_else(|| fc_match("monospace"))
            .unwrap_or_else(|| "DejaVu Sans Mono".to_string())
    })
    .clone()
    .into()
}

/// The interface family: Zeno Sans UI, else the desktop's sans-serif
/// family as fontconfig names it (`Noto Sans`). GPUI's own default family
/// is often not installed, and its fallback lacks the semibold faces
/// headings use.
fn ui_font() -> Option<String> {
    installed(UI_FAMILY).or_else(|| fc_match("sans-serif"))
}

/// `family`, when fontconfig has it (it substitutes another otherwise).
fn installed(family: &str) -> Option<String> {
    fc_match(family).filter(|found| found == family)
}

/// The family fontconfig gives `pattern`.
fn fc_match(pattern: &str) -> Option<String> {
    let output = std::process::Command::new("fc-match")
        .args(["-f", "%{family[0]}", pattern])
        .output()
        .ok()?;
    let family = String::from_utf8(output.stdout).ok()?;
    let family = family.trim();
    (output.status.success() && !family.is_empty()).then(|| family.to_string())
}
