//! Opening links and files from outside the window, a step at a time: the
//! remote an application is from, the one its runtime is from, and then the
//! application. Each is asked about by itself.

use std::path::{Path, PathBuf};

use gpui_kit::{AppContext as _, Context};

#[cfg(target_os = "linux")]
use crate::app::Closing;
use crate::app::{Dialog, SoftwareCenter, View};
use crate::failure::Failure;
use crate::flatpak::bundle::{Bundle, Room, in_the_way};
use crate::flatpak::links::{File, Link, Wish};
use crate::flatpak::repo::Repo;
use crate::flatpak::terms::Need;
use crate::flatpak::{Change, Found, Installation, Remote};
#[cfg(target_os = "linux")]
use crate::handover::{self, Request};
use crate::model::Action;
use crate::pages::snap::Sought;
use crate::pages::sources;
use crate::{archive, snap};

/// What the ID in an `appstream:` link starts with, among what is looked for.
pub(crate) const APPSTREAM: &str = "appstream:";

/// What is waited for before the next step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    /// Nothing.
    Ready,
    /// The answer to a question.
    Asking,
    /// A remote is added, and Flatpak read again after that.
    Adding
}

/// A file that was opened, until what it names is shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Opening {
    /// The file.
    file: File,
    /// Where its remote was added.
    to: Option<Installation>,
    /// Whether the remote for the runtime was asked about.
    asked: bool,
    /// What is waited for.
    stage: Stage
}

/// Why a remote is asked about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Purpose {
    /// What the application that needs it is called.
    pub title: String,
    /// Where it has to be, when only the runtime is from it.
    pub runtime: Option<Installation>
}

impl SoftwareCenter {
    /// Does what later starts of the program are for, as they come.
    #[cfg(target_os = "linux")]
    pub(crate) fn serve(
        requests: async_channel::Receiver<Request>,
        window: &gpui_kit::Window,
        cx: &mut Context<Self>
    ) {
        cx.spawn_in(window, async move |this, cx| {
            while let Ok(request) = requests.recv().await {
                let done = this.update_in(cx, |this, window, cx| {
                    handover::raise(window, request.token.as_deref());
                    this.receive(request, window, cx);
                });
                if done.is_err() {
                    return;
                }
            }
        })
        .detach();
    }

    /// Shows in the open window what `request` asks for.
    #[cfg(target_os = "linux")]
    pub fn receive(
        &mut self,
        request: Request,
        window: &mut gpui_kit::Window,
        cx: &mut Context<Self>
    ) {
        // It is wanted again.
        if self.closing == Closing::WhenDone {
            self.closing = Closing::No;
        }
        if request.updates {
            self.go_top(View::Updates, window, cx);
        }
        if let Some(text) = request.search {
            self.search_for(&text, window, cx);
        }
        if let Some(show) = request.show {
            self.open_link(Link::read(&show), cx);
            // Otherwise it is looked for once that was read.
            if self.wanted.is_some() && self.catalogue.ready().is_some() {
                self.list_all();
                self.arrive(cx);
            }
        }
        cx.notify();
    }

    /// Shows what `link` leads to, as soon as that is known.
    pub fn open_link(&mut self, link: Link, cx: &mut Context<Self>) {
        match link {
            Link::Package(name) => self.wanted = Some(name),
            Link::App(id) => self.wanted = Some(format!("{APPSTREAM}{id}")),
            Link::Snap(name) => self.seek_snap(Sought::Page(name), cx),
            link => self.open_file(link, cx)
        }
    }

    /// Gets the file that `link` leads to, and asks about what it names.
    pub fn open_file(&mut self, link: Link, cx: &mut Context<Self>) {
        match &link {
            Link::File(path) if archive::is_one(path) => {
                self.look_into_archive(path.clone(), cx);
                return;
            }
            Link::File(path) if archive::is_source(path) => {
                self.fail(
                    "This is not a package yet",
                    &"The file has the source of a package, which has to be \
                      built first. In a terminal, zoi install builds and \
                      installs it. What can be opened here ends in .zpa.",
                    cx
                );
                return;
            }
            Link::Address(at) if archive::is_one(Path::new(at)) => {
                self.fail(
                    "This cannot be opened",
                    &"Download the file first, then open it here.",
                    cx
                );
                return;
            }
            _ => {}
        }
        if let Link::File(path) = &link
            && snap::file::is_one(path)
        {
            self.seek_snap(Sought::File(path.clone()), cx);
            return;
        }
        if !self.options.live {
            return;
        }
        self.fetching = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let file =
                cx.background_spawn(async move { File::open(&link) }).await;
            let _ = this.update(cx, |this, cx| {
                this.fetching = false;
                match file {
                    Ok(file) => this.show_file(file, cx),
                    Err(e) => this.fail("This cannot be opened", &e, cx)
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Says what went wrong.
    pub(crate) fn fail(
        &mut self,
        title: impl Into<String>,
        error: &dyn std::fmt::Display,
        cx: &mut Context<Self>
    ) {
        let failure = Failure::new(title, format!("{error:#}"));
        self.show_over(Dialog::Failure(failure), cx);
    }

    /// Asks about what `file` names.
    pub fn show_file(&mut self, file: File, cx: &mut Context<Self>) {
        self.opening = Some(Opening {
            file,
            to: None,
            asked: false,
            stage: Stage::Ready
        });
        self.go_on_opening(cx);
    }

    /// Goes on with what was opened now that Flatpak was read.
    pub fn go_on_after_reading(&mut self, cx: &mut Context<Self>) {
        // What was read while it is still being added does not have it.
        let is_done = !self.jobs.iter().any(crate::app::Job::changes);
        if let Some(opening) = &mut self.opening
            && opening.stage == Stage::Adding
            && is_done
        {
            opening.stage = Stage::Ready;
        }
        self.go_on_opening(cx);
    }

    /// Takes the next step with what was opened, unless something has to
    /// happen before.
    pub fn go_on_opening(&mut self, cx: &mut Context<Self>) {
        let is_ready = self
            .opening
            .as_ref()
            .is_some_and(|opening| opening.stage == Stage::Ready);
        if !is_ready
            || !self.knows_flatpak()
            || self.catalogue.ready().is_none()
            || self.jobs.iter().any(crate::app::Job::changes)
        {
            return;
        }
        let Some(opening) = self.opening.take() else {
            return;
        };
        let missing = match &self.flatpak.found {
            Found::Ready(_) => None,
            Found::Failing(why) => Some((
                "Flatpak did not answer",
                format!("{why}\nCheck again, then open this once more.")
            )),
            Found::NoLibrary => Some((
                "Flatpak's library is missing",
                "Install it as it says here, then open this once more."
                    .to_string()
            )),
            Found::Absent | Found::TooOld(_) => Some((
                "This needs Flatpak",
                "Flatpak is not here, or too old. Open this again once it is."
                    .to_string()
            ))
        };
        if let Some((title, why)) = missing {
            self.go(View::Sources(sources::Tab::Flatpak), cx);
            self.fail(title, &why, cx);
            return;
        }
        match opening.file.clone() {
            File::Remote(repo) => {
                self.go(View::Sources(sources::Tab::Flatpak), cx);
                self.ask_about_remote(*repo, cx);
            }
            File::App(wish) => self.go_on_with(opening, *wish, cx),
            File::Unread(path) => self.read_bundle(path, cx),
            File::Bundle { bundle, runtime } => {
                self.go_on_with_bundle(opening, bundle, runtime, cx);
            }
        }
    }

    /// Has Flatpak read the file at `path`, and asks about what is in it.
    fn read_bundle(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let Some(flatpak) = self.flatpak.found.ready().cloned() else {
            return;
        };
        if !self.options.live {
            return;
        }
        self.fetching = true;
        cx.spawn(async move |this, cx| {
            let read = cx
                .background_spawn(async move {
                    let bundle = flatpak.open_bundle(&path)?;
                    let runtime = bundle.runtime_source().map(Box::new);
                    anyhow::Ok(File::Bundle {
                        bundle: Box::new(bundle),
                        runtime
                    })
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.fetching = false;
                match read {
                    Ok(file) => this.show_file(file, cx),
                    Err(e) => this.fail("This cannot be opened", &e, cx)
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Takes the next step to install `bundle`, whose runtime may be from
    /// the remote `source`.
    fn go_on_with_bundle(
        &mut self,
        opening: Opening,
        bundle: Box<Bundle>,
        source: Option<Box<Repo>>,
        cx: &mut Context<Self>
    ) {
        let rooms = self.rooms_for(&bundle);
        let copy = self
            .of_ref(&bundle.reference)
            .map(|software| software.source.clone());
        let details = copy.map_or(View::Installed, View::Details);
        if rooms.iter().any(|(_, room)| *room == Room::Same) {
            self.go(details, cx);
            return;
        }
        // Another place is not taken silently where a source is in the way.
        let wanted = rooms
            .iter()
            .find(|(place, _)| Some(place) == opening.to.as_ref())
            .or_else(|| {
                rooms
                    .iter()
                    .find(|(place, _)| place.scope() == self.settings.scope)
            });
        let to = wanted
            .filter(|(_, room)| !matches!(room, Room::Taken))
            .or_else(|| rooms.iter().find(|(_, room)| room.source().is_some()));
        let Some((to, room)) = to else {
            self.go(details, cx);
            self.fail(
                format!("{} is installed from a source", bundle.title),
                &"This file would take its place, and its updates would come \
                  from elsewhere then. Remove what is installed first, then \
                  open the file again.",
                cx
            );
            return;
        };
        if let Some(why) = in_the_way(&bundle, room) {
            self.go(details, cx);
            self.fail(format!("{} is not installed", bundle.title), &why, cx);
            return;
        }
        let to = to.clone();
        let is_nowhere = matches!(
            self.need_of(&bundle, &to),
            Need::Missing { from, .. } if from.is_empty()
        );
        if let Some(source) = source.filter(|_| is_nowhere && !opening.asked) {
            let is_there = self.flatpak.state.remotes.iter().any(|remote| {
                remote.installation == to && source.is_at(&remote.url)
            });
            if !is_there {
                let title = bundle.title.clone();
                self.ask_for(opening, *source, Some(to), title, cx);
                return;
            }
        }
        self.go(View::Installed, cx);
        self.show_over(Dialog::Bundle { bundle, to }, cx);
    }

    /// Takes the next step to install what `wish` names.
    fn go_on_with(
        &mut self,
        opening: Opening,
        wish: Wish,
        cx: &mut Context<Self>
    ) {
        let title = wish.title().to_string();
        let copy = self
            .of_ref(&wish.reference)
            .filter(|software| {
                software
                    .copies
                    .iter()
                    .any(|copy| copy.installed.reference == wish.reference)
            })
            .map(|software| software.source.clone());
        if let Some(source) = copy {
            self.go(View::Details(source), cx);
            return;
        }
        let all: Vec<Remote> = self
            .flatpak
            .state
            .remotes
            .iter()
            .filter(|remote| remote.is_at(&wish.url))
            .cloned()
            .collect();
        let usable = || all.iter().filter(|remote| remote.enabled);
        let remote = usable()
            .find(|remote| Some(&remote.installation) == opening.to.as_ref())
            .or_else(|| {
                usable().find(|remote| {
                    remote.installation.scope() == self.settings.scope
                })
            })
            .or_else(|| usable().next());
        let Some(remote) = remote else {
            self.go_on_without(opening, wish, all.first(), cx);
            return;
        };
        let to = remote.installation.clone();
        let is_there = |repo: &Repo| {
            self.flatpak.state.remotes.iter().any(|remote| {
                remote.installation == to && repo.is_at(&remote.url)
            })
        };
        if let Some(runtime) = wish.runtime.clone().filter(|_| !opening.asked)
            && !is_there(&runtime)
        {
            self.ask_for(opening, runtime, Some(to), title, cx);
            return;
        }
        let change = Change::Install {
            reference: wish.reference.clone(),
            remote: remote.name.clone(),
            to
        };
        self.offer(wish, change, cx);
    }

    /// Asks for the remote of what `wish` names, where there is none in use;
    /// `off` is one that is turned off.
    fn go_on_without(
        &mut self,
        opening: Opening,
        wish: Wish,
        off: Option<&Remote>,
        cx: &mut Context<Self>
    ) {
        let title = wish.title().to_string();
        if let Some(off) = off {
            self.go(View::Sources(sources::Tab::Flatpak), cx);
            self.fail(
                "Its source is turned off",
                &format!(
                    "{title} is from {}. Turn that on, then open this again.",
                    off.title
                ),
                cx
            );
            return;
        }
        let cannot = format!("{title} cannot be installed");
        if opening.to.is_some() {
            let says = "Its source was added, but Flatpak does not list it.";
            self.fail(cannot, &says, cx);
            return;
        }
        match wish.repo {
            Ok(repo) => self.ask_for(opening, repo, None, title, cx),
            Err(e) => self.fail(cannot, &e, cx)
        }
    }

    /// Asks whether to use `repo`, which the application `title` is from,
    /// or its runtime if that has to be there for `runtime`.
    fn ask_for(
        &mut self,
        mut opening: Opening,
        repo: Repo,
        runtime: Option<Installation>,
        title: String,
        cx: &mut Context<Self>
    ) {
        opening.stage = Stage::Asking;
        opening.asked |= runtime.is_some();
        self.opening = Some(opening);
        self.ask_about_remote_for(repo, Some(Purpose { title, runtime }), cx);
    }

    /// Asks whether to carry out `change`, which installs what `wish` names.
    fn offer(&mut self, wish: Wish, change: Change, cx: &mut Context<Self>) {
        let reference = wish.reference.clone();
        self.brought = Some(wish);
        self.list_all();
        let source = self
            .of_ref(&reference)
            .map(|software| software.source.clone());
        let Some(source) = source else {
            return;
        };
        self.go(View::Details(source.clone()), cx);
        let is_first = self.dialog.is_none();
        self.show_over(Dialog::Flatpak { source, change }, cx);
        if is_first {
            self.look_at(cx);
        }
    }

    /// Uses the remote that `change` adds, then goes on with what needs it.
    pub fn use_remote(&mut self, change: Change, cx: &mut Context<Self>) {
        // Closing the question would drop it.
        let mut opening = self.opening.take();
        if let Some(opening) = &mut opening
            && opening.stage == Stage::Asking
        {
            opening.stage = Stage::Adding;
            opening
                .to
                .get_or_insert_with(|| change.installation().clone());
        }
        self.start(Action::Flatpak(change.into()), cx);
        self.opening = opening;
    }

    /// Goes on without the remote for the runtime: that can be here already.
    pub fn go_without_remote(&mut self, cx: &mut Context<Self>) {
        let opening = self.opening.take();
        self.close_dialog(cx);
        self.opening = opening;
        if let Some(opening) = &mut self.opening {
            opening.stage = Stage::Ready;
        }
        self.go_on_opening(cx);
    }
}
