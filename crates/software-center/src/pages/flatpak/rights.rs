//! What Flatpak's applications may do, one of them or all, to be changed.

use gpui_kit::assets::IconName;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, InteractiveElement, IntoElement, ParentElement, Role,
    SharedString, Styled, TestSupportExt as _, div, px
};
use napled::prelude::Switch;

use super::leftovers::group;
use crate::app::{Dialog, Load, SoftwareCenter, View};
use crate::flatpak::answers::{ASKED, Answer};
use crate::flatpak::overrides::{
    Altered, Drafts, Hold, Kind, Overview, Whose, means, opens, reaches
};
use crate::flatpak::permissions::Access;
use crate::flatpak::protocol::Document;
use crate::pages::dialogs::{buttons, sheet};
use crate::pages::setup::setting;
use crate::pages::{empty, loading, page_title};
use crate::process::plain;
use crate::rights::{Review, Shown};
use crate::theme;
use crate::widgets::{
    Look, button, column, heading, notice, pill, pills, row, short_link, text
};

/// How many files are listed at most.
const DOCUMENTS: usize = 50;

/// Something that is allowed or not.
struct Switched {
    /// Its kind.
    kind: Kind,
    /// What Flatpak calls it.
    name: &'static str,
    /// What it is called here.
    title: &'static str,
    /// What it is for, or what goes wrong without it.
    about: &'static str
}

/// `name` of `kind`, with its words.
const fn switched(
    kind: Kind,
    name: &'static str,
    title: &'static str,
    about: &'static str
) -> Switched {
    Switched {
        kind,
        name,
        title,
        about
    }
}

/// The part with the network, the desktop and other programs.
const DESKTOP: [Switched; 13] = [
    switched(
        Kind::Shared,
        "network",
        "Network",
        "The internet, and other computers at home."
    ),
    switched(
        Kind::Socket,
        "wayland",
        "Windows",
        "Show windows on a desktop with Wayland."
    ),
    switched(
        Kind::Socket,
        "fallback-x11",
        "Windows without Wayland",
        "Show windows the old way (X11), only where there is no Wayland."
    ),
    switched(
        Kind::Socket,
        "x11",
        "Windows the old way",
        "X11, always. With it, an application can see what you type in others \
         and what those show."
    ),
    switched(
        Kind::Shared,
        "ipc",
        "Memory shared with the desktop",
        "Windows the old way are slow without it."
    ),
    switched(
        Kind::Socket,
        "pulseaudio",
        "Sound",
        "Play sound, and record with the microphone without asking."
    ),
    switched(Kind::Socket, "cups", "Printers", "Print without a dialog."),
    switched(Kind::Socket, "pcsc", "Smart cards", "Read smart cards."),
    switched(
        Kind::Socket,
        "ssh-auth",
        "SSH keys",
        "Log in to other computers with your keys."
    ),
    switched(
        Kind::Socket,
        "gpg-agent",
        "GPG keys",
        "Sign and decrypt with your keys."
    ),
    switched(
        Kind::Socket,
        "session-bus",
        "All your programs",
        "Control every program you run. Opens the whole sandbox."
    ),
    switched(
        Kind::Socket,
        "system-bus",
        "All services of the system",
        "Talk to every service that runs on this computer."
    ),
    switched(
        Kind::Feature,
        "bluetooth",
        "Bluetooth",
        "Use Bluetooth directly."
    )
];

/// The part with the devices.
const DEVICES: [Switched; 6] = [
    switched(
        Kind::Device,
        "dri",
        "Graphics card",
        "Games and videos are slow without it, or do not start."
    ),
    switched(
        Kind::Device,
        "input",
        "Game controllers",
        "Also what else is typed or moved with. Needs Flatpak 1.15.6."
    ),
    switched(
        Kind::Device,
        "usb",
        "USB devices",
        "Every one of them. Needs Flatpak 1.15.11."
    ),
    switched(
        Kind::Device,
        "kvm",
        "Virtual machines",
        "Run other systems at full speed."
    ),
    switched(
        Kind::Device,
        "shm",
        "Memory of other programs",
        "What programs outside the sandbox share, for sound with JACK."
    ),
    switched(
        Kind::Device,
        "all",
        "All devices",
        "Cameras, controllers, USB sticks and everything else. Opens the \
         whole sandbox."
    )
];

/// What is for those who make programs.
const FURTHER: [Switched; 4] = [
    switched(
        Kind::Feature,
        "devel",
        "Look into programs",
        "Debuggers need it."
    ),
    switched(
        Kind::Feature,
        "multiarch",
        "Programs for other processors",
        "Such as 32-bit games."
    ),
    switched(
        Kind::Feature,
        "canbus",
        "CAN buses",
        "The networks in cars and machines."
    ),
    switched(
        Kind::Feature,
        "per-app-dev-shm",
        "Memory shared by its own windows",
        "Between several that run of the same application."
    )
];

/// The kinds that are switched on and off, by the part that also has what of
/// them is not known here.
const SWITCHED: [&[Switched]; 3] = [&DESKTOP, &DEVICES, &FURTHER];

/// The words for `hold` of `name`.
fn state(kind: Kind, name: &str, hold: Option<&Hold>) -> String {
    match hold {
        None => "Not said".to_string(),
        Some(Hold::No) => "Not allowed".to_string(),
        Some(Hold::Sometimes) => "Allowed only in some cases".to_string(),
        Some(yes) => means(kind, name, yes)
            .map_or_else(|| "Allowed".to_string(), |allowed| allowed.text)
    }
}

/// `hold` of `name` as the row of it says it, also when that opens the whole
/// sandbox or leads out of it.
fn told(kind: Kind, name: &str, hold: Option<&Hold>) -> String {
    if let Some(access) = hold.and_then(|hold| reaches(kind, name, hold)) {
        return access.in_words();
    }
    let mut says = state(kind, name, hold);
    if hold.and_then(|hold| opens(kind, name, hold)).is_some() {
        says.push_str(". Opens the whole sandbox.");
    }
    says
}

/// What `kind` and `name` are called in the list of changes.
fn title(kind: Kind, name: &str) -> String {
    let known = SWITCHED
        .iter()
        .flat_map(|part| part.iter())
        .find(|one| one.kind == kind && one.name == name);
    if let Some(known) = known {
        return known.title.to_string();
    }
    match kind {
        Kind::Files => match name {
            "host" => "All files (host)".to_string(),
            "home" => "Your home folder (home)".to_string(),
            name => plain(name)
        },
        Kind::Variable => format!("Variable {}", plain(name)),
        Kind::Kept => format!("Folder kept apart: {}", plain(name)),
        _ => plain(name)
    }
}

/// `hold` in the list of changes.
fn short(kind: Kind, hold: Option<&Hold>) -> String {
    let says = match (kind, hold) {
        (Kind::Variable | Kind::Kept, None) => "not set",
        (_, None) => "not said",
        (Kind::Variable, Some(Hold::No)) => "taken away",
        (_, Some(Hold::No)) => "not allowed",
        (_, Some(Hold::Sometimes)) => "allowed in some cases",
        (Kind::Variable, Some(Hold::Yes(value))) => {
            return format!("\u{201c}{}\u{201d}", plain(value));
        }
        (Kind::Kept, Some(Hold::Yes(_))) => "kept apart",
        (_, Some(Hold::Yes(how))) => match how.as_str() {
            "ro" => "read",
            "rw" => "read and change",
            "create" => "read and change, made if missing",
            "see" => "see",
            "talk" => "talk",
            "own" => "be it",
            "" => "allowed",
            other => return plain(other)
        }
    };
    says.to_string()
}

/// `kind` and `name` as a part of an element's id.
fn key(kind: Kind, name: &str) -> String {
    format!("{kind:?}-{name}").to_lowercase()
}

/// What the dialog that adds something of `kind` says: its title, a line
/// about it, and its lines, each with an example.
#[must_use]
pub fn addition(
    kind: Kind
) -> (
    &'static str,
    &'static str,
    &'static [(&'static str, &'static str)]
) {
    match kind {
        Kind::Files => (
            "Allow a folder or file",
            "It can only be read at first. What you open in the application \
             with the usual file dialog needs none of this.",
            &[("Folder or file", "~/Games")]
        ),
        Kind::Kept => (
            "Keep a folder apart",
            "The application finds a folder of its own there, instead of the \
             one in your home folder.",
            &[("Folder in your home folder", ".mygame")]
        ),
        Kind::System => (
            "Allow a service of the system",
            "The name it has on D-Bus. With .* at the end it stands for all \
             that start so.",
            &[("Name", "org.freedesktop.UPower")]
        ),
        Kind::Variable => (
            "Set a variable",
            "What the application finds in its environment.",
            &[("Name", "GTK_THEME"), ("Value", "Adwaita:dark")]
        ),
        _ => (
            "Allow another program",
            "The name it has on D-Bus. With .* at the end it stands for all \
             that start so.",
            &[("Name", "org.example.Player")]
        )
    }
}

impl SoftwareCenter {
    /// What a row says of being changed: whether that is saved, and the link
    /// that has it be as without the change.
    fn changed_right(
        &self,
        kind: Kind,
        name: &str,
        is_own: bool,
        cx: &mut Context<Self>
    ) -> Vec<AnyElement> {
        let is_draft = self
            .right_drafts()
            .is_some_and(|all| all.contains_key(&(kind, name.to_string())));
        let mut all = Vec::new();
        if is_draft || is_own {
            let (says, color) = if is_draft {
                ("Not saved yet", theme::strong())
            } else {
                ("Changed", theme::muted_foreground())
            };
            all.push(text(says, 13., color).into_any_element());
        }
        if is_own {
            let named = name.to_string();
            all.push(
                short_link(
                    SharedString::from(format!(
                        "right-reset-{}",
                        key(kind, name)
                    )),
                    "Reset",
                    format!("Reset {}", title(kind, name))
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.draft_right(kind, named.clone(), None, cx);
                }))
                .into_any_element()
            );
        }
        all
    }

    /// A choice of what holds for `name`: `ways`, each with its words.
    fn hold_choice(
        kind: Kind,
        name: &str,
        now: Option<&Hold>,
        ways: Vec<(&'static str, Option<Hold>)>,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let all: Vec<_> = ways
            .into_iter()
            .map(|(words, hold)| {
                let id = format!("right-{}-{words}", key(kind, name));
                let named = name.to_string();
                let is_now = now == hold.as_ref();
                pill(SharedString::from(id), words, is_now).on_change(
                    cx.listener(move |this, _: &bool, _, cx| {
                        this.draft_right(kind, named.clone(), hold.clone(), cx);
                    })
                )
            })
            .collect();
        pills(all).into_any_element()
    }

    /// The row of something that is allowed or not.
    fn switched_row(
        &self,
        overview: &Overview,
        kind: Kind,
        name: &str,
        title: &str,
        about: &str,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let (hold, is_own) = overview.get(kind, name);
        let yes = Hold::Yes(String::new());
        if overview.whose == Whose::All {
            let ways = vec![
                ("As the app says", None),
                ("Allow", Some(yes)),
                ("Never", Some(Hold::No)),
            ];
            return setting(
                title,
                about,
                row()
                    .gap(px(14.))
                    .flex_shrink_0()
                    .children(self.changed_right(kind, name, is_own, cx))
                    .child(Self::hold_choice(kind, name, hold, ways, cx))
                    .into_any_element()
            );
        }
        let mut says = about.to_string();
        if hold == Some(&Hold::Sometimes) {
            says.push_str(" Allowed only in some cases now.");
        }
        let usual = overview.usual.get(kind, name).cloned();
        let named = name.to_string();
        let switch = Switch::new(SharedString::from(format!(
            "right-{}",
            key(kind, name)
        )))
        .aria_label(title.to_string())
        .checked(matches!(hold, Some(Hold::Yes(_) | Hold::Sometimes)))
        .on_change(cx.listener(move |this, on: &bool, _, cx| {
            let hold = if *on { yes.clone() } else { Hold::No };
            // As it is without the user, there is nothing to say.
            let is_usual = match &usual {
                Some(Hold::Sometimes) => *on,
                Some(usual) => *usual == hold,
                None => !*on
            };
            let hold = (!is_usual).then_some(hold);
            this.draft_right(kind, named.clone(), hold, cx);
        }));
        setting(
            title,
            &says,
            row()
                .gap(px(14.))
                .flex_shrink_0()
                .children(self.changed_right(kind, name, is_own, cx))
                .child(switch)
                .into_any_element()
        )
    }

    /// The rows of what is in `known`, and of what else there is of its
    /// `kinds`, which nobody here knows.
    fn switched_rows(
        &self,
        overview: &Overview,
        known: &[Switched],
        kinds: &[Kind],
        cx: &mut Context<Self>
    ) -> Vec<AnyElement> {
        let mut rows: Vec<AnyElement> = known
            .iter()
            .map(|one| {
                self.switched_row(
                    overview, one.kind, one.name, one.title, one.about, cx
                )
            })
            .collect();
        for kind in kinds {
            let is_known = |name: &str| {
                SWITCHED
                    .iter()
                    .flat_map(|part| part.iter())
                    .any(|one| one.kind == *kind && one.name == name)
            };
            for name in overview.names(*kind) {
                if !is_known(name) {
                    let about = "Zoi does not know what this is.";
                    rows.push(
                        self.switched_row(
                            overview, *kind, name, name, about, cx
                        )
                    );
                }
            }
        }
        rows
    }

    /// The rows of what is in `kind`, each with `ways` to allow it.
    fn chosen_rows(
        &self,
        overview: &Overview,
        kind: Kind,
        ways: &[(&'static str, Hold)],
        cx: &mut Context<Self>
    ) -> Vec<AnyElement> {
        let mut rows = Vec::new();
        for name in overview.names(kind) {
            let (hold, is_own) = overview.get(kind, name);
            // One that may be made is one that may be changed.
            let now = match hold {
                Some(Hold::Yes(how)) if how == "create" => {
                    Some(Hold::Yes("rw".to_string()))
                }
                hold => hold.cloned()
            };
            let ways = ways
                .iter()
                .map(|(words, hold)| (*words, Some(hold.clone())))
                .collect();
            rows.push(setting(
                name,
                &told(kind, name, hold),
                row()
                    .gap(px(14.))
                    .flex_shrink_0()
                    .children(self.changed_right(kind, name, is_own, cx))
                    .child(Self::hold_choice(
                        kind,
                        name,
                        now.as_ref(),
                        ways,
                        cx
                    ))
                    .into_any_element()
            ));
        }
        rows
    }

    /// The rows of what is there or not, such as variables.
    fn kept_rows(
        &self,
        overview: &Overview,
        kind: Kind,
        cx: &mut Context<Self>
    ) -> Vec<AnyElement> {
        let mut rows = Vec::new();
        for name in overview.names(kind) {
            let (hold, is_own) = overview.get(kind, name);
            let says = match hold {
                Some(Hold::Yes(value)) if kind == Kind::Variable => {
                    plain(value)
                }
                Some(Hold::Yes(_)) => "Kept in its own folder".to_string(),
                _ => "Taken away".to_string()
            };
            // Flatpak cannot say that a folder is not kept.
            let takes_away = kind == Kind::Variable
                && !is_own
                && matches!(hold, Some(Hold::Yes(_)));
            let named = name.to_string();
            let remove = takes_away.then(|| {
                button(
                    SharedString::from(format!("right-no-{}", key(kind, name))),
                    "Take away",
                    Look::Open
                )
                .aria_label(format!("Take {name} away"))
                .on_click(cx.listener(
                    move |this, _, _, cx| {
                        let no = Some(Hold::No);
                        this.draft_right(kind, named.clone(), no, cx);
                    }
                ))
            });
            rows.push(setting(
                name,
                &says,
                row()
                    .gap(px(14.))
                    .flex_shrink_0()
                    .children(self.changed_right(kind, name, is_own, cx))
                    .children(remove)
                    .into_any_element()
            ));
        }
        rows
    }

    /// The button that adds something of `kind`.
    fn add_right(
        kind: Kind,
        label: &'static str,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let id = format!("right-add-{}", key(kind, ""));
        row()
            .mt(px(10.))
            .child(button(SharedString::from(id), label, Look::Plain).on_click(
                cx.listener(move |this, _, window, cx| {
                    this.open_dialog(Dialog::AddRight(kind), window, cx);
                })
            ))
            .into_any_element()
    }

    /// The rows of what the application `id` asked for, or can.
    fn answer_rows(
        &self,
        id: &str,
        answers: &[Answer],
        cx: &mut Context<Self>
    ) -> Vec<AnyElement> {
        let busy = !self.jobs.is_empty();
        let mut rows = Vec::new();
        for one in ASKED {
            let now = answers
                .iter()
                .find(|a| a.table == one.table && a.object == one.object)
                .map(|answer| answer.says.as_str())
                .filter(|says| *says != "ask");
            let ways =
                [("Ask", None), ("Allow", Some("yes")), ("Never", Some("no"))]
                    .map(|(words, says)| {
                        let id = id.to_string();
                        let key = format!("answer-{}-{words}", one.object);
                        pill(SharedString::from(key), words, now == says)
                            .on_change(cx.listener(
                                move |this, _: &bool, _, cx| {
                                    let (table, object) =
                                        (one.table, one.object);
                                    this.answer(&id, table, object, says, cx);
                                }
                            ))
                    });
            rows.push(setting(
                one.title,
                one.about,
                pills(ways).into_any_element()
            ));
        }
        for (at, one) in
            answers.iter().filter(|one| !one.is_asked()).enumerate()
        {
            let answer = one.clone();
            let id = id.to_string();
            let forget = button(
                SharedString::from(format!("answer-forget-{at}")),
                "Forget",
                Look::Open
            )
            .aria_label(format!("Forget: {}", one.title()))
            .disabled(busy)
            .on_click(cx.listener(move |this, _, _, cx| {
                this.answer(&id, &answer.table, &answer.object, None, cx);
            }));
            rows.push(setting(
                &one.title(),
                &format!("You allowed it: {}", one.says),
                forget.into_any_element()
            ));
        }
        rows
    }

    /// The files that the application `id` was given, if there are any.
    fn render_documents(
        &self,
        id: &str,
        documents: &Result<Vec<Document>, String>,
        cx: &mut Context<Self>
    ) -> Option<AnyElement> {
        let title = "Files you gave it";
        let all = match documents {
            Ok(all) if all.is_empty() => return None,
            Ok(all) => all,
            Err(why) => {
                let why = format!("They could not be read. {}", plain(why));
                return Some(group(title, &why, Vec::new()));
            }
        };
        let back = |key: String,
                    words: &'static str,
                    label: String,
                    which: Vec<Document>,
                    cx: &mut Context<Self>| {
            let id = id.to_string();
            button(SharedString::from(key), words, Look::Open)
                .aria_label(label)
                .disabled(self.takes_back)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.take_back(&id, which.clone(), cx);
                }))
        };
        let mut rows = Vec::new();
        for (at, one) in all.iter().take(DOCUMENTS).enumerate() {
            let (name, folder) = one.place();
            let may = if one.writes {
                "It can change it"
            } else {
                "It can only read it"
            };
            let take = back(
                format!("document-back-{at}"),
                "Take back",
                format!("Take back: {name}"),
                vec![one.clone()],
                cx
            );
            let line = format!("{may}. In {folder}");
            rows.push(setting(&name, &line, take.into_any_element()));
        }
        if all.len() > 1 {
            let line = match all.len().saturating_sub(DOCUMENTS) {
                0 => String::new(),
                more => format!("Also {more} that are not listed here.")
            };
            let take = back(
                "documents-back".to_string(),
                "Take all back",
                "Take all of these files back".to_string(),
                all.clone(),
                cx
            );
            rows.push(setting(
                &format!("All {} files", all.len()),
                &line,
                take.into_any_element()
            ));
        }
        Some(group(
            title,
            "You opened or chose them with it. Taking one back does not \
             delete it. What is allowed under Files can be reached without \
             being given.",
            rows
        ))
    }

    /// The page of what one application may do, or all.
    pub(in crate::pages) fn render_rights(
        &self,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let shown = match &self.rights {
            Load::Loading => return loading("Reading what it may do…"),
            Load::Failed(reason) => {
                return empty(
                    IconName::TriangleAlert,
                    "What it may do could not be read",
                    reason,
                    Some(
                        button("rights-again", "Try again", Look::Primary)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.look_at_rights(cx);
                            }))
                    )
                );
            }
            Load::Ready(shown) => shown.clone()
        };
        let Shown {
            overview,
            answers,
            documents
        } = shown;
        // As it is with what is not saved yet.
        let overview = match self.right_drafts() {
            Some(drafts) => overview.with(drafts),
            None => overview
        };
        let title = match (&self.view, &overview.whose) {
            (View::Rights(Some(copy)), _) => {
                let name = self
                    .of_ref(&copy.reference)
                    .map_or(&copy.reference.id, |software| &software.title);
                format!("What {name} may do")
            }
            _ => "What all Flatpaks may do".to_string()
        };
        let about = match (&overview.whose, overview.everyone) {
            (Whose::All, false) => {
                "For every application from Flatpak that you run. What you set \
                 for one of them counts for more."
            }
            (Whose::App(_), false) => {
                "Only for you. The changes count when it is started the next \
                 time."
            }
            (_, true) => {
                "For everyone on this computer. What somebody changed only for \
                 themself counts for more. Saving needs the password."
            }
        };
        let own = overview.own.len();
        let reset = (own > 0).then(|| {
            row()
                .gap(px(14.))
                .mb(px(22.))
                .child(text(
                    if own == 1 {
                        "1 thing is changed here.".to_string()
                    } else {
                        format!("{own} things are changed here.")
                    },
                    14.,
                    theme::secondary_foreground()
                ))
                .child(
                    button("rights-reset", "Reset all", Look::Plain)
                        .disabled(self.saves_rights)
                        .on_click(
                            cx.listener(|this, _, _, cx| this.reset_rights(cx))
                        )
                )
        });
        let everyone = overview.everyone;
        let turns = self.can_change_everyones().then(|| {
            let turn = |id: &'static str,
                        words: &'static str,
                        to: bool,
                        cx: &mut Context<Self>| {
                pill(id, words, everyone == to).on_change(cx.listener(
                    move |this, _: &bool, _, cx| this.turn_rights(to, cx)
                ))
            };
            pills([
                turn("rights-mine", "Only for you", false, cx),
                turn("rights-everyone", "For everyone", true, cx)
            ])
            .mb(px(22.))
        });
        let alerts = alerts(
            ["rights-open", "rights-out", "rights-reads"],
            &overview.opens(),
            &overview.reaches(),
            22.
        );
        let others = overview.others();
        let files = [
            ("No", Hold::No),
            ("Read", Hold::Yes("ro".to_string())),
            ("Read and change", Hold::Yes("rw".to_string()))
        ];
        let names = [
            ("No", Hold::No),
            ("Talk", Hold::Yes("talk".to_string())),
            ("Be it", Hold::Yes("own".to_string()))
        ];
        let answers = match &overview.whose {
            Whose::App(id) if !everyone => Some(group(
                "What it asks for",
                "It asks you while it runs, and your answers are kept.",
                self.answer_rows(id, &answers, cx)
            )),
            _ => None
        };
        let documents = match &overview.whose {
            Whose::App(id) if !everyone => {
                self.render_documents(id, &documents, cx)
            }
            _ => None
        };
        column()
            .child(page_title(&title, about))
            .children(turns)
            .children(alerts)
            .when(overview.whose == Whose::All, |page| {
                page.child(
                    notice(
                        "rights-all",
                        IconName::TriangleAlert,
                        "This changes all of them at once",
                        "An application can stop working when something is \
                         taken away that it needs, and each can reach what is \
                         allowed here."
                            .to_string(),
                        true
                    )
                    .mb(px(22.))
                )
            })
            .children(reset)
            .child(
                column()
                    .gap(px(28.))
                    .children(answers)
                    .children(documents)
                    .child(group(
                        "Desktop and network",
                        "",
                        self.switched_rows(
                            &overview,
                            &DESKTOP,
                            &[Kind::Shared, Kind::Socket],
                            cx
                        )
                    ))
                    .child(
                        column()
                            .child(group(
                                "Files",
                                "What it reaches without asking.",
                                self.chosen_rows(
                                    &overview,
                                    Kind::Files,
                                    &files,
                                    cx
                                )
                            ))
                            .child(Self::add_right(
                                Kind::Files,
                                "Allow a folder…",
                                cx
                            ))
                    )
                    .child(group(
                        "Devices",
                        "",
                        self.switched_rows(
                            &overview,
                            &DEVICES,
                            &[Kind::Device],
                            cx
                        )
                    ))
                    .child(
                        column()
                            .child(group(
                                "Other programs",
                                "Those it can talk to, by their names on \
                                 D-Bus.",
                                self.chosen_rows(
                                    &overview,
                                    Kind::Session,
                                    &names,
                                    cx
                                )
                            ))
                            .child(Self::add_right(
                                Kind::Session,
                                "Allow a program…",
                                cx
                            ))
                    )
                    .child(
                        column()
                            .child(group(
                                "Services of the system",
                                "",
                                self.chosen_rows(
                                    &overview,
                                    Kind::System,
                                    &names,
                                    cx
                                )
                            ))
                            .child(Self::add_right(
                                Kind::System,
                                "Allow a service…",
                                cx
                            ))
                    )
                    .child(
                        column()
                            .child(group(
                                "Variables",
                                "Some applications are set up with them.",
                                self.kept_rows(&overview, Kind::Variable, cx)
                            ))
                            .child(Self::add_right(
                                Kind::Variable,
                                "Set a variable…",
                                cx
                            ))
                    )
                    .child(
                        column()
                            .child(group(
                                "Folders kept apart",
                                "",
                                self.kept_rows(&overview, Kind::Kept, cx)
                            ))
                            .child(Self::add_right(
                                Kind::Kept,
                                "Keep a folder apart…",
                                cx
                            ))
                    )
                    .child(group(
                        "For developers",
                        "",
                        self.switched_rows(
                            &overview,
                            &FURTHER,
                            &[Kind::Feature],
                            cx
                        )
                    ))
                    .when(!others.is_empty(), |page| {
                        page.child(
                            column()
                                .gap(px(10.))
                                .child(group(
                                    "Also in the file",
                                    "Zoi does not know these. They stay as \
                                     they are, also with Reset all.",
                                    Vec::new()
                                ))
                                .child(code("rights-others", &others))
                        )
                    })
            )
            .into_any_element()
    }

    /// What is not saved yet on the open page, at the bottom of the window.
    pub(in crate::pages) fn render_right_drafts(
        &self,
        cx: &mut Context<Self>
    ) -> Option<AnyElement> {
        if !matches!(self.view, View::Rights(_)) {
            return None;
        }
        let count = self.right_drafts().map(Drafts::len)?;
        let saving = self.saves_rights;
        let says = if count == 1 {
            "1 change is not saved yet".to_string()
        } else {
            format!("{count} changes are not saved yet")
        };
        let bar = row()
            .gap(px(10.))
            .px(px(crate::pages::MARGIN))
            .py(px(11.))
            .border_t_1()
            .border_color(theme::hairline())
            .bg(theme::popover())
            .child(
                text(says, 14.5, theme::strong())
                    .flex_1()
                    .min_w_0()
                    .truncate()
            )
            .child(
                button("rights-discard", "Discard", Look::Plain)
                    .disabled(saving)
                    .on_click(
                        cx.listener(|this, _, _, cx| this.discard_rights(cx))
                    )
            )
            .child(
                button(
                    "rights-review",
                    if saving {
                        "Saving…"
                    } else {
                        "Review and save…"
                    },
                    Look::Primary
                )
                .disabled(saving)
                .on_click(cx.listener(|this, _, _, cx| this.review_rights(cx)))
            );
        Some(bar.into_any_element())
    }

    /// What `review` changes, in words and as it is written, before that is
    /// done.
    pub(in crate::pages) fn render_right_review(
        &self,
        review: &Review,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let Review { before, after } = review;
        let had = before.reaches();
        let mut reached = after.reaches();
        reached.retain(|one| !had.contains(one));
        let leads_out = reached.iter().any(|one| one.writes);
        let had = before.opens();
        let open: Vec<_> = after
            .opens()
            .into_iter()
            .filter(|one| !had.contains(one))
            .collect();
        let changes = before.altered(after).into_iter().map(|one| {
            let Altered {
                kind,
                name,
                before,
                after
            } = one;
            let (was, is) =
                (short(kind, before.as_ref()), short(kind, after.as_ref()));
            let says = if was == is {
                format!("Stays: {is}")
            } else {
                format!("{was} → {is}")
            };
            column()
                .py(px(5.))
                .child(text(title(kind, &name), 14.5, theme::strong()))
                .child(text(says, 13.5, theme::muted_foreground()))
        });
        let (gone, new) = before.lines(after);
        let lines: Vec<String> = gone
            .iter()
            .map(|line| format!("- {line}"))
            .chain(new.iter().map(|line| format!("+ {line}")))
            .collect();
        let file = self
            .flatpak
            .found
            .ready()
            .and_then(|flatpak| flatpak.rights_file(before).ok())
            .map(|path| path.display().to_string())
            .unwrap_or_default();
        let whom = match (&before.whose, before.everyone) {
            (Whose::All, false) => "For all applications, only for you.",
            (Whose::App(_), false) => "For this application, only for you.",
            (Whose::All, true) => {
                "For all applications, for everyone on this computer. You are \
                 asked for the password."
            }
            (Whose::App(_), true) => {
                "For this application, for everyone on this computer. You are \
                 asked for the password."
            }
        };
        let look = if open.is_empty() && !leads_out {
            Look::Primary
        } else {
            Look::Danger
        };
        let alerts = alerts(
            [
                "rights-review-open",
                "rights-review-out",
                "rights-review-reads"
            ],
            &open,
            &reached,
            14.
        );
        let title = "Save these changes?";
        let review = review.clone();
        sheet(520.)
            .id("rights-question")
            .role(Role::AlertDialog)
            .aria_label(title)
            .child(heading(title, 19.))
            .child(
                text(whom, 14.5, theme::muted_foreground())
                    .mt(px(8.))
                    .mb(px(14.))
            )
            .children(alerts)
            .child(
                column()
                    .id("rights-changes")
                    .flex_shrink_0()
                    .max_h(px(230.))
                    .overflow_y_scroll()
                    .children(changes)
            )
            .child(
                text(
                    if after.text().is_some() {
                        format!("In {file}:")
                    } else {
                        format!("Nothing is left to say, so this goes: {file}")
                    },
                    13.,
                    theme::muted_foreground()
                )
                .mt(px(12.))
                .mb(px(7.))
            )
            .child(code("rights-lines", &lines))
            .child(
                buttons()
                    .mt(px(18.))
                    .child(button("cancel", "Cancel", Look::Plain).on_click(
                        cx.listener(|this, _, _, cx| this.close_dialog(cx))
                    ))
                    .child(button("confirm", "Save", look).on_click(
                        cx.listener(move |this, _, _, cx| {
                            this.close_dialog(cx);
                            this.save_rights(review.clone(), cx);
                        })
                    ))
            )
            .test_support()
            .into_any_element()
    }
}

/// What to know before allowing what does `open`, which leaves nothing of the
/// sandbox, and `reached`, whose files lead out of it or can all be read. Each
/// has its own of the `ids`, and so much room `below`.
fn alerts(
    ids: [&'static str; 3],
    open: &[&'static str],
    reached: &[Access],
    below: f32
) -> Vec<AnyElement> {
    /// What to weigh before.
    const TRUST: &str =
        "Only allow that if you trust it like a program outside of Flatpak.";
    let of = |writes: bool| {
        let all: Vec<String> = reached
            .iter()
            .filter(|one| one.writes == writes)
            .map(Access::in_words)
            .collect();
        all.join(". ")
    };
    let [whole, out, reads] = ids;
    [
        (
            whole,
            "This opens the whole sandbox",
            open.join(". "),
            TRUST
        ),
        (out, "This leads out of the sandbox", of(true), TRUST),
        (reads, "This lets it read a lot of yours", of(false), "")
    ]
    .into_iter()
    .filter(|(_, _, does, _)| !does.is_empty())
    .map(|(id, title, does, more)| {
        let says = format!("{does}. {more}");
        let says = says.trim_end().to_string();
        div()
            .id(id)
            .flex_shrink_0()
            .mb(px(below))
            .child(notice("notice", IconName::TriangleAlert, title, says, true))
            .test_support()
            .into_any_element()
    })
    .collect()
}

/// `lines` of a file.
fn code(id: &'static str, lines: &[String]) -> AnyElement {
    div()
        .id(id)
        .flex_shrink_0()
        .max_h(px(150.))
        .overflow_scroll()
        .px(px(13.))
        .py(px(10.))
        .rounded(theme::radius())
        .bg(theme::code())
        .child(
            text(lines.join("\n"), 12.5, theme::foreground())
                .font_family(theme::mono())
                .whitespace_nowrap()
        )
        .into_any_element()
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn each_is_there_once() {
        let mut all: Vec<(Kind, &str)> = SWITCHED
            .iter()
            .flat_map(|part| part.iter())
            .map(|one| (one.kind, one.name))
            .collect();
        let count = all.len();
        all.sort_unstable();
        all.dedup();
        assert_eq!(all.len(), count);
    }

    #[test]
    fn what_opens_the_sandbox_says_so() {
        let yes = |how: &str| Hold::Yes(how.to_string());
        for (kind, name, how, is_open) in [
            (Kind::Files, "~/Games", "rw", false),
            (Kind::Session, "org.freedesktop.Flatpak", "talk", true),
            (Kind::Session, "org.a.B", "talk", false)
        ] {
            let says = told(kind, name, Some(&yes(how)));
            assert_eq!(says.contains("whole sandbox"), is_open, "{says}");
        }
        for name in ["home", "host", "xdg-config"] {
            let says = |how: &str| told(Kind::Files, name, Some(&yes(how)));
            assert!(says("rw").contains("outside the sandbox"), "{name}");
            assert!(!says("ro").contains("sandbox"), "{name}");
        }
        // The others are switches, which say it before they are on.
        for one in SWITCHED.iter().flat_map(|part| part.iter()) {
            let is_open = opens(one.kind, one.name, &yes("")).is_some();
            assert_eq!(one.about.contains("whole sandbox"), is_open);
        }
    }

    #[test]
    fn what_holds_is_said_in_words() {
        let yes = |how: &str| Some(Hold::Yes(how.to_string()));
        for (name, hold, words) in [
            ("~/Games", yes("ro"), "Read ~/Games"),
            ("~/Games", yes("rw"), "Read and change ~/Games"),
            ("home", Some(Hold::No), "Not allowed")
        ] {
            assert_eq!(state(Kind::Files, name, hold.as_ref()), words);
        }
    }
}
