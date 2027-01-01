//! The window: where it is, what it knows, and what it is doing.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use anyhow::{Result, anyhow};
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::prelude::*;
use gpui_kit::{
    Context, Entity, FocusHandle, KeyDownEvent, PathPromptOptions,
    ScrollHandle, SharedString, Subscription, Window, point, px
};
use napled::ThemeMode;
use serde_json::Value;
use zoi_core::progress::{self, Cancel, Event, Phase};
use zoi_core::types::Scope;

use crate::archive::Archive;
use crate::asks::Asked;
use crate::catalogue::{Catalogue, Filter};
use crate::config::Config;
use crate::failure::{Around, Failure, Step, Tried};
use crate::firmware::Finish;
use crate::flatpak::change::Mark;
use crate::flatpak::links::{Link, Wish};
use crate::flatpak::permissions::Sandbox;
use crate::flatpak::protocol::Part;
use crate::flatpak::repo::Repo;
use crate::flatpak::source::Facts;
use crate::flatpak::updates::{Want, Wanted};
use crate::flatpak::versions::Build;
use crate::flatpak::{
    self, Coming, Known, Newer, Order, Outdated, Ref, overrides, same
};
use crate::form::{self, Drafts, Field, Takes, Target};
use crate::inside::{self, Inside};
use crate::look::{Holders, Manual};
use crate::machine::{self, Personal};
use crate::model::{
    Action, Category, Change, Choices, HeldBack, Kind, NewZoi, Purpose,
    Software, Task, Update
};
use crate::opening::{self, APPSTREAM, Opening};
use crate::pages::details::shots::Shots;
use crate::pages::firmware::Firmware;
use crate::pages::flatpak::rights::addition;
use crate::pages::review::listed;
use crate::pages::settings::set_up_terminal;
use crate::pages::snap::Snaps;
use crate::pages::{maintenance, sources};
use crate::pictures::Pictures;
use crate::plan::Planned;
use crate::process::{Cancelled, Said, Stopper, plain};
use crate::questions::{self, Question};
use crate::reads::{self, Reads};
use crate::settings::{Appearance, Settings};
use crate::upkeep::{self, Place, Upkeep};
use crate::zoi::{self, Knowledge, Offered, Source};
use crate::{firmware, rights, snap, theme, timer};

/// How much of a long list is shown at first, and added at a time.
pub const PAGE: usize = 60;

/// How often it looks whether packages were changed elsewhere.
const WATCH: Duration = Duration::from_secs(5);

/// The setting of Zoi that sends usage and crash reports.
pub const REPORTS: &str = "telemetry_enabled";

/// How it is started.
#[derive(Debug, Clone)]
pub struct Options {
    /// The distribution's set-up.
    pub config: Config,
    /// Where fetched pictures and catalogues are kept.
    pub cache: PathBuf,
    /// Where the user's settings are kept, if anywhere.
    pub settings: Option<PathBuf>,
    /// Today, in days since 1970-01-01: which application is featured.
    pub day: u64,
    /// Whether to ask Zoi, and carry out what is chosen. Off in tests.
    pub live: bool,
    /// Whether snapshots of the system are taken before it changes.
    pub snapshots: bool
}

/// Where the window is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum View {
    /// The front page.
    Discover,
    /// Everything of one kind.
    Browse(Kind),
    /// Everything for one purpose.
    Category(Category),
    /// What the search finds.
    Search,
    /// One piece of software, by its source.
    Details(String),
    /// A package's manual, by its source.
    Manual(String),
    /// What an application of Flatpak may do, or all of them.
    Rights(Option<Box<flatpak::Installed>>),
    /// The versions there are of something that Flatpak has installed.
    Versions(Box<flatpak::Installed>),
    /// What there is to look after of an installed snap, by its name.
    Snap(String),
    /// One of Flatpak's sources.
    Source {
        /// Its name.
        name: String,
        /// Where it is set up.
        at: flatpak::Installation
    },
    /// What is installed.
    Installed,
    /// What is outdated.
    Updates,
    /// What was changed.
    History,
    /// Where software comes from.
    Sources(sources::Tab),
    /// What `system.lua` declares.
    System,
    /// What `home.lua` declares.
    Home,
    /// Looking after the computer and Zoi.
    Maintenance(maintenance::Tab),
    /// What stays in the terminal.
    Terminal,
    /// The user's settings.
    Settings
}

/// Something read in the background.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Load<T> {
    /// It is being read.
    Loading,
    /// It is here.
    Ready(T),
    /// It could not be read, and why.
    Failed(String)
}

impl<T> Load<T> {
    /// It, when it is here.
    pub fn ready(&self) -> Option<&T> {
        match self {
            Self::Ready(value) => Some(value),
            Self::Loading | Self::Failed(_) => None
        }
    }
}

/// What is shown over the window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Dialog {
    /// Installing something, and where to.
    Install {
        /// What to install.
        source: String,
        /// The scope chosen.
        scope: Scope
    },
    /// Installing something with Flatpak, or removing it.
    Flatpak {
        /// What it is about.
        source: String,
        /// What is done then.
        change: flatpak::Change
    },
    /// Installing a snap, updating one that wants to do more than before, or
    /// removing one.
    Snap {
        /// What it is about.
        source: String,
        /// What is done then.
        order: snap::Order
    },
    /// Showing what changes of what applications may do come to, before they
    /// are saved.
    Rights(Box<rights::Review>),
    /// Allowing something of this kind that is typed.
    AddRight(overrides::Kind),
    /// Installing what a file has in it.
    Bundle {
        /// What it says.
        bundle: Box<flatpak::bundle::Bundle>,
        /// Where to.
        to: flatpak::Installation
    },
    /// Installing the package that a file has in it.
    Archive {
        /// What Zoi says of it.
        file: Box<Archive>,
        /// The scope chosen.
        scope: Scope,
        /// Whether the person said they trust where it is from.
        trusted: bool
    },
    /// Asking before something is taken away or back.
    Confirm {
        /// The question.
        title: String,
        /// What it means.
        text: String,
        /// The button's text.
        yes: String,
        /// What is done then.
        action: Action
    },
    /// Asking before a change is undone that brings back versions with known
    /// security problems.
    Undo {
        /// The question.
        title: String,
        /// What it does.
        text: String,
        /// The problems, a sentence each.
        problems: Vec<String>,
        /// What is done then.
        action: Action
    },
    /// Something went wrong.
    Failure(Failure),
    /// Zoi stopped to ask, before it changed anything.
    Asked {
        /// What was being done.
        title: String,
        /// What it asks.
        asked: Asked,
        /// What is done when the person wants to go on.
        tried: Tried
    },
    /// Using another remote with Flatpak.
    Remote {
        /// What its file says.
        repo: Box<Repo>,
        /// Its name here.
        name: String,
        /// Whom it is for.
        to: flatpak::Installation,
        /// What needs it, when it is not added for its own sake.
        purpose: Option<opening::Purpose>
    },
    /// Flatpak's updates want more than before. Nothing was changed.
    Wanted {
        /// What each wants.
        wants: Vec<Want>,
        /// What is done when the person agrees to it.
        order: Order
    },
    /// What a command printed.
    Output {
        /// What it was for.
        title: String,
        /// Its lines.
        log: Vec<String>
    },
    /// Something to know or to do now.
    Told {
        /// What it is about.
        title: String,
        /// It, as sentences.
        lines: Vec<String>
    },
    /// Installing newer firmware for the device that fwupd calls this.
    Firmware(String),
    /// Changing a setting.
    Edit(Field),
    /// Adding something to a file.
    Add {
        /// The file.
        target: Target,
        /// The block of it.
        block: &'static str
    },
    /// Asking for a line that a command needs.
    Ask(Question),
    /// A screenshot, large.
    Shot {
        /// Of what.
        source: String,
        /// Which one.
        index: usize
    }
}

/// The question whether `sources`, known by `titles`, are to be installed in
/// `scope`, or removed from it.
fn several(
    sources: Vec<String>,
    titles: &[String],
    scope: Scope,
    removes: bool,
    declare: bool
) -> Dialog {
    let does = if removes { "Remove" } else { "Install" };
    let whom = if scope == Scope::System {
        "for everyone on this PC"
    } else {
        "for you"
    };
    let what = match titles {
        [one] => one.clone(),
        all => format!("{} packages", all.len())
    };
    let more = if removes {
        " Packages nothing else needs go with them. Your own files stay, and \
         History can bring them back."
    } else {
        ""
    };
    Dialog::Confirm {
        title: format!("{does} {what} {whom}?"),
        text: format!("{}.{more}", listed(titles)),
        yes: does.to_string(),
        action: Action::Several {
            sources,
            scope,
            removes,
            declare
        }
    }
}

/// Whether the window is to close although something is being done.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Closing {
    /// It is not.
    #[default]
    No,
    /// It asks, over everything else, what to do.
    Asking,
    /// It closes once everything is done.
    WhenDone
}

/// How far something being done is, as Zoi tells it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Progress {
    /// What Zoi is doing.
    pub phase: Option<Phase>,
    /// How much of it is done, from 0 to 100, once that is known.
    pub percent: Option<u8>,
    /// Whether it can still be cancelled, with nothing changed.
    pub can_cancel: bool,
    /// Whether it was cancelled, and Zoi is about to stop.
    pub cancelled: bool,
    /// Whether the command that told this has ended.
    pub ended: bool,
    /// Whether it has changed something. With Flatpak that stays, and snapd
    /// undoes it.
    pub changed: bool
}

/// Something being done.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Job {
    /// What.
    pub action: Action,
    /// What was chosen besides.
    pub choices: Choices,
    /// In words ("Installing btop").
    pub title: String,
    /// What Zoi printed.
    pub log: Vec<String>,
    /// What the packages it installed or updated tell the user: each by its
    /// source, with the text.
    pub messages: Vec<(String, String)>,
    /// How far it is.
    pub progress: Progress,
    /// Whether one button started it together with others: cancelled, those
    /// after it are not done either.
    pub together: bool
}

impl Job {
    /// Whether it changes something, not only shows it.
    #[must_use]
    pub fn changes(&self) -> bool {
        !self.action.only_reads()
    }

    /// Whether it adds a remote to Flatpak.
    fn adds_remote(&self) -> bool {
        matches!(
            &self.action,
            Action::Flatpak(Order {
                change: flatpak::Change::AddRemote { .. },
                ..
            })
        )
    }

    /// Takes in what Zoi says about it.
    pub fn hear(&mut self, said: Said) {
        match said {
            Said::Line(line) | Said::Ask(line) => self.log.push(line),
            Said::Progress(line) => self.note(&line),
            Said::GoesOn => self.progress.cancelled = false
        }
    }

    /// Takes in how far it is.
    fn note(&mut self, line: &progress::Line) {
        let progress = &mut self.progress;
        match &line.event {
            // The next of its commands: the sync before an update has ended.
            Event::Start { .. } if progress.ended => {
                *progress = Progress {
                    cancelled: progress.cancelled,
                    ..Progress::default()
                };
            }
            Event::Phase { phase, cancel } => {
                progress.phase = Some(*phase);
                progress.changed |= *phase == Phase::Change;
                progress.can_cancel =
                    *cancel == Cancel::Now && zoi::can_cancel(&self.action);
            }
            Event::Message { package, text } => {
                self.messages.push((package.clone(), text.clone()));
            }
            Event::End { .. } => {
                progress.ended = true;
                progress.can_cancel = false;
                return;
            }
            _ => {}
        }
        progress.percent = line.percent.or(progress.percent);
    }

    /// Whether it is a part of updating everything there is.
    pub fn updates_all(&self) -> bool {
        self.together
            || matches!(&self.action, Action::Update { sources, .. }
                if sources.is_empty())
    }
}

/// What is about to be done, and what Zoi says it comes to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reviewed {
    /// What is about to be done.
    pub action: Action,
    /// Zoi's plan of it; `None` where Zoi has nothing to tell.
    pub plan: Load<Option<Planned>>,
    /// Whether the plan is made again, for what was just picked in it.
    pub again: bool,
    /// The plan before that.
    before: Option<Planned>,
    /// Why what was picked last cannot be had.
    pub refused: Option<String>,
    /// Whether the packages that come or go too are listed.
    pub listed: bool
}

impl Reviewed {
    /// Whether it is not known yet what is agreed to.
    #[must_use]
    pub fn is_open(&self) -> bool {
        self.again || self.plan == Load::Loading
    }

    /// Takes in the plan that was made. What was picked is taken back where
    /// Zoi cannot do it: the rest can still be done.
    pub fn take(&mut self, plan: Result<Option<Planned>>) {
        self.again = false;
        let before = self.before.take();
        self.refused = None;
        self.plan = match (plan, before) {
            (Ok(plan), _) => Load::Ready(plan),
            (Err(e), Some(before)) => {
                self.refused = Some(format!("{e:#}"));
                Load::Ready(Some(before))
            }
            (Err(e), None) => Load::Failed(format!("{e:#}"))
        };
    }
}

/// A line being typed in a dialog.
pub struct Entry {
    /// What it is.
    pub label: SharedString,
    /// The field.
    pub state: Entity<InputState>,
    /// Listens for the Enter key.
    _submit: Subscription
}

/// The Software Center.
pub struct SoftwareCenter {
    /// How it was started.
    pub options: Options,
    /// The user's settings.
    pub settings: Settings,
    /// What is on offer.
    pub catalogue: Load<Catalogue>,
    /// What of it Zoi has. Everything Zoi is asked is about this.
    own: Arc<Vec<Software>>,
    /// What Flatpak has, as far as it is known yet.
    pub flatpak: Arc<Known>,
    /// Whether Flatpak has been looked at.
    flatpak_read: bool,
    /// What is known of snaps.
    pub snaps: Snaps,
    /// What is known of the devices' firmware.
    pub firmware: Firmware,
    /// Where it comes from.
    pub sources: Vec<Source>,
    /// The extensions of Zoi on offer.
    pub extensions: Vec<Offered>,
    /// What is outdated.
    pub updates: Load<Vec<Update>>,
    /// What could not be checked for updates, each with the reason.
    pub unchecked: Vec<String>,
    /// The updates that do not go with other software now.
    pub held_back: Vec<HeldBack>,
    /// The software ticked in a list, by source, while some is chosen.
    pub chosen: Option<Vec<String>>,
    /// The updates ticked, by source and scope, while some are chosen.
    pub picked: Option<Vec<(String, Scope)>>,
    /// The updates that were downloaded, by source and version.
    downloaded: Vec<(String, String)>,
    /// The newer Zoi, if there is one that Zoi has to fetch itself.
    pub new_zoi: Option<NewZoi>,
    /// Whether that was looked for.
    zoi_checked: bool,
    /// Whether it is being looked for updates: what is shown can be old.
    pub checking: bool,
    /// How often everything was read, to tell the last time apart.
    round: usize,
    /// Whether the file of a remote is being fetched.
    pub fetching: bool,
    /// What of Flatpak's is outdated.
    pub outdated: Outdated,
    /// Whether Flatpak's remotes are being asked for new versions.
    pub asking: bool,
    /// The scopes whose outdated runtimes are listed one by one.
    pub runtimes_open: Vec<Scope>,
    /// The software all of whose add-ons are listed.
    pub add_ons_open: Option<String>,
    /// Whether the lists of what Flatpak's remotes offer are being fetched.
    pub listing: bool,
    /// Whether those are fetched next time however new they are.
    pub fetch_lists: bool,
    /// Whether the lists of software were fetched because there were none.
    fetched_first: bool,
    /// How many bytes of settings and files the Flatpaks of the open page
    /// keep, if any, by ID.
    pub data: BTreeMap<String, Load<Option<u64>>>,
    /// The versions the open page lists.
    pub builds: Load<Vec<Build>>,
    /// What else there is to know of the source whose page is open.
    pub facts: Load<Facts>,
    /// What the open page tells an application may do.
    pub rights: Load<rights::Shown>,
    /// Whether that is what holds for everyone.
    pub rights_everyone: bool,
    /// What of such pages is changed and not saved yet.
    pub right_drafts: BTreeMap<rights::Of, overrides::Drafts>,
    /// Whether some of it is being saved.
    pub saves_rights: bool,
    /// Whether files are taken back from an application right now.
    pub takes_back: bool,
    /// How often Flatpak was looked at.
    flatpak_round: usize,
    /// What was changed.
    pub history: Load<Vec<Change>>,
    /// The pictures.
    pub pictures: Entity<Pictures>,
    /// Where the window is.
    pub view: View,
    /// Where it was before.
    pub back: Vec<View>,
    /// What lists are limited to.
    pub filter: Filter,
    /// How much of a list is shown.
    pub shown: usize,
    /// The search field.
    pub search: Entity<InputState>,
    /// What is searched for.
    pub query: String,
    /// The packages that have a command or file, by what was searched for.
    pub within: Option<(String, Load<Holders>)>,
    /// The manual that was opened last.
    pub manual: Option<Manual>,
    /// What is over the window.
    pub dialog: Option<Dialog>,
    /// What the dialog is about to do, where Zoi's plan of it is shown.
    pub review: Option<Reviewed>,
    /// What the remote says of the Flatpak the dialog is about to install.
    pub coming: Option<Load<Coming>>,
    /// What the sandbox of what a remote offers is worth, by the remote's
    /// name, where the remote said what it may do.
    pub sandboxes: HashMap<(String, Ref), Sandbox>,
    /// What was asked about that.
    asked_about: HashSet<(String, Ref)>,
    /// How often one of the two was asked for: only the last counts.
    planned: usize,
    /// What is shown once that is closed, in order.
    later: VecDeque<Dialog>,
    /// Whether the window is to close.
    pub closing: Closing,
    /// When packages had last been changed as everything was read.
    seen: Vec<Option<SystemTime>>,
    /// What is being done, the first at this moment.
    pub jobs: VecDeque<Job>,
    /// Whether the first job has been started.
    working: bool,
    /// Cancels it.
    stopper: Arc<Stopper>,
    /// Whether a notification tells the user of updates once a day; `None`
    /// where they cannot choose, or until it is known.
    pub notifies: Option<bool>,
    /// Whether that is being changed.
    switching: bool,
    /// How often that was looked up or changed: only the last counts.
    looked: usize,
    /// A package to show as soon as it is known.
    pub wanted: Option<String>,
    /// A file that was opened, until what it names is shown.
    pub opening: Option<Opening>,
    /// The application that the last one named.
    pub brought: Option<Wish>,
    /// What the configuration files say.
    pub personal: Personal,
    /// What else the pages show.
    pub reads: Reads,
    /// What the installed package whose page was opened last is made of.
    pub inside: Option<(String, Load<Inside>)>,
    /// How often that was read: only the last counts.
    opened: usize,
    /// What the tabs of Maintenance and the System page show.
    pub upkeep: Upkeep,
    /// How often that was read: only the last counts.
    looks: usize,
    /// What `system.lua` declares, once the administrator let it be read.
    pub machine: Option<Value>,
    /// Changes to the files not carried out yet.
    pub drafts: Drafts,
    /// Whether the settings page shows the system's settings.
    pub for_everyone: bool,
    /// The lines of the dialog.
    pub entries: Vec<Entry>,
    /// What is wrong with them.
    pub entry_error: Option<String>,
    /// How far the page is scrolled.
    pub scroll: ScrollHandle,
    /// The screenshots on it.
    pub shots: Shots,
    /// The keyboard's place when nothing else has it.
    pub focus: FocusHandle,
    /// Its place in what is over the window.
    pub over: FocusHandle,
    /// Where it was before something was over the window.
    before: Option<FocusHandle>,
    /// Whether it was put where it belongs since that changed.
    placed: bool,
    /// What the window listens to.
    _subscriptions: Vec<Subscription>
}

impl SoftwareCenter {
    /// A window started with `options`, reading what Zoi knows when they
    /// are for real use.
    pub fn new(
        options: Options,
        window: &mut Window,
        cx: &mut Context<Self>
    ) -> Self {
        let settings = Settings::load(options.settings.as_deref());
        let pictures = Pictures::new(options.cache.clone(), options.live, cx);
        let search = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Search apps, tools and packages")
        });
        let subscriptions = vec![
            cx.subscribe_in(
                &search,
                window,
                |this, search, event: &InputEvent, _, cx| {
                    if matches!(event, InputEvent::Change) {
                        let query = search.read(cx).value().to_string();
                        this.searched(query, cx);
                    }
                }
            ),
            cx.observe(&pictures, |_, _, cx| cx.notify()),
            cx.observe_window_appearance(window, |this, window, cx| {
                this.apply_appearance(window, cx);
            }),
        ];
        let live = options.live;
        let mut this = Self {
            options,
            settings,
            catalogue: Load::Loading,
            own: Arc::default(),
            flatpak: Arc::default(),
            flatpak_read: false,
            snaps: Snaps::new(live),
            firmware: Firmware::default(),
            sources: Vec::new(),
            extensions: Vec::new(),
            updates: Load::Loading,
            unchecked: Vec::new(),
            held_back: Vec::new(),
            picked: None,
            chosen: None,
            downloaded: Vec::new(),
            new_zoi: None,
            zoi_checked: false,
            checking: false,
            round: 0,
            outdated: Outdated::default(),
            asking: false,
            fetching: false,
            runtimes_open: Vec::new(),
            add_ons_open: None,
            listing: false,
            fetch_lists: false,
            fetched_first: false,
            data: BTreeMap::new(),
            builds: Load::Loading,
            facts: Load::Loading,
            rights: Load::Loading,
            rights_everyone: false,
            right_drafts: BTreeMap::new(),
            saves_rights: false,
            takes_back: false,
            flatpak_round: 0,
            history: Load::Loading,
            pictures,
            view: View::Discover,
            back: Vec::new(),
            filter: Filter::default(),
            shown: PAGE,
            search,
            query: String::new(),
            within: None,
            manual: None,
            dialog: None,
            review: None,
            coming: None,
            sandboxes: HashMap::new(),
            asked_about: HashSet::new(),
            planned: 0,
            later: VecDeque::new(),
            closing: Closing::No,
            seen: Vec::new(),
            jobs: VecDeque::new(),
            working: false,
            stopper: Arc::default(),
            notifies: None,
            switching: false,
            looked: 0,
            wanted: None,
            opening: None,
            brought: None,
            personal: Personal::default(),
            reads: Reads::default(),
            inside: None,
            opened: 0,
            upkeep: Upkeep::default(),
            looks: 0,
            machine: None,
            drafts: Drafts::default(),
            for_everyone: false,
            entries: Vec::new(),
            entry_error: None,
            scroll: ScrollHandle::new(),
            shots: Shots::default(),
            focus: cx.focus_handle(),
            over: cx.focus_handle(),
            before: None,
            placed: true,
            _subscriptions: subscriptions
        };
        this.apply_appearance(window, cx);
        window.focus(&this.focus, cx);
        // The window asks before it closes.
        let center = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            center
                .update(cx, |this, cx| this.may_close(window, cx))
                .unwrap_or(true)
        });
        if live {
            this.reload(cx);
            Self::watch(cx);
        }
        this
    }

    // MARK: closing

    /// Whether something is being changed, or waits for it.
    fn is_changing(&self) -> bool {
        self.jobs.iter().any(Job::changes)
    }

    /// Whether the window may close now, asked when the user closes it.
    /// When not, it asks what to do.
    pub fn may_close(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>
    ) -> bool {
        if !self.is_changing() {
            return true;
        }
        if self.closing != Closing::Asking {
            self.remember_focus(window, cx);
        }
        self.closing = Closing::Asking;
        // Keys must not reach a line of the dialog under the question.
        window.focus(&self.over, cx);
        cx.notify();
        false
    }

    /// Keeps the window open after all.
    pub fn stay(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.closing = Closing::No;
        self.placed = false;
        if let Some(entry) = self.entries.first() {
            entry.state.update(cx, |state, cx| state.focus(window, cx));
        }
        cx.notify();
    }

    /// Closes the window once everything is done.
    pub fn leave_when_done(&mut self, cx: &mut Context<Self>) {
        self.closing = Closing::WhenDone;
        self.placed = false;
        self.leave_if_done(cx);
        cx.notify();
    }

    /// Ends the program if it was asked to and everything is done, unless
    /// there is something to read about it.
    fn leave_if_done(&mut self, cx: &mut Context<Self>) {
        if self.closing != Closing::WhenDone || !self.jobs.is_empty() {
            return;
        }
        if self.dialog.is_none() && self.later.is_empty() {
            cx.quit();
        } else {
            self.closing = Closing::No;
        }
    }

    // MARK: reading

    /// Reads everything again whenever packages were changed elsewhere, such
    /// as by `zoi` in a terminal.
    fn watch(cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(WATCH).await;
                let Ok((flatpak, snaps)) = this.update(cx, |this, _| {
                    (Arc::clone(&this.flatpak), this.snaps.watched())
                }) else {
                    return;
                };
                let (now, is_old, snaps_are_old) = cx
                    .background_spawn(async move {
                        let snaps_are_old = snaps
                            .is_some_and(|(place, mark)| place.mark() != mark);
                        (zoi::last_changes(), flatpak.is_old(), snaps_are_old)
                    })
                    .await;
                let alive = this.update(cx, |this, cx| {
                    // After a job of its own it reads everything anyway.
                    if !this.jobs.is_empty() {
                        return;
                    }
                    if this.seen != now {
                        this.reload(cx);
                        return;
                    }
                    if is_old {
                        this.look_at_flatpak(cx);
                    }
                    if snaps_are_old {
                        this.look_at_snaps(cx);
                    }
                });
                if alive.is_err() {
                    return;
                }
            }
        })
        .detach();
    }

    /// Fetches the application catalogues that the system does not have, or
    /// only in an older version, and reads what is on offer again when there
    /// are new ones.
    fn fetch_catalogues(&self, cx: &mut Context<Self>) {
        let cache = self.options.cache.clone();
        let round = self.round;
        cx.spawn(async move |this, cx| {
            let read = cx
                .background_spawn(async move {
                    if !zoi::fetch_catalogues(&cache) {
                        return None;
                    }
                    let knowledge = zoi::read(&cache).ok()?;
                    let history = zoi::history(&knowledge.software);
                    Some((knowledge, history))
                })
                .await;
            let Some((knowledge, history)) = read else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                if this.round != round {
                    // What was read again meanwhile is newer, but may not
                    // have the new catalogues.
                    this.reload(cx);
                    return;
                }
                this.learn(knowledge);
                this.history = Load::Ready(history);
                cx.notify();
            });
        })
        .detach();
    }

    /// Reads everything again, keeping what is shown until it is here.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.seen = zoi::last_changes();
        self.round += 1;
        self.checking = true;
        let round = self.round;
        self.pictures.update(cx, |pictures, _| pictures.retry());
        self.look_for_zoi(cx);
        self.look_after(cx);
        self.look_at_flatpak(cx);
        self.look_at_snaps(cx);
        self.look_at_firmware(false, cx);
        let cache = self.options.cache.clone();
        cx.spawn(async move |this, cx| {
            let (read, personal, reads) = cx
                .background_spawn(async move {
                    (zoi::read(&cache), machine::read(), reads::read())
                })
                .await;
            let software = this.update(cx, |this, cx| {
                if this.round != round {
                    // Another reload began later and knows better.
                    return None;
                }
                this.personal = personal;
                this.reads = reads;
                match read {
                    Ok(knowledge) => {
                        this.learn(knowledge);
                        this.fetch_first_lists(cx);
                    }
                    Err(e) => {
                        if this.catalogue.ready().is_none() {
                            this.catalogue = Load::Failed(format!("{e:#}"));
                        }
                    }
                }
                this.go_on_opening(cx);
                this.go_on_to_snap(cx);
                this.look_inside(cx);
                // Not before: the packages can be shown without them.
                this.fetch_catalogues(cx);
                cx.notify();
                Some(Arc::clone(&this.own))
            });
            let Ok(Some(software)) = software else {
                return;
            };
            let named = Arc::clone(&software);
            let history = cx
                .background_spawn(async move { zoi::history(&named) })
                .await;
            let latest = this.update(cx, |this, cx| {
                let latest = this.round == round;
                if latest {
                    this.history = Load::Ready(history);
                    cx.notify();
                }
                latest
            });
            // Zoi takes a while to work the updates out. What was read again
            // meanwhile is newer.
            if !latest.unwrap_or_default() {
                return;
            }
            let updates = cx
                .background_spawn(async move { zoi::updates(&software) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.round != round {
                    return;
                }
                this.checking = false;
                this.updates = match updates {
                    Ok(found) => {
                        this.unchecked = found.unchecked;
                        this.held_back = found.held_back;
                        Load::Ready(found.updates)
                    }
                    Err(e) => Load::Failed(format!("{e:#}"))
                };
                cx.notify();
            });
        })
        .detach();
    }

    /// Looks for a newer Zoi, unless that was done.
    fn look_for_zoi(&mut self, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.zoi_checked, true) {
            return;
        }
        cx.spawn(async move |this, cx| {
            let found =
                cx.background_spawn(async move { zoi::newer_zoi() }).await;
            let _ = this.update(cx, |this, cx| {
                match found {
                    Ok(found) => this.new_zoi = found,
                    // Without a connection: the next time then.
                    Err(_) => this.zoi_checked = false
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Reads what Flatpak has, apart from everything of Zoi's: neither waits
    /// for the other. What is on this computer comes first; what only the
    /// remotes know can take a while.
    fn look_at_flatpak(&mut self, cx: &mut Context<Self>) {
        self.flatpak_round += 1;
        let round = self.flatpak_round;
        let cache = self.options.cache.join("flatpak");
        cx.spawn(async move |this, cx| {
            let from = cache.clone();
            let known =
                cx.background_spawn(async move { Known::read(&from) }).await;
            let first = this.update(cx, |this, cx| {
                if this.flatpak_round != round {
                    return None;
                }
                // The sizes known before are better than none.
                let details = this.flatpak.details.clone();
                let known = Arc::new(Known { details, ..known });
                this.learn_flatpak(Arc::clone(&known));
                this.go_on_after_reading(cx);
                this.look_at_data(cx);
                this.look_at_source(cx);
                this.asking = known.found.ready().is_some();
                this.listing = this.asking;
                cx.notify();
                Some(known)
            });
            let Ok(Some(first)) = first else {
                return;
            };
            if first.found.ready().is_none() {
                return;
            }
            let known = Known::clone(&first);
            let known =
                cx.background_spawn(async move { known.newest() }).await;
            let newest = this.update(cx, |this, cx| {
                if this.flatpak_round != round {
                    return None;
                }
                this.asking = false;
                cx.notify();
                let known = Arc::new(known);
                if known != first {
                    this.learn_flatpak(Arc::clone(&known));
                }
                Some(known)
            });
            let Ok(Some(newest)) = newest else {
                return;
            };
            // Last, as nothing that is installed waits for it.
            let known = Known::clone(&newest);
            let Ok(all) = this.read_with(cx, |this, _| this.fetch_lists) else {
                return;
            };
            let known = cx
                .background_spawn(async move { known.refreshed(&cache, all) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.flatpak_round != round {
                    return;
                }
                this.listing = false;
                if all {
                    this.fetch_lists = false;
                }
                if known != *newest {
                    this.learn_flatpak(Arc::new(known));
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Takes in what Zoi knows.
    pub fn learn(&mut self, knowledge: Knowledge) {
        self.sources = knowledge.sources;
        self.extensions = knowledge.extensions;
        self.own = Arc::new(knowledge.software);
        self.list_all();
    }

    /// Whether Flatpak has been looked at.
    pub fn knows_flatpak(&self) -> bool {
        self.flatpak_read
    }

    /// Takes in what Flatpak has.
    pub fn learn_flatpak(&mut self, known: Arc<Known>) {
        self.outdated = known.outdated();
        self.flatpak = known;
        self.flatpak_read = true;
        // What Zoi has is not known yet otherwise.
        if self.catalogue.ready().is_some() {
            self.list_all();
        }
    }

    /// Makes one catalogue of what Zoi and Flatpak have, and of the snaps
    /// that are installed.
    pub(crate) fn list_all(&mut self) {
        let own = self.own.to_vec();
        let software = match &self.brought {
            Some(wish) => {
                same::merge(own, &Known::clone(&self.flatpak).with(wish))
            }
            None => same::merge(own, &self.flatpak)
        };
        let software = snap::merge(software, self.snaps.installed());
        let catalogue = Catalogue::new(software);
        let found = self
            .wanted
            .as_ref()
            .and_then(|name| match name.strip_prefix(APPSTREAM) {
                Some(id) => catalogue.with_id(id),
                None => catalogue.named(name)
            })
            .map(|software| software.source.clone());
        if let Some(source) = found {
            self.wanted = None;
            let from = std::mem::replace(&mut self.view, View::Details(source));
            self.back.push(from);
        } else if self.flatpak_read {
            // Neither has it.
            let wanted = self.wanted.take();
            if let Some(id) =
                wanted.as_deref().and_then(|w| w.strip_prefix(APPSTREAM))
            {
                self.over(Dialog::Failure(Failure::new(
                    "This application was not found",
                    format!(
                        "None of your sources has {}, or its list was not \
                         fetched yet.",
                        plain(id)
                    )
                )));
            }
        }
        self.catalogue = Load::Ready(catalogue);
        self.join_store();
    }

    /// The software `source` names, also a snap that was found in the store.
    pub fn software(&self, source: &str) -> Option<&Software> {
        self.catalogue
            .ready()?
            .get(source)
            .or_else(|| self.snaps.seen(source))
    }

    /// Whether `part` is `source`, or a sub-package of it that is not listed
    /// by itself.
    fn belongs_to(&self, part: &str, source: &str) -> bool {
        part == source
            || (zoi::whole_package(part) == source
                && self.software(part).is_none_or(|s| s.source == source))
    }

    /// The update there is for `source`. Updating one sub-package updates the
    /// others of its package too.
    pub fn update_of(&self, source: &str) -> Option<&Update> {
        let all = self.updates.ready()?;
        all.iter()
            .find(|u| u.source == source)
            .or_else(|| all.iter().find(|u| self.belongs_to(&u.source, source)))
    }

    /// The newer build there is of a copy of `software` that Flatpak has.
    pub fn newer_of(&self, software: &Software) -> Option<&Newer> {
        self.outdated.apps.iter().find(|newer| {
            software.copies.iter().any(|copy| {
                copy.installed.reference == newer.reference
                    && copy.installed.installation == newer.installation
            })
        })
    }

    /// How many updates there are, of software and of firmware.
    pub fn count_updates(&self) -> usize {
        self.count_software() + self.firmware.found.offers.len()
    }

    /// How many updates of software there are, whoever has them.
    pub fn count_software(&self) -> usize {
        self.updates.ready().map_or(0, Vec::len)
            + self.outdated.count()
            + self.snaps.newer.len()
    }

    /// The application featured today.
    pub fn featured(&self) -> Option<&Software> {
        self.catalogue
            .ready()?
            .featured_today(self.options.day, &self.options.config.featured)
    }

    // MARK: going places

    /// Goes to `view`, from where the back button returns.
    pub fn go(&mut self, view: View, cx: &mut Context<Self>) {
        if view == self.view {
            return;
        }
        let from = std::mem::replace(&mut self.view, view);
        self.back.push(from);
        self.arrive(cx);
    }

    /// Turns to another tab of the page. The back button leaves the page.
    pub fn turn_to(&mut self, view: View, cx: &mut Context<Self>) {
        if view != self.view {
            self.view = view;
            self.arrive(cx);
        }
    }

    /// Goes to a place in the sidebar, which starts a new path.
    pub fn go_top(
        &mut self,
        view: View,
        window: &mut Window,
        cx: &mut Context<Self>
    ) {
        self.back.clear();
        self.view = view;
        self.clear_search(window, cx);
        self.arrive(cx);
    }

    /// Goes back.
    pub fn go_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = self.back.pop() else {
            return;
        };
        if self.view == View::Search {
            self.clear_search(window, cx);
        }
        self.view = view;
        self.arrive(cx);
    }

    /// Starts the new page at its top.
    pub(crate) fn arrive(&mut self, cx: &mut Context<Self>) {
        self.filter = Filter::default();
        self.chosen = None;
        self.shown = PAGE;
        self.scroll.set_offset(point(px(0.), px(0.)));
        self.shots.reset();
        if self.view == View::Settings {
            self.look_at_timer(cx);
        }
        if self.view == View::Updates {
            self.look_at_firmware(true, cx);
        }
        if matches!(self.view, View::Rights(_)) {
            self.rights = Load::Loading;
            self.rights_everyone = false;
            self.look_at_rights(cx);
        }
        self.look_at_builds(cx);
        self.facts = Load::Loading;
        self.look_at_source(cx);
        self.look_at_data(cx);
        self.look_inside(cx);
        self.look_after(cx);
        self.look_at_snap(cx);
        self.look_after_snap(cx);
        self.look_at_channels(cx);
        self.look_in_store(cx);
        cx.notify();
    }

    /// Reads what the open tab of Maintenance, or the System page, shows,
    /// keeping what is there until that is here.
    pub fn look_after(&mut self, cx: &mut Context<Self>) {
        let place = match self.view {
            View::Maintenance(tab) => Place::Tab(tab),
            View::System => Place::System,
            _ => return
        };
        if !self.options.live {
            return;
        }
        self.looks += 1;
        let looks = self.looks;
        let more = (place == Place::Tab(maintenance::Tab::Space))
            .then_some(Place::Flatpak);
        for place in [Some(place), more].into_iter().flatten() {
            cx.spawn(async move |this, cx| {
                let found = cx
                    .background_spawn(async move { upkeep::read(place) })
                    .await;
                let _ = this.update(cx, |this, cx| {
                    if this.looks == looks
                        && let Some(found) = found
                    {
                        this.upkeep.take(found);
                        cx.notify();
                    }
                });
            })
            .detach();
        }
    }

    /// Reads what the package is made of whose page is open, keeping what is
    /// shown of it until that is here.
    fn look_inside(&mut self, cx: &mut Context<Self>) {
        let View::Details(source) = &self.view else {
            return;
        };
        let Some(software) = self
            .software(source)
            .filter(|s| self.options.live && s.is_from_zoi())
        else {
            return;
        };
        let source = source.clone();
        let installed = software.installed.clone();
        if self.inside.as_ref().is_none_or(|(of, _)| *of != source) {
            self.inside = Some((source.clone(), Load::Loading));
        }
        self.opened += 1;
        let opened = self.opened;
        cx.spawn(async move |this, cx| {
            let of = source.clone();
            let read = cx
                .background_spawn(
                    async move { inside::read(&source, &installed) }
                )
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.opened == opened {
                    this.inside = Some((of, Load::Ready(read)));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Empties the search field.
    fn clear_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.query.clear();
        self.search.update(cx, |search, cx| {
            if !search.value().is_empty() {
                search.set_value("", window, cx);
            }
        });
    }

    /// Searches for `text`, as if it was typed on the front page.
    pub fn search_for(
        &mut self,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>
    ) {
        self.go_top(View::Discover, window, cx);
        self.search.update(cx, |search, cx| {
            search.set_value(text.to_string(), window, cx);
        });
        self.searched(text.to_string(), cx);
    }

    /// The search field's text changed.
    fn searched(&mut self, query: String, cx: &mut Context<Self>) {
        if query == self.query {
            return;
        }
        self.query = query;
        self.within = None;
        self.shown = PAGE;
        self.scroll.set_offset(point(px(0.), px(0.)));
        match (self.query.trim().is_empty(), &self.view) {
            (false, View::Search) => {}
            (false, _) => self.go(View::Search, cx),
            (true, View::Search) => {
                self.view = self.back.pop().unwrap_or(View::Discover);
            }
            (true, _) => {}
        }
        self.look_in_store(cx);
        cx.notify();
    }

    /// The keys that work everywhere.
    pub fn on_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>
    ) {
        let keys = &event.keystroke;
        match keys.key.as_str() {
            "escape" if self.closing == Closing::Asking => {
                self.stay(window, cx);
            }
            // Nothing under the question is reached.
            _ if self.closing == Closing::Asking => return,
            "escape" if self.dialog.is_some() => self.close_dialog(cx),
            "escape" => self.go_back(window, cx),
            "left" if keys.modifiers.alt => self.go_back(window, cx),
            side @ ("left" | "right")
                if matches!(self.dialog, Some(Dialog::Shot { .. })) =>
            {
                self.turn_shot(side == "right", cx);
            }
            "k" | "f" if keys.modifiers.control => {
                self.close_dialog(cx);
                self.search
                    .update(cx, |search, cx| search.focus(window, cx));
            }
            _ => return
        }
        cx.stop_propagation();
    }

    // MARK: dialogs

    /// Notes where the focus is, before something is over the window.
    fn remember_focus(&mut self, window: &Window, cx: &Context<Self>) {
        // One dialog can follow another before a frame is drawn.
        if self.dialog.is_none() && !self.over.contains_focused(window, cx) {
            self.before = window.focused(cx);
        }
    }

    /// Puts the focus in what is over the window when that is new, and back
    /// to where it was once nothing is.
    pub fn keep_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.placed, true) {
            return;
        }
        if self.closing == Closing::Asking || self.dialog.is_some() {
            if self.closing == Closing::Asking || self.entries.is_empty() {
                if self.before.is_none() {
                    self.before = window.focused(cx);
                }
                window.focus(&self.over, cx);
            }
            return;
        }
        let before = self.before.take();
        // Something else may have it by now, such as the search field.
        if self.over.contains_focused(window, cx) {
            let before = before
                .filter(|before| self.focus.contains(before, window))
                .unwrap_or_else(|| self.focus.clone());
            window.focus(&before, cx);
        }
    }

    /// Has Zoi plan what the dialog that is open would do, in the
    /// background. What was picked in the plan that is shown stays picked.
    pub fn look_at(&mut self, cx: &mut Context<Self>) {
        // A plan still being made is no longer wanted.
        self.planned += 1;
        self.coming = None;
        self.snaps.offer = None;
        if let Some(Dialog::Snap { order, .. }) = &self.dialog {
            let order = order.clone();
            self.review = None;
            self.ask_about_offer(&order, cx);
            return;
        }
        if let Some(Dialog::Flatpak { change, .. }) = &self.dialog {
            let change = change.clone();
            self.review = None;
            self.ask_remote(change, cx);
            return;
        }
        let action = match &self.dialog {
            Some(Dialog::Install { source, scope }) => Action::Install {
                source: source.clone(),
                scope: *scope,
                declare: self.declares(source, *scope, false)
            },
            Some(Dialog::Archive { file, scope, .. }) => file.action(*scope),
            Some(Dialog::Confirm {
                action:
                    action @ (Action::Remove { .. } | Action::Several { .. }),
                ..
            }) => action.clone(),
            _ => {
                self.review = None;
                return;
            }
        };
        let live = self.options.live;
        let shown = self.review.take().filter(|r| r.action == action);
        let choices = shown
            .as_ref()
            .and_then(|review| review.plan.ready()?.as_ref())
            .map(Planned::picked)
            .unwrap_or_default();
        self.review = Some(match shown {
            Some(review) if review.plan.ready().is_some() => Reviewed {
                again: live,
                ..review
            },
            _ => Reviewed {
                action: action.clone(),
                plan: if live {
                    Load::Loading
                } else {
                    Load::Ready(None)
                },
                again: false,
                before: None,
                refused: None,
                listed: false
            }
        });
        if !live {
            return;
        }
        let planned = self.planned;
        cx.spawn(async move |this, cx| {
            let plan = cx
                .background_spawn(async move { zoi::plan(&action, &choices) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.planned == planned
                    && let Some(review) = &mut this.review
                {
                    review.take(plan);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Asks the remote what `change` comes to, when that installs something
    /// or goes to another version of it.
    fn ask_remote(&mut self, change: flatpak::Change, cx: &mut Context<Self>) {
        let (copy, key) = match &change {
            flatpak::Change::Install {
                reference, remote, ..
            }
            | flatpak::Change::Move {
                reference, remote, ..
            } => (None, Some((remote.clone(), reference.clone()))),
            flatpak::Change::Go { reference, at, .. } => {
                (self.flatpak.state.copy(reference, at).cloned(), None)
            }
            _ => return
        };
        self.coming = Some(Load::Loading);
        if !self.options.live {
            return;
        }
        let command = self.flatpak.found.ready().cloned();
        let planned = self.planned;
        cx.spawn(async move |this, cx| {
            let coming = cx
                .background_spawn(async move {
                    let command = command.ok_or_else(|| {
                        anyhow!("Flatpak is not here any more.")
                    })?;
                    match (&change, &copy) {
                        (
                            flatpak::Change::Install {
                                reference,
                                remote,
                                to
                            }
                            | flatpak::Change::Move {
                                reference,
                                remote,
                                to,
                                ..
                            },
                            _
                        ) => command.coming(reference, remote, to),
                        (flatpak::Change::Go { commit, .. }, Some(copy)) => {
                            command.coming_at(copy, commit)
                        }
                        _ => Err(anyhow!("It is not installed any more."))
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if let (Ok(coming), Some(key)) = (&coming, key) {
                    let sandbox = coming.terms.permissions.sandbox();
                    this.sandboxes.insert(key, sandbox);
                }
                if this.planned == planned {
                    this.coming = Some(match coming {
                        Ok(coming) => Load::Ready(coming),
                        Err(e) => Load::Failed(format!("{e:#}"))
                    });
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Asks the remotes whether the sandbox holds `software` back, where
    /// there are other ways to install it: that is what sets them apart.
    pub fn ask_about_sandbox(
        &mut self,
        software: &Software,
        cx: &mut Context<Self>
    ) {
        if !self.options.live {
            return;
        }
        let ways = self.ways(software);
        if ways.len() < 2 {
            return;
        }
        for way in ways {
            let Dialog::Flatpak {
                change:
                    flatpak::Change::Install {
                        reference,
                        remote,
                        to
                    },
                ..
            } = way.dialog
            else {
                continue;
            };
            let key = (remote.clone(), reference.clone());
            let Some(command) = self.flatpak.found.ready().cloned() else {
                return;
            };
            if !self.asked_about.insert(key.clone()) {
                continue;
            }
            cx.spawn(async move |this, cx| {
                let coming = cx
                    .background_spawn(async move {
                        command.coming(&reference, &remote, &to)
                    })
                    .await;
                // Nothing is said of it otherwise.
                let Ok(coming) = coming else {
                    return;
                };
                let _ = this.update(cx, |this, cx| {
                    let sandbox = coming.terms.permissions.sandbox();
                    this.sandboxes.insert(key, sandbox);
                    cx.notify();
                });
            })
            .detach();
        }
    }

    /// Does with Flatpak what the dialog that is open asks about, on the
    /// terms it shows.
    pub fn start_flatpak(&mut self, cx: &mut Context<Self>) {
        let Some(Dialog::Flatpak { change, .. }) = &self.dialog else {
            return;
        };
        let change = change.clone();
        let terms = match (&change, &self.coming) {
            (
                flatpak::Change::Install { reference, .. }
                | flatpak::Change::Move { reference, .. }
                | flatpak::Change::Go { reference, .. },
                Some(Load::Ready(coming))
            ) if !coming.renamed => {
                vec![(reference.clone(), coming.terms.clone())]
            }
            // Nobody knows yet what is agreed to.
            (
                flatpak::Change::Install { .. }
                | flatpak::Change::Move { .. }
                | flatpak::Change::Go { .. },
                _
            ) => return,
            _ => Vec::new()
        };
        self.start(Action::Flatpak(Order { change, terms }), cx);
    }

    /// Changes what the Flatpak dialog that is open is about.
    pub fn change_flatpak(
        &mut self,
        to: flatpak::Change,
        cx: &mut Context<Self>
    ) {
        if let Some(Dialog::Flatpak { change, .. }) = &mut self.dialog
            && *change != to
        {
            *change = to;
            self.look_at(cx);
            cx.notify();
        }
    }

    /// The software that `reference` is.
    pub fn of_ref(&self, reference: &Ref) -> Option<&Software> {
        self.catalogue
            .ready()?
            .all()
            .iter()
            .find(|software| software.is_ref(reference))
    }

    /// The installed software that `reference` is an add-on of.
    fn with_add_on(&self, reference: &Ref) -> Option<&Software> {
        let takes = |software: &&Software| {
            software.copies.iter().any(|copy| copy.takes(reference))
        };
        // Some are for several: the one whose page is open comes first.
        let open = match &self.view {
            View::Details(source) => self.software(source).filter(takes),
            _ => None
        };
        open.or_else(|| self.catalogue.ready()?.all().iter().find(takes))
    }

    /// Picks something in the plan that is shown, and has it made again.
    pub fn change_plan(
        &mut self,
        change: impl FnOnce(&mut Planned),
        cx: &mut Context<Self>
    ) {
        if let Some(Reviewed {
            plan: Load::Ready(Some(plan)),
            before,
            ..
        }) = &mut self.review
        {
            // The last one that Zoi made.
            before.get_or_insert_with(|| plan.clone());
            change(plan);
            self.look_at(cx);
        }
        cx.notify();
    }

    /// Does what was reviewed, as it was picked.
    pub fn start_reviewed(&mut self, cx: &mut Context<Self>) {
        if matches!(self.dialog, Some(Dialog::Flatpak { .. })) {
            self.start_flatpak(cx);
            return;
        }
        if matches!(self.dialog, Some(Dialog::Snap { .. })) {
            self.start_snap(cx);
            return;
        }
        if let Some(Dialog::Bundle { bundle, to }) = &self.dialog {
            // What was agreed to is in it.
            let change = self.install_bundle(bundle, to);
            self.start(Action::Flatpak(change.into()), cx);
            return;
        }
        let Some(review) = self.review.clone().filter(|r| !r.is_open()) else {
            return;
        };
        if let Some(Dialog::Archive {
            file,
            scope,
            trusted
        }) = &self.dialog
            && !Self::may_install_archive(file, *scope, *trusted, &review)
        {
            return;
        }
        let choices = match &review.plan {
            Load::Ready(Some(plan)) => plan.decided(),
            _ => Choices::default()
        };
        self.start_with(review.action, choices, cx);
    }

    /// Shows `dialog`.
    pub fn open_dialog(
        &mut self,
        dialog: Dialog,
        window: &mut Window,
        cx: &mut Context<Self>
    ) {
        self.remember_focus(window, cx);
        self.placed = false;
        self.entry_error = None;
        self.entries = Self::entries_of(&dialog, window, cx);
        self.dialog = Some(dialog);
        self.look_at(cx);
        if let Some(entry) = self.entries.first() {
            entry.state.update(cx, |state, cx| state.focus(window, cx));
        }
        cx.notify();
    }

    /// The lines `dialog` has to be filled in.
    fn entries_of(
        dialog: &Dialog,
        window: &mut Window,
        cx: &mut Context<Self>
    ) -> Vec<Entry> {
        // Each with its name, an example, what is in it, and whether it is
        // hidden.
        let lines: Vec<(String, String, String, bool)> = match dialog {
            Dialog::Edit(field) if !matches!(field.takes, Takes::Choice(_)) => {
                vec![(
                    field.title.clone(),
                    if field.takes == Takes::List {
                        "One, two, three".to_string()
                    } else {
                        String::new()
                    },
                    field.typed(),
                    field.takes == Takes::Password
                )]
            }
            Dialog::Add { block, .. } => machine::questions(block)
                .iter()
                .map(|(label, example)| {
                    (
                        (*label).to_string(),
                        (*example).to_string(),
                        String::new(),
                        false
                    )
                })
                .collect(),
            Dialog::AddRight(kind) => addition(*kind)
                .2
                .iter()
                .map(|(label, example)| {
                    (
                        (*label).to_string(),
                        (*example).to_string(),
                        String::new(),
                        false
                    )
                })
                .collect(),
            Dialog::Ask(question) => vec![(
                question.label().to_string(),
                question.example().to_string(),
                String::new(),
                question.is_hidden()
            )],
            _ => Vec::new()
        };
        lines
            .into_iter()
            .map(|(label, example, value, hidden)| {
                let state = cx.new(|cx| {
                    InputState::new(window, cx)
                        .placeholder(example)
                        .masked(hidden)
                        .default_value(value)
                });
                let submit = cx.subscribe_in(
                    &state,
                    window,
                    |this, _, event: &InputEvent, window, cx| {
                        let takes_away = matches!(&this.dialog,
                            Some(Dialog::Ask(question)) if question.takes_away());
                        if matches!(event, InputEvent::PressEnter { .. })
                            && !takes_away
                        {
                            this.submit(window, cx);
                        }
                    }
                );
                Entry {
                    label: label.into(),
                    state,
                    _submit: submit
                }
            })
            .collect()
    }

    /// Takes what was typed in the dialog.
    pub fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let answers: Vec<String> = self
            .entries
            .iter()
            .map(|entry| entry.state.read(cx).value().to_string())
            .collect();
        let only = answers.first().map(String::as_str).unwrap_or_default();
        let result = match self.dialog.clone() {
            Some(Dialog::Edit(field)) => field.read(only).and_then(|value| {
                self.set(field.target, &field.path, value).map(|()| None)
            }),
            Some(Dialog::Add { target, block }) => {
                machine::addition(block, &answers).and_then(|(path, value)| {
                    let now = self.now(target).unwrap_or_default();
                    if form::look_up(&now, &path).is_some() {
                        return Err("It is there already.".to_string());
                    }
                    self.set(target, &path, Some(value)).map(|()| None)
                })
            }
            Some(Dialog::AddRight(kind)) => {
                match overrides::name_of(kind, only) {
                    Ok(name) => {
                        let how = match kind {
                            overrides::Kind::Files => "ro",
                            overrides::Kind::Session
                            | overrides::Kind::System => "talk",
                            overrides::Kind::Variable => {
                                answers.get(1).map_or("", String::as_str)
                            }
                            _ => ""
                        };
                        let hold = Some(overrides::Hold::Yes(how.to_string()));
                        self.close_dialog(cx);
                        self.draft_right(kind, name, hold, cx);
                        return;
                    }
                    Err(e) => Err(e)
                }
            }
            Some(Dialog::Ask(Question::Remote)) => {
                match questions::address(only) {
                    Ok(address) => {
                        self.close_dialog(cx);
                        self.open_file(Link::Address(address), cx);
                        return;
                    }
                    Err(e) => Err(e)
                }
            }
            Some(Dialog::Ask(Question::Language(scope))) => {
                match self.add_language(only, scope, cx) {
                    Ok(()) => return,
                    Err(e) => Err(e)
                }
            }
            Some(Dialog::Ask(question)) => question.task(only).map(Some),
            _ => return
        };
        match result {
            Ok(None) => self.close_dialog(cx),
            Ok(Some(task)) => self.start(Action::Run(task), cx),
            Err(error) => {
                self.entry_error = Some(error);
                if let Some(entry) = self.entries.first() {
                    entry.state.update(cx, |state, cx| state.focus(window, cx));
                }
                cx.notify();
            }
        }
    }

    /// Lets a key be chosen among the files, and asks whether to trust it.
    pub fn choose_key(&mut self, cx: &mut Context<Self>) {
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Trust this key".into())
        });
        cx.spawn(async move |this, cx| {
            // Nothing is chosen, or it says why there is nothing to choose
            // with.
            let dialog = match chosen.await {
                Ok(Ok(Some(paths))) => match paths.first() {
                    Some(path) => sources::key_in(path),
                    None => return
                },
                Ok(Err(error)) => Dialog::Failure(Failure::new(
                    "No file could be chosen",
                    format!("{error:#}")
                )),
                Ok(Ok(None)) | Err(_) => return
            };
            let _ = this.update(cx, |this, cx| this.show_over(dialog, cx));
        })
        .detach();
    }

    /// Lets the file of a remote or an application be chosen, and asks about
    /// what it names.
    pub fn choose_remote(&mut self, cx: &mut Context<Self>) {
        Self::choose_file(
            |this, path, cx| {
                this.open_file(Link::File(path), cx);
            },
            cx
        );
    }

    /// Lets a file be chosen, and does `then` with it.
    pub(crate) fn choose_file(
        then: fn(&mut Self, PathBuf, &mut Context<Self>),
        cx: &mut Context<Self>
    ) {
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Look at it".into())
        });
        cx.spawn(async move |this, cx| {
            let chosen = match chosen.await {
                Ok(Ok(Some(mut paths))) => paths.pop(),
                Ok(Err(error)) => {
                    let _ = this.update(cx, |this, cx| {
                        this.show_over(
                            Dialog::Failure(Failure::new(
                                "No file could be chosen",
                                format!("{error:#}")
                            )),
                            cx
                        );
                    });
                    None
                }
                Ok(Ok(None)) | Err(_) => None
            };
            let Some(path) = chosen else {
                return;
            };
            let _ = this.update(cx, |this, cx| then(this, path, cx));
        })
        .detach();
    }

    /// Lets a place be chosen, and saves the audit log there.
    pub fn export_history(&mut self, cx: &mut Context<Self>) {
        let home = dirs::home_dir().unwrap_or_default();
        let chosen = cx.prompt_for_new_path(&home, Some("zoi-history.json"));
        cx.spawn(async move |this, cx| {
            let chosen = match chosen.await {
                Ok(Ok(Some(path))) => Ok(path),
                Ok(Err(error)) => Err(error),
                Ok(Ok(None)) | Err(_) => return
            };
            let _ = this.update(cx, |this, cx| match chosen {
                Ok(path) => this.start(
                    Action::Run(Task::new(
                        "Saving the audit log",
                        &["history", "--export", &path.to_string_lossy()],
                        Scope::User,
                        Purpose::Show
                    )),
                    cx
                ),
                Err(error) => this.show_over(
                    Dialog::Failure(Failure::new(
                        "No place could be chosen",
                        format!("{error:#}")
                    )),
                    cx
                )
            });
        })
        .detach();
    }

    /// Shows `dialog` when no other one is open, or after it.
    pub fn show_over(&mut self, dialog: Dialog, cx: &mut Context<Self>) {
        self.over(dialog);
        cx.notify();
    }

    /// Closes what is over the window, and shows what waited for that.
    pub fn close_dialog(&mut self, cx: &mut Context<Self>) {
        if self.dialog.is_some() {
            self.placed = false;
        }
        if let Some(Dialog::Remote {
            purpose: Some(_), ..
        }) = &self.dialog
        {
            self.opening = None;
        }
        self.dialog = self.later.pop_front();
        self.look_at(cx);
        self.entries.clear();
        self.entry_error = None;
        cx.notify();
    }

    /// Shows the next large screenshot, or the one before.
    pub fn turn_shot(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Some(Dialog::Shot { source, index }) = &self.dialog else {
            return;
        };
        let count = self.software(source).map_or(0, |s| s.screenshots.len());
        if count == 0 {
            return;
        }
        let step = if forward { 1 } else { count - 1 };
        let (source, index) = (source.clone(), (index + step) % count);
        // The row under it goes there too once the large view is closed.
        if let Some(place) = self.shots.place(&source, index) {
            self.before = Some(place.clone());
        }
        self.dialog = Some(Dialog::Shot { source, index });
        cx.notify();
    }

    /// Ticks the software `source`, or no longer.
    pub fn choose(&mut self, source: &str, on: bool, cx: &mut Context<Self>) {
        if let Some(chosen) = &mut self.chosen {
            chosen.retain(|other| other != source);
            if on {
                chosen.push(source.to_string());
            }
        }
        cx.notify();
    }

    /// Asks whether what is ticked is to be installed, or removed where it
    /// is: once for the user and once for everyone, as those are done apart.
    pub fn ask_about_chosen(
        &mut self,
        removes: bool,
        window: &mut Window,
        cx: &mut Context<Self>
    ) {
        let chosen = self.chosen.take().unwrap_or_default();
        let mut parts: Vec<((Scope, bool), Vec<(String, String)>)> = Vec::new();
        for source in &chosen {
            let Some(software) = self.software(source) else {
                continue;
            };
            let offered = software.offered_scopes();
            let scopes: Vec<Scope> = if removes {
                software.installed.iter().map(|copy| copy.scope).collect()
            } else if offered.contains(&self.settings.scope) {
                vec![self.settings.scope]
            } else {
                offered.into_iter().take(1).collect()
            };
            let named = (source.clone(), software.title.clone());
            for scope in scopes {
                let key = (scope, self.declares(source, scope, removes));
                match parts.iter_mut().find(|(other, _)| *other == key) {
                    Some((_, all)) => all.push(named.clone()),
                    None => parts.push((key, vec![named.clone()]))
                }
            }
        }
        let mut dialogs = parts.into_iter().map(|((scope, declare), all)| {
            let (sources, titles): (Vec<_>, Vec<_>) = all.into_iter().unzip();
            several(sources, &titles, scope, removes, declare)
        });
        let first = dialogs.next();
        self.later.extend(dialogs);
        if let Some(first) = first {
            self.open_dialog(first, window, cx);
        }
        cx.notify();
    }

    /// The button of a piece of software: get it, or update it.
    pub fn press_get(
        &mut self,
        source: &str,
        window: &mut Window,
        cx: &mut Context<Self>
    ) {
        let Some(software) = self.software(source) else {
            return;
        };
        if let Some(way) = self.ways(software).into_iter().next() {
            self.open_dialog(way.dialog, window, cx);
        }
    }

    // MARK: doing things

    /// Whether anything waits or runs for `source`.
    pub fn is_busy(&self, wanted: &str) -> bool {
        self.jobs.iter().any(|job| match &job.action {
            Action::Install { source, .. } | Action::Remove { source, .. } => {
                self.belongs_to(source, wanted)
            }
            Action::Update { sources, .. }
            | Action::Several { sources, .. } => {
                sources.iter().any(|source| self.belongs_to(source, wanted))
            }
            Action::Run(task) => task
                .replaces()
                .is_some_and(|source| self.belongs_to(source, wanted)),
            Action::Flatpak(order) => {
                self.software(wanted).is_some_and(|software| {
                    order.change.references().iter().any(|r| software.is_ref(r))
                })
            }
            Action::Snap(order) => {
                snap::source_of(order.name()) == wanted
                    || self
                        .software(wanted)
                        .and_then(|software| self.snap_of(software))
                        .is_some_and(|snap| snap.name == order.name())
            }
            _ => false
        })
    }

    /// Whether `newer` is being updated, or waits for that.
    pub fn is_updating(&self, newer: &Newer) -> bool {
        self.jobs.iter().any(|job| {
            matches!(&job.action, Action::Flatpak(order)
                if *order.change.installation() == newer.installation
                    && order.change.references().contains(&newer.reference))
        })
    }

    /// `action` in words, as it is being done.
    fn describe(&self, action: &Action) -> String {
        let title = |source: &str| {
            self.software(source)
                .map(|s| s.title.clone())
                .or_else(|| self.update_of(source).map(|u| u.title.clone()))
                .unwrap_or_else(|| source.to_string())
        };
        match action {
            Action::Install { source, .. } => {
                format!("Installing {}", title(source))
            }
            Action::Remove { source, .. } => {
                format!("Removing {}", title(source))
            }
            Action::Several {
                sources, removes, ..
            } => {
                let does = if *removes { "Removing" } else { "Installing" };
                match sources.as_slice() {
                    [source] => format!("{does} {}", title(source)),
                    sources => format!("{does} {} packages", sources.len())
                }
            }
            Action::Update {
                sources,
                scope,
                download
            } => {
                let does = if *download { "Downloading" } else { "Updating" };
                match sources.as_slice() {
                    [] if *download => "Downloading the updates".to_string(),
                    [] if *scope == Scope::System => {
                        "Updating the system".to_string()
                    }
                    [] => "Updating your packages".to_string(),
                    [source] => format!("{does} {}", title(source)),
                    [first, rest @ ..] => format!(
                        "{does} {} and {} more",
                        title(first),
                        rest.len()
                    )
                }
            }
            Action::Undo { .. } => "Undoing a change".to_string(),
            Action::GoBack { .. } => "Going back to a snapshot".to_string(),
            Action::Refresh { .. } => "Checking for new versions".to_string(),
            Action::Run(task) => task.title.clone(),
            Action::Flatpak(order) => self.describe_flatpak(&order.change),
            Action::Snap(order) => {
                let source = snap::source_of(order.name());
                let title = self
                    .software(&source)
                    .map_or_else(|| order.name(), |s| s.title.as_str());
                order.describe(title)
            }
            Action::Firmware(order) => {
                format!("Updating the firmware of {}", order.title)
            }
        }
    }

    /// What Flatpak does, in words.
    fn describe_flatpak(&self, change: &flatpak::Change) -> String {
        let does = match change {
            flatpak::Change::Install { .. } => "Installing",
            flatpak::Change::InstallBundle { bundle, .. } => {
                return format!("Installing {}", bundle.title);
            }
            flatpak::Change::Remove { .. }
            | flatpak::Change::RemoveRemote { .. } => "Removing",
            flatpak::Change::Update {
                part: Part::Download,
                ..
            } => "Downloading",
            flatpak::Change::Update { .. } => "Updating",
            flatpak::Change::Move { .. } => "Moving",
            flatpak::Change::Copy { .. } => "Copying",
            flatpak::Change::Go { .. } => "Changing the version of",
            flatpak::Change::StartWith { .. } => "Choosing what starts for",
            flatpak::Change::Mark {
                mark,
                reference,
                patterns,
                on,
                ..
            } => {
                let does = match (mark, on) {
                    (Mark::Held, true) => "Holding",
                    (Mark::Kept, true) => "Keeping",
                    (_, false) => "Letting go of"
                };
                if reference.is_none() {
                    return format!("{does} {}", patterns.join(", "));
                }
                does
            }
            flatpak::Change::AddRemote { repo, .. } => {
                return format!("Adding {}", repo.title);
            }
            flatpak::Change::RemoveUnused { .. } => {
                return "Removing runtimes nothing needs".to_string();
            }
            flatpak::Change::DeleteData { id } => {
                return format!("Deleting the data of {id}");
            }
            flatpak::Change::ClearData { id } => {
                let title = self.title_of_id(id);
                return format!("Deleting the data of {title}");
            }
            flatpak::Change::KeepData { label, .. } => {
                let title = self.title_of_id(&label.id);
                return format!("Copying the data of {title}");
            }
            flatpak::Change::BringData { label, .. } => {
                let title = self.title_of_id(&label.id);
                return format!("Bringing back the data of {title}");
            }
            flatpak::Change::Answer { id, says, .. } => {
                let does = if says.is_some() {
                    "Keeping your answer to"
                } else {
                    "Forgetting an answer to"
                };
                return format!("{does} {id}");
            }
            flatpak::Change::ResetPermissions { id } => {
                return format!("Forgetting what you allowed {id}");
            }
            flatpak::Change::SetRemote { .. } => "Changing",
            flatpak::Change::Stop { id } => {
                return format!("Stopping {}", self.title_of_id(id));
            }
            flatpak::Change::Repair { at, mends } => {
                let does = if *mends { "Mending" } else { "Checking" };
                let whose = if *at == flatpak::Installation::User {
                    "your Flatpaks"
                } else {
                    "the Flatpaks for everyone"
                };
                return format!("{does} {whose}");
            }
            flatpak::Change::SetLanguages { .. } => {
                return "Changing the languages of Flatpak".to_string();
            }
            flatpak::Change::TurnRemote { on: true, .. } => "Turning on",
            flatpak::Change::TurnRemote { on: false, .. } => "Turning off"
        };
        if let Some(name) = change.remote() {
            let remotes = &self.flatpak.state.remotes;
            let title = remotes
                .iter()
                .find(|remote| remote.name == name)
                .map_or(name, |remote| &remote.title);
            return format!("{does} {title}");
        }
        match change.references() {
            [one] => {
                let title = self
                    .of_ref(one)
                    .map(|software| software.title.clone())
                    .or_else(|| self.flatpak.add_on_title(one))
                    .unwrap_or_else(|| one.id.clone());
                format!("{does} {title}")
            }
            all => format!("{does} {} Flatpaks", all.len())
        }
    }

    /// Does `action`, after what is already being done.
    pub fn start(&mut self, action: Action, cx: &mut Context<Self>) {
        self.start_with(action, Choices::default(), cx);
    }

    /// Does `action` with `choices`, after what is already being done.
    pub fn start_with(
        &mut self,
        action: Action,
        choices: Choices,
        cx: &mut Context<Self>
    ) {
        // The question it answers is closed, not a result to be read.
        if !matches!(
            self.dialog,
            Some(
                Dialog::Failure(_)
                    | Dialog::Asked { .. }
                    | Dialog::Wanted { .. }
                    | Dialog::Output { .. }
                    | Dialog::Told { .. }
            )
        ) {
            self.close_dialog(cx);
        }
        if self.jobs.iter().any(|job| job.action == action) {
            return;
        }
        let title = self.describe(&action);
        let fetch = matches!(&action,
            Action::Run(task) if task.changes_sources());
        self.jobs.push_back(Job {
            action,
            choices,
            title,
            log: Vec::new(),
            messages: Vec::new(),
            progress: Progress::default(),
            together: false
        });
        self.work(cx);
        if fetch {
            self.check_again(cx);
        }
        cx.notify();
    }

    /// Starts the first job, unless one runs.
    fn work(&mut self, cx: &mut Context<Self>) {
        if self.working || !self.options.live {
            return;
        }
        let Some(job) = self.jobs.front() else {
            return;
        };
        self.working = true;
        let action = job.action.clone();
        let choices = job.choices.clone();
        let stopper = Arc::new(Stopper::default());
        self.stopper = Arc::clone(&stopper);
        let said = Arc::new(Mutex::new(Vec::<Said>::new()));
        let heard = Arc::clone(&said);
        let command = self.flatpak.found.ready().cloned();
        let snapd = self.snaps.place.clone();
        let task = cx.background_spawn(async move {
            let say = |said| {
                heard
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(said);
            };
            match &action {
                Action::Flatpak(order) => command
                    .ok_or_else(|| anyhow!("Flatpak is not here any more."))?
                    .carry_out(order, &stopper, &say),
                Action::Snap(order) => snapd
                    .ok_or_else(|| anyhow!("Snap is not here any more."))?
                    .carry_out(order, &stopper, &say),
                Action::Firmware(order) => {
                    firmware::carry_out(order, &stopper, &say)
                }
                action => zoi::run(action, &choices, &stopper, &say)
            }
        });
        let result = Arc::new(Mutex::new(None));
        let finished = Arc::clone(&result);
        cx.background_spawn(async move {
            let outcome = task.await;
            *finished.lock().unwrap_or_else(PoisonError::into_inner) =
                Some(outcome);
        })
        .detach();
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(120))
                    .await;
                let outcome = result
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .take();
                let new = std::mem::take(
                    &mut *said.lock().unwrap_or_else(PoisonError::into_inner)
                );
                let done = outcome.is_some();
                let alive = this.update(cx, |this, cx| {
                    if !new.is_empty() {
                        for said in new {
                            this.hear(said);
                        }
                        cx.notify();
                    }
                    match outcome {
                        Some(Err(e)) if e.is::<Cancelled>() => {
                            this.stopped(cx);
                        }
                        Some(outcome) => this.finish(outcome, cx),
                        None => {}
                    }
                });
                if done || alive.is_err() {
                    return;
                }
            }
        })
        .detach();
    }

    /// Takes in what is said about the first job.
    pub fn hear(&mut self, said: Said) {
        let Some(job) = self.jobs.front_mut() else {
            return;
        };
        let title = job.title.clone();
        let asks = match &said {
            Said::Ask(line) => Some(line.clone()),
            _ => None
        };
        job.hear(said);
        if let Some(line) = asks {
            self.over(Dialog::Told {
                title,
                lines: vec![line]
            });
        }
    }

    /// Cancels what is being done, if nothing has been changed yet, or if it
    /// is undone then.
    pub fn cancel(&mut self, cx: &mut Context<Self>) {
        let Some(job) = self.jobs.front_mut() else {
            return;
        };
        if !job.progress.can_cancel || job.progress.cancelled {
            return;
        }
        job.progress.cancelled = true;
        let everything = job.updates_all();
        self.stopper.stop();
        if everything {
            // One button updates the system, the user's packages and
            // Flatpak's.
            let mut first = true;
            self.jobs
                .retain(|job| std::mem::take(&mut first) || !job.updates_all());
        }
        cx.notify();
    }

    /// The first job was cancelled, before it changed anything if Zoi did it.
    pub fn stopped(&mut self, cx: &mut Context<Self>) {
        self.working = false;
        let job = self.jobs.pop_front();
        let changed = job.as_ref().is_some_and(Job::changes);
        if job.as_ref().is_some_and(Job::adds_remote) {
            self.opening = None;
        }
        if let Some(job) = job.filter(|job| job.progress.changed) {
            let left = match &job.action {
                Action::Flatpak(_) => Some(
                    "What was finished before stays, such as a runtime it \
                     needs."
                ),
                Action::Snap(order) => Some(order.undone()),
                _ => None
            };
            if let Some(left) = left {
                self.over(Dialog::Output {
                    title: format!("{} was cancelled", job.title),
                    log: vec![left.to_string()]
                });
            }
        }
        self.go_on(changed, cx);
    }

    /// The first job ended, with what it printed or with an error.
    pub fn finish(
        &mut self,
        outcome: Result<Vec<String>>,
        cx: &mut Context<Self>
    ) {
        self.working = false;
        let mut changed = true;
        if let Some(mut job) = self.jobs.pop_front() {
            changed = job.changes();
            let messages = std::mem::take(&mut job.messages);
            if matches!(job.action, Action::Firmware(_)) {
                self.renew_firmware();
            }
            match outcome {
                Ok(printed) => self.done(job, printed),
                Err(error) => {
                    if job.adds_remote() {
                        self.opening = None;
                    }
                    let dialog = Self::about_error(job, error);
                    self.over(dialog);
                }
            }
            // Also when something else failed: these packages are there.
            self.pass_on(messages);
        }
        self.go_on(changed, cx);
    }

    /// Shows what packages tell the user, each by its source: what is left to
    /// do by hand, most of the time.
    fn pass_on(&mut self, messages: Vec<(String, String)>) {
        let mut all: Vec<(String, Vec<String>)> = Vec::new();
        for (package, text) in messages {
            let lines = text
                .lines()
                .map(plain)
                .filter(|line| !line.trim().is_empty());
            match all.iter_mut().find(|(source, _)| *source == package) {
                Some((_, told)) => told.extend(lines),
                None => all.push((package, lines.collect()))
            }
        }
        for (package, lines) in all {
            let name = self.software(&package).map_or_else(
                || plain(package.rsplit('/').next().unwrap_or(&package)),
                |software| software.title.clone()
            );
            self.over(Dialog::Told {
                title: format!("A message from {name}"),
                lines
            });
        }
    }

    /// What to show of the `error` that `job` ended with.
    fn about_error(job: Job, error: anyhow::Error) -> Dialog {
        let error = match (error.downcast::<Wanted>(), &job.action) {
            (Ok(Wanted(wants)), Action::Flatpak(order)) => {
                return Dialog::Wanted {
                    wants,
                    order: order.clone()
                };
            }
            (Ok(wanted), _) => wanted.into(),
            (Err(error), _) => error
        };
        let tried = Tried {
            action: job.action,
            choices: job.choices
        };
        match error.downcast::<Asked>() {
            Ok(asked) => Dialog::Asked {
                title: job.title,
                asked,
                tried
            },
            Err(error) => Dialog::Failure(Failure::of(
                format!("{} did not work", job.title),
                &error,
                job.log,
                tried
            ))
        }
    }

    /// Updates what the dialog that is open asks about, on the terms it
    /// shows, or only the `others`, which want nothing new.
    pub fn go_on_wanted(&mut self, others: bool, cx: &mut Context<Self>) {
        let Some(Dialog::Wanted { wants, mut order }) = self.dialog.clone()
        else {
            return;
        };
        self.close_dialog(cx);
        let asked = |one: &Ref| wants.iter().any(|want| want.reference == *one);
        if others {
            if let flatpak::Change::Update { references, .. } =
                &mut order.change
            {
                references.retain(|one| !asked(one));
            }
        } else {
            // It may have been asked about before, on other terms.
            order.terms.retain(|(one, _)| !asked(one));
            order.terms.extend(
                wants
                    .iter()
                    .map(|want| (want.reference.clone(), want.terms.clone()))
            );
        }
        self.start(Action::Flatpak(order), cx);
    }

    /// Does what Zoi asked about, now that its warning was read.
    pub fn go_on_warned(&mut self, cx: &mut Context<Self>) {
        let Some(Dialog::Asked { tried, asked, .. }) = self.dialog.clone()
        else {
            return;
        };
        self.close_dialog(cx);
        let mut choices = tried.choices;
        choices.warned = true;
        for id in asked.advisories {
            if !choices.accepted.contains(&id) {
                choices.accepted.push(id);
            }
        }
        self.start_with(tried.action, choices, cx);
    }

    /// What there is to know about `failure` for its next steps.
    pub fn around(&self, failure: &Failure) -> Around {
        let source = match failure.tried.as_ref().map(|t| &t.action) {
            Some(
                Action::Install { source, .. } | Action::Remove { source, .. }
            ) => Some(source.as_str()),
            Some(Action::Update { sources, .. }) => {
                sources.first().map(String::as_str)
            }
            _ => None
        };
        let in_the_way = self.catalogue.ready().and_then(|catalogue| {
            failure.names().into_iter().find_map(|name| {
                let other =
                    catalogue.get(name).or_else(|| catalogue.named(name))?;
                let is_it = source
                    .is_some_and(|asked| self.belongs_to(asked, &other.source));
                (other.is_installed() && !is_it)
                    .then(|| (other.source.clone(), other.title.clone()))
            })
        });
        let can_be_mine = matches!(
            failure.tried.as_ref().map(|t| &t.action),
            Some(Action::Install {
                source,
                scope: Scope::System,
                ..
            }) if self.software(source).is_some_and(|s| s.allows(Scope::User))
        );
        Around {
            in_the_way,
            can_be_mine
        }
    }

    /// Does `step` about the failure that is shown.
    pub fn take_step(
        &mut self,
        step: Step,
        window: &mut Window,
        cx: &mut Context<Self>
    ) {
        let Some(Dialog::Failure(Failure {
            tried: Some(Tried { action, choices }),
            ..
        })) = self.dialog.clone()
        else {
            return;
        };
        self.close_dialog(cx);
        match step {
            Step::Again => self.again(action, choices, cx),
            Step::Online => self.again(
                action,
                Choices {
                    offline: false,
                    ..choices
                },
                cx
            ),
            Step::Offline => self.again(
                action,
                Choices {
                    offline: true,
                    ..choices
                },
                cx
            ),
            Step::Replace(replace) => {
                self.again(action, Choices { replace, ..choices }, cx);
            }
            Step::ForMe => {
                if let Action::Install { source, .. } = action {
                    let scope = Scope::User;
                    let declare = self.declares(&source, scope, false);
                    self.again(
                        Action::Install {
                            source,
                            scope,
                            declare
                        },
                        choices,
                        cx
                    );
                }
            }
            Step::Refresh => self.check_again(cx),
            Step::Review => {
                if let Action::Run(task) = &action
                    && let Some(path) = task.archive()
                {
                    // It is looked at again, as it may be another by now.
                    self.open_file(Link::File(path.to_path_buf()), cx);
                    return;
                }
                if let Action::Snap(snap::Order::File { file, .. }) = action {
                    // It is read again, as it may be another by now.
                    self.open_file(Link::File(file.path), cx);
                    return;
                }
                if let Action::Snap(order) = action {
                    // What was agreed to was something else.
                    let order = order.agree(snap::Confinement::Strict);
                    let source = snap::source_of(order.name());
                    let dialog = Dialog::Snap { source, order };
                    self.open_dialog(dialog, window, cx);
                    return;
                }
                if let Action::Flatpak(Order {
                    change: flatpak::Change::InstallBundle { bundle, .. },
                    ..
                }) = action
                {
                    // It is read again, as it may be another by now.
                    self.open_file(Link::File(bundle.path), cx);
                    return;
                }
                if let Action::Flatpak(Order { change, .. }) = action
                    && let Some(source) = change
                        .references()
                        .first()
                        .and_then(|one| {
                            self.of_ref(one).or_else(|| self.with_add_on(one))
                        })
                        .map(|software| software.source.clone())
                {
                    let dialog = Dialog::Flatpak { source, change };
                    self.open_dialog(dialog, window, cx);
                }
            }
            Step::Show(source, _) => self.go(View::Details(source), cx),
            Step::Updates => self.go_top(View::Updates, window, cx),
            Step::Installed => self.go_top(View::Installed, window, cx),
            Step::Space => {
                let space = View::Maintenance(maintenance::Tab::Space);
                self.go_top(space, window, cx);
            }
            Step::Settings => self.go_top(View::Settings, window, cx),
            Step::Check => self.start(
                Action::Run(Task::new(
                    "Check Zoi",
                    &["doctor"],
                    Scope::User,
                    Purpose::Show
                )),
                cx
            )
        }
    }

    /// Does `action` once more. Changes to a file can be others by now.
    fn again(
        &mut self,
        action: Action,
        choices: Choices,
        cx: &mut Context<Self>
    ) {
        match action {
            Action::Run(Task {
                purpose: Purpose::Apply(target),
                ..
            }) => self.apply_drafts(target, cx),
            action => self.start_with(action, choices, cx)
        }
    }

    /// Starts the next job, or reads everything again after the last one if
    /// it `changed` anything.
    fn go_on(&mut self, changed: bool, cx: &mut Context<Self>) {
        self.work(cx);
        if self.options.live && changed && self.jobs.is_empty() {
            self.reload(cx);
        }
        if changed {
            self.look_at_rights(cx);
            self.look_at_data(cx);
            self.look_after_snap(cx);
        }
        self.leave_if_done(cx);
        cx.notify();
    }

    /// Shows `dialog`, once the one that is open is closed: something may be
    /// being typed in it.
    fn over(&mut self, dialog: Dialog) {
        if self.dialog.is_some() {
            self.later.push_back(dialog);
        } else {
            self.show(dialog);
        }
    }

    /// Shows `dialog`, which has no lines to fill in.
    fn show(&mut self, dialog: Dialog) {
        self.entries.clear();
        self.entry_error = None;
        self.review = None;
        self.coming = None;
        self.snaps.offer = None;
        self.placed = false;
        self.dialog = Some(dialog);
    }

    /// Offers to have the terminal find what `action` installed, the first
    /// time that is a command for the user only.
    fn tell_of_terminal(&mut self, action: &Action) {
        let sources = match action {
            Action::Install {
                source,
                scope: Scope::User,
                ..
            } => std::slice::from_ref(source),
            Action::Several {
                sources,
                scope: Scope::User,
                removes: false,
                ..
            } => sources.as_slice(),
            _ => return
        };
        let Some(terminal) = self.reads.terminal.filter(|t| !t.found) else {
            return;
        };
        let tool = sources
            .iter()
            .filter_map(|source| self.software(source))
            .find(|software| software.kind == Kind::Tool);
        if let Some(tool) = tool
            && !self.settings.told_of_terminal
        {
            let title = format!("Use {} in a terminal?", tool.title);
            self.over(set_up_terminal(terminal, title));
            self.settings.told_of_terminal = true;
            self.keep_settings();
        }
    }

    /// Takes in what `job`, which worked, printed or changed.
    fn done(&mut self, job: Job, printed: Vec<String>) {
        self.tell_of_terminal(&job.action);
        match job.action {
            // Its list is another one.
            Action::Flatpak(order)
                if matches!(&order.change,
                    flatpak::Change::SetRemote { to, .. }
                        if to.changes_offer()) =>
            {
                self.fetch_lists = true;
            }
            Action::Flatpak(order)
                if matches!(
                    order.change,
                    flatpak::Change::Repair { .. }
                        | flatpak::Change::Copy { .. }
                ) =>
            {
                self.over(Dialog::Output {
                    title: job.title,
                    log: printed
                });
            }
            Action::Snap(_) if !printed.is_empty() => {
                self.over(Dialog::Output {
                    title: job.title,
                    log: printed
                });
            }
            Action::Firmware(order) if !printed.is_empty() => {
                self.note_firmware(Finish::of(&printed));
                self.over(Dialog::Told {
                    title: format!("{} is almost updated", order.title),
                    lines: printed
                });
            }
            Action::Run(task) => match task.purpose {
                Purpose::Change => {
                    if task.args.first().is_some_and(|arg| arg == "upgrade") {
                        self.new_zoi = None;
                        self.zoi_checked = false;
                    }
                }
                Purpose::Show => self.over(Dialog::Output {
                    title: task.title,
                    log: match printed.as_slice() {
                        [] => job.log,
                        // JSON without anything in it.
                        [nothing] if nothing == "[]" => Vec::new(),
                        _ => printed
                    }
                }),
                Purpose::Check => self.over(Dialog::Output {
                    title: task.title,
                    log: inside::checked(&printed)
                }),
                Purpose::Extension => {
                    self.over(sources::asked_about(&task, &printed));
                }
                Purpose::Unlock => {
                    let text = printed.join("\n");
                    let value = text
                        .find('{')
                        .zip(text.rfind('}'))
                        .and_then(|(from, to)| text.get(from..=to))
                        .and_then(|json| {
                            serde_json::from_str::<Value>(json).ok()
                        });
                    if value.is_some() {
                        self.machine = value;
                    } else {
                        self.over(Dialog::Failure(Failure {
                            log: job.log,
                            ..Failure::new(
                                "system.lua could not be read",
                                "Zoi did not say what it declares."
                            )
                        }));
                    }
                }
                Purpose::Apply(target) => {
                    let now = self.now(target);
                    match target {
                        Target::MyConfig => {}
                        Target::SystemConfig => {
                            self.personal.system_config =
                                now.unwrap_or_default();
                        }
                        Target::Machine => self.machine = now,
                        Target::Home => {
                            self.personal.home = now.unwrap_or_default();
                        }
                    }
                    self.drafts.clear(target);
                }
            },
            Action::Update {
                scope,
                download: true,
                ..
            } => {
                let got = self
                    .updates
                    .ready()
                    .into_iter()
                    .flatten()
                    .filter(|update| update.scope == scope)
                    .map(|update| (update.source.clone(), update.to.clone()));
                self.downloaded.extend(got);
            }
            // The file lists it from now on, or no longer.
            Action::Install {
                source,
                scope: Scope::System,
                declare: true
            } => self.listed(source, true),
            Action::Remove {
                source,
                scope: Scope::System,
                declare: true
            } => self.listed(source, false),
            Action::Several {
                sources,
                scope: Scope::System,
                removes,
                declare: true
            } => {
                for source in sources {
                    self.listed(source, !removes);
                }
            }
            Action::Flatpak(Order {
                change: flatpak::Change::KeepData { label, to },
                ..
            }) => {
                let title = self.title_of_id(&label.id);
                self.over(Self::tell_of_copy(&title, &to));
            }
            _ => {}
        }
    }

    /// Notes that `system.lua` lists `package`, or does not.
    fn listed(&mut self, package: String, listed: bool) {
        if let Some(machine) = &mut self.machine {
            form::apply(
                machine,
                &if listed {
                    zoi_system::edit::Change::AddPackage { package }
                } else {
                    zoi_system::edit::Change::RemovePackage { package }
                }
            );
        }
    }

    // MARK: the files

    /// Whether installing or removing `source` in `scope` changes
    /// `system.lua` or `home.lua` too.
    pub fn declares(&self, source: &str, scope: Scope, remove: bool) -> bool {
        match scope {
            Scope::System => self.personal.managed,
            Scope::User if remove => form::lists(&self.personal.home, source),
            Scope::User => {
                self.personal.home_error.is_none()
                    && (self.personal.managed || self.personal.has_home)
            }
            Scope::Project => false
        }
    }

    /// What `target` says without the changes not carried out yet.
    fn base(&self, target: Target) -> Option<&Value> {
        match target {
            Target::MyConfig => Some(&self.personal.config),
            Target::SystemConfig => Some(&self.personal.system_config),
            Target::Machine => self.machine.as_ref(),
            Target::Home => Some(&self.personal.home)
        }
    }

    /// What `target` says with them.
    pub fn now(&self, target: Target) -> Option<Value> {
        Some(self.drafts.over(target, self.base(target)?))
    }

    /// Gives a setting a value, or takes it away. The user's own
    /// configuration changes at once; everything else once it is applied.
    ///
    /// # Errors
    ///
    /// Returns why the user's configuration could not be changed.
    pub fn set(
        &mut self,
        target: Target,
        path: &[String],
        value: Option<Value>
    ) -> Result<(), String> {
        if self.is_applying(target) {
            // They would be taken for ones that were carried out.
            return Err("The changes before this one are still being made. \
                        Try again when they are."
                .to_string());
        }
        if target != Target::MyConfig {
            if let Some(base) = self.base(target).cloned() {
                self.drafts.set(target, &base, path, value);
            }
            return Ok(());
        }
        let Some(key) = path.first() else {
            return Ok(());
        };
        if self.options.live {
            machine::change_mine(key, value.as_ref())
                .map_err(|e| format!("{e:#}"))?;
        }
        self.personal.note(key, value);
        Ok(())
    }

    /// [`Self::set`] from a switch or a choice, which has no place for an
    /// error of its own.
    pub fn set_now(
        &mut self,
        target: Target,
        path: &[String],
        value: Option<Value>,
        cx: &mut Context<Self>
    ) {
        match self.set(target, path, value) {
            Ok(()) => {
                self.close_dialog(cx);
                if target == Target::MyConfig
                    && path.first().is_some_and(|key| key == REPORTS)
                    && self.personal.config.get(REPORTS)
                        == Some(&Value::Bool(false))
                {
                    // What waits to be sent is deleted with this only.
                    self.start(
                        Action::Run(Task::new(
                            "Deleting reports not sent yet",
                            &["telemetry", "disable"],
                            Scope::User,
                            Purpose::Change
                        )),
                        cx
                    );
                }
            }
            Err(error) => self.show(Dialog::Failure(Failure::new(
                "The setting was not changed",
                error
            )))
        }
        cx.notify();
    }

    /// Forgets the changes to `target`.
    pub fn discard(&mut self, target: Target, cx: &mut Context<Self>) {
        self.drafts.clear(target);
        cx.notify();
    }

    /// Whether the changes to `target` are being carried out.
    pub fn is_applying(&self, target: Target) -> bool {
        self.jobs.iter().any(|job| {
            matches!(&job.action, Action::Run(task)
                if task.purpose == Purpose::Apply(target))
        })
    }

    /// Carries out the changes to `target`.
    pub fn apply_drafts(&mut self, target: Target, cx: &mut Context<Self>) {
        let changes = self.drafts.changes(target);
        if changes.is_empty() || self.is_applying(target) {
            return;
        }
        let (title, args, scope, input) = match target {
            Target::MyConfig => return,
            Target::SystemConfig => (
                "Changing the settings for everyone",
                &["config", "edit", "--system", "-"][..],
                Scope::System,
                form::settings_of(&changes)
            ),
            Target::Machine => (
                "Changing this system",
                &["system", "edit", "-"][..],
                Scope::System,
                serde_json::json!(changes)
            ),
            Target::Home => (
                "Changing your setup",
                &["home", "edit", "-"][..],
                Scope::User,
                serde_json::json!(changes)
            )
        };
        let mut task = Task::new(title, args, scope, Purpose::Apply(target));
        task.input = Some(input.to_string());
        self.start(Action::Run(task), cx);
    }

    /// Asks the administrator to let `system.lua` be read.
    pub fn unlock(&mut self, cx: &mut Context<Self>) {
        self.start(
            Action::Run(Task::new(
                "Reading what this system declares",
                &["system", "show"],
                Scope::System,
                Purpose::Unlock
            )),
            cx
        );
    }

    /// Looks for newer versions again.
    pub fn check_again(&mut self, cx: &mut Context<Self>) {
        self.zoi_checked = false;
        self.fetch_lists = true;
        self.renew_firmware();
        self.start(Action::Refresh { scope: Scope::User }, cx);
    }

    /// Whether no registry offers anything, as before its lists of software
    /// were fetched for the first time.
    fn has_no_lists(&self) -> bool {
        !self.sources.is_empty() && self.sources.iter().all(|s| s.count == 0)
    }

    /// Fetches the lists of software when there are none, as for a user of a
    /// new system. Tries it once: an error is shown, with a way to try again.
    pub fn fetch_first_lists(&mut self, cx: &mut Context<Self>) {
        if !self.fetched_first && self.has_no_lists() {
            self.fetched_first = true;
            self.check_again(cx);
        }
    }

    /// Whether the first lists of software are on their way.
    pub fn awaits_first_lists(&self) -> bool {
        self.has_no_lists()
            && self
                .jobs
                .iter()
                .any(|job| matches!(job.action, Action::Refresh { .. }))
    }

    /// The scopes there are updates in, the system first.
    fn outdated_scopes(&self) -> Vec<Scope> {
        [Scope::System, Scope::User]
            .into_iter()
            .filter(|scope| {
                self.updates
                    .ready()
                    .is_some_and(|all| all.iter().any(|u| u.scope == *scope))
            })
            .collect()
    }

    /// Updates everything: the system first, then the user's, then what
    /// Flatpak and snapd have.
    pub fn update_all(&mut self, cx: &mut Context<Self>) {
        for scope in self.outdated_scopes() {
            self.start(Action::update_all(scope), cx);
        }
        let changes = self.outdated.changes(|_| true);
        for change in changes {
            let action = Action::Flatpak(change.into());
            self.start(action.clone(), cx);
            for job in &mut self.jobs {
                job.together |= job.action == action;
            }
        }
        self.update_snaps(|_| true, true, cx);
    }

    /// Updates those of Flatpak's that `wanted` picks.
    pub fn update_flatpaks(
        &mut self,
        wanted: impl Fn(&Newer) -> bool,
        cx: &mut Context<Self>
    ) {
        for change in self.outdated.changes(wanted) {
            self.start(Action::Flatpak(change.into()), cx);
        }
    }

    /// Installs the updates that are ticked.
    pub fn update_picked(&mut self, cx: &mut Context<Self>) {
        let picked = self.picked.clone().unwrap_or_default();
        let is_it = |key: &str, scope: Scope| {
            picked.iter().any(|(one, at)| one == key && *at == scope)
        };
        self.update_some(|update| is_it(&update.source, update.scope), cx);
        self.update_flatpaks(|newer| is_it(&newer.row(), newer.scope()), cx);
        self.update_snaps(
            |newer| is_it(&newer.row(), Scope::System),
            false,
            cx
        );
    }

    /// Downloads every update, to be installed later.
    pub fn download_all(&mut self, cx: &mut Context<Self>) {
        for scope in self.outdated_scopes() {
            self.start(
                Action::Update {
                    sources: Vec::new(),
                    scope,
                    download: true
                },
                cx
            );
        }
        for change in self.outdated.downloads() {
            self.start(Action::Flatpak(change.into()), cx);
        }
    }

    /// Whether every update that is shown was downloaded.
    pub fn is_downloaded(&self) -> bool {
        let are_here = self.outdated.downloads().is_empty();
        are_here
            && self.updates.ready().is_some_and(|all| {
                all.iter().all(|update| {
                    self.downloaded.iter().any(|(source, to)| {
                        *source == update.source && *to == update.to
                    })
                })
            })
    }

    /// Installs the updates that `wanted` picks, the system's first.
    pub fn update_some(
        &mut self,
        wanted: impl Fn(&Update) -> bool,
        cx: &mut Context<Self>
    ) {
        for scope in self.outdated_scopes() {
            let sources: Vec<String> = self
                .updates
                .ready()
                .into_iter()
                .flatten()
                .filter(|update| update.scope == scope && wanted(update))
                .map(|update| update.source.clone())
                .collect();
            if !sources.is_empty() {
                self.start(
                    Action::Update {
                        sources,
                        scope,
                        download: false
                    },
                    cx
                );
            }
        }
        self.picked = None;
        cx.notify();
    }

    /// Whether the update of `source` in `scope` is ticked.
    pub fn is_picked(&self, source: &str, scope: Scope) -> bool {
        self.picked.as_ref().is_some_and(|picked| {
            picked.iter().any(|(s, at)| s == source && *at == scope)
        })
    }

    /// Ticks the update of `source` in `scope`, or no longer.
    pub fn pick(
        &mut self,
        source: &str,
        scope: Scope,
        on: bool,
        cx: &mut Context<Self>
    ) {
        if let Some(picked) = &mut self.picked {
            picked.retain(|(s, at)| s != source || *at != scope);
            if on {
                picked.push((source.to_string(), scope));
            }
        }
        cx.notify();
    }

    // MARK: settings

    /// Looks up whether a notification tells the user of updates.
    fn look_at_timer(&mut self, cx: &mut Context<Self>) {
        // Changing it ends with that anyway.
        if !self.options.live || self.switching {
            return;
        }
        self.looked += 1;
        let looked = self.looked;
        cx.spawn(async move |this, cx| {
            let state =
                cx.background_spawn(async move { timer::state() }).await;
            let _ = this.update(cx, |this, cx| {
                if this.looked == looked {
                    this.notifies = state;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Has a notification tell the user of updates once a day, or not.
    pub fn set_notifies(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.switching || self.notifies == Some(on) {
            return;
        }
        if !self.options.live {
            self.notifies = Some(on);
            cx.notify();
            return;
        }
        self.switching = true;
        self.looked += 1;
        cx.spawn(async move |this, cx| {
            let (result, state) = cx
                .background_spawn(
                    async move { (timer::turn(on), timer::state()) }
                )
                .await;
            let _ = this.update(cx, |this, cx| {
                this.switching = false;
                // What it is now, also when that did not work.
                this.notifies = state;
                if let Err(e) = result {
                    this.over(Dialog::Failure(Failure::new(
                        "The notifications were not changed",
                        format!("{e:#}")
                    )));
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Turns the theme on that the settings or the desktop ask for.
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

    /// Changes the settings and keeps them.
    pub fn change_settings(
        &mut self,
        change: impl FnOnce(&mut Settings),
        window: &mut Window,
        cx: &mut Context<Self>
    ) {
        change(&mut self.settings);
        self.keep_settings();
        self.apply_appearance(window, cx);
    }

    /// Writes the settings down.
    fn keep_settings(&self) {
        if let Some(path) = &self.options.settings
            && let Err(e) = self.settings.save(path)
        {
            eprintln!("The settings were not saved: {e:#}");
        }
    }
}
