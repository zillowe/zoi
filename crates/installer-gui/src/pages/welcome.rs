//! The welcome screen: the language, region and keyboard layout, as
//! Calamares asks them first. The Language page of the summary shows the
//! same lists.

use gpui_kit::assets::IconName;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, Context, InteractiveElement, IntoElement, KeyDownEvent,
    ParentElement, SharedString, StatefulInteractiveElement, Styled,
    TestSupportExt as _, Window, div, px
};
use napled::ThemeMode;
use napled::prelude::{ButtonVariant, Toggle, ToggleGroup};

use crate::app::{Installer, Screen};
use crate::widgets::{
    any, button, column, field, label, list_row, panel, reachable, row
};
use crate::{lang, theme};

/// The choice between the desktop's theme, the light one, the dark one and
/// Night, for OLED screens.
fn theme_choice() -> ToggleGroup {
    let chosen = (!theme::is_as_desktop()).then(theme::mode);
    let choice = |id: &'static str, label: &'static str, mode| {
        Toggle::new(id)
            .outline()
            .label(label)
            .pressed(chosen == mode)
            .on_change(move |_, window, cx| theme::choose(mode, window, cx))
    };
    ToggleGroup::new()
        .toggle(choice("theme-desktop", "Like the desktop", None))
        .toggle(choice("theme-light", "Light", Some(ThemeMode::Light)))
        .toggle(choice("theme-dark", "Dark", Some(ThemeMode::Dark)))
        .toggle(choice("theme-night", "Night", Some(ThemeMode::Night)))
        .joined()
}

/// Where the up or down key of `event` goes from `at` in a list of `count`
/// (the first one without a place); `None` for another key, or an empty
/// list.
fn neighbour(
    event: &KeyDownEvent,
    at: Option<usize>,
    count: usize
) -> Option<usize> {
    let last = count.checked_sub(1)?;
    match (event.keystroke.key.as_str(), at) {
        ("up" | "down", None) => Some(0),
        ("up", Some(at)) => Some(at.saturating_sub(1)),
        ("down", Some(at)) => Some((at + 1).min(last)),
        _ => None
    }
}

impl Installer {
    /// Sets up the language search.
    pub fn setup_language_form(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>
    ) {
        self.input("search", "", "Search languages", false, window, cx);
    }

    /// Adds the keyboard layout select, on `current`.
    pub fn keymap_choice(
        &mut self,
        current: &str,
        window: &mut Window,
        cx: &mut Context<Self>
    ) {
        let options = self
            .facts
            .keymaps
            .iter()
            .map(|k| (k.clone(), crate::summary::keymap_label(k)))
            .collect();
        self.choice("keymap", options, current, true, window, cx);
    }

    /// What choosing a keyboard layout does to the live system.
    pub fn keymap_note(&self) -> AnyElement {
        Self::footer_note(
            IconName::Info,
            theme::muted_foreground(),
            if self.options.dry_run {
                "Dry run: the keyboard layout of this computer stays as it is."
            } else {
                "The live system switches to this layout too. Try it before \
                 you type a password."
            }
        )
    }

    /// The locale being chosen: the configuration's on the welcome screen,
    /// the draft's on the Language page.
    fn chosen_locale(&self) -> String {
        match (&self.screen, &self.draft) {
            (Screen::Detail(_), Some(draft)) => draft.config.locale.clone(),
            _ => self.config.locale.clone()
        }
    }

    /// The language whose regions are shown.
    fn shown_language(&self) -> String {
        match (&self.screen, &self.draft) {
            (Screen::Detail(_), Some(draft)) => draft.language.clone(),
            _ => self.welcome_language.clone()
        }
    }

    /// Picks `locale`.
    fn pick_locale(
        &mut self,
        locale: String,
        window: &mut Window,
        cx: &mut Context<Self>
    ) {
        if let (Screen::Detail(_), Some(draft)) =
            (&self.screen, &mut self.draft)
        {
            draft.config.locale = locale;
        } else {
            self.config.locale = locale;
            if self.guess_keymap() {
                let keymap = self.config.keymap.clone();
                self.keymap_choice(&keymap, window, cx);
            }
            if self.guess_timezone() {
                let timezone = self.config.timezone.clone();
                self.zone_choice(&timezone, window, cx);
            }
        }
        cx.notify();
    }

    /// Takes the keymap people writing in the language mostly have, until
    /// one is chosen. Whether it changed.
    pub fn guess_keymap(&mut self) -> bool {
        if self.keymap_chosen {
            return false;
        }
        let guessed = zoios_installer::guess::keymap(
            &self.config.locale,
            &self.facts.keymaps
        );
        match guessed {
            Some(keymap) if keymap != self.config.keymap => {
                self.want_keymap(&keymap);
                self.config.keymap = keymap;
                true
            }
            _ => false
        }
    }

    /// Takes the time zone of the locale's country, until one is chosen.
    /// Whether it changed.
    pub fn guess_timezone(&mut self) -> bool {
        if self.timezone_chosen {
            return false;
        }
        let guessed = zoios_installer::guess::time_zone(
            &self.config.locale,
            &self.facts.zone_tab,
            &self.facts.timezones
        );
        match guessed {
            Some(zone) if zone != self.config.timezone => {
                self.config.timezone = zone;
                true
            }
            _ => false
        }
    }

    /// Shows the regions of `language`, picking its first locale unless
    /// the current one is of it.
    fn pick_language(
        &mut self,
        language: &lang::Language,
        window: &mut Window,
        cx: &mut Context<Self>
    ) {
        let code = language.code.clone();
        match (&self.screen, &mut self.draft) {
            (Screen::Detail(_), Some(draft)) => {
                draft.language.clone_from(&code);
            }
            _ => self.welcome_language.clone_from(&code)
        }
        if lang::split(&self.chosen_locale()).0 != code
            && let Some(first) = language.locales.first()
        {
            self.pick_locale(first.clone(), window, cx);
        }
        cx.notify();
    }

    /// The languages the search finds.
    fn languages_found(&self, cx: &App) -> Vec<lang::Language> {
        let needle = self.value("search", cx).to_lowercase();
        let mut languages = lang::languages(&self.facts.locales);
        languages.retain(|l| {
            needle.is_empty()
                || l.english.to_lowercase().contains(&needle)
                || l.native.to_lowercase().contains(&needle)
                || l.code.starts_with(&needle)
        });
        languages
    }

    /// The up and down keys in the list of languages: picks the one above
    /// or below. With the search hiding the one picked, the first.
    fn turn_language(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>
    ) {
        let languages = self.languages_found(cx);
        let shown = self.shown_language();
        let at = languages.iter().position(|l| l.code == shown);
        let Some(to) = neighbour(event, at, languages.len()) else {
            return;
        };
        cx.stop_propagation();
        if let Some(language) = languages.get(to) {
            self.pick_language(language, window, cx);
            self.language_scroll.scroll_to_item(to);
        }
    }

    /// The up and down keys in the list of regions.
    fn turn_region(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>
    ) {
        let shown = self.shown_language();
        let locale = self.chosen_locale();
        let locales = lang::languages(&self.facts.locales)
            .into_iter()
            .find(|l| l.code == shown)
            .map(|l| l.locales)
            .unwrap_or_default();
        let at = locales.iter().position(|l| *l == locale);
        let Some(to) = neighbour(event, at, locales.len()) else {
            return;
        };
        cx.stop_propagation();
        if let Some(locale) = locales.get(to) {
            self.pick_locale(locale.clone(), window, cx);
            self.region_scroll.scroll_to_item(to);
        }
    }

    /// The two lists: languages (searchable) and the chosen one's regions.
    pub fn render_language_lists(
        &mut self,
        height: f32,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let languages = lang::languages(&self.facts.locales);
        let shown = self.shown_language();
        let locale = self.chosen_locale();
        let language_rows: Vec<AnyElement> = self
            .languages_found(cx)
            .iter()
            .map(|language| {
                let picked = language.clone();
                list_row(
                    SharedString::from(format!("language-{}", language.code)),
                    language.native.clone(),
                    if language.native == language.english {
                        String::new()
                    } else {
                        language.english.clone()
                    },
                    language.code == shown
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.pick_language(&picked, window, cx);
                }))
                .into_any_element()
            })
            .collect();
        let regions: Vec<AnyElement> = languages
            .iter()
            .find(|l| l.code == shown)
            .map(|l| l.locales.clone())
            .unwrap_or_default()
            .into_iter()
            .map(|code| {
                let picked = code.clone();
                list_row(
                    SharedString::from(format!("locale-{code}")),
                    lang::region_label(&code),
                    code.clone(),
                    code == locale
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.pick_locale(picked.clone(), window, cx);
                }))
                .into_any_element()
            })
            .collect();
        row()
            .gap(px(12.))
            .h(px(height))
            .child(
                panel()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .child(div().p(px(10.)).child(self.text_field("search")))
                    .child(
                        // One stop for Tab, where the arrows choose.
                        reachable(div().id("languages"))
                            .role(gpui_kit::Role::ListBox)
                            .aria_label("Language")
                            .track_scroll(&self.language_scroll)
                            .on_key_down(cx.listener(
                                |this, event, window, cx| {
                                    this.turn_language(event, window, cx);
                                }
                            ))
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .children(language_rows)
                            .test_support()
                    )
            )
            .child(
                panel()
                    .flex_grow(1.15)
                    .flex_basis(px(0.))
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .child(
                        div()
                            .pt(px(12.))
                            .px(px(14.))
                            .pb(px(8.))
                            .child(label("Region and format"))
                    )
                    .child(
                        reachable(div().id("regions"))
                            .role(gpui_kit::Role::ListBox)
                            .aria_label("Region and format")
                            .track_scroll(&self.region_scroll)
                            .on_key_down(cx.listener(
                                |this, event, window, cx| {
                                    this.turn_region(event, window, cx);
                                }
                            ))
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .children(regions)
                            .test_support()
                    )
            )
            .into_any_element()
    }

    /// The welcome screen.
    pub fn render_welcome(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>
    ) -> (AnyElement, AnyElement) {
        let name = self.distro().name.clone();
        let content = column()
            .child(
                row()
                    .gap(px(20.))
                    .child(div().flex_1().min_w_0().child(Self::heading(
                        format!("Welcome to {name}"),
                        "Choose your language. Nothing is changed on this \
                         computer until you confirm it at the end."
                    )))
                    .child(div().flex_shrink_0().child(theme_choice()))
            )
            .when_some(self.options.warning.clone(), |c, warning| {
                c.child(div().mt(px(12.)).child(crate::widgets::note_line(
                    IconName::TriangleAlert,
                    theme::warning_text(),
                    warning
                )))
            })
            .children(
                self.drivers_offer(cx)
                    .map(|offer| div().mt(px(12.)).child(offer))
            )
            .child(
                div()
                    .mt(px(20.))
                    .child(self.render_language_lists(390., cx))
            )
            .child(
                row()
                    .mt(px(14.))
                    .gap(px(12.))
                    .items_end()
                    .child(div().flex_1().min_w_0().child(field(
                        "Time zone",
                        self.select_field("timezone")
                    )))
                    .child(div().flex_1().min_w_0().child(field(
                        "Keyboard layout",
                        self.select_field("keymap")
                    )))
                    .child(div().flex_1().min_w_0().child(field(
                        "Try your keyboard",
                        self.text_field("try")
                    )))
            )
            .into_any_element();
        let mut buttons = vec![any(button("quit", "Quit")
            .on_click(cx.listener(|this, _, _, cx| this.ask_quit(cx))))];
        if self.simple {
            buttons.insert(0, Self::advanced_button(cx));
        }
        buttons.push(any(button("continue", "Continue")
            .variant(ButtonVariant::Default)
            .icon_end(IconName::ChevronRight)
            .disabled(self.leaving_welcome)
            .on_click(cx.listener(|this, _, window, cx| {
                this.leave_welcome(window, cx);
            }))));
        let footer = Self::footer(self.keymap_note(), buttons);
        (content, footer)
    }
}
