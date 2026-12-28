//! Looking after Flatpak.

use gpui_kit::{
    AnyElement, Context, IntoElement, ParentElement, SharedString, Styled, px
};
use zoi_core::types::Scope;

use crate::app::{Dialog, SoftwareCenter};
use crate::flatpak::care::{Care, Languages, Past, Tongues};
use crate::flatpak::{Change, Installation, Installed};
use crate::model::Action;
use crate::pages::chores::Press;
use crate::pages::flatpak::{group, whose};
use crate::pages::loading;
use crate::pages::setup::setting;
use crate::questions::Question;
use crate::widgets::{Look, button, column, row, size};

/// The question whether to stop `title`, the application `id`.
fn stop(title: &str, id: &str) -> Dialog {
    Dialog::Confirm {
        title: format!("Stop {title}?"),
        text: "It ends at once, without asking. What is not saved in it is \
               lost."
            .to_string(),
        yes: "Stop it".to_string(),
        action: Action::Flatpak(Change::Stop { id: id.to_string() }.into())
    }
}

/// The question whether to mend what is in `at`.
fn mend(at: &Installation) -> Dialog {
    let whose = if *at == Installation::User {
        "your own Flatpaks"
    } else {
        "the Flatpaks for everyone"
    };
    Dialog::Confirm {
        title: format!("Mend {whose}?"),
        text: "Every file is checked, and what is damaged is downloaded \
               again. That can take long and cannot be cancelled. Settings \
               and files of the applications stay. Close what runs first."
            .to_string(),
        yes: "Mend".to_string(),
        action: Action::Flatpak(
            Change::Repair {
                at: at.clone(),
                mends: true
            }
            .into()
        )
    }
}

/// What is downloaded for `tongues`, in words.
fn about(tongues: &Tongues) -> String {
    let main = match tongues.instead.as_deref() {
        None => "The languages this PC is set to".to_string(),
        Some("*") => return "All languages.".to_string(),
        // Flatpak passes over the others then.
        Some(set) => return format!("These, set in a terminal: {set}.")
    };
    if tongues.more.is_empty() {
        format!("{main}.")
    } else {
        format!("{main}, and {}.", tongues.more.join(", "))
    }
}

/// The row of something Flatpak did.
fn past_row(past: &Past) -> AnyElement {
    let whom = if past.is_mine {
        "for you"
    } else {
        "for everyone"
    };
    setting(
        &format!("{} {}", past.did, past.what),
        &format!("{}, {whom}", past.time),
        row().into_any_element()
    )
}

impl SoftwareCenter {
    /// What runs, and stopping it.
    fn render_running(
        &self,
        care: &Care,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let title = "What runs now";
        let running = match &care.running {
            Ok(running) => running,
            Err(why) => return group(title, why, Vec::new())
        };
        let rows: Vec<AnyElement> = running
            .iter()
            .map(|(id, count)| {
                let name = self.title_of_id(id);
                let button = self.press_button(
                    format!("flatpak-stop-{id}"),
                    "Stop",
                    &name,
                    Press::Ask(Box::new(stop(&name, id))),
                    cx
                );
                let says = match count {
                    1 => id.clone(),
                    count => format!("{id}, {count} times")
                };
                setting(&name, &says, button.into_any_element())
            })
            .collect();
        let about = if rows.is_empty() {
            "No application of Flatpak runs."
        } else {
            "Also those without a window, in the background."
        };
        group(title, about, rows)
    }

    /// Checking and mending.
    fn render_repair(&self, cx: &mut Context<Self>) -> AnyElement {
        let places: Vec<Installation> = self
            .flatpak
            .found
            .ready()
            .into_iter()
            .flat_map(|flatpak| flatpak.installations().cloned())
            .collect();
        let rows = places
            .iter()
            .map(|at| {
                let title = whose(at);
                let check = self.does_button(
                    format!("flatpak-check{}", at.option()),
                    "Check",
                    &title,
                    Change::Repair {
                        at: at.clone(),
                        mends: false
                    },
                    cx
                );
                let mend = self.press_button(
                    format!("flatpak-mend{}", at.option()),
                    "Mend",
                    &title,
                    Press::Ask(Box::new(mend(at))),
                    cx
                );
                let says = if *at == Installation::User {
                    ""
                } else {
                    "Mending asks for your password."
                };
                setting(
                    &title,
                    says,
                    row()
                        .gap(px(8.))
                        .flex_shrink_0()
                        .child(check)
                        .child(mend)
                        .into_any_element()
                )
            })
            .collect();
        group(
            "Files of Flatpak",
            "When an application does not start any more, some of its files \
             may be damaged. Checking changes nothing.",
            rows
        )
    }

    /// The languages of `at`, a row for each of those besides.
    fn language_rows(
        &self,
        at: &Installation,
        tongues: &Tongues,
        cx: &mut Context<Self>
    ) -> Vec<AnyElement> {
        let title = whose(at);
        let place = at.option();
        let set = |to| Change::SetLanguages { at: at.clone(), to };
        let (label, to) = if tongues.instead.is_none() {
            ("All languages", Languages::All)
        } else {
            ("Only those of this PC", Languages::Ours)
        };
        let turn = self.does_button(
            format!("languages-turn{place}"),
            label,
            &title,
            set(to),
            cx
        );
        // The question knows no other places.
        let everyone = match at {
            Installation::User => Some(false),
            Installation::System => Some(true),
            Installation::Named(_) => None
        };
        let is_set = tongues.instead.is_some();
        let add = everyone.filter(|_| !is_set).map(|everyone| {
            button(
                SharedString::from(format!("languages-add{place}")),
                "Add one",
                Look::Open
            )
            .aria_label(format!("{title}: Add a language"))
            .on_click(cx.listener(move |this, _, window, cx| {
                let question = Question::Language(if everyone {
                    Scope::System
                } else {
                    Scope::User
                });
                this.open_dialog(Dialog::Ask(question), window, cx);
            }))
        });
        let mut rows = vec![setting(
            &title,
            &about(tongues),
            row()
                .gap(px(8.))
                .flex_shrink_0()
                .children(add)
                .child(turn)
                .into_any_element()
        )];
        for one in tongues.more.iter().filter(|_| !is_set) {
            let mut left = tongues.more.clone();
            left.retain(|other| other != one);
            let button = self.does_button(
                format!("languages-remove{place}-{one}"),
                "Remove",
                one,
                set(Languages::More(left)),
                cx
            );
            rows.push(setting(
                one,
                &format!("{title}, added"),
                button.into_any_element()
            ));
        }
        rows
    }

    /// The languages.
    fn render_languages(
        &self,
        care: &Care,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let mut rows = Vec::new();
        for (at, tongues) in &care.languages {
            match tongues {
                Ok(tongues) => {
                    rows.extend(self.language_rows(at, tongues, cx));
                }
                Err(why) => rows.push(setting(
                    &whose(at),
                    why,
                    row().into_any_element()
                ))
            }
        }
        group(
            "Languages",
            "The translations Flatpak downloads. New ones come with the next \
             update of each application.",
            rows
        )
    }

    /// Has Flatpak download the language `answer` too, in `scope`.
    ///
    /// # Errors
    ///
    /// Returns what is wrong with it.
    pub fn add_language(
        &mut self,
        answer: &str,
        scope: Scope,
        cx: &mut Context<Self>
    ) -> Result<(), String> {
        let one = answer.trim();
        if !crate::flatpak::care::is_language(one) {
            return Err("It is a code such as de or pt_BR.".to_string());
        }
        let at = if scope == Scope::User {
            Installation::User
        } else {
            Installation::System
        };
        let mut all = self
            .upkeep
            .care
            .iter()
            .flat_map(|care| &care.languages)
            .find(|(place, _)| *place == at)
            .and_then(|(_, tongues)| tongues.as_ref().ok())
            .map(|tongues| tongues.more.clone())
            // Those that are set would be lost.
            .ok_or_else(|| "It is not known yet what is set.".to_string())?;
        if all.iter().any(|other| other == one) {
            return Err("It is there already.".to_string());
        }
        all.push(one.to_string());
        let to = Languages::More(all);
        self.start(Action::Flatpak(Change::SetLanguages { at, to }.into()), cx);
        Ok(())
    }

    /// Who needs the runtime or add-on `one`, in words.
    fn about_runtime(&self, one: &Installed) -> String {
        let installed = &self.flatpak.state.installed;
        let mut users: Vec<String> = installed
            .iter()
            .filter(|app| app.runtime.as_ref() == Some(&one.reference))
            .map(|app| self.title_of_ref(&app.reference))
            .collect();
        users.sort_by_key(|title| title.to_lowercase());
        users.dedup();
        if !users.is_empty() {
            return format!("Used by {}.", users.join(", "));
        }
        // Add-ons and parts have the name of what they are for in front.
        let id = &one.reference.id;
        let of = installed
            .iter()
            .filter(|other| {
                id.strip_prefix(&other.reference.id)
                    .is_some_and(|rest| rest.starts_with('.'))
            })
            .max_by_key(|other| other.reference.id.len());
        match of {
            Some(of) if of.reference.app => {
                format!("Part of {}.", self.title_of_ref(&of.reference))
            }
            Some(of) => format!("Part of {}.", of.reference.id),
            None => "No application here names it.".to_string()
        }
    }

    /// All runtimes and add-ons.
    fn render_runtimes(&self) -> AnyElement {
        let mut all: Vec<&Installed> = self
            .flatpak
            .state
            .installed
            .iter()
            .filter(|one| !one.reference.app)
            .collect();
        all.sort_by_key(|one| std::cmp::Reverse(one.size));
        let bytes: u64 = all.iter().map(|one| one.size).sum();
        let rows: Vec<AnyElement> = all
            .iter()
            .map(|one| {
                let title =
                    format!("{} {}", one.reference.id, one.reference.branch);
                let says = format!(
                    "About {}, {}. {}",
                    size(one.size),
                    whose(&one.installation).to_lowercase(),
                    self.about_runtime(one)
                );
                setting(&title, &says, row().into_any_element())
            })
            .collect();
        let says = if rows.is_empty() {
            "There are none.".to_string()
        } else {
            format!(
                "What the applications share, at most {} in all. Those that \
                 nothing needs can be removed under Space.",
                size(bytes)
            )
        };
        group("Runtimes and add-ons", &says, rows)
    }

    /// The tab.
    pub(super) fn render_flatpak_care(
        &self,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let page = column().gap(px(26.));
        let Some(care) = &self.upkeep.care else {
            return page.child(loading("Asking Flatpak…")).into_any_element();
        };
        let past = match &care.past {
            Ok(past) if past.is_empty() => {
                group("What Flatpak did", "Nothing in 30 days.", Vec::new())
            }
            Ok(past) => group(
                "What Flatpak did",
                "In the last 30 days, also from a terminal and other \
                 programs. History has what Zoi did.",
                past.iter().map(past_row).collect()
            ),
            Err(why) => group(
                "What Flatpak did",
                &format!("It cannot be told here. {why}"),
                Vec::new()
            )
        };
        page.child(self.render_running(care, cx))
            .child(self.render_repair(cx))
            .child(self.render_languages(care, cx))
            .child(self.render_runtimes())
            .child(past)
            .into_any_element()
    }
}
