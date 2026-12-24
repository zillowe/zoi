//! The welcome screen: the language, region and keyboard layout, as
//! Calamares asks them first. The Language page of the summary shows the
//! same lists.

use gpui_kit::assets::IconName;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, InteractiveElement, IntoElement, ParentElement,
    SharedString, StatefulInteractiveElement, Styled, Window, div, px
};
use napled::ThemeMode;
use napled::prelude::{ButtonVariant, Toggle, ToggleGroup};

use crate::app::{Installer, Screen};
use crate::widgets::{any, button, column, field, label, list_row, panel, row};
use crate::{lang, theme};

/// The choice between the light theme, the dark one and Night, for OLED
/// screens.
fn theme_choice() -> ToggleGroup {
    let choice = |id: &'static str, label: &'static str, mode: ThemeMode| {
        Toggle::new(id)
            .outline()
            .label(label)
            .pressed(theme::mode() == mode)
            .on_change(move |_, _, cx| {
                theme::set_mode(mode, cx);
                cx.refresh_windows();
            })
    };
    ToggleGroup::new()
        .toggle(choice("theme-light", "Light", ThemeMode::Light))
        .toggle(choice("theme-dark", "Dark", ThemeMode::Dark))
        .toggle(choice("theme-night", "Night", ThemeMode::Night))
        .joined()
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
                if self.options.live {
                    crate::system::load_keymap(&keymap);
                }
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

    /// The two lists: languages (searchable) and the chosen one's regions.
    pub fn render_language_lists(
        &mut self,
        height: f32,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let languages = lang::languages(&self.facts.locales);
        let needle = self.value("search", cx).to_lowercase();
        let shown = self.shown_language();
        let locale = self.chosen_locale();
        let language_rows: Vec<AnyElement> = languages
            .iter()
            .filter(|l| {
                needle.is_empty()
                    || l.english.to_lowercase().contains(&needle)
                    || l.native.to_lowercase().contains(&needle)
                    || l.code.starts_with(&needle)
            })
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
                        div()
                            .id("languages")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .children(language_rows)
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
                        div()
                            .id("regions")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .children(regions)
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
            .on_click(cx.listener(|this, _, window, cx| {
                this.leave_welcome(window, cx);
            }))));
        let footer = Self::footer(
            Self::footer_note(
                IconName::Info,
                theme::muted_foreground(),
                "The live system switches to this keyboard layout right away."
            ),
            buttons
        );
        (content, footer)
    }
}
