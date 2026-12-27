//! The window: where it is, what was chosen, and what it is doing.
//!
//! What it does in the background answers to a number, and an answer to an
//! old number is dropped: nobody waits for it any more.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::{
    Context, FocusHandle, KeyDownEvent, KeyUpEvent, PathPromptOptions,
    ScrollHandle, Subscription, Window
};
use jiff::civil::Date;
use napled::ThemeMode;
use zoi_media::distribution::Distribution;
use zoi_media::download::Cache;
use zoi_media::drive::{self, Choices, Drive, DriveError, Drives, Identity};
use zoi_media::elevated::{self, Request};
use zoi_media::image::look;
use zoi_media::job::{Job, Step};
use zoi_media::own_file::{OwnFile, examine};
use zoi_media::release::{Image, Offers, Release, ReleaseId, Source};
use zoi_media::seen::Seen;
use zoi_media::write::{WriteError, needed};
use zoi_media::{Error, SignedBy};

use crate::pace::{Pace, percent};
use crate::settings::{Appearance, Settings};
use crate::theme;

/// How often it looks which drives there are.
const LOOK: Duration = Duration::from_secs(2);

/// How often it is shown how far a job is.
const TICK: Duration = Duration::from_millis(200);

/// What a drive is called after it was made a normal one.
pub const LABEL: &str = "USB";

/// How it is started.
#[derive(Clone)]
pub struct Options {
    /// The distributions, with their servers and keys.
    pub sources: Vec<Source>,
    /// The drives of this computer.
    pub drives: Arc<dyn Drives>,
    /// The downloaded images.
    pub cache: Cache,
    /// Where the newest releases that were seen are kept.
    pub seen: PathBuf,
    /// Where the user's settings are kept, if anywhere.
    pub settings: Option<PathBuf>,
    /// Today.
    pub today: Date
}

/// What the window shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    /// What to write.
    Start,
    /// Which release and edition.
    Release,
    /// Getting and checking the image.
    Check,
    /// Which drive.
    Drive,
    /// Writing.
    Work,
    /// How it went.
    End,
    /// The settings.
    Settings
}

/// What is done with a drive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Purpose {
    /// An image is written to it.
    Write,
    /// It is made a normal, empty drive.
    Restore
}

/// Something that is got in the background.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Load<T, E> {
    /// It is not here yet.
    Loading,
    /// It is here.
    Ready(T),
    /// It cannot be had.
    Failed(E)
}

impl<T, E> Load<T, E> {
    /// It, when it is here.
    pub fn ready(&self) -> Option<&T> {
        match self {
            Self::Ready(value) => Some(value),
            Self::Loading | Self::Failed(_) => None
        }
    }
}

/// What is asked over the window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Question {
    /// Whether to erase the drive.
    Erase,
    /// Whether to stop writing.
    Stop,
    /// Whether to stop writing and close.
    Leave
}

/// Why a file cannot be written to a drive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoImage {
    /// Something went wrong with it.
    Error(Error),
    /// It is no image of a drive or disc.
    OtherFile
}

/// Where an image comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Subject {
    /// A release.
    Release {
        /// The image.
        image: Image,
        /// Which signature of the release was good.
        signed_by: SignedBy
    },
    /// The user's own file.
    Own(PathBuf)
}

/// An image that was checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checked {
    /// Where it is.
    pub path: PathBuf,
    /// Its SHA-512 checksum.
    pub sha512: String,
    /// Its size.
    pub size: u64,
    /// What was found out about it, if it is the user's own.
    pub own: Option<OwnFile>
}

/// The Media Writer.
pub struct MediaWriter {
    /// How it was started.
    pub options: Options,
    /// The user's settings.
    pub settings: Settings,
    /// What is shown.
    pub screen: Screen,
    /// What was shown before the settings.
    before_settings: Screen,
    /// What is done with a drive.
    pub purpose: Purpose,
    /// Which of the distributions was chosen.
    pub distribution: usize,
    /// Its releases.
    pub offers: Load<Offers, Error>,
    /// The newer release that was offered before and is gone now, until the
    /// user agrees to an older one.
    pub newer: Option<ReleaseId>,
    /// Whether the other releases are listed.
    pub lists_others: bool,
    /// The release that was chosen.
    pub release: Option<ReleaseId>,
    /// The edition that was chosen, by its id.
    pub profile: String,
    /// The computers that were chosen, by their id.
    pub arch: String,
    /// What is written.
    pub subject: Option<Subject>,
    /// The image, once it was checked.
    pub checked: Load<Checked, NoImage>,
    /// Why the desktop could not show its window for choosing a file, if it
    /// was asked and could not.
    pub no_file_window: Option<String>,
    /// Whether the image is being got or checked.
    pub getting: bool,
    /// The drives there are.
    pub drives: Load<Vec<Drive>, DriveError>,
    /// Whether they are being listed.
    listing: bool,
    /// Whether large and external drives are offered.
    pub all_drives: bool,
    /// The drive that was chosen.
    pub drive: Option<Identity>,
    /// Whether the chosen drive went away.
    pub drive_gone: bool,
    /// The drive that was written last, and ejected then.
    pub ejected: Option<Identity>,
    /// How it went.
    pub outcome: Result<(), WriteError>,
    /// What is asked over the window.
    pub question: Option<Question>,
    /// Whether the window closes when the job has ended.
    leaving: bool,
    /// The job that runs.
    pub job: Job,
    /// How fast it goes.
    pub pace: Pace,
    /// The number of what runs: only its answer counts.
    turn: usize,
    /// The bytes that the downloads use.
    pub cached: u64,
    /// The page.
    pub scroll: ScrollHandle,
    /// The window's focus.
    pub focus: FocusHandle,
    /// The focus of what is over the window.
    pub over: FocusHandle,
    /// The button that says no to a question.
    pub no: FocusHandle,
    /// What had the focus before a question.
    before: Option<FocusHandle>,
    /// Whether the focus is where it should be.
    placed: bool,
    /// The key that did something in [`Self::on_key`] and was not let go
    /// since.
    held: Option<String>,
    /// Listens to the desktop's theme.
    _subscription: Subscription
}

impl MediaWriter {
    /// A window that starts with `options`.
    pub fn new(
        options: Options,
        window: &mut Window,
        cx: &mut Context<Self>
    ) -> Self {
        let subscription =
            cx.observe_window_appearance(window, |this, window, cx| {
                this.apply_appearance(window, cx);
            });
        let this = Self {
            settings: Settings::load(options.settings.as_deref()),
            options,
            screen: Screen::Start,
            before_settings: Screen::Start,
            purpose: Purpose::Write,
            distribution: 0,
            offers: Load::Loading,
            newer: None,
            lists_others: false,
            release: None,
            profile: String::new(),
            arch: String::new(),
            subject: None,
            checked: Load::Loading,
            no_file_window: None,
            getting: false,
            drives: Load::Loading,
            listing: false,
            all_drives: false,
            drive: None,
            drive_gone: false,
            ejected: None,
            outcome: Ok(()),
            question: None,
            leaving: false,
            job: Job::new(),
            pace: Pace::default(),
            turn: 0,
            cached: 0,
            scroll: ScrollHandle::new(),
            focus: cx.focus_handle(),
            over: cx.focus_handle(),
            no: cx.focus_handle().tab_stop(true),
            before: None,
            placed: true,
            held: None,
            _subscription: subscription
        };
        this.apply_appearance(window, cx);
        window.focus(&this.focus, cx);
        // The window asks before it closes.
        let writer = cx.weak_entity();
        window.on_window_should_close(cx, move |_, cx| {
            writer.update(cx, Self::may_close).unwrap_or(true)
        });
        Self::watch_drives(cx);
        this
    }

    // MARK: moving

    /// Shows `screen`.
    pub fn go(&mut self, screen: Screen, cx: &mut Context<Self>) {
        self.screen = screen;
        self.question = None;
        self.no_file_window = None;
        self.placed = false;
        self.scroll.set_offset(gpui_kit::Point::default());
        cx.notify();
    }

    /// Goes back to the start, and forgets what was chosen.
    pub fn restart(&mut self, cx: &mut Context<Self>) {
        self.stop_getting();
        self.purpose = Purpose::Write;
        self.subject = None;
        self.checked = Load::Loading;
        self.forget_drive();
        self.go(Screen::Start, cx);
    }

    /// Goes back, where there is a back.
    pub fn back(&mut self, cx: &mut Context<Self>) {
        match self.screen {
            Screen::Start | Screen::Work => {}
            Screen::Check => {
                self.stop_getting();
                if matches!(self.subject, Some(Subject::Own(_))) {
                    self.restart(cx);
                } else {
                    self.go(Screen::Release, cx);
                }
            }
            Screen::Drive if self.purpose == Purpose::Write => {
                self.go(Screen::Check, cx);
            }
            Screen::Release | Screen::Drive | Screen::End => {
                self.restart(cx);
            }
            Screen::Settings => self.go(self.before_settings, cx)
        }
    }

    /// Opens the settings.
    pub fn open_settings(&mut self, cx: &mut Context<Self>) {
        if self.screen == Screen::Settings || self.is_writing() {
            return;
        }
        self.before_settings = self.screen;
        self.cached = self.options.cache.size();
        self.go(Screen::Settings, cx);
    }

    /// The keys that work everywhere.
    pub fn on_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let keys = &event.keystroke;
        // A key that is held down closes a question or goes back once, not
        // both. X11 does not say which presses are repeated.
        if event.is_held || self.held.as_ref() == Some(&keys.key) {
            return;
        }
        match keys.key.as_str() {
            "escape" if self.question.is_some() => self.answer_no(cx),
            // Nothing under the question is reached.
            _ if self.question.is_some() => return,
            "escape" => self.back(cx),
            "left" if keys.modifiers.alt => self.back(cx),
            _ => return
        }
        self.held = Some(keys.key.clone());
        cx.stop_propagation();
    }

    /// A key was let go.
    pub fn on_key_up(&mut self, event: &KeyUpEvent) {
        if self.held.as_ref() == Some(&event.keystroke.key) {
            self.held = None;
        }
    }

    /// Puts the focus on the button that says no when a question is new, and
    /// back to where it was once there is none. A new page starts with the
    /// focus on nothing, so that Tab goes to the first thing on it.
    pub fn keep_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.placed, true) {
            return;
        }
        if self.question.is_some() {
            self.before = window.focused(cx);
            window.focus(&self.no, cx);
            return;
        }
        let before = self
            .before
            .take()
            .filter(|_| self.over.contains_focused(window, cx))
            .filter(|before| self.focus.contains(before, window))
            .unwrap_or_else(|| self.focus.clone());
        window.focus(&before, cx);
    }

    // MARK: releases

    /// The distribution that was chosen.
    #[must_use]
    pub fn chosen_distribution(&self) -> Option<&Distribution> {
        self.options
            .sources
            .get(self.distribution)
            .map(|source| &source.distribution)
    }

    /// Chooses the distribution at `at` and asks for its releases.
    pub fn choose_distribution(&mut self, at: usize, cx: &mut Context<Self>) {
        self.distribution = at;
        self.purpose = Purpose::Write;
        self.release = None;
        self.lists_others = false;
        self.profile = String::new();
        self.go(Screen::Release, cx);
        self.look_for_releases(cx);
    }

    /// Asks the server which releases there are.
    pub fn look_for_releases(&mut self, cx: &mut Context<Self>) {
        let Some(source) = self.options.sources.get(self.distribution) else {
            return;
        };
        let source = source.clone();
        self.offers = Load::Loading;
        self.newer = None;
        self.turn += 1;
        let turn = self.turn;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let offers = cx
                .background_executor()
                .spawn(async move { source.offers() })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.turn == turn {
                    this.take_offers(offers, cx);
                }
            });
        })
        .detach();
    }

    /// Takes in which releases there are.
    pub fn take_offers(
        &mut self,
        offers: Result<Offers, Error>,
        cx: &mut Context<Self>
    ) {
        cx.notify();
        let offers = match offers {
            Ok(offers) => offers,
            Err(error) => {
                self.offers = Load::Failed(error);
                return;
            }
        };
        let id = self
            .chosen_distribution()
            .map(|d| d.id.clone())
            .unwrap_or_default();
        let mut seen = Seen::load(self.options.seen.clone());
        self.newer = seen.newer_than(&id, &offers);
        if self.newer.is_none() {
            // Not being able to remember is no reason not to go on.
            seen.remember(&id, &offers, false).ok();
        }
        let best = offers.best.id.clone();
        self.offers = Load::Ready(offers);
        self.choose_release(best, cx);
    }

    /// The user agrees to releases older than one that was offered before.
    pub fn accept_older(&mut self, cx: &mut Context<Self>) {
        self.newer = None;
        if let (Some(distribution), Load::Ready(offers)) =
            (self.chosen_distribution(), &self.offers)
        {
            Seen::load(self.options.seen.clone())
                .remember(&distribution.id, offers, true)
                .ok();
        }
        cx.notify();
    }

    /// The release that was chosen.
    #[must_use]
    pub fn chosen_release(&self) -> Option<&Release> {
        self.offers.ready()?.get(self.release.as_ref()?)
    }

    /// Chooses the release `id`, and an edition that it has.
    pub fn choose_release(&mut self, id: ReleaseId, cx: &mut Context<Self>) {
        self.release = Some(id);
        let profiles = self.profiles();
        if !profiles.iter().any(|(id, ..)| *id == self.profile) {
            let usual = self
                .chosen_distribution()
                .and_then(|d| d.profile.iter().find(|p| p.default))
                .map(|p| p.id.clone());
            self.profile = usual
                .filter(|usual| profiles.iter().any(|(id, ..)| id == usual))
                .or_else(|| profiles.first().map(|(id, ..)| id.clone()))
                .unwrap_or_default();
        }
        self.keep_arch();
        cx.notify();
    }

    /// Chooses the edition `id`.
    pub fn choose_profile(&mut self, id: String, cx: &mut Context<Self>) {
        self.profile = id;
        self.keep_arch();
        cx.notify();
    }

    /// Chooses the first computers that there is an image for, unless those
    /// that were chosen have one.
    fn keep_arch(&mut self) {
        let all = self.archs();
        if !all.iter().any(|(id, _)| *id == self.arch) {
            self.arch =
                all.first().map(|(id, _)| id.clone()).unwrap_or_default();
        }
    }

    /// The editions of the chosen release: ids, names and descriptions.
    #[must_use]
    pub fn profiles(&self) -> Vec<(String, String, String)> {
        let (Some(release), Some(distribution)) =
            (self.chosen_release(), self.chosen_distribution())
        else {
            return Vec::new();
        };
        let known = distribution
            .profile
            .iter()
            .filter(|p| release.images.iter().any(|i| i.profile == p.id))
            .map(|p| (p.id.clone(), p.name.clone(), p.description.clone()));
        let mut all: Vec<_> = known.collect();
        // One that is newer than this program goes by its id.
        for image in &release.images {
            if !all.iter().any(|(id, ..)| *id == image.profile) {
                let id = &image.profile;
                all.push((id.clone(), id.clone(), String::new()));
            }
        }
        all
    }

    /// The computers the chosen edition is there for: ids and names.
    #[must_use]
    pub fn archs(&self) -> Vec<(String, String)> {
        let (Some(release), Some(distribution)) =
            (self.chosen_release(), self.chosen_distribution())
        else {
            return Vec::new();
        };
        distribution
            .arch
            .iter()
            .filter(|arch| release.image(&self.profile, &arch.id).is_some())
            .map(|arch| (arch.id.clone(), arch.name.clone()))
            .collect()
    }

    /// The image that was chosen.
    #[must_use]
    pub fn chosen_image(&self) -> Option<&Image> {
        self.chosen_release()?.image(&self.profile, &self.arch)
    }

    /// Whether the chosen image was downloaded before.
    #[must_use]
    pub fn has_image(&self) -> bool {
        self.chosen_image()
            .zip(self.chosen_distribution())
            .is_some_and(|(image, distribution)| {
                self.options.cache.has(&distribution.id, image)
            })
    }

    // MARK: the image

    /// Gets the chosen image and checks it.
    pub fn get_image(&mut self, cx: &mut Context<Self>) {
        // An older release than before is agreed to first.
        if self.newer.is_some() {
            return;
        }
        let (Some(image), Some(release)) =
            (self.chosen_image().cloned(), self.chosen_release())
        else {
            return;
        };
        self.subject = Some(Subject::Release {
            signed_by: release.signed_by,
            image
        });
        self.check(cx);
    }

    /// Takes the user's own file at `path`.
    pub fn take_file(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if self.is_writing() {
            return;
        }
        self.stop_getting();
        self.purpose = Purpose::Write;
        self.forget_drive();
        self.subject = Some(Subject::Own(path));
        self.check(cx);
    }

    /// Asks the desktop for a file.
    pub fn ask_for_file(&mut self, cx: &mut Context<Self>) {
        self.no_file_window = None;
        cx.notify();
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Choose".into())
        });
        cx.spawn(async move |this, cx| {
            // Without an answer the window is closing.
            if let Ok(picked) = picked.await {
                let _ =
                    this.update(cx, |this, cx| this.take_picked(picked, cx));
            }
        })
        .detach();
    }

    /// Takes in what the desktop's window for choosing a file came to:
    /// files, none, or that there is no such window.
    pub fn take_picked(
        &mut self,
        picked: anyhow::Result<Option<Vec<PathBuf>>>,
        cx: &mut Context<Self>
    ) {
        match picked {
            Ok(paths) => {
                if let Some(path) = paths.into_iter().flatten().next() {
                    self.take_file(path, cx);
                }
            }
            Err(error) => {
                // Said on the first page, unless the user went on.
                if self.screen == Screen::Start {
                    self.no_file_window = Some(format!("{error:#}"));
                    cx.notify();
                }
            }
        }
    }

    /// Gets or checks the subject, whatever it is.
    pub fn check(&mut self, cx: &mut Context<Self>) {
        let Some(subject) = self.subject.clone() else {
            return;
        };
        let turn = self.start_job(cx);
        let job = self.job.clone();
        self.getting = true;
        self.checked = Load::Loading;
        self.go(Screen::Check, cx);
        let sources = self.options.sources.clone();
        let cache = self.options.cache.clone();
        let at = self.distribution;
        cx.spawn(async move |this, cx| {
            let checked = cx
                .background_executor()
                .spawn(async move {
                    match subject {
                        Subject::Release { image, .. } => {
                            get(&sources, at, &cache, &image, &job)
                        }
                        Subject::Own(path) => own(&sources, &path, &job)
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.turn == turn {
                    this.getting = false;
                    this.checked = match checked {
                        Ok(checked) => Load::Ready(checked),
                        Err(error) => Load::Failed(error)
                    };
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Stops getting or checking an image. What was downloaded is kept, and
    /// used the next time.
    pub fn stop_getting(&mut self) {
        if std::mem::take(&mut self.getting) {
            self.job.stop();
            self.turn += 1;
        }
    }

    // MARK: drives

    /// Looks for drives as long as they are to be chosen from.
    fn watch_drives(cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(LOOK).await;
                let alive = this.update(cx, |this, cx| {
                    if this.screen == Screen::Drive {
                        this.look_for_drives(cx);
                    }
                });
                if alive.is_err() {
                    return;
                }
            }
        })
        .detach();
    }

    /// Goes to the drives, for `purpose`.
    pub fn choose_drive_for(
        &mut self,
        purpose: Purpose,
        cx: &mut Context<Self>
    ) {
        if purpose == Purpose::Write && self.checked.ready().is_none() {
            return;
        }
        self.purpose = purpose;
        self.forget_drive();
        self.drives = Load::Loading;
        self.go(Screen::Drive, cx);
        self.look_for_drives(cx);
    }

    /// Looks which drives there are.
    pub fn look_for_drives(&mut self, cx: &mut Context<Self>) {
        // A service that hangs is not asked twice.
        if std::mem::replace(&mut self.listing, true) {
            return;
        }
        let drives = Arc::clone(&self.options.drives);
        let image = self.image_path().map(Path::to_path_buf);
        cx.spawn(async move |this, cx| {
            let found = cx
                .background_executor()
                .spawn(async move { drives.list(image.as_deref()) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.listing = false;
                if this.screen == Screen::Drive {
                    this.take_drives(found, cx);
                }
            });
        })
        .detach();
    }

    /// The image that is to be written, if one is.
    fn image_path(&self) -> Option<&Path> {
        (self.purpose == Purpose::Write)
            .then(|| self.checked.ready())
            .flatten()
            .map(|checked| checked.path.as_path())
    }

    /// Takes in which drives there are. A chosen one that is gone is not
    /// chosen any more, and nothing is asked about it.
    pub fn take_drives(
        &mut self,
        found: Result<Vec<Drive>, DriveError>,
        cx: &mut Context<Self>
    ) {
        self.drives = match found {
            Ok(drives) => Load::Ready(drives),
            Err(error) => Load::Failed(error)
        };
        self.keep_drive();
        cx.notify();
    }

    /// Drops the choice of a drive that cannot be chosen now.
    fn keep_drive(&mut self) {
        let Some(chosen) = &self.drive else {
            return;
        };
        let can = self
            .choices()
            .drives
            .iter()
            .any(|drive| drive.identity == *chosen && self.fits(drive));
        if !can {
            self.drive = None;
            self.drive_gone = true;
            if self.question == Some(Question::Erase) {
                self.question = None;
                self.placed = false;
            }
        }
    }

    /// No drive is chosen any more.
    fn forget_drive(&mut self) {
        self.drive = None;
        self.drive_gone = false;
    }

    /// The drives to choose from.
    #[must_use]
    pub fn choices(&self) -> Choices {
        let all = self.drives.ready().cloned().unwrap_or_default();
        drive::choices(all, self.all_drives)
    }

    /// Whether a drive that was just written has to be plugged in again: as
    /// long as it is not among those that are there. Its name and number may
    /// be others then.
    #[must_use]
    pub fn needs_replug(&self) -> bool {
        self.ejected.as_ref().zip(self.drives.ready()).is_some_and(
            |(ejected, drives)| {
                !drives.iter().any(|Drive { identity, .. }| {
                    identity.vendor == ejected.vendor
                        && identity.model == ejected.model
                        && identity.serial == ejected.serial
                        && identity.size == ejected.size
                })
            }
        )
    }

    /// How large a drive must be.
    #[must_use]
    pub fn needs(&self) -> u64 {
        match self.checked.ready() {
            Some(checked) if self.purpose == Purpose::Write => {
                needed(checked.size)
            }
            _ => 0
        }
    }

    /// Whether `drive` is large enough.
    #[must_use]
    pub fn fits(&self, drive: &Drive) -> bool {
        drive.identity.size >= self.needs()
    }

    /// The drive that was chosen, as it is now.
    #[must_use]
    pub fn chosen_drive(&self) -> Option<Drive> {
        let chosen = self.drive.as_ref()?;
        self.choices()
            .drives
            .into_iter()
            .find(|drive| drive.identity == *chosen)
    }

    /// Chooses the drive at `at` of those offered.
    pub fn choose_drive(&mut self, at: usize, cx: &mut Context<Self>) {
        let chosen = self
            .choices()
            .drives
            .into_iter()
            .nth(at)
            .filter(|drive| self.fits(drive));
        if let Some(drive) = chosen {
            self.drive = Some(drive.identity);
            self.drive_gone = false;
            cx.notify();
        }
    }

    /// Offers large and external drives, or not.
    pub fn show_all_drives(&mut self, all: bool, cx: &mut Context<Self>) {
        self.all_drives = all;
        let had = self.drive.is_some();
        self.keep_drive();
        // It did not go away: it is only not offered.
        self.drive_gone &= !had;
        cx.notify();
    }

    // MARK: questions

    /// Asks `question` over the window.
    pub fn ask(&mut self, question: Question, cx: &mut Context<Self>) {
        self.question = Some(question);
        self.placed = false;
        cx.notify();
    }

    /// Asks whether to erase the chosen drive.
    pub fn ask_to_erase(&mut self, cx: &mut Context<Self>) {
        if self.chosen_drive().is_some() {
            self.ask(Question::Erase, cx);
        }
    }

    /// The answer to the question is no.
    pub fn answer_no(&mut self, cx: &mut Context<Self>) {
        self.question = None;
        self.placed = false;
        cx.notify();
    }

    /// The answer to the question is yes.
    pub fn answer_yes(&mut self, cx: &mut Context<Self>) {
        match self.question.take() {
            Some(Question::Erase) => self.work(cx),
            Some(Question::Stop) => self.job.stop(),
            Some(Question::Leave) => {
                self.leaving = true;
                self.job.stop();
            }
            None => {}
        }
        self.placed = false;
        cx.notify();
    }

    /// Whether the window may close now, asked when the user closes it. A
    /// drive that is being written is made empty first.
    pub fn may_close(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.is_writing() {
            self.stop_getting();
            return true;
        }
        if !self.leaving && self.question != Some(Question::Leave) {
            self.ask(Question::Leave, cx);
        }
        false
    }

    // MARK: writing

    /// Whether a drive is being written.
    #[must_use]
    pub fn is_writing(&self) -> bool {
        self.screen == Screen::Work
    }

    /// Whether the job was told to stop.
    #[must_use]
    pub fn is_stopping(&self) -> bool {
        self.job.is_stopped()
    }

    /// Writes the image to the chosen drive, or makes that a normal one. The
    /// user was asked.
    fn work(&mut self, cx: &mut Context<Self>) {
        let Some(drive) = self.drive.clone() else {
            return;
        };
        let checked = self.checked.ready().cloned();
        if self.purpose == Purpose::Write && checked.is_none() {
            return;
        }
        let turn = self.start_job(cx);
        self.go(Screen::Work, cx);
        let job = self.job.clone();
        let purpose = self.purpose;
        let drives = Arc::clone(&self.options.drives);
        cx.spawn(async move |this, cx| {
            let outcome = cx
                .background_executor()
                .spawn(async move {
                    let request =
                        match checked.filter(|_| purpose == Purpose::Write) {
                            Some(checked) => Request::Write {
                                image: checked.path,
                                sha512: checked.sha512,
                                drive
                            },
                            None => Request::Restore {
                                drive,
                                label: LABEL.to_string()
                            }
                        };
                    elevated::run(drives, &request, &job)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.turn == turn {
                    this.take_outcome(outcome, cx);
                }
            });
        })
        .detach();
    }

    /// Takes in how writing went.
    pub fn take_outcome(
        &mut self,
        outcome: Result<(), WriteError>,
        cx: &mut Context<Self>
    ) {
        // It is ejected now, and does not show up until it is plugged in
        // again.
        self.ejected = self
            .drive
            .clone()
            .filter(|_| outcome.is_ok() && self.purpose == Purpose::Write);
        self.outcome = outcome;
        self.go(Screen::End, cx);
        if self.leaving {
            cx.quit();
        }
    }

    /// Tries again what did not work: with the drives, where one has to be
    /// chosen anew.
    pub fn try_again(&mut self, cx: &mut Context<Self>) {
        self.choose_drive_for(self.purpose, cx);
    }

    // MARK: jobs

    /// Begins a new job, and shows how far it is as long as it runs. Returns
    /// its number.
    fn start_job(&mut self, cx: &mut Context<Self>) -> usize {
        self.turn += 1;
        self.job = Job::new();
        self.pace = Pace::default();
        let turn = self.turn;
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                let goes_on = this.update(cx, |this, cx| {
                    let runs = this.turn == turn
                        && (this.getting || this.is_writing());
                    if runs {
                        this.tick(Instant::now(), cx);
                    }
                    runs
                });
                if !goes_on.unwrap_or(false) {
                    return;
                }
            }
        })
        .detach();
        turn
    }

    /// Looks how far the job is.
    pub fn tick(&mut self, now: Instant, cx: &mut Context<Self>) {
        self.pace.note(now, self.job.progress());
        cx.notify();
    }

    /// What a screen reader says while something is done: every step, and
    /// every tenth of it.
    #[must_use]
    pub fn said(&self) -> String {
        let progress = self.pace.progress();
        let what = match (self.screen, progress.step) {
            (Screen::Check, _) if !self.getting => return String::new(),
            (Screen::Check | Screen::Work, _) => step_name(progress.step),
            _ => return String::new()
        };
        match percent(progress) {
            Some(percent) if percent >= 10 => {
                format!("{what}, {}%", percent / 10 * 10)
            }
            _ => what.to_string()
        }
    }

    // MARK: settings

    /// Deletes the downloaded images.
    pub fn delete_downloads(&mut self, cx: &mut Context<Self>) {
        // One that is to be written is not deleted under the user.
        self.stop_getting();
        let cache = self.options.cache.clone();
        // It waits for a download to stop.
        cx.spawn(async move |this, cx| {
            let left = cx
                .background_executor()
                .spawn(async move {
                    cache.clear().ok();
                    cache.size()
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.cached = left;
                cx.notify();
            });
        })
        .detach();
        self.before_settings = Screen::Start;
        self.subject = None;
        self.checked = Load::Loading;
        cx.notify();
    }

    /// Chooses the theme and keeps it.
    pub fn choose_appearance(
        &mut self,
        appearance: Appearance,
        window: &mut Window,
        cx: &mut Context<Self>
    ) {
        self.settings.appearance = appearance;
        if let Some(path) = &self.options.settings {
            // Not being able to remember is no reason not to change it.
            self.settings.save(path).ok();
        }
        self.apply_appearance(window, cx);
    }

    /// Turns the theme on that was chosen.
    pub fn apply_appearance(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>
    ) {
        let mode = match self.settings.appearance {
            Appearance::Light => ThemeMode::Light,
            Appearance::Dark => ThemeMode::Dark,
            Appearance::Night => ThemeMode::Night,
            Appearance::Desktop => window.appearance().into()
        };
        theme::set_mode(mode, cx);
        cx.notify();
    }
}

/// What the step `step` is called.
#[must_use]
pub fn step_name(step: Step) -> &'static str {
    match step {
        Step::Preparing => "Getting ready",
        Step::Downloading => "Downloading",
        Step::Checking => "Checking",
        Step::Writing => "Writing",
        Step::ReadingBack => "Checking what was written",
        Step::Finishing => "Finishing"
    }
}

/// Gets `image` of the source at `at`.
fn get(
    sources: &[Source],
    at: usize,
    cache: &Cache,
    image: &Image,
    job: &Job
) -> Result<Checked, NoImage> {
    let source = sources
        .get(at)
        .ok_or(NoImage::Error(Error::NothingOffered))?;
    let path = cache
        .get(source.web(), &source.distribution.id, image, job)
        .map_err(NoImage::Error)?;
    let size = std::fs::metadata(&path)
        .map_err(|e| {
            NoImage::Error(Error::File {
                file: path.display().to_string(),
                detail: e.to_string()
            })
        })?
        .len();
    Ok(Checked {
        path,
        sha512: image.sha512.clone(),
        size,
        own: None
    })
}

/// Looks at the user's own file at `path`.
fn own(sources: &[Source], path: &Path, job: &Job) -> Result<Checked, NoImage> {
    let looks = look(path).map_err(NoImage::Error)?;
    if looks.label.is_none() && !looks.disk {
        return Err(NoImage::OtherFile);
    }
    let own = examine(sources, path, job).map_err(NoImage::Error)?;
    Ok(Checked {
        path: own.path.clone(),
        sha512: own.digests.sha512.clone(),
        size: own.digests.size,
        own: Some(own)
    })
}
