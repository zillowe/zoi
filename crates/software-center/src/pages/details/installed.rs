//! What is on the page of an installed package only: holding its version, and
//! parts that open for its versions, what it needs, its files, what it runs
//! and its commands. One installed for the user and for everyone has all of
//! it twice.

use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, IntoElement, ParentElement, SharedString, Styled, div,
    px
};
use napled::prelude::{Accordion, AccordionItem, Spinner, Switch};
use zoi_core::types::Scope;
use zoi_core::utils::shell_quote;

use crate::app::{Dialog, Load, SoftwareCenter, View};
use crate::inside::{self, At, Copy, Linked, More, Older, shown};
use crate::model::{Action, Installed, Purpose, Software, Task, scope_name};
use crate::pages::maintenance::Tab;
use crate::pages::setup::setting;
use crate::theme;
use crate::widgets::{
    Look, button, column, heading, link, list, panel, row, size, terminal_note,
    text
};
use crate::zoi::whole_package;

/// The most files listed on the page.
const FILES: usize = 12;

/// The most packages listed on the page.
const PACKAGES: usize = 60;

/// Whose a copy in `scope` is.
fn whose(scope: Scope) -> &'static str {
    if scope == Scope::System {
        "For everyone on this PC"
    } else {
        "For you"
    }
}

/// Text in the colour of what is not important.
fn quiet(content: impl Into<SharedString>) -> gpui_kit::Div {
    text(content, 14., theme::muted_foreground())
}

/// An element id of the copy in `scope`.
fn id(name: &str, scope: Scope) -> SharedString {
    format!("{name}-{}", scope_name(scope)).into()
}

/// Asks before `task` is carried out.
fn ask(title: String, about: String, yes: &str, task: Task) -> Dialog {
    Dialog::Confirm {
        title,
        text: about,
        yes: yes.to_string(),
        action: Action::Run(task)
    }
}

/// Going back from the build of `copy` to the build `older` of it.
fn go_back(title: &str, copy: &Copy, older: &Older) -> Dialog {
    let version = shown(&older.build);
    let part = copy.parts.first().cloned().unwrap_or_default();
    let mut about = format!(
        "It takes the place of {}. The next update brings the newest version \
         again, unless you hold this one.",
        shown(&copy.build)
    );
    if let At::Registry(Some(bytes)) = older.at {
        about = format!("{about} {} are downloaded.", size(bytes));
    }
    for problem in &older.problems {
        about.push_str("\n\n");
        about.push_str(problem);
    }
    ask(
        format!("Go back to {title} {version}?"),
        about,
        if older.problems.is_empty() {
            "Go back"
        } else {
            "Go back anyway"
        },
        Task::new(
            format!("Going back to {title} {version}"),
            &[
                "downgrade",
                "--scope",
                scope_name(copy.scope),
                &part,
                &older.build
            ],
            copy.scope,
            Purpose::Change
        )
    )
}

/// Having `copy` count as wanted for itself, or only for what needs it.
fn mark(title: &str, copy: &Copy, wanted: bool) -> Task {
    let how = if wanted {
        "--as-explicit"
    } else {
        "--as-dependency"
    };
    let mut args = vec!["mark", "--scope", scope_name(copy.scope), how];
    args.extend(copy.parts.iter().map(String::as_str));
    let title = if wanted {
        format!("Keeping {title}")
    } else {
        format!("Changing why {title} is installed")
    };
    Task::new(title, &args, copy.scope, Purpose::Change)
}

/// Installing `copy` again, as it is.
fn again(title: &str, copy: &Copy, direct: bool) -> Dialog {
    let sources: Vec<String> = copy
        .parts
        .iter()
        .map(|part| format!("{part}@{}", copy.build))
        .collect();
    let mut args =
        vec!["install", "--scope", scope_name(copy.scope), "--force"];
    args.extend(sources.iter().map(String::as_str));
    let mut about = format!(
        "{} is downloaded and put in place once more, which mends its files. \
         What it marks as settings keeps your changes.",
        shown(&copy.build)
    );
    if !direct {
        about.push_str(" From then on it counts as installed by you.");
    }
    ask(
        format!("Install {title} again?"),
        about,
        "Install again",
        Task::new(
            format!("Installing {title} again"),
            &args,
            copy.scope,
            Purpose::Change
        )
    )
}

/// Checking the files of `copy`.
fn check(software: &Software, copy: &Copy) -> Task {
    let name = format!("@{}/{}", software.repo, software.name);
    Task::new(
        format!("The files of {}", software.title),
        &[
            "package",
            "verify",
            "installed",
            &name,
            "--scope",
            scope_name(copy.scope),
            "--json"
        ],
        Scope::User,
        Purpose::Check
    )
}

impl SoftwareCenter {
    /// All of it, when `software` is installed.
    pub(super) fn render_installed(
        &self,
        software: &Software,
        cx: &mut Context<Self>
    ) -> Option<AnyElement> {
        if !software.is_installed() {
            return None;
        }
        let several = software.installed.len() > 1;
        let copies: Vec<AnyElement> = software
            .installed
            .iter()
            .map(|copy| {
                column()
                    .gap(px(6.))
                    .when(several, |c| {
                        c.child(self.copy_heading(software, copy, cx))
                    })
                    .child(list(vec![self.hold_row(software, copy, cx)]))
                    .children(self.sections(software, copy, cx))
                    .into_any_element()
            })
            .collect();
        Some(
            column()
                .gap(px(30.))
                .mt(px(30.))
                .children(copies)
                .into_any_element()
        )
    }

    /// Whose copy it is, with buttons that are about it alone.
    fn copy_heading(
        &self,
        software: &Software,
        copy: &Installed,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let scope = copy.scope;
        let busy = self.is_busy(&software.source);
        let update = self
            .updates
            .ready()
            .into_iter()
            .flatten()
            .find(|update| {
                update.scope == scope
                    && whole_package(&update.source)
                        == whole_package(&software.source)
            })
            .map(|update| update.source.clone());
        let removed = software.clone();
        row()
            .gap(px(9.))
            .mb(px(4.))
            .child(heading(whose(scope), 18.))
            .child(quiet(copy.version.clone()).flex_1())
            .when_some(update, |r, source| {
                r.child(
                    button(id("update", scope), "Update", Look::Open)
                        .disabled(busy)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.start(
                                Action::update(source.clone(), scope),
                                cx
                            );
                        }))
                )
            })
            .child(
                button(id("remove", scope), "Remove", Look::Open)
                    .disabled(busy)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.ask_to_remove(&removed, scope, window, cx);
                    }))
            )
            .into_any_element()
    }

    /// Whether updates leave the version alone.
    fn hold_row(
        &self,
        software: &Software,
        copy: &Installed,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let held = self.reads.held.of(&software.name, copy.scope);
        let about = match held {
            None => format!(
                "Updates leave {} at {} while this is on.",
                software.title, copy.version
            ),
            Some((pin, _)) => format!("It is {} now.", pin.describe())
        };
        // Whoever holds it lets it go.
        let (args, scope, title) = match held {
            None => (
                vec!["pin", &software.source, &copy.version],
                copy.scope,
                format!("Holding {}", software.title)
            ),
            Some((_, by)) => (
                vec!["unpin", &software.source],
                by,
                format!("Letting {} update again", software.title)
            )
        };
        let task = Task::new(title, &args, scope, Purpose::Change);
        let waits = self.jobs.iter().any(
            |job| matches!(&job.action, Action::Run(other) if *other == task)
        );
        setting(
            "Hold this version",
            &about,
            Switch::new(id("hold", copy.scope))
                .aria_label("Hold this version")
                .checked(held.is_some())
                .disabled(waits)
                .on_change(cx.listener(move |this, _: &bool, _, cx| {
                    this.start(Action::Run(task.clone()), cx);
                }))
                .into_any_element()
        )
    }

    /// The parts that open.
    fn sections(
        &self,
        software: &Software,
        installed: &Installed,
        cx: &mut Context<Self>
    ) -> Option<AnyElement> {
        let (_, load) = self
            .inside
            .as_ref()
            .filter(|(source, _)| *source == software.source)?;
        let Load::Ready(inside) = load else {
            return Some(
                row()
                    .gap(px(10.))
                    .p(px(14.))
                    .child(Spinner::new())
                    .child(quiet("Looking at what is installed…"))
                    .into_any_element()
            );
        };
        let copy = inside.copy(installed.scope)?;
        let part = |title: String, content: AnyElement| {
            AccordionItem::new(title).child(content)
        };
        let mut sections = Accordion::new(SharedString::from(format!(
            "more-{}-{}",
            scope_name(copy.scope),
            software.short_source()
        )))
        .multiple()
        .item(part(
            "Versions".to_string(),
            self.versions(software, copy, cx)
        ))
        .item(part(
            "Why it is here, and what it needs".to_string(),
            self.relations(software, copy, installed.direct, cx)
        ))
        .item(part(
            match copy.files.len() {
                1 => "1 file".to_string(),
                count => format!("{count} files")
            },
            self.files(software, copy, installed.direct, cx)
        ));
        if !copy.services.is_empty() {
            sections = sections.item(part(
                "What it runs in the background".to_string(),
                Self::services(copy, cx)
            ));
        }
        sections = sections
            .item(part("In the terminal".to_string(), Self::commands(copy)));
        Some(sections.into_any_element())
    }

    /// The versions to go back to.
    fn versions(
        &self,
        software: &Software,
        copy: &Copy,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let now = format!("{} is installed.", shown(&copy.build));
        let split = copy.parts.len() > 1;
        if split || copy.older.is_empty() {
            let why = if split {
                "It has several parts, which go back one by one, with the \
                 command below."
            } else {
                "No older one is kept on this PC. Updates keep the one they \
                 replace."
            };
            return column()
                .gap(px(4.))
                .child(quiet(now))
                .child(quiet(why))
                .children(Self::more_versions(software, copy, cx))
                .into_any_element();
        }
        let busy = self.is_busy(&software.source);
        let rows = copy
            .older
            .iter()
            .enumerate()
            .map(|(index, older)| {
                let mut about = match older.at {
                    At::Store => "Kept on this PC".to_string(),
                    At::Downloads => "Downloaded before".to_string(),
                    At::Registry(Some(bytes)) => {
                        format!("To download, {}", size(bytes))
                    }
                    At::Registry(None) => "To download".to_string()
                };
                if !older.problems.is_empty() {
                    about.push_str(", with known security problems");
                }
                let version = shown(&older.build);
                let dialog = go_back(&software.title, copy, older);
                setting(
                    &version,
                    &about,
                    button(
                        SharedString::from(format!(
                            "{}-{index}",
                            id("back-to", copy.scope)
                        )),
                        "Go back",
                        Look::Open
                    )
                    .aria_label(format!("Go back to {version}"))
                    .disabled(busy)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_dialog(dialog.clone(), window, cx);
                    }))
                    .into_any_element()
                )
            })
            .collect();
        column()
            .gap(px(10.))
            .child(quiet(now))
            .child(list(rows))
            .children(Self::more_versions(software, copy, cx))
            .into_any_element()
    }

    /// Finding the older versions that the source of `software` still has,
    /// if it may have others than those listed.
    fn more_versions(
        software: &Software,
        copy: &Copy,
        cx: &mut Context<Self>
    ) -> Option<AnyElement> {
        let about = match copy.more {
            More::No => return None,
            More::Unasked => "Its source may still have others.",
            More::Failed => {
                "The list of the others its source has could not be downloaded."
            }
        };
        let source = software.source.clone();
        let installed = software.installed.clone();
        Some(
            row()
                .gap(px(10.))
                .child(quiet(about))
                .child(
                    button(
                        id("more-versions", copy.scope),
                        "Find them",
                        Look::Open
                    )
                    .aria_label("Find other versions")
                    .on_click(cx.listener(
                        move |_, _, _, cx| {
                            Self::list_versions(
                                source.clone(),
                                installed.clone(),
                                cx
                            );
                        }
                    ))
                )
                .into_any_element()
        )
    }

    /// Downloads the list of the older versions there are of the package
    /// `source`, and shows them if its page is still open then.
    fn list_versions(
        source: String,
        installed: Vec<Installed>,
        cx: &mut Context<Self>
    ) {
        cx.spawn(async move |this, cx| {
            let of = source.clone();
            let read = cx
                .background_spawn(async move {
                    inside::read_with_list(&source, &installed)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.inside.as_ref().is_some_and(|(shown, _)| *shown == of) {
                    this.inside = Some((of, Load::Ready(read)));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Packages, those on offer as links to their pages.
    fn linked(
        &self,
        what: &'static str,
        scope: Scope,
        packages: &[Linked],
        cx: &mut Context<Self>
    ) -> AnyElement {
        let mut shown: Vec<AnyElement> = packages
            .iter()
            .take(PACKAGES)
            .enumerate()
            .map(|(index, package)| {
                let software = package.source.as_deref().and_then(|source| {
                    self.software(source)
                        .or_else(|| self.software(whole_package(source)))
                });
                let Some(software) = software else {
                    return quiet(package.name.clone()).into_any_element();
                };
                // Of a part the name says which one it is.
                let name = if package.name.contains(':') {
                    package.name.clone()
                } else {
                    software.title.clone()
                };
                let source = software.source.clone();
                let id = format!("{}-{index}", id(what, scope));
                link(SharedString::from(id), name)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.go(View::Details(source.clone()), cx);
                    }))
                    .into_any_element()
            })
            .collect();
        let more = packages.len().saturating_sub(PACKAGES);
        if more > 0 {
            shown.push(quiet(format!("and {more} more")).into_any_element());
        }
        row()
            .flex_wrap()
            .gap_x(px(14.))
            .gap_y(px(4.))
            .children(shown)
            .into_any_element()
    }

    /// Why it is installed, what needs it and what it needs.
    fn relations(
        &self,
        software: &Software,
        copy: &Copy,
        direct: bool,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let needed = !copy.needed_by.is_empty();
        let why = match (direct, needed) {
            (true, false) => "You installed it, and nothing else needs it.",
            (true, true) => "You installed it, and these need it too:",
            (false, true) => "It came with these, which need it:",
            (false, false) => {
                "It came with something that is gone. Nothing needs it any \
                 more."
            }
        };
        // Without a package that needs it, it would be removed as unused.
        let offer = match (direct, needed) {
            (false, _) => Some((
                "Keep it",
                "It then stays when what it came with is removed.",
                Action::Run(mark(&software.title, copy, true))
            )),
            (true, true) => Some((
                "Only for these",
                "It can then go once nothing needs it any more.",
                Action::Run(mark(&software.title, copy, false))
            )),
            (true, false) => None
        };
        let source = software.source.clone();
        let title = software.title.clone();
        column()
            .items_start()
            .gap(px(8.))
            .child(quiet(why))
            .when(needed, |c| {
                c.child(self.linked(
                    "needed-by",
                    copy.scope,
                    &copy.needed_by,
                    cx
                ))
            })
            .when_some(offer, |c, (label, about, action)| {
                c.child(
                    row()
                        .gap(px(12.))
                        .child(
                            button(id("mark", copy.scope), label, Look::Open)
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        this.start(action.clone(), cx);
                                    }
                                ))
                        )
                        .child(quiet(about))
                )
            })
            .child(
                quiet(if copy.needs.is_empty() {
                    "It needs no other package."
                } else {
                    "It needs:"
                })
                .mt(px(8.))
            )
            .when(!copy.needs.is_empty(), |c| {
                c.child(self.linked("needs", copy.scope, &copy.needs, cx))
                    .child(
                        link(id("tree", copy.scope), "And what those need")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.start(
                                    Action::Run(super::tree(&title, &source)),
                                    cx
                                );
                            }))
                    )
            })
            .into_any_element()
    }

    /// Its files, and whether they are as they were.
    fn files(
        &self,
        software: &Software,
        copy: &Copy,
        direct: bool,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let busy = self.is_busy(&software.source);
        let check = check(software, copy);
        let again = again(&software.title, copy, direct);
        let more = copy.files.len().saturating_sub(FILES);
        let all = Dialog::Output {
            title: format!("The files of {}", software.title),
            log: copy.files.clone()
        };
        let lines = copy.files.iter().take(FILES).map(|file| {
            text(file.clone(), 12.5, theme::foreground())
                .font_family(theme::mono())
                .truncate()
        });
        column()
            .items_start()
            .gap(px(12.))
            .child(
                row()
                    .gap(px(9.))
                    .child(
                        button(
                            id("check-files", copy.scope),
                            "Check them",
                            Look::Open
                        )
                        .on_click(cx.listener(
                            move |this, _, _, cx| {
                                this.start(Action::Run(check.clone()), cx);
                            }
                        ))
                    )
                    // The parts of a split package can be of other builds.
                    .when(copy.parts.len() == 1, |r| {
                        r.child(
                            button(
                                id("again", copy.scope),
                                "Install again",
                                Look::Open
                            )
                            .disabled(busy)
                            .on_click(cx.listener(
                                move |this, _, window, cx| {
                                    this.open_dialog(again.clone(), window, cx);
                                }
                            ))
                        )
                    })
                    .child(quiet("Whether they are as they were installed."))
            )
            .when(!copy.files.is_empty(), |c| {
                c.child(
                    panel()
                        .w_full()
                        .px(px(14.))
                        .py(px(10.))
                        .flex()
                        .flex_col()
                        .children(lines)
                )
            })
            .when(more > 0, |c| {
                c.child(
                    link(id("all-files", copy.scope), format!("{more} more"))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open_dialog(all.clone(), window, cx);
                        }))
                )
            })
            .into_any_element()
    }

    /// Its services, which Maintenance looks after.
    fn services(copy: &Copy, cx: &mut Context<Self>) -> AnyElement {
        column()
            .items_start()
            .gap(px(8.))
            .children(copy.services.iter().cloned().map(quiet))
            .child(
                link(id("to-services", copy.scope), "Start and stop services")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.go(View::Maintenance(Tab::Services), cx);
                    }))
            )
            .into_any_element()
    }

    /// The commands it adds, and going back to a version not kept here.
    fn commands(copy: &Copy) -> AnyElement {
        let added = match copy.commands.as_slice() {
            [] => "It adds no command.".to_string(),
            [one] => format!("It adds the command {one}."),
            all => format!("It adds the commands {}.", all.join(", "))
        };
        let part = copy.parts.first().map(String::as_str).unwrap_or_default();
        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(quiet(added))
            .child(terminal_note(
                id("downgrade", copy.scope),
                "Go back to a version that is not kept on this PC, if its \
                 source still has it:",
                format!(
                    "zoi downgrade --scope {} {} VERSION",
                    scope_name(copy.scope),
                    shell_quote(part)
                )
            ))
            .into_any_element()
    }
}
