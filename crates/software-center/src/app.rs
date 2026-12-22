//! The window: where it is, what it knows, and what it is doing.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::prelude::*;
use gpui_kit::{
    Context, Entity, FocusHandle, KeyDownEvent, ScrollHandle, SharedString,
    Subscription, Window, point, px
};
use serde_json::Value;
use zoi_core::types::Scope;

use crate::catalogue::{Catalogue, Filter};
use crate::config::Config;
use crate::form::{self, Drafts, Field, Takes, Target};
use crate::machine::{self, Personal};
use crate::model::{
    Action, Category, Change, Kind, Purpose, Software, Task, Update
};
use crate::pictures::Pictures;
use crate::questions::Question;
use crate::settings::{Appearance, Settings};
use crate::theme;
use crate::zoi::{self, Knowledge, Source};

/// How much of a long list is shown at first, and added at a time.
pub const PAGE: usize = 60;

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
    /// What is installed.
    Installed,
    /// What is outdated.
    Updates,
    /// What was changed.
    History,
    /// Where software comes from.
    Sources,
    /// What `system.lua` declares.
    System,
    /// What `home.lua` declares.
    Home,
    /// Looking after the computer and Zoi.
    Maintenance,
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
    /// Something went wrong.
    Failure(Failure),
    /// What a command printed.
    Output {
        /// What it was for.
        title: String,
        /// Its lines.
        log: Vec<String>
    },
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

/// Something that went wrong.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    /// What was being done.
    pub title: String,
    /// Why it did not work.
    pub error: String,
    /// What Zoi printed.
    pub log: Vec<String>
}

/// Something being done.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Job {
    /// What.
    pub action: Action,
    /// In words ("Installing btop").
    pub title: String,
    /// What Zoi printed.
    pub log: Vec<String>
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
    /// Where it comes from.
    pub sources: Vec<Source>,
    /// What is outdated.
    pub updates: Load<Vec<Update>>,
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
    /// What is over the window.
    pub dialog: Option<Dialog>,
    /// What is being done, the first at this moment.
    pub jobs: VecDeque<Job>,
    /// Whether the first job has been started.
    working: bool,
    /// A package to show as soon as it is known.
    pub wanted: Option<String>,
    /// What the configuration files say.
    pub personal: Personal,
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
    /// The keyboard's place when nothing else has it.
    pub focus: FocusHandle,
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
            sources: Vec::new(),
            updates: Load::Loading,
            history: Load::Loading,
            pictures,
            view: View::Discover,
            back: Vec::new(),
            filter: Filter::default(),
            shown: PAGE,
            search,
            query: String::new(),
            dialog: None,
            jobs: VecDeque::new(),
            working: false,
            wanted: None,
            personal: Personal::default(),
            machine: None,
            drafts: Drafts::default(),
            for_everyone: false,
            entries: Vec::new(),
            entry_error: None,
            scroll: ScrollHandle::new(),
            focus: cx.focus_handle(),
            _subscriptions: subscriptions
        };
        this.apply_appearance(window, cx);
        window.focus(&this.focus, cx);
        if live {
            this.reload(cx);
        }
        this
    }

    // MARK: reading

    /// Reads everything again, keeping what is shown until it is here.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        let cache = self.options.cache.clone();
        cx.spawn(async move |this, cx| {
            let (read, personal) = cx
                .background_spawn(async move {
                    (zoi::read(&cache), machine::read())
                })
                .await;
            let software = this.update(cx, |this, cx| {
                this.personal = personal;
                match read {
                    Ok(knowledge) => this.learn(knowledge),
                    Err(e) => {
                        if this.catalogue.ready().is_none() {
                            this.catalogue = Load::Failed(format!("{e:#}"));
                        }
                    }
                }
                cx.notify();
                this.catalogue
                    .ready()
                    .map(|c| c.all().to_vec())
                    .unwrap_or_default()
            });
            let Ok(software) = software else {
                return;
            };
            let software = Arc::new(software);
            let named = Arc::clone(&software);
            let history = cx
                .background_spawn(async move { zoi::history(&named) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.history = Load::Ready(history);
                cx.notify();
            });
            let updates = cx
                .background_spawn(async move { zoi::updates(&software) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.updates = match updates {
                    Ok(updates) => Load::Ready(updates),
                    Err(e) => Load::Failed(format!("{e:#}"))
                };
                cx.notify();
            });
        })
        .detach();
    }

    /// Takes in what Zoi knows.
    pub fn learn(&mut self, knowledge: Knowledge) {
        self.sources = knowledge.sources;
        let catalogue = Catalogue::new(knowledge.software);
        if let Some(source) = self
            .wanted
            .take()
            .and_then(|name| catalogue.named(&name).map(|s| s.source.clone()))
        {
            let from = std::mem::replace(&mut self.view, View::Details(source));
            self.back.push(from);
        }
        self.catalogue = Load::Ready(catalogue);
    }

    /// The software `source` names.
    pub fn software(&self, source: &str) -> Option<&Software> {
        self.catalogue.ready()?.get(source)
    }

    /// The update there is for `source`.
    pub fn update_of(&self, source: &str) -> Option<&Update> {
        self.updates.ready()?.iter().find(|u| u.source == source)
    }

    /// The application featured today.
    pub fn featured(&self) -> Option<&Software> {
        self.catalogue
            .ready()?
            .featured(self.options.day, &self.options.config.featured)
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
    fn arrive(&mut self, cx: &mut Context<Self>) {
        self.filter = Filter::default();
        self.shown = PAGE;
        self.scroll.set_offset(point(px(0.), px(0.)));
        cx.notify();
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

    /// The search field's text changed.
    fn searched(&mut self, query: String, cx: &mut Context<Self>) {
        if query == self.query {
            return;
        }
        self.query = query;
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

    /// Shows `dialog`.
    pub fn open_dialog(
        &mut self,
        dialog: Dialog,
        window: &mut Window,
        cx: &mut Context<Self>
    ) {
        self.entry_error = None;
        self.entries = Self::entries_of(&dialog, window, cx);
        self.dialog = Some(dialog);
        match self.entries.first() {
            Some(entry) => {
                entry.state.update(cx, |state, cx| state.focus(window, cx));
            }
            None => window.focus(&self.focus, cx)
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
            Dialog::Ask(question) => vec![(
                question.label().to_string(),
                question.example().to_string(),
                String::new(),
                false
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
                        if matches!(event, InputEvent::PressEnter { .. }) {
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
            Some(Dialog::Ask(question)) => {
                question.task(only).map(|task| Some((question, task)))
            }
            _ => return
        };
        match result {
            Ok(None) => self.close_dialog(cx),
            Ok(Some((question, task))) => {
                self.start(Action::Run(task), cx);
                if question.changes_sources() {
                    self.check_again(cx);
                }
            }
            Err(error) => {
                self.entry_error = Some(error);
                if let Some(entry) = self.entries.first() {
                    entry.state.update(cx, |state, cx| state.focus(window, cx));
                }
                cx.notify();
            }
        }
    }

    /// Closes what is over the window.
    pub fn close_dialog(&mut self, cx: &mut Context<Self>) {
        self.dialog = None;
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
        self.dialog = Some(Dialog::Shot {
            source: source.clone(),
            index: (index + step) % count
        });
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
        let offered = software.offered_scopes();
        let preferred = self.settings.scope;
        let Some(scope) = offered
            .iter()
            .copied()
            .find(|s| *s == preferred)
            .or_else(|| offered.first().copied())
        else {
            return;
        };
        self.open_dialog(
            Dialog::Install {
                source: source.to_string(),
                scope
            },
            window,
            cx
        );
    }

    // MARK: doing things

    /// Whether anything waits or runs for `source`.
    pub fn is_busy(&self, wanted: &str) -> bool {
        self.jobs.iter().any(|job| match &job.action {
            Action::Install { source, .. }
            | Action::Remove { source, .. }
            | Action::Update {
                source: Some(source),
                ..
            } => source == wanted,
            _ => false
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
            Action::Update {
                source: Some(source),
                ..
            } => format!("Updating {}", title(source)),
            Action::Update {
                source: None,
                scope: Scope::System
            } => "Updating the system".to_string(),
            Action::Update { source: None, .. } => {
                "Updating your packages".to_string()
            }
            Action::Undo { .. } => "Undoing a change".to_string(),
            Action::GoBack { .. } => "Going back to a snapshot".to_string(),
            Action::Refresh { .. } => "Checking for new versions".to_string(),
            Action::Run(task) => task.title.clone()
        }
    }

    /// Does `action`, after what is already being done.
    pub fn start(&mut self, action: Action, cx: &mut Context<Self>) {
        self.close_dialog(cx);
        if self.jobs.iter().any(|job| job.action == action) {
            return;
        }
        let title = self.describe(&action);
        self.jobs.push_back(Job {
            action,
            title,
            log: Vec::new()
        });
        self.work(cx);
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
        let printed = Arc::new(Mutex::new(Vec::<String>::new()));
        let lines = Arc::clone(&printed);
        let task = cx.background_spawn(async move {
            zoi::run(&action, &|line| {
                lines
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(line);
            })
            .map_err(|e| format!("{e:#}"))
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
                    &mut *printed
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                );
                let done = outcome.is_some();
                let alive = this.update(cx, |this, cx| {
                    if !new.is_empty() {
                        if let Some(job) = this.jobs.front_mut() {
                            job.log.extend(new);
                        }
                        cx.notify();
                    }
                    if let Some(outcome) = outcome {
                        this.finish(outcome, cx);
                    }
                });
                if done || alive.is_err() {
                    return;
                }
            }
        })
        .detach();
    }

    /// The first job ended, with what it printed or with an error.
    pub fn finish(
        &mut self,
        outcome: Result<Vec<String>, String>,
        cx: &mut Context<Self>
    ) {
        self.working = false;
        let mut changed = true;
        if let Some(job) = self.jobs.pop_front() {
            changed = !matches!(
                &job.action,
                Action::Run(Task {
                    purpose: Purpose::Show | Purpose::Unlock,
                    ..
                })
            );
            match outcome {
                Ok(printed) => self.done(job, printed),
                Err(error) => {
                    self.over(Dialog::Failure(Failure {
                        title: format!("{} did not work", job.title),
                        error,
                        log: job.log
                    }));
                }
            }
        }
        self.work(cx);
        if self.options.live && changed && self.jobs.is_empty() {
            self.reload(cx);
        }
        cx.notify();
    }

    /// Shows `dialog`, which has no lines to fill in.
    fn over(&mut self, dialog: Dialog) {
        self.entries.clear();
        self.entry_error = None;
        self.dialog = Some(dialog);
    }

    /// Takes in what `job`, which worked, printed or changed.
    fn done(&mut self, job: Job, printed: Vec<String>) {
        match job.action {
            Action::Run(task) => match task.purpose {
                Purpose::Change => {}
                Purpose::Show => self.over(Dialog::Output {
                    title: task.title,
                    log: if printed.is_empty() { job.log } else { printed }
                }),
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
                            title: "system.lua could not be read".to_string(),
                            error: "Zoi did not say what it declares."
                                .to_string(),
                            log: job.log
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
            Ok(()) => self.close_dialog(cx),
            Err(error) => self.over(Dialog::Failure(Failure {
                title: "The setting was not changed".to_string(),
                error,
                log: Vec::new()
            }))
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
        self.start(Action::Refresh { scope: Scope::User }, cx);
    }

    /// Updates everything: the system first, then the user's.
    pub fn update_all(&mut self, cx: &mut Context<Self>) {
        let scopes: Vec<Scope> = [Scope::System, Scope::User]
            .into_iter()
            .filter(|scope| {
                self.updates
                    .ready()
                    .is_some_and(|all| all.iter().any(|u| u.scope == *scope))
            })
            .collect();
        for scope in scopes {
            self.start(
                Action::Update {
                    source: None,
                    scope
                },
                cx
            );
        }
    }

    // MARK: settings

    /// Turns the dark theme on or off, as the settings or the desktop say.
    pub fn apply_appearance(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>
    ) {
        let dark = match self.settings.appearance {
            Appearance::Light => false,
            Appearance::Dark => true,
            Appearance::Desktop => matches!(
                window.appearance(),
                gpui_kit::WindowAppearance::Dark
                    | gpui_kit::WindowAppearance::VibrantDark
            )
        };
        theme::set_dark(dark, cx);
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
        if let Some(path) = &self.options.settings
            && let Err(e) = self.settings.save(path)
        {
            eprintln!("The settings were not saved: {e:#}");
        }
        self.apply_appearance(window, cx);
    }
}
