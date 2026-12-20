//! The installer's look: the Zillowe website's dark theme.
//!
//! The colours are the website's `.dark` tokens; every control the
//! installer draws itself takes them from here, and the component library
//! (text inputs, selects, scroll bars) gets them through a theme of its own,
//! [`install`]ed at start-up.

use gpui_kit::component::{Theme, ThemeMode, ThemeRegistry};
use gpui_kit::{App, FontWeight, Hsla, Pixels, Rgba, px};

/// A colour from `0xRRGGBB`.
fn hex(rgb: u32) -> Hsla {
    Rgba {
        r: f32::from(((rgb >> 16) & 0xff) as u8) / 255.,
        g: f32::from(((rgb >> 8) & 0xff) as u8) / 255.,
        b: f32::from((rgb & 0xff) as u8) / 255.,
        a: 1.
    }
    .into()
}

/// A colour from `0xRRGGBB` at `alpha` opacity.
fn hexa(rgb: u32, alpha: f32) -> Hsla {
    let mut color = hex(rgb);
    color.a = alpha;
    color
}

/// The window's background.
pub fn background() -> Hsla {
    hex(0x23_2530)
}

/// Text.
pub fn foreground() -> Hsla {
    hex(0xe0_e0e0)
}

/// White, for text on the primary colour and emphasis.
pub fn white() -> Hsla {
    hex(0xff_ffff)
}

/// Cards and panels.
pub fn card() -> Hsla {
    hex(0x28_2a36)
}

/// Pop-ups and dialogs.
pub fn popover() -> Hsla {
    hex(0x21_232d)
}

/// The primary colour (buttons, selection).
pub fn primary() -> Hsla {
    hex(0x57_54f3)
}

/// The primary colour at `alpha` opacity, for tinted backgrounds.
pub fn primary_tint(alpha: f32) -> Hsla {
    hexa(0x57_54f3, alpha)
}

/// The secondary colour: borders, inputs, icon wells.
pub fn secondary() -> Hsla {
    hex(0x3a_3c4d)
}

/// Text on the secondary colour, and labels.
pub fn secondary_foreground() -> Hsla {
    hex(0xc0_c0c0)
}

/// Muted text: values, hints.
pub fn muted_foreground() -> Hsla {
    hex(0xad_adad)
}

/// The sidebar, title bar and input fields.
pub fn sidebar() -> Hsla {
    hex(0x1f_212a)
}

/// Borders.
pub fn border() -> Hsla {
    hex(0x3a_3c4d)
}

/// The faint outline of cards (white at 6 %).
pub fn outline() -> Hsla {
    hexa(0xff_ffff, 0.06)
}

/// The outline of a hovered card (white at 12 %).
pub fn outline_hover() -> Hsla {
    hexa(0xff_ffff, 0.12)
}

/// Row separators in lists (white at 4 %).
pub fn separator() -> Hsla {
    hexa(0xff_ffff, 0.04)
}

/// Destruction: erasing a disk.
pub fn destructive() -> Hsla {
    hex(0xdc_143c)
}

/// Destructive colour at `alpha` opacity.
pub fn destructive_tint(alpha: f32) -> Hsla {
    hexa(0xdc_143c, alpha)
}

/// Error text.
pub fn error_text() -> Hsla {
    hex(0xff_6b81)
}

/// Warnings and items still required.
pub fn warning() -> Hsla {
    hex(0xff_8c00)
}

/// Warning colour at `alpha` opacity.
pub fn warning_tint(alpha: f32) -> Hsla {
    hexa(0xff_8c00, alpha)
}

/// Warning text.
pub fn warning_text() -> Hsla {
    hex(0xff_b35c)
}

/// Success.
pub fn success() -> Hsla {
    hex(0x00_ced1)
}

/// Success colour at `alpha` opacity.
pub fn success_tint(alpha: f32) -> Hsla {
    hexa(0x00_ced1, alpha)
}

/// Links and "Change".
pub fn link() -> Hsla {
    hex(0xa9_a7ff)
}

/// Icons in their wells.
pub fn icon_tint() -> Hsla {
    hex(0xcf_cfff)
}

/// Placeholders and steps still to come.
pub fn placeholder() -> Hsla {
    hex(0x7d_7f8f)
}

/// The ring of an unchecked radio button or check box.
pub fn control_ring() -> Hsla {
    hex(0x6b_6d80)
}

/// Third lines of a card (what a disk holds).
pub fn faint() -> Hsla {
    hex(0x8f_91a3)
}

/// The log's background.
pub fn log_background() -> Hsla {
    hex(0x19_1a22)
}

/// The log's text.
pub fn log_text() -> Hsla {
    hex(0xb9_bbc9)
}

/// A partition the installer keeps, in the layout bar.
pub fn kept_partition() -> Hsla {
    hex(0x4a_4c60)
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

/// The component library's theme: the same colours, as a theme file.
const THEME: &str = r##"{
  "name": "Zillowe",
  "author": "Zillowe",
  "themes": [
    {
      "name": "Zillowe Dark",
      "mode": "dark",
      "radius": 8,
      "radius.lg": 12,
      "font.size": 14,
      "shadow": false,
      "colors": {
        "accent.background": "#3a3c4d",
        "accent.foreground": "#e0e0e0",
        "background": "#232530",
        "border": "#3a3c4d",
        "caret": "#e0e0e0",
        "foreground": "#e0e0e0",
        "input.border": "#3a3c4d",
        "link": "#a9a7ff",
        "link.active": "#a9a7ff",
        "link.hover": "#c4c3ff",
        "list.background": "#21232d",
        "list.active.background": "#5754f329",
        "list.active.border": "#5754f3",
        "list.even.background": "#21232d",
        "list.head.background": "#21232d",
        "list.hover.background": "#2b2d3a",
        "list.highlight.foreground": "#a9a7ff",
        "muted.background": "#3a3c4d",
        "muted.foreground": "#adadad",
        "popover.background": "#21232d",
        "popover.foreground": "#e0e0e0",
        "primary.background": "#5754f3",
        "primary.active.background": "#4a47e0",
        "primary.foreground": "#ffffff",
        "primary.hover.background": "#6764f5",
        "progress.bar.background": "#5754f3",
        "ring": "#5754f3",
        "scrollbar.background": "#00000000",
        "scrollbar.thumb.background": "#3a3c4de6",
        "scrollbar.thumb.hover.background": "#4a4c60",
        "secondary.background": "#3a3c4d",
        "secondary.active.background": "#32343f",
        "secondary.foreground": "#c0c0c0",
        "secondary.hover.background": "#43455a",
        "selection.background": "#5754f366",
        "sidebar.background": "#1f212a",
        "sidebar.border": "#3a3c4d",
        "sidebar.foreground": "#e0e0e0",
        "switch.background": "#3a3c4d",
        "danger.background": "#dc143c",
        "danger.foreground": "#ffffff",
        "warning.background": "#ff8c00",
        "warning.foreground": "#ffffff",
        "success.background": "#00ced1",
        "success.foreground": "#ffffff",
        "title_bar.background": "#1f212a",
        "title_bar.border": "#3a3c4d",
        "overlay": "#0a0b0f99",
        "window.border": "#3a3c4d"
      }
    }
  ]
}"##;

/// Installs the installer's theme into the component library.
pub fn install(cx: &mut App) {
    let registry = ThemeRegistry::global_mut(cx);
    if let Err(e) = registry.load_themes_from_str(THEME) {
        eprintln!("zoios-installer-gui: the theme did not load: {e:#}");
    }
    let dark = ThemeRegistry::global(cx)
        .themes()
        .get("Zillowe Dark")
        .cloned();
    if let Some(dark) = dark {
        Theme::global_mut(cx).dark_theme = dark;
    }
    Theme::change(ThemeMode::Dark, None, cx);
    if let Some(family) = ui_font() {
        Theme::global_mut(cx).font_family = family.into();
        Theme::sync_base(cx);
    }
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
