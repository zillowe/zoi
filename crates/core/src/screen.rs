//! The place in the terminal that shows what Zoi is doing right now.
//!
//! While something runs there is one live line, `⠹ Installing [###---] 57/322
//! libxcb`, with the downloads that run now below it. Everything else is an
//! ordinary line above it, which stays.
//!
//! One [`Screen`] owns that place, and nothing may write to the terminal
//! behind its back:
//!
//! - `print!`, `println!`, `eprint!` and `eprintln!` are Zoi's own in every
//!   crate that says `#[macro_use] extern crate zoi_core;`. They take the live
//!   line away, print, and it comes back below.
//! - Questions, and programs that get the terminal, run in [`suspend`].
//! - The part of Zoi that runs as root through `sudo` is started with
//!   [`helper_status`]. The live lines stay there meanwhile if `sudo` asks for
//!   nothing, and [`stand_below`] has the helper take them away before it
//!   prints or asks.
//!
//! Between two writes the cursor is at the top left of the live lines, and
//! everything from there on is theirs. So they are taken away by clearing
//! from the cursor to the end, without knowing how many rows they have: also
//! after the terminal was resized, and from a signal handler. They are
//! shorter than the terminal is wide, so none of them ever wraps, and the
//! cursor is never hidden.
//!
//! Without a terminal (or with `NO_COLOR` or `TERM=dumb`) nothing is drawn.
//!
//! A terminal that can show progress in its tab, its title or the task bar is
//! told how far the live line is ([`shows_progress`]).
//!
//! What cannot be written (a full disk, a closed terminal) is lost and does
//! not stop Zoi: the macros of the standard library panic then, which ended
//! transactions halfway. [`lost_output`] tells of it at the end.

use std::fmt::{Arguments, Write as _};
use std::io::{IsTerminal as _, Write as _};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex, MutexGuard, PoisonError, Weak};
use std::thread::ThreadId;
use std::time::{Duration, Instant};

use colored::Colorize as _;
use unicode_width::UnicodeWidthChar as _;

/// The least time between two drawings.
const INTERVAL: Duration = Duration::from_millis(100);

/// Takes the live lines away: from the cursor, which is at their top left, to
/// the end of the screen.
const ERASE: &str = "\r\x1b[J";

/// Has the terminal show no progress any more.
const NO_PROGRESS: &str = "\x1b]9;4;0\x1b\\";

/// What the line begins with, one after the other.
const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

/// The size taken for a terminal that does not know its own (a serial line).
const UNKNOWN_SIZE: Size = Size {
    columns: 80,
    rows: 24
};

/// Prints to standard output like [`std::print!`], above the live lines.
#[macro_export]
macro_rules! print {
    ($($arg:tt)*) => {
        $crate::screen::print(
            $crate::screen::Stream::Out,
            false,
            ::std::format_args!($($arg)*)
        )
    };
}

/// Prints a line to standard output like [`std::println!`], above the live
/// lines.
#[macro_export]
macro_rules! println {
    () => {
        $crate::screen::print(
            $crate::screen::Stream::Out,
            true,
            ::std::format_args!("")
        )
    };
    ($($arg:tt)*) => {
        $crate::screen::print(
            $crate::screen::Stream::Out,
            true,
            ::std::format_args!($($arg)*)
        )
    };
}

/// Prints to standard error like [`std::eprint!`], above the live lines.
#[macro_export]
macro_rules! eprint {
    ($($arg:tt)*) => {
        $crate::screen::print(
            $crate::screen::Stream::Err,
            false,
            ::std::format_args!($($arg)*)
        )
    };
}

/// Prints a line to standard error like [`std::eprintln!`], above the live
/// lines.
#[macro_export]
macro_rules! eprintln {
    () => {
        $crate::screen::print(
            $crate::screen::Stream::Err,
            true,
            ::std::format_args!("")
        )
    };
    ($($arg:tt)*) => {
        $crate::screen::print(
            $crate::screen::Stream::Err,
            true,
            ::std::format_args!($($arg)*)
        )
    };
}

/// Where something is printed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stream {
    /// Standard output.
    Out,
    /// Standard error.
    Err
}

/// The size of a terminal in characters; 0 is unknown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Size {
    /// How wide it is.
    columns: u16,
    /// How high it is.
    rows: u16
}

/// What a [`Screen`] is drawn on.
trait Terminal: Send {
    /// Its size now.
    fn size(&self) -> Size;

    /// Writes `text`, which draws the live lines or (`shown` is false) takes
    /// them away.
    fn draw(&mut self, text: &str, shown: bool);

    /// Writes what is printed.
    fn print(&mut self, stream: Stream, text: &str);
}

/// The terminal Zoi was started from.
struct RealTerminal;

/// Whether the terminal was told how far Zoi is, for [`tidy`].
static TOLD: AtomicBool = AtomicBool::new(false);

/// Whether live lines are in the terminal, for [`tidy`].
static DRAWN: AtomicBool = AtomicBool::new(false);

/// Whether what was last printed without live lines did not end its line: a
/// live line would write over it.
static PARTIAL: AtomicBool = AtomicBool::new(false);

/// Whether Zoi is being ended by a signal: nothing is drawn any more.
static ENDING: AtomicBool = AtomicBool::new(false);

/// Why something printed was lost, the first time.
static LOST: Mutex<Option<std::io::Error>> = Mutex::new(None);

/// Whether Zoi ends when nobody reads what it prints (see
/// [`end_when_unread`]).
static END_WHEN_UNREAD: AtomicBool = AtomicBool::new(false);

/// Whether the printing is done by the standard library's macros (see
/// [`capture`]).
static CAPTURED: AtomicBool = AtomicBool::new(false);

/// The exit status after the reader of the output left: that of a process
/// killed by `SIGPIPE` (128 + 13), as a shell reports it.
const UNREAD_EXIT_CODE: i32 = 141;

/// Has Zoi end quietly, like other programs, when the reader of its output
/// leaves (`zoi list | head`). Only for a command that changes nothing: the
/// others finish what they began.
pub fn end_when_unread(end: bool) {
    END_WHEN_UNREAD.store(end, Ordering::SeqCst);
}

/// Prints with the macros of the standard library from now on. A test's output
/// is only captured from those.
#[doc(hidden)]
pub fn capture() {
    CAPTURED.store(true, Ordering::SeqCst);
}

/// Writes `text` to `stream`. If that fails, it is lost, which is noted.
fn write_out(stream: Stream, text: &str) {
    if CAPTURED.load(Ordering::SeqCst) {
        match stream {
            Stream::Out => std::print!("{text}"),
            Stream::Err => std::eprint!("{text}")
        }
        return;
    }
    // A line reaches the standard output at its end, and the rest with it.
    let written = match stream {
        Stream::Out => std::io::stdout().lock().write_all(text.as_bytes()),
        Stream::Err => std::io::stderr().lock().write_all(text.as_bytes())
    };
    if let Err(e) = written {
        note_lost(e);
    }
}

/// Notes that something printed was lost because of `error`, or ends Zoi if
/// it is to end when nobody reads.
fn note_lost(error: std::io::Error) {
    if error.kind() == std::io::ErrorKind::BrokenPipe {
        if END_WHEN_UNREAD.load(Ordering::SeqCst) {
            std::process::exit(UNREAD_EXIT_CODE);
        }
        return;
    }
    LOST.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get_or_insert(error);
}

/// Why a part of the output could not be written, if one could not. A reader
/// that left is no reason. What is still buffered is written first.
pub fn lost_output() -> Option<std::io::Error> {
    if let Err(e) = std::io::stdout().flush() {
        note_lost(e);
    }
    LOST.lock().unwrap_or_else(PoisonError::into_inner).take()
}

impl Terminal for RealTerminal {
    fn size(&self) -> Size {
        // Closed meanwhile: crossterm would start `tput` to ask.
        let (columns, rows) = if std::io::stderr().is_terminal() {
            crossterm::terminal::size().unwrap_or_default()
        } else {
            (0, 0)
        };
        Size { columns, rows }
    }

    fn draw(&mut self, text: &str, shown: bool) {
        if ENDING.load(Ordering::SeqCst) {
            return;
        }
        DRAWN.store(shown, Ordering::SeqCst);
        // In one piece, so that nothing is seen half drawn. A terminal that
        // is gone is no reason to stop.
        let mut stderr = std::io::stderr().lock();
        let _ = stderr.write_all(text.as_bytes());
        let _ = stderr.flush();
    }

    fn print(&mut self, stream: Stream, text: &str) {
        match stream {
            Stream::Out => {
                write_out(stream, text);
                let _ = std::io::stdout().flush();
            }
            Stream::Err => write_out(stream, text)
        }
    }
}

/// Whether live lines can be shown: both outputs are the terminal, and it
/// knows more than plain text.
fn is_usable() -> bool {
    let set = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty());
    let term = set("TERM");
    std::io::stdout().is_terminal()
        && std::io::stderr().is_terminal()
        && set("NO_COLOR").is_none()
        && term.as_ref().is_none_or(|term| term != "dumb")
        && understands_escapes(term.is_some())
}

/// Whether the terminal shows how far a program is in its tab, title or the
/// task bar when it is told so (`OSC 9;4`), by the variables `var` has. Only
/// one that is known to: others show it as a notification.
fn shows_progress(var: impl Fn(&str) -> Option<String>) -> bool {
    // These do not pass it on, but the variables of the terminal they were
    // started in stay.
    if ["TMUX", "STY"].iter().any(|name| var(name).is_some()) {
        return false;
    }
    let is = |name: &str, value: &str| var(name).is_some_and(|v| v == value);
    var("WT_SESSION").is_some()
        || is("ConEmuANSI", "ON")
        || is("TERM_PROGRAM", "ghostty")
        || is("TERM", "xterm-ghostty")
        || is("TERM_PROGRAM", "WezTerm")
        // GNOME's: 0.80 and later, as Ptyxis and Console use.
        || var("VTE_VERSION")
            .and_then(|version| version.parse::<u32>().ok())
            .is_some_and(|version| version >= 8000)
}

/// Whether the terminal understands escape sequences: one with a name does.
#[cfg(not(windows))]
fn understands_escapes(named: bool) -> bool {
    named
}

/// Whether the console understands escape sequences; turns that on.
#[cfg(windows)]
fn understands_escapes(_named: bool) -> bool {
    crossterm::ansi_support::supports_ansi()
}

/// What is done to the packages of a [`Live::packages`], in this order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Stage {
    /// They are downloaded and verified, or built.
    Download,
    /// They are checked together.
    Check,
    /// They are installed.
    Install
}

impl Stage {
    /// What the live line says.
    fn label(self) -> &'static str {
        match self {
            Self::Download => "Downloading",
            Self::Check => "Checking",
            Self::Install => "Installing"
        }
    }
}

/// What a live line shows.
struct Phase {
    /// What tells it apart.
    id: u64,
    /// What is done.
    label: String,
    /// The same, for packages.
    stage: Option<Stage>,
    /// How many are done.
    done: u64,
    /// How many there are; 0 is unknown.
    total: u64,
    /// What runs now, the newest last.
    steps: Vec<Weak<Mutex<Shown>>>,
    /// How far it was when it was last drawn, in percent, if that is known.
    percent: Option<u64>
}

/// What a [`Step`] shows.
#[derive(Debug, Clone, Default)]
struct Shown {
    /// What it is about.
    name: String,
    /// What happens to it.
    note: String,
    /// How much of it is done.
    position: u64,
    /// How much there is.
    length: Option<u64>,
    /// Whether that is bytes.
    bytes: bool,
    /// Whether it has a row of its own.
    row: bool,
    /// Whether it is over.
    finished: bool
}

impl Shown {
    /// How far it is, in words.
    fn amount(&self) -> String {
        let total = self.length.filter(|total| *total > 0);
        match (total, self.bytes) {
            (Some(total), true) => format!(
                "{}/{}",
                crate::utils::format_bytes(self.position),
                crate::utils::format_bytes(total)
            ),
            (Some(total), false) => format!("{}/{total}", self.position),
            (None, true) if self.position > 0 => {
                crate::utils::format_bytes(self.position)
            }
            (None, _) => String::new()
        }
    }

    /// Its name and what happens to it.
    fn title(&self) -> String {
        match (self.name.is_empty(), self.note.is_empty()) {
            (_, true) => self.name.clone(),
            (true, false) => self.note.clone(),
            (false, false) => format!("{}: {}", self.name, self.note)
        }
    }
}

/// How a part of a live line looks.
#[derive(Clone, Copy)]
enum Paint {
    /// Like other text.
    Plain,
    /// The spinner.
    Spinner,
    /// The bar.
    Bar
}

/// A live line that is put together from its parts and never gets longer
/// than there is room.
struct Row {
    /// The line.
    text: String,
    /// The columns left.
    left: usize
}

impl Row {
    /// An empty one with room for `columns`.
    fn new(columns: usize) -> Self {
        Self {
            text: String::new(),
            left: columns
        }
    }

    /// Adds `part`, or what fits of it, painted as `paint`. A space goes
    /// before it, unless it is the first one.
    fn add(&mut self, part: &str, paint: Paint) {
        let part = clean(part);
        if part.is_empty() || self.left == 0 {
            return;
        }
        if !self.text.is_empty() {
            self.text.push(' ');
            self.left -= 1;
        }
        let part = fit(&part, self.left);
        self.left = self.left.saturating_sub(columns(&part));
        let part = match paint {
            Paint::Plain => part,
            Paint::Spinner => part.green().to_string(),
            Paint::Bar => part.cyan().to_string()
        };
        self.text.push_str(&part);
    }
}

/// How many columns `text` takes, or more: some terminals draw characters
/// that belong together (an emoji of several) next to each other.
fn columns(text: &str) -> usize {
    text.chars().map(|c| c.width().unwrap_or_default()).sum()
}

/// `text`, shortened to `room` columns.
fn fit(text: &str, room: usize) -> String {
    if columns(text) <= room {
        return text.to_string();
    }
    let mut left = room.saturating_sub(1);
    let mut short = String::new();
    for c in text.chars() {
        let width = c.width().unwrap_or_default();
        if width > left {
            break;
        }
        left -= width;
        short.push(c);
    }
    if room > 0 {
        short.push('…');
    }
    short
}

/// `text` without what moves the cursor or changes colors: names come from
/// registries and servers.
#[must_use]
pub fn clean(text: &str) -> String {
    let mut chars = text.chars().peekable();
    let mut cleaned = String::with_capacity(text.len());
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            if chars.next() == Some('[') {
                while chars.next().is_some_and(|c| !('@'..='~').contains(&c)) {}
            }
        } else if matches!(c, '\n' | '\t') {
            cleaned.push(' ');
        } else if !c.is_control()
            && !matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        {
            cleaned.push(c);
        }
    }
    cleaned
}

/// `[###---]` with `cells` characters inside, `done` of `total` filled.
fn bar(done: u64, total: u64, cells: usize) -> String {
    let filled = (u128::from(done.min(total)) * cells as u128)
        .checked_div(u128::from(total))
        .and_then(|filled| usize::try_from(filled).ok())
        .unwrap_or_default();
    format!("[{}{}]", "#".repeat(filled), "-".repeat(cells - filled))
}

impl Phase {
    /// The rows it is drawn as in a terminal of `size`: the live line, and
    /// below it the downloads that run now, at most a third of the screen.
    fn rows(&mut self, size: Size, frame: usize) -> Vec<String> {
        // Never the last column: a full row can wrap.
        let room = usize::from(size.columns).saturating_sub(1).max(1);
        let cells = match room {
            0..30 => 0,
            30..70 => 10,
            _ => 20
        };
        self.steps.retain(|step| step.strong_count() > 0);
        let steps: Vec<Shown> = self
            .steps
            .iter()
            .filter_map(Weak::upgrade)
            .map(|step| lock(&step).clone())
            .filter(|step| !step.finished)
            .collect();
        let own: Vec<&Shown> = steps.iter().filter(|step| step.row).collect();
        // The only thing there is needs no line for all of them.
        let only = own.first().filter(|_| self.total <= 1 && own.len() == 1);
        let below = usize::from(size.rows / 3);
        let below = if only.is_some() { 0 } else { below };

        let mut row = Row::new(room);
        let spinner = SPINNER.get(frame % SPINNER.len()).copied();
        row.add(spinner.unwrap_or_default(), Paint::Spinner);
        row.add(&self.label, Paint::Plain);
        let (done, total, amount) = match only {
            Some(step) => (
                step.position,
                step.length.unwrap_or_default(),
                step.amount()
            ),
            None if self.stage == Some(Stage::Check) => {
                (0, 0, format!("{} packages", self.total))
            }
            None if self.total > 0 => (
                self.done,
                self.total,
                format!("{}/{}", self.done, self.total)
            ),
            None => (0, 0, String::new())
        };
        self.percent = done.min(total).saturating_mul(100).checked_div(total);
        if total > 0 && cells > 0 {
            row.add(&bar(done, total, cells), Paint::Bar);
        }
        row.add(&amount, Paint::Plain);
        if own.is_empty() || below == 0 {
            let newest = steps.last().map(Shown::title).unwrap_or_default();
            row.add(&newest, Paint::Plain);
        }

        let mut rows = vec![row.text];
        for step in own.iter().take(below) {
            let mut row = Row::new(room);
            let name = fit(&clean(&step.title()), room / 3);
            let pad = (room / 3).saturating_sub(columns(&name));
            row.add(&format!("  {name}{}", " ".repeat(pad)), Paint::Plain);
            let length = step.length.unwrap_or_default();
            if length > 0 && cells > 0 {
                row.add(&bar(step.position, length, cells), Paint::Bar);
            }
            row.add(&step.amount(), Paint::Plain);
            rows.push(row.text);
        }
        rows
    }
}

/// The state of a [`Screen`].
struct State {
    /// What it is drawn on.
    terminal: Box<dyn Terminal>,
    /// What goes on: building a package can install others, so there can be
    /// several. The last is shown.
    phases: Vec<Phase>,
    /// The ID of the next one.
    next: u64,
    /// Whether the live lines are in the terminal.
    shown: bool,
    /// Whether the last thing printed was not a whole line.
    partial: bool,
    /// When the live lines were last drawn.
    drawn: Option<Instant>,
    /// How often they were.
    frame: usize,
    /// Whether a thread draws them.
    ticking: bool,
    /// The thread that has the terminal for itself, and how often.
    holder: Option<(ThreadId, usize)>,
    /// What the others printed meanwhile.
    waiting: Vec<(Stream, String)>,
    /// Whether the terminal is told how far it is (see [`shows_progress`]).
    tells: bool
}

impl State {
    /// Draws the live lines, if there are any and nobody has the terminal for
    /// itself.
    fn draw(&mut self, now: Instant) {
        if self.holder.is_some() || self.partial {
            return;
        }
        let size = self.terminal.size();
        let size = Size {
            columns: if size.columns == 0 {
                UNKNOWN_SIZE.columns
            } else {
                size.columns
            },
            rows: if size.rows == 0 {
                UNKNOWN_SIZE.rows
            } else {
                size.rows
            }
        };
        let Some(phase) = self.phases.last_mut() else {
            return;
        };
        let rows = phase.rows(size, self.frame);
        // Without wrapping, for a terminal that is narrower than it says or
        // draws a character wider.
        let mut text = String::from("\x1b[?7l\r");
        text.push_str(&rows.join("\x1b[K\r\n"));
        text.push_str("\x1b[J");
        if rows.len() > 1 {
            let _ = write!(text, "\x1b[{}A", rows.len() - 1);
        }
        text.push_str("\r\x1b[?7h");
        if self.tells {
            // Each time: it forgets what is not repeated.
            let _ = match phase.percent {
                Some(percent) => write!(text, "\x1b]9;4;1;{percent}\x1b\\"),
                None => write!(text, "\x1b]9;4;3\x1b\\")
            };
            TOLD.store(true, Ordering::SeqCst);
        }
        self.terminal.draw(&text, true);
        self.shown = true;
        self.drawn = Some(now);
        self.frame = self.frame.wrapping_add(1);
    }

    /// [`Self::draw`], unless they were drawn just now: whoever prints a lot
    /// does not draw as often.
    fn draw_if_due(&mut self) {
        let now = Instant::now();
        if self.drawn.is_none_or(|drawn| now - drawn >= INTERVAL) {
            self.draw(now);
        }
    }

    /// Takes the live lines away.
    fn erase(&mut self) {
        if self.shown {
            self.terminal.draw(ERASE, false);
            self.shown = false;
        }
    }

    /// Makes ready for a helper that knows how to take the live lines away.
    /// They stay if it `stays`, with what it is about to do.
    fn lend(&mut self, stays: bool) {
        self.erase();
        if self.partial {
            // What takes them away would take this too.
            self.terminal.print(Stream::Err, "\n");
            self.partial = false;
        }
        if stays {
            self.draw(Instant::now());
        }
    }

    /// Goes to an empty line, after somebody else wrote to the terminal: where
    /// the cursor is then is not known. As many spaces as a line has only wrap
    /// when there was something on it.
    fn begin_line(&mut self) {
        let columns = self.terminal.size().columns;
        if columns > 0 {
            let spaces = " ".repeat(usize::from(columns));
            self.terminal.draw(&format!("{spaces}{ERASE}"), false);
        }
        self.partial = false;
    }

    /// Prints `text` above the live lines.
    fn print(&mut self, stream: Stream, text: &str) {
        if text.is_empty() {
            return;
        }
        self.erase();
        self.terminal.print(stream, text);
        self.partial = !text.ends_with('\n');
    }

    /// The phase `id`.
    fn phase(&mut self, id: u64) -> Option<&mut Phase> {
        self.phases.iter_mut().find(|phase| phase.id == id)
    }
}

/// What [`Screen`]s share.
struct Inner {
    /// Its state.
    state: Mutex<State>,
    /// Told when a thread gives the terminal back.
    free: Condvar,
    /// Whether anything is shown: if not, printing needs no lock.
    active: AtomicBool,
    /// Whether it is the terminal of this process, drawn by a thread.
    real: bool
}

/// The owner of a terminal.
#[derive(Clone)]
struct Screen(Arc<Inner>);

/// The one of this process.
static SCREEN: LazyLock<Screen> =
    LazyLock::new(|| Screen::new(Box::new(RealTerminal), true));

/// Locks `mutex`, also after a thread that had it crashed.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Screen {
    /// The owner of `terminal`; `real` for that of this process.
    fn new(terminal: Box<dyn Terminal>, real: bool) -> Self {
        Self(Arc::new(Inner {
            state: Mutex::new(State {
                terminal,
                phases: Vec::new(),
                next: 0,
                shown: false,
                partial: false,
                drawn: None,
                frame: 0,
                ticking: false,
                holder: None,
                waiting: Vec::new(),
                tells: real && shows_progress(|name| std::env::var(name).ok())
            }),
            free: Condvar::new(),
            active: AtomicBool::new(false),
            real
        }))
    }

    /// Shows a phase from now on and returns its ID.
    fn begin(&self, label: String, first: Option<Stage>, total: u64) -> u64 {
        let mut state = lock(&self.0.state);
        let id = state.next;
        state.next += 1;
        if state.phases.is_empty() && self.0.real {
            // What is still on its way belongs above.
            let _ = std::io::stdout().flush();
            state.partial = PARTIAL.load(Ordering::SeqCst);
            #[cfg(unix)]
            unix::catch();
        }
        state.phases.push(Phase {
            id,
            label,
            stage: first,
            done: 0,
            total,
            steps: Vec::new(),
            percent: None
        });
        self.0.active.store(true, Ordering::SeqCst);
        state.draw_if_due();
        if self.0.real && !state.ticking {
            let screen = self.clone();
            state.ticking = std::thread::Builder::new()
                .name("zoi-screen".to_string())
                .spawn(move || screen.keep_drawing())
                .is_ok();
        }
        id
    }

    /// Draws the live lines until there are none.
    fn keep_drawing(&self) {
        loop {
            std::thread::sleep(INTERVAL);
            let mut state = lock(&self.0.state);
            if state.phases.is_empty() {
                state.ticking = false;
                return;
            }
            state.draw_if_due();
        }
    }

    /// Ends the phase `id`.
    fn end(&self, id: u64) {
        let mut state = lock(&self.0.state);
        state.phases.retain(|phase| phase.id != id);
        if state.phases.is_empty() {
            state.erase();
            if state.tells && TOLD.swap(false, Ordering::SeqCst) {
                state.terminal.draw(NO_PROGRESS, false);
            }
            if self.0.real {
                PARTIAL.store(state.partial, Ordering::SeqCst);
            }
            state.partial = false;
            state.drawn = None;
            self.0.active.store(false, Ordering::SeqCst);
            #[cfg(unix)]
            if self.0.real {
                unix::release();
            }
        }
    }

    /// Prints `text` above the live lines, or later when another thread has
    /// the terminal for itself.
    fn print(&self, stream: Stream, text: String) {
        let mut state = lock(&self.0.state);
        match state.holder {
            Some((holder, _)) if holder != std::thread::current().id() => {
                state.waiting.push((stream, text));
            }
            Some(_) => state.terminal.print(stream, &text),
            None => {
                state.print(stream, &text);
                state.draw_if_due();
            }
        }
    }

    /// Runs `work` with the terminal for itself.
    fn suspend<T>(&self, work: impl FnOnce() -> T) -> T {
        self.hold(State::erase, work)
    }

    /// Runs `work` with the terminal for itself, after `prepare`.
    fn hold<T>(
        &self,
        prepare: impl FnOnce(&mut State),
        work: impl FnOnce() -> T
    ) -> T {
        let me = std::thread::current().id();
        {
            let mut state = lock(&self.0.state);
            loop {
                match state.holder {
                    None => {
                        prepare(&mut state);
                        state.holder = Some((me, 1));
                        break;
                    }
                    Some((holder, depth)) if holder == me => {
                        state.holder = Some((me, depth + 1));
                        break;
                    }
                    Some(_) => {
                        state = self
                            .0
                            .free
                            .wait(state)
                            .unwrap_or_else(PoisonError::into_inner);
                    }
                }
            }
        }
        let _held = Held(self);
        work()
    }
}

/// While it lives, its thread has the terminal for itself.
struct Held<'a>(&'a Screen);

impl Drop for Held<'_> {
    fn drop(&mut self) {
        let mut state = lock(&self.0.0.state);
        if let Some((holder, depth)) = state.holder
            && depth > 1
        {
            state.holder = Some((holder, depth - 1));
            return;
        }
        state.holder = None;
        state.shown = false;
        if self.0.0.real {
            PARTIAL.store(false, Ordering::SeqCst);
        }
        if !state.phases.is_empty() {
            state.begin_line();
        }
        for (stream, text) in std::mem::take(&mut state.waiting) {
            state.print(stream, &text);
        }
        // At once: what is started for each package would leave no line most
        // of the time.
        state.draw(Instant::now());
        drop(state);
        self.0.0.free.notify_one();
    }
}

/// Prints `text`, with a line break after it if it is a `line`: what `print!`
/// and the other macros do. What cannot be written is lost (see
/// [`lost_output`]).
pub fn print(stream: Stream, line: bool, text: Arguments<'_>) {
    let mut text = text.to_string();
    if line {
        text.push('\n');
    }
    if SCREEN.0.active.load(Ordering::SeqCst) {
        SCREEN.print(stream, text);
        return;
    }
    give_way();
    if !text.is_empty() {
        PARTIAL.store(!text.ends_with('\n'), Ordering::SeqCst);
    }
    write_out(stream, &text);
}

/// Whether a line for each package is wanted although there is a live line.
static DETAILS: AtomicBool = AtomicBool::new(false);

/// Whether the live line is that of the process that started this one.
static CONDENSED: AtomicBool = AtomicBool::new(false);

/// Prints a line for each package also where a live line is shown, for
/// `--verbose`.
pub fn show_details() {
    DETAILS.store(true, Ordering::SeqCst);
}

/// Whether [`show_details`] was called.
#[must_use]
pub fn shows_details() -> bool {
    DETAILS.load(Ordering::SeqCst)
}

/// The process that started this one shows a live line for what it does.
pub fn condense() {
    CONDENSED.store(true, Ordering::SeqCst);
}

/// The process that started this one may have left its live lines in the
/// terminal ([`helper_status`]): they are taken away before anything is
/// printed or asked here.
pub fn stand_below() {
    if std::io::stderr().is_terminal() {
        DRAWN.store(true, Ordering::SeqCst);
    }
}

/// Takes away what [`stand_below`] told of. Nothing of this process may be
/// shown.
fn give_way() {
    if DRAWN.swap(false, Ordering::SeqCst) {
        let mut stderr = std::io::stderr().lock();
        let _ = stderr.write_all(ERASE.as_bytes());
        let _ = stderr.flush();
    }
}

/// Whether a live line stands for what is done to each package: only what is
/// worth keeping is printed then.
#[must_use]
pub fn is_condensed() -> bool {
    !DETAILS.load(Ordering::SeqCst)
        && (CONDENSED.load(Ordering::SeqCst)
            || SCREEN.0.active.load(Ordering::SeqCst))
}

/// Runs `work` without the live lines: a question, or a program that gets the
/// terminal (`sudo` may ask for the password). What other threads print waits
/// until it is over, and so does another `suspend`.
///
/// `work` must not wait for a thread that does either.
pub fn suspend<T>(work: impl FnOnce() -> T) -> T {
    if !SCREEN.0.active.load(Ordering::SeqCst) {
        give_way();
    }
    // Nothing is ever drawn there.
    if !is_usable() {
        return work();
    }
    SCREEN.suspend(work)
}

/// Runs `command`, which gets the terminal, in [`suspend`].
///
/// # Errors
///
/// Returns an error if it cannot be started or waited for.
pub fn status(
    command: &mut std::process::Command
) -> std::io::Result<std::process::ExitStatus> {
    suspend(|| command.status())
}

/// Runs `command`, which starts Zoi as root through `sudo` or `doas`, as
/// [`status`] does. If it is `condensed`, so that the other Zoi calls
/// [`stand_below`], and `sudo` will not ask for a password, the live lines stay
/// meanwhile.
///
/// # Errors
///
/// Returns an error if it cannot be started or waited for.
pub fn helper_status(
    command: &mut std::process::Command,
    condensed: bool
) -> std::io::Result<std::process::ExitStatus> {
    if !condensed || !is_usable() {
        return status(command);
    }
    let stays = command.get_program() == "sudo" && sudo_asks_nothing();
    SCREEN.hold(|state| state.lend(stays), || command.status())
}

/// How long it is taken for granted that `sudo` still asks for nothing. Each
/// use of it starts the time over after which it asks again.
const SUDO_KNOWN: Duration = Duration::from_secs(20);

/// Whether `sudo` can be used now without a question.
fn sudo_asks_nothing() -> bool {
    /// When it last could.
    static KNOWN: Mutex<Option<Instant>> = Mutex::new(None);
    let mut known = lock(&KNOWN);
    if known.is_none_or(|known| known.elapsed() > SUDO_KNOWN) {
        let asks_nothing = std::process::Command::new("sudo")
            .args(["-n", "-v"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|status| status.success());
        *known = asks_nothing.then(Instant::now);
    }
    known.is_some()
}

/// Shows in a live line what goes on, until it is dropped.
#[must_use = "dropping it takes the live line away"]
pub struct Live {
    /// Where it is shown, if it is, and its ID there.
    shown: Option<(Screen, u64)>,
    /// Whether details are printed.
    verbose: bool,
    /// Whether not even warnings are printed.
    quiet: bool,
    /// When it began.
    began: Instant
}

impl Live {
    /// One on the terminal, if live lines can be shown.
    fn on_terminal(label: &str, stage: Option<Stage>, total: u64) -> Self {
        let screen = is_usable().then(|| SCREEN.clone());
        Self::on(screen, label, stage, total)
    }

    /// One on `screen`.
    fn on(
        screen: Option<Screen>,
        label: &str,
        stage: Option<Stage>,
        total: u64
    ) -> Self {
        Self {
            shown: screen.map(|screen| {
                let id = screen.begin(label.to_string(), stage, total);
                (screen, id)
            }),
            verbose: false,
            quiet: false,
            began: Instant::now()
        }
    }

    /// Shows `label`, such as `Checking`, and how many of `total` are done; 0
    /// when that is not known.
    pub fn new(label: &str, total: usize) -> Self {
        Self::on_terminal(label, None, total as u64)
    }

    /// Shows how `total` packages are downloaded, checked and installed: the
    /// functions that do it tell. `verbose` prints a line for each, and what
    /// was verified.
    pub fn packages(total: usize, verbose: bool) -> Self {
        let stage = Stage::Download;
        let mut live =
            Self::on_terminal(stage.label(), Some(stage), total as u64);
        live.verbose = verbose;
        if verbose && live.is_shown() {
            // Also for what is removed or undone meanwhile.
            show_details();
        }
        live
    }

    /// Shows nothing at all, and prints no warnings either.
    pub fn hidden() -> Self {
        let mut live = Self::on(None, "", None, 0);
        live.quiet = true;
        live
    }

    /// Whether it can be seen.
    #[must_use]
    pub fn is_shown(&self) -> bool {
        self.shown.is_some()
    }

    /// Whether it is seen and prints no details: what another process does
    /// for it shall not print them either.
    #[must_use]
    pub fn is_condensed(&self) -> bool {
        self.is_shown() && !self.verbose
    }

    /// Changes what it shows.
    fn change(&self, change: impl FnOnce(&mut Phase)) {
        if let Some((screen, id)) = &self.shown
            && let Some(phase) = lock(&screen.0.state).phase(*id)
        {
            change(phase);
        }
    }

    /// One more is done.
    pub fn advance(&self) {
        self.change(|phase| phase.done += 1);
    }

    /// Shows `label` from now on.
    pub fn set_label(&self, label: &str) {
        self.change(|phase| {
            if phase.label != label {
                phase.label = label.to_string();
            }
        });
    }

    /// The packages are at `stage` now. Nothing happens when one is further
    /// already.
    pub fn enter(&self, stage: Stage) {
        self.change(|phase| {
            if phase.stage.is_some_and(|now| now < stage) {
                phase.stage = Some(stage);
                phase.label = stage.label().to_string();
                phase.done = 0;
            }
        });
    }

    /// A package is through `stage`.
    pub fn passed(&self, stage: Stage) {
        self.change(|phase| {
            if phase.stage == Some(stage) {
                phase.done += 1;
            }
        });
    }

    /// Shows `name` as what is worked on, until the step is over.
    pub fn step(&self, name: &str) -> Step {
        let step = Step {
            shown: Arc::new(Mutex::new(Shown {
                name: name.to_string(),
                ..Shown::default()
            })),
            details: self.verbose && self.is_shown(),
            quiet: self.quiet
        };
        self.change(|phase| phase.steps.push(Arc::downgrade(&step.shown)));
        step
    }

    /// Prints that all is done: `Installed 5 packages in 12s`. Takes the live
    /// line away; without one nothing is printed.
    pub fn summarize(self, done: &str, count: usize) {
        let shown = self.is_shown();
        let took = self.began.elapsed();
        drop(self);
        if shown && count > 0 {
            println!("{}", summary(done, count, took));
        }
    }
}

/// `:: Installed 5 packages in 12s`.
fn summary(done: &str, count: usize, took: Duration) -> String {
    format!(
        "{} {done} {count} package{} in {}",
        "::".bold().green(),
        if count == 1 { "" } else { "s" },
        crate::utils::human_duration(took)
    )
}

impl Drop for Live {
    fn drop(&mut self) {
        if let Some((screen, id)) = self.shown.take() {
            screen.end(id);
        }
    }
}

/// Something a [`Live`] works on, shown until its last copy is dropped or it
/// is [finished](Self::finish).
#[derive(Clone)]
pub struct Step {
    /// What is shown.
    shown: Arc<Mutex<Shown>>,
    /// Whether [`Self::detail`] prints.
    details: bool,
    /// Whether [`Self::note`] does not.
    quiet: bool
}

impl Step {
    /// One that nobody sees and that prints nothing.
    #[must_use]
    pub fn hidden() -> Self {
        Self {
            shown: Arc::default(),
            details: false,
            quiet: true
        }
    }

    /// One that nobody sees; what is worth keeping is printed.
    #[must_use]
    pub fn unseen() -> Self {
        Self {
            quiet: false,
            ..Self::hidden()
        }
    }

    /// Says what happens; empty for nothing special.
    pub fn set_message(&self, message: impl Into<String>) {
        lock(&self.shown).note = message.into();
    }

    /// What was said to happen.
    #[must_use]
    pub fn message(&self) -> String {
        lock(&self.shown).note.clone()
    }

    /// Gives it a row of its own with a bar, or takes that away.
    pub fn set_row(&self, row: bool) {
        lock(&self.shown).row = row;
    }

    /// What it counts are bytes, or not.
    pub fn count_bytes(&self, bytes: bool) {
        lock(&self.shown).bytes = bytes;
    }

    /// Sets how much there is.
    pub fn set_length(&self, length: u64) {
        lock(&self.shown).length = Some(length);
    }

    /// How much there is is not known.
    pub fn unset_length(&self) {
        lock(&self.shown).length = None;
    }

    /// How much there is, if known.
    #[must_use]
    pub fn length(&self) -> Option<u64> {
        lock(&self.shown).length
    }

    /// Sets how much is done.
    pub fn set_position(&self, position: u64) {
        lock(&self.shown).position = position;
    }

    /// How much is done.
    #[must_use]
    pub fn position(&self) -> u64 {
        lock(&self.shown).position
    }

    /// `more` is done.
    pub fn inc(&self, more: u64) {
        let mut shown = lock(&self.shown);
        shown.position = shown.position.saturating_add(more);
    }

    /// It is over.
    pub fn finish(&self) {
        lock(&self.shown).finished = true;
    }

    /// Prints what is worth keeping, such as a warning, as an ordinary line
    /// on standard error.
    pub fn note(&self, line: impl std::fmt::Display) {
        if !self.quiet {
            eprintln!("{line}");
        }
    }

    /// Prints what is only of interest with `--verbose`.
    pub fn detail(&self, line: impl std::fmt::Display) {
        if self.details {
            eprintln!("{line}");
        }
    }
}

/// Takes the live lines away for good, as a signal is about to end Zoi. Safe
/// to call from a signal handler.
#[cfg(unix)]
pub fn end() {
    ENDING.store(true, Ordering::SeqCst);
    tidy();
}

/// Takes the live lines away, so that a signal handler can print. They come
/// back below. Safe to call from a signal handler.
#[cfg(unix)]
pub fn tidy() {
    if DRAWN.swap(false, Ordering::SeqCst) {
        // Not through a lock, which the interrupted code may have.
        let _ = nix::unistd::write(std::io::stderr(), ERASE.as_bytes());
    }
    if TOLD.swap(false, Ordering::SeqCst) {
        let _ = nix::unistd::write(std::io::stderr(), NO_PROGRESS.as_bytes());
    }
}

#[cfg(unix)]
pub use unix::release as release_signals;

/// Leaving the terminal tidy when a signal ends Zoi.
#[cfg(unix)]
mod unix {
    use std::os::raw::c_int;
    use std::sync::Mutex;

    use nix::errno::Errno;
    use nix::sys::signal::{
        SaFlags, SigAction, SigHandler, SigSet, Signal, raise, sigaction
    };

    /// The signals that are caught now.
    static CAUGHT: Mutex<Vec<Signal>> = Mutex::new(Vec::new());

    /// The default reaction to a signal.
    fn default_action() -> SigAction {
        SigAction::new(SigHandler::SigDfl, SaFlags::empty(), SigSet::empty())
    }

    /// Ends Zoi by `signal`, as if it were not caught.
    extern "C" fn ended(signal: c_int) {
        let errno = Errno::last_raw();
        super::end();
        if let Ok(signal) = Signal::try_from(signal) {
            // SAFETY: The default action runs no code of ours.
            let _ = unsafe { sigaction(signal, &default_action()) };
            let _ = raise(signal);
        }
        Errno::set_raw(errno);
    }

    /// Catches the signals that would end Zoi. One that is ignored or has a
    /// handler is left alone.
    pub(super) fn catch() {
        let action = SigAction::new(
            SigHandler::Handler(ended),
            SaFlags::SA_RESTART,
            SigSet::empty()
        );
        let mut caught = super::lock(&CAUGHT);
        for signal in [Signal::SIGINT, Signal::SIGTERM] {
            if caught.contains(&signal) {
                continue;
            }
            // SAFETY: `ended` only uses atomics and calls that are allowed
            // in a signal handler.
            let Ok(previous) = (unsafe { sigaction(signal, &action) }) else {
                continue;
            };
            if matches!(previous.handler(), SigHandler::SigDfl) {
                caught.push(signal);
            } else {
                // SAFETY: It is what was set just before.
                let _ = unsafe { sigaction(signal, &previous) };
            }
        }
    }

    /// Catches them no longer: to be called before setting another handler,
    /// which finds the default then.
    pub fn release() {
        for signal in super::lock(&CAUGHT).drain(..) {
            // SAFETY: The default action runs no code of ours.
            let _ = unsafe { sigaction(signal, &default_action()) };
        }
    }
}

#[cfg(test)]
mod tests;
