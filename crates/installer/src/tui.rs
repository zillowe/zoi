//! The guided installer: a few questions ([`simple`]), or a menu of every
//! choice, like archinstall's.
//!
//! Each line of the main menu is a choice and what is chosen; Enter changes
//! it. Lists filter as you type. Nothing is written to a disk until
//! "Install" is confirmed.

mod simple;

use std::cmp::Ordering;
use std::fmt::Write as _;
use std::io::{self, Stdout};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode,
    enable_raw_mode
};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, Borders, List, ListItem, ListState, Paragraph, Wrap
};
use zoi_core::types::SnapshotPolicy;
use zoi_system::dns::{Dns, DnsSetting};

use crate::autologin::DisplayManager;
use crate::config::{
    Bootloader, BootloaderConfig, Credentials, DiskConfig, Filesystem,
    Firewall, Firmware, InstallConfig, ManualMount, Network, RaidLevel, Shrink,
    StaticNetwork, Swap, Unlock, User, WholeDisk, Zram, ZramAlgorithm
};
use crate::distro::Distro;
use crate::report::Place;
use crate::review::{self, Machine, Review, Severity};
use crate::security::{SecurityCheck, Vantage};
use crate::strength::{Rules, strength};
use crate::{disk, hardware};

/// The terminal, restored when dropped.
struct Screen {
    /// The ratatui terminal.
    terminal: Terminal<CrosstermBackend<Stdout>>
}

impl Screen {
    /// Switches to the full-screen interface.
    fn open() -> Result<Self> {
        enable_raw_mode()?;
        let mut stdout = io::stdout();
        execute!(stdout, EnterAlternateScreen)?;
        Ok(Self {
            terminal: Terminal::new(CrosstermBackend::new(stdout))?
        })
    }
}

impl Screen {
    /// Leaves the full-screen interface for `run` (cfdisk, a shell), and
    /// comes back to it whatever `run` did.
    fn suspend<T>(&mut self, run: impl FnOnce() -> T) -> Result<T> {
        let _ = disable_raw_mode();
        let _ = execute!(self.terminal.backend_mut(), LeaveAlternateScreen);
        let _ = self.terminal.show_cursor();
        let result = run();
        enable_raw_mode()?;
        execute!(self.terminal.backend_mut(), EnterAlternateScreen)?;
        self.terminal.clear()?;
        Ok(result)
    }
}

/// Where `program` is on `PATH`, as `command -v` finds it.
#[must_use]
pub fn find_program(program: &str) -> Option<PathBuf> {
    std::env::var_os("PATH")?
        .to_string_lossy()
        .split(':')
        .map(|dir| Path::new(dir).join(program))
        .find(|path| path.is_file())
}

impl Drop for Screen {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let _ = execute!(self.terminal.backend_mut(), LeaveAlternateScreen);
        let _ = self.terminal.show_cursor();
    }
}

/// The next key pressed.
fn next_key() -> Result<event::KeyEvent> {
    loop {
        if let Event::Key(key) = event::read()?
            && key.kind == KeyEventKind::Press
        {
            return Ok(key);
        }
    }
}

/// Whether `key` is Ctrl-C.
fn is_interrupt(key: &event::KeyEvent) -> bool {
    key.code == KeyCode::Char('c')
        && key.modifiers.contains(KeyModifiers::CONTROL)
}

/// The rows a bordered box `width` columns wide needs to show all of `text`,
/// wrapped at words: at least `least`, borders included.
fn box_height(text: &str, width: u16, least: u16) -> u16 {
    let width = usize::from(width.saturating_sub(2)).max(1);
    let mut rows = 0;
    for line in text.lines() {
        rows += 1;
        let mut used = 0;
        for word in line.split_whitespace().map(|w| w.chars().count()) {
            if used > 0 && used + 1 + word > width {
                rows += 1;
                used = word;
            } else {
                used += word + usize::from(used > 0);
            }
            // A word longer than a row goes on over the next ones.
            while used > width {
                rows += 1;
                used -= width;
            }
        }
    }
    u16::try_from(rows + 2).unwrap_or(u16::MAX).max(least)
}

/// Shows `options` and returns the index picked, or `None` on Esc. Typing
/// filters the list.
fn select(
    screen: &mut Screen,
    title: &str,
    help: &str,
    options: &[String],
    current: usize
) -> Result<Option<usize>> {
    select_explained(screen, title, help, options, &[], current)
}

/// Like [`select`], with the text in `details` of the option the cursor is
/// on in the box below the list, where all of it can be read.
fn select_explained(
    screen: &mut Screen,
    title: &str,
    help: &str,
    options: &[String],
    details: &[String],
    current: usize
) -> Result<Option<usize>> {
    let mut filter = String::new();
    let mut state = ListState::default();
    state.select(Some(current.min(options.len().saturating_sub(1))));
    loop {
        let needle = filter.to_lowercase();
        let shown: Vec<usize> = (0..options.len())
            .filter(|&i| {
                options
                    .get(i)
                    .is_some_and(|o| o.to_lowercase().contains(&needle))
            })
            .collect();
        if state.selected().is_none_or(|s| s >= shown.len()) {
            state.select((!shown.is_empty()).then_some(0));
        }
        let about = state
            .selected()
            .and_then(|s| shown.get(s))
            .and_then(|&i| details.get(i))
            .filter(|text| !text.is_empty())
            .map(|text| format!("{text}\n\n"))
            .unwrap_or_default();
        screen.terminal.draw(|f| {
            let footer = if filter.is_empty() {
                format!(
                    "{about}{help}  Type to filter, Enter to choose, Esc to \
                     go back."
                )
            } else {
                format!(
                    "Filter: {filter}  (Backspace to change, Esc to go back)"
                )
            };
            let rows = Layout::default()
                .direction(Direction::Vertical)
                .constraints([
                    Constraint::Min(3),
                    Constraint::Length(box_height(&footer, f.area().width, 3))
                ])
                .split(f.area());
            let items: Vec<ListItem> = shown
                .iter()
                .filter_map(|&i| options.get(i))
                .map(|o| ListItem::new(o.as_str()))
                .collect();
            let list = List::new(items)
                .block(
                    Block::default()
                        .borders(Borders::ALL)
                        .title(title.to_string())
                )
                .highlight_style(
                    Style::default()
                        .fg(Color::Black)
                        .bg(Color::Cyan)
                        .add_modifier(Modifier::BOLD)
                )
                .highlight_symbol("> ");
            if let Some(area) = rows.first() {
                f.render_stateful_widget(list, *area, &mut state);
            }
            if let Some(area) = rows.get(1) {
                f.render_widget(
                    Paragraph::new(footer)
                        .wrap(Wrap { trim: true })
                        .block(Block::default().borders(Borders::ALL)),
                    *area
                );
            }
        })?;
        let key = next_key()?;
        if is_interrupt(&key) {
            return Ok(None);
        }
        match key.code {
            KeyCode::Esc => return Ok(None),
            KeyCode::Enter => {
                return Ok(state
                    .selected()
                    .and_then(|s| shown.get(s).copied()));
            }
            KeyCode::Down => {
                let next = state.selected().map_or(0, |s| s + 1);
                if next < shown.len() {
                    state.select(Some(next));
                }
            }
            KeyCode::Up => {
                state.select(Some(
                    state.selected().unwrap_or(0).saturating_sub(1)
                ));
            }
            KeyCode::PageDown => {
                let next = state.selected().unwrap_or(0) + 10;
                state.select(Some(next.min(shown.len().saturating_sub(1))));
            }
            KeyCode::PageUp => {
                state.select(Some(
                    state.selected().unwrap_or(0).saturating_sub(10)
                ));
            }
            KeyCode::Backspace => {
                filter.pop();
            }
            KeyCode::Char(c) => filter.push(c),
            _ => {}
        }
    }
}

/// Asks for a line of text (shown as `*` with `secret`); `None` on Esc.
fn input(
    screen: &mut Screen,
    title: &str,
    help: &str,
    initial: &str,
    secret: bool
) -> Result<Option<String>> {
    input_with_hint(screen, title, help, initial, secret, &|_| String::new())
}

/// Like [`input`], with what `hint` says about the text so far shown below
/// the help.
fn input_with_hint(
    screen: &mut Screen,
    title: &str,
    help: &str,
    initial: &str,
    secret: bool,
    hint: &dyn Fn(&str) -> String
) -> Result<Option<String>> {
    let mut text = initial.to_string();
    loop {
        let hint_text = hint(&text);
        screen.terminal.draw(|f| {
            let rows = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Length(3), Constraint::Min(3)])
                .split(f.area());
            let shown = if secret {
                "*".repeat(text.chars().count())
            } else {
                text.clone()
            };
            if let Some(area) = rows.first() {
                f.render_widget(
                    Paragraph::new(format!("{shown}_")).block(
                        Block::default()
                            .borders(Borders::ALL)
                            .title(title.to_string())
                    ),
                    *area
                );
            }
            if let Some(area) = rows.get(1) {
                f.render_widget(
                    Paragraph::new(format!(
                        "{help}\n\n{hint_text}{}Enter to confirm, Esc to go \
                         back.",
                        if hint_text.is_empty() { "" } else { "\n\n" }
                    ))
                    .wrap(Wrap { trim: true }),
                    *area
                );
            }
        })?;
        let key = next_key()?;
        if is_interrupt(&key) {
            return Ok(None);
        }
        match key.code {
            KeyCode::Esc => return Ok(None),
            KeyCode::Enter => return Ok(Some(text)),
            KeyCode::Backspace => {
                text.pop();
            }
            KeyCode::Char(c) => text.push(c),
            _ => {}
        }
    }
}

/// Shows `text` while something takes a moment.
fn working(screen: &mut Screen, title: &str, text: &str) -> Result<()> {
    screen.terminal.draw(|f| {
        f.render_widget(
            Paragraph::new(text.to_string())
                .wrap(Wrap { trim: false })
                .block(
                    Block::default()
                        .borders(Borders::ALL)
                        .title(title.to_string())
                ),
            f.area()
        );
    })?;
    Ok(())
}

/// Asks which partition of the disk to shrink, and to what size, until the
/// new system fits; `None` when none is.
fn choose_shrink(
    screen: &mut Screen,
    details: &crate::beside::DiskDetails
) -> Result<Option<Shrink>> {
    let title = "Shrink a partition";
    working(
        screen,
        title,
        "Looking at how small each partition can get. On a large disk this \
         takes a while."
    )?;
    let found = crate::shrink::candidates(details);
    if found.is_empty() {
        message(
            screen,
            title,
            "The disk has no partition of 10 GiB or more with NTFS, ext4 or \
             btrfs."
        )?;
        return Ok(None);
    }
    let names: Vec<String> = found
        .iter()
        .map(crate::shrink::Candidate::describe)
        .collect();
    let mut current = 0;
    loop {
        let Some(i) = select(
            screen,
            title,
            "Its files stay. Have a backup of them all the same.",
            &names,
            current
        )?
        else {
            return Ok(None);
        };
        current = i;
        let Some(chosen) = found.get(i) else {
            return Ok(None);
        };
        if let Err(why) = &chosen.min_gib {
            message(screen, title, &format!("{}: {why}.", chosen.node))?;
            continue;
        }
        let Some(size) = input(
            screen,
            &format!("New size of {} (GiB)", chosen.node),
            &format!("{}. The rest is for the new system.", chosen.describe()),
            &chosen.suggested_gib().to_string(),
            false
        )?
        else {
            continue;
        };
        let checked = size
            .trim()
            .parse::<u64>()
            .map_err(|_| format!("'{size}' is not a number of GiB"))
            .and_then(|size| chosen.to(size))
            .and_then(|shrink| {
                crate::beside::probe(details, Some(&shrink))
                    .map(|_| shrink)
                    .map_err(|e| format!("{e:#}"))
            });
        match checked {
            Ok(shrink) => return Ok(Some(shrink)),
            Err(why) => message(screen, title, &format!("{why}."))?
        }
    }
}

/// Shows `text` until a key is pressed.
fn message(screen: &mut Screen, title: &str, text: &str) -> Result<()> {
    screen.terminal.draw(|f| {
        f.render_widget(
            Paragraph::new(format!("{text}\n\nPress any key."))
                .wrap(Wrap { trim: false })
                .block(
                    Block::default()
                        .borders(Borders::ALL)
                        .title(title.to_string())
                ),
            f.area()
        );
    })?;
    next_key()?;
    Ok(())
}

/// `text` with its lines wrapped at words to `width` columns; what goes over
/// is indented a little more than the line it continues.
fn wrap_indented(text: &str, width: usize) -> String {
    let mut out: Vec<String> = Vec::new();
    for line in text.lines() {
        let indent = line.chars().take_while(|c| *c == ' ').count() + 4;
        let mut row = String::new();
        let mut empty = true;
        for (i, word) in line.split(' ').enumerate() {
            let needed = row.chars().count() + 1 + word.chars().count();
            if !empty && needed > width {
                out.push(std::mem::replace(&mut row, " ".repeat(indent)));
            } else if i > 0 {
                row.push(' ');
            }
            row.push_str(word);
            empty = empty && word.is_empty();
        }
        out.push(row);
    }
    out.join("\n")
}

/// Shows `review` and `warnings` and asks to go ahead: by typing the name
/// of the disk it erases, or with Enter when it erases none. `true` to
/// install.
fn review_screen(
    screen: &mut Screen,
    title: &str,
    review: &Review,
    warnings: &[String]
) -> Result<bool> {
    let mut text = review.text();
    if !warnings.is_empty() {
        text.push_str("\n\nWarnings\n");
        for warning in warnings {
            text.push_str("  ! ");
            text.push_str(warning);
            text.push('\n');
        }
    }
    // The list is at the end of the text: this is always in sight.
    let security = review
        .security
        .as_ref()
        .map(|found| format!("{}.\n", found.headline()))
        .unwrap_or_default();
    let mut scroll: u16 = 0;
    let mut typed = String::new();
    let mut wrong = false;
    loop {
        let prompt = match review.confirm_device() {
            Some((device, destruction)) => format!(
                "{}Type {} and Enter to {} and install; Esc to go back; \
                 Up/Down to scroll.\n{security}> {typed}_",
                if wrong {
                    "That is not the disk's name. "
                } else {
                    ""
                },
                review::confirmation_word(device),
                destruction.verb()
            ),
            None => format!(
                "{security}Enter to install, Esc to go back, Up/Down to \
                 scroll."
            )
        };
        let width = usize::from(screen.terminal.size()?.width);
        let wrapped = wrap_indented(&text, width.saturating_sub(2));
        let lines = u16::try_from(wrapped.lines().count()).unwrap_or(u16::MAX);
        // How far it scrolls: until the last line is at the bottom.
        let mut end = 0;
        screen.terminal.draw(|f| {
            let rows = Layout::default()
                .direction(Direction::Vertical)
                .constraints([
                    Constraint::Min(5),
                    Constraint::Length(box_height(&prompt, f.area().width, 4))
                ])
                .split(f.area());
            if let Some(area) = rows.first() {
                end = lines.saturating_sub(area.height.saturating_sub(2));
                scroll = scroll.min(end);
                f.render_widget(
                    Paragraph::new(wrapped.as_str()).scroll((scroll, 0)).block(
                        Block::default()
                            .borders(Borders::ALL)
                            .title(title.to_string())
                    ),
                    *area
                );
            }
            if let Some(area) = rows.get(1) {
                let style = if review.confirm_device().is_some() {
                    Style::default().fg(Color::Red).add_modifier(Modifier::BOLD)
                } else {
                    Style::default()
                };
                f.render_widget(
                    Paragraph::new(prompt.as_str())
                        .style(style)
                        .wrap(Wrap { trim: false })
                        .block(Block::default().borders(Borders::ALL)),
                    *area
                );
            }
        })?;
        let key = next_key()?;
        if is_interrupt(&key) {
            return Ok(false);
        }
        match key.code {
            KeyCode::Esc => return Ok(false),
            KeyCode::Up => scroll = scroll.saturating_sub(1),
            KeyCode::Down => scroll = (scroll + 1).min(end),
            KeyCode::PageUp => scroll = scroll.saturating_sub(10),
            KeyCode::PageDown => scroll = (scroll + 10).min(end),
            KeyCode::Enter => match review.confirm_device() {
                Some((device, _)) if review::confirms(&typed, device) => {
                    return Ok(true);
                }
                Some(_) => {
                    wrong = true;
                    typed.clear();
                }
                None => return Ok(true)
            },
            KeyCode::Backspace => {
                typed.pop();
            }
            KeyCode::Char(c) if review.confirm_device().is_some() => {
                typed.push(c);
            }
            _ => {}
        }
    }
}

/// Counts down `seconds` before `what` starts; any key cancels. `true` when
/// the countdown ran out.
fn countdown(screen: &mut Screen, what: &str, seconds: u64) -> Result<bool> {
    let start = Instant::now();
    let total = Duration::from_secs(seconds);
    loop {
        let Some(remaining) = total.checked_sub(start.elapsed()) else {
            return Ok(true);
        };
        let left = remaining.as_secs() + 1;
        screen.terminal.draw(|f| {
            f.render_widget(
                Paragraph::new(format!(
                    "{what} in {left} s.\n\nPress any key to cancel."
                ))
                .style(
                    Style::default()
                        .fg(Color::Red)
                        .add_modifier(Modifier::BOLD)
                )
                .wrap(Wrap { trim: false })
                .block(
                    Block::default().borders(Borders::ALL).title(" Starting ")
                ),
                f.area()
            );
        })?;
        let wait = remaining.min(Duration::from_millis(200));
        if event::poll(wait)?
            && let Event::Key(key) = event::read()?
            && key.kind == KeyEventKind::Press
        {
            return Ok(false);
        }
    }
}

/// Asks how large zram is, now `current`, on a machine with `memory` GiB of
/// RAM. `Some(None)` is the default, and `None` when left.
#[allow(clippy::option_option)]
fn ask_zram_size(
    screen: &mut Screen,
    current: Option<u64>,
    memory: u64
) -> Result<Option<Option<u64>>> {
    let options = [
        "Half the RAM, up to 8 GiB".to_string(),
        format!("As large as the RAM ({memory} GiB)"),
        "Another size".to_string()
    ];
    let index = match current {
        None => 0,
        Some(gib) if gib == memory => 1,
        Some(_) => 2
    };
    let chosen = select(
        screen,
        "zram size",
        &format!(
            "This computer has {memory} GiB of RAM. The size is how much \
             memory zram can take in; compressed, that uses about a third of \
             it."
        ),
        &options,
        index
    )?;
    match chosen {
        None => return Ok(None),
        Some(0) => return Ok(Some(None)),
        Some(1) => return Ok(Some(Some(memory))),
        Some(_) => {}
    }
    let Some(size) = input(
        screen,
        "zram size (GiB)",
        &format!("This computer has {memory} GiB of RAM."),
        &current.unwrap_or(memory).to_string(),
        false
    )?
    else {
        return Ok(None);
    };
    let size = size.trim();
    if let Some(gib) = size.parse().ok().filter(|g| *g > 0) {
        return Ok(Some(Some(gib)));
    }
    message(
        screen,
        "zram size",
        &format!("'{size}' is not a size of 1 GiB or more.")
    )?;
    Ok(None)
}

/// Asks a yes/no question; Esc is no.
fn confirm(screen: &mut Screen, question: &str) -> Result<bool> {
    let options = ["No".to_string(), "Yes".to_string()];
    Ok(select(screen, question, "", &options, 0)? == Some(1))
}

/// Asks for a password (for the account `account`, if it is one) twice,
/// showing how strong it is and asking before taking one that falls short
/// of `rules`; `None` if
/// left or not repeated the same.
fn new_password(
    screen: &mut Screen,
    rules: &Rules,
    what: &str,
    account: Option<&str>
) -> Result<Option<String>> {
    let hint = |text: &str| {
        if text.is_empty() {
            String::new()
        } else {
            format!("Strength: {}", strength(text, account).label())
        }
    };
    let Some(first) =
        input_with_hint(screen, what, "Type the password.", "", true, &hint)?
    else {
        return Ok(None);
    };
    if first.is_empty() {
        message(screen, what, "The password is empty; nothing changed.")?;
        return Ok(None);
    }
    if let Some(warning) = rules.warning(&first, account)
        && !confirm(screen, &format!("{warning} Use it anyway?"))?
    {
        return Ok(None);
    }
    let Some(second) = input(
        screen,
        &format!("{what} (again)"),
        "Type it again.",
        "",
        true
    )?
    else {
        return Ok(None);
    };
    if first != second {
        message(screen, what, "The two passwords differ; nothing changed.")?;
        return Ok(None);
    }
    Ok(Some(first))
}

/// The line of `user` in the list of users.
#[must_use]
pub fn user_line(user: &User, has_password: bool) -> String {
    let mut line = user.name.clone();
    if user.sudo {
        line.push_str(" (sudo)");
    }
    if !has_password {
        line.push_str(", no password");
    }
    line
}

/// What can be changed of `user`, with what it is now, then removing it and
/// going back.
fn user_options(user: &User, has_password: bool) -> [String; 7] {
    let or_none = |text: String| {
        if text.is_empty() {
            "none".to_string()
        } else {
            text
        }
    };
    let keys: Vec<String> =
        user.ssh_keys.iter().map(|k| review::short_key(k)).collect();
    [
        format!("Password: {}", if has_password { "set" } else { "none" }),
        format!(
            "Full name: {}",
            or_none(user.full_name.clone().unwrap_or_default())
        ),
        format!(
            "May use sudo (administrator): {}",
            if user.sudo { "yes" } else { "no" }
        ),
        format!("Other groups: {}", or_none(user.groups.join(" "))),
        format!("SSH keys: {}", or_none(keys.join(", "))),
        "Remove this user".to_string(),
        "Done".to_string()
    ]
}

/// The groups in `text`, or the first word that is not a group name.
fn parse_groups(text: &str) -> Result<Vec<String>, String> {
    text.split_whitespace()
        .map(|group| {
            if crate::config::valid_username(group) {
                Ok(group.to_string())
            } else {
                Err(group.to_string())
            }
        })
        .collect()
}

/// Asks for the full name of the user `name`, now `now`, until it is one;
/// empty for none, `None` when left.
fn ask_full_name(
    screen: &mut Screen,
    name: &str,
    now: &str
) -> Result<Option<String>> {
    let mut text = now.to_string();
    loop {
        let Some(typed) = input(
            screen,
            &format!("Full name of {name}"),
            "Shown on login screens; empty for none.",
            &text,
            false
        )?
        else {
            return Ok(None);
        };
        let full_name = typed.trim();
        if full_name.is_empty()
            || zoi_system::account::valid_full_name(full_name)
        {
            return Ok(Some(full_name.to_string()));
        }
        message(
            screen,
            "Full name",
            "A full name cannot contain ':' or ','."
        )?;
        text = typed;
    }
}

/// Asks for the groups of the user `name` besides `wheel`, now `now`, until
/// all are group names; `None` when left.
fn ask_groups(
    screen: &mut Screen,
    name: &str,
    now: &[String]
) -> Result<Option<Vec<String>>> {
    let mut text = now.join(" ");
    loop {
        let Some(typed) = input(
            screen,
            &format!("Other groups for {name}"),
            "Space-separated, such as video audio input; empty for none. A \
             group no package creates is created.",
            &text,
            false
        )?
        else {
            return Ok(None);
        };
        match parse_groups(&typed) {
            Ok(groups) => return Ok(Some(groups)),
            Err(bad) => message(
                screen,
                "Groups",
                &format!("'{bad}' is not a group name.")
            )?
        }
        text = typed;
    }
}

/// Every file name under `dir` (recursively) ending in one of `suffixes`,
/// without the suffix.
fn names_under(dir: &Path, suffixes: &[&str]) -> Vec<String> {
    let mut found = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if let Some(name) = path.file_name().and_then(|n| n.to_str())
                && let Some(stem) =
                    suffixes.iter().find_map(|s| name.strip_suffix(s))
            {
                found.push(stem.to_string());
            }
        }
    }
    found.sort();
    found.dedup();
    found
}

/// The console keymaps in the folder `dir`; none when there is no such
/// folder.
pub(crate) fn keymaps_in(dir: &Path) -> Vec<String> {
    names_under(dir, &[".map.gz", ".map"])
}

/// The console keymaps available.
#[must_use]
pub fn keymaps() -> Vec<String> {
    let found = keymaps_in(Path::new("/usr/share/kbd/keymaps"));
    if found.is_empty() {
        ["us", "uk", "de", "fr", "es", "it", "ar", "ru"]
            .map(String::from)
            .to_vec()
    } else {
        found
    }
}

/// The UTF-8 locales in `list`, glibc's `SUPPORTED`. The character set is
/// beside the name: that of a locale which has no other, as `hi_IN`, does
/// not say it.
fn utf8_locales(list: &str) -> Vec<String> {
    list.lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let name = fields.next()?;
            (fields.next() == Some("UTF-8")).then(|| name.to_string())
        })
        .collect()
}

/// The locales glibc supports.
#[must_use]
pub fn locales() -> Vec<String> {
    let found = utf8_locales(
        &std::fs::read_to_string("/usr/share/i18n/SUPPORTED")
            .unwrap_or_default()
    );
    if found.is_empty() {
        vec!["en_US.UTF-8".to_string()]
    } else {
        found
    }
}

/// The time zones.
#[must_use]
pub fn timezones() -> Vec<String> {
    timezones_in(Path::new("/usr/share/zoneinfo"))
}

/// The time zones in the database at `root`, by their paths in it
/// (`America/Argentina/Salta`), and UTC.
fn timezones_in(root: &Path) -> Vec<String> {
    let mut zones = vec!["UTC".to_string()];
    for region in std::fs::read_dir(root).into_iter().flatten().flatten() {
        let name = region.file_name().to_string_lossy().into_owned();
        if !name.starts_with(|c: char| c.is_ascii_uppercase())
            || matches!(name.as_str(), "Etc" | "SystemV" | "US")
            || !region.path().is_dir()
        {
            continue;
        }
        let mut folders = vec![(region.path(), name)];
        while let Some((folder, name)) = folders.pop() {
            for entry in
                std::fs::read_dir(folder).into_iter().flatten().flatten()
            {
                let path = entry.path();
                let zone =
                    format!("{name}/{}", entry.file_name().to_string_lossy());
                if path.is_dir() {
                    folders.push((path, zone));
                } else {
                    zones.push(zone);
                }
            }
        }
    }
    zones.sort();
    zones.dedup();
    zones
}

/// What the main menu shows for each choice.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Item {
    /// Console keymap.
    Keymap,
    /// Locale.
    Locale,
    /// Disks.
    Disk,
    /// Disk encryption.
    Encryption,
    /// Swap.
    Swap,
    /// Bootloader.
    Bootloader,
    /// UEFI Secure Boot (when the distribution supports it).
    SecureBoot,
    /// `SELinux` or `AppArmor` (when the distribution packages one).
    AccessControl,
    /// Privacy and security options (when the distribution has some).
    Hardening,
    /// What the starting system shows (when the distribution lets one
    /// choose).
    BootScreen,
    /// Kernel (when the distribution offers several).
    Kernel,
    /// The kernel started when that one does not start.
    FallbackKernel,
    /// Host name.
    Hostname,
    /// The root account: its password and SSH keys.
    Root,
    /// Which firewall (when the distribution lets one choose).
    Firewall,
    /// User accounts.
    Users,
    /// Disks on the network.
    NetworkDisks,
    /// Leaving the user to the first start.
    FirstBootUser,
    /// The company domain to join.
    Domain,
    /// The user logged in at every start (a desktop with users).
    Autologin,
    /// Profile.
    Profile,
    /// Groups of applications beside it.
    AppGroups,
    /// Network.
    Network,
    /// Reaching the system only through Tailscale (when it runs an SSH
    /// server).
    Tailscale,
    /// Stopping to charge the battery early (on a laptop that can).
    ChargeLimit,
    /// VLANs, bonds and bridges.
    Links,
    /// The proxy.
    Proxy,
    /// DNS servers.
    Dns,
    /// Extra packages.
    Packages,
    /// Where the packages come from: the network, or an offline set.
    PackageSource,
    /// Time zone.
    Timezone,
    /// NTP.
    Ntp,
    /// Firmware.
    Firmware,
    /// Extra registries (advanced).
    Registries,
    /// Commands run in the new system after installing (advanced).
    CustomCommands,
    /// Commands run in the live system when the installation fails
    /// (advanced).
    ErrorCommands,
    /// Another machine the log is sent to (advanced).
    LogServer,
    /// Save the configuration.
    Save,
    /// Install.
    Install,
    /// Leave.
    Abort
}

/// Asks whether to use `others` too: a RAID set with the chosen disk,
/// or one of them for `/home`. `None` when left.
#[allow(clippy::type_complexity)]
fn choose_more_disks(
    screen: &mut Screen,
    others: &[&disk::Disk],
    filesystem: Filesystem,
    separate_home: bool
) -> Result<Option<(Option<RaidLevel>, Vec<String>, Option<String>)>> {
    let mut options = vec![
        "No: only this disk".to_string(),
        "RAID across this disk and others (all erased)".to_string(),
    ];
    if !separate_home && !filesystem.is_pool() {
        options.push("/home on another disk (erased)".to_string());
    }
    let Some(choice) = select(screen, "More disks?", "", &options, 0)? else {
        return Ok(None);
    };
    match choice {
        1 => {
            let mut picked: Vec<String> = Vec::new();
            loop {
                let left: Vec<&&disk::Disk> = others
                    .iter()
                    .filter(|d| !picked.contains(&d.path))
                    .collect();
                let mut names: Vec<String> =
                    left.iter().map(|d| d.describe()).collect();
                names.push(format!("Done ({} more disks)", picked.len()));
                let Some(i) = select(
                    screen,
                    "Add a disk to the RAID set",
                    "It is erased and laid out as the first.",
                    &names,
                    0
                )?
                else {
                    return Ok(None);
                };
                match left.get(i) {
                    Some(d) => picked.push(d.path.clone()),
                    None => break
                }
            }
            if picked.is_empty() {
                return Ok(Some((None, Vec::new(), None)));
            }
            let count = picked.len() + 1;
            let levels: Vec<RaidLevel> = RaidLevel::offered(filesystem)
                .into_iter()
                .filter(|l| count >= l.min_disks())
                .collect();
            let names: Vec<String> =
                levels.iter().map(|l| l.label().to_string()).collect();
            let Some(level) = select(screen, "RAID level", "", &names, 0)?
                .and_then(|i| levels.get(i).copied())
            else {
                return Ok(None);
            };
            Ok(Some((Some(level), picked, None)))
        }
        2 => {
            let names: Vec<String> =
                others.iter().map(|d| d.describe()).collect();
            let Some(home) = select(
                screen,
                "The disk for /home",
                "Everything on it is lost.",
                &names,
                0
            )?
            .and_then(|i| others.get(i)) else {
                return Ok(None);
            };
            Ok(Some((None, Vec::new(), Some(home.path.clone()))))
        }
        _ => Ok(Some((None, Vec::new(), None)))
    }
}

/// How many `commands` there are, for the menu.
fn count_commands(commands: &[String]) -> String {
    match commands.len() {
        0 => "none".to_string(),
        1 => "1 command".to_string(),
        n => format!("{n} commands")
    }
}

/// Adds and removes `commands`, shown under `title` with `help`; `example`
/// is one.
fn edit_commands(
    screen: &mut Screen,
    commands: &mut Vec<String>,
    title: &str,
    help: &str,
    example: &str
) -> Result<()> {
    loop {
        let mut options: Vec<String> =
            commands.iter().map(|c| format!("Remove: {c}")).collect();
        options.push("Add a command".to_string());
        options.push("Done".to_string());
        let Some(i) = select(
            screen,
            title,
            help,
            &options,
            options.len().saturating_sub(2)
        )?
        else {
            return Ok(());
        };
        if i < commands.len() {
            commands.remove(i);
            continue;
        }
        if i > commands.len() {
            return Ok(());
        }
        if let Some(command) = input(
            screen,
            "Add a command",
            &format!("A shell command line, such as: {example}"),
            "",
            false
        )? && !command.trim().is_empty()
        {
            commands.push(command.trim().to_string());
        }
    }
}

/// What each partition of the disk `details` describes is for, before the
/// user is asked: as `old` had it for those still there, else guessed from
/// their types. `/` is encrypted as `old` or the disk chosen before in
/// `config` was: a passphrase typed already is not to be dropped unnoticed.
fn first_uses(
    config: &InstallConfig,
    details: &crate::beside::DiskDetails,
    bootloader: Bootloader,
    old: Option<&crate::config::ManualLayout>
) -> crate::config::ManualLayout {
    let mut layout = crate::manual::prefill(details, bootloader);
    layout.encrypt = config.encrypts();
    layout.unlock = config.unlock();
    if let Some(old) = old {
        layout.encrypt |= old.encrypt;
        layout.unlock = old.unlock;
        layout.compress = old.compress;
        for part in &old.partitions {
            if crate::manual::find(details, &part.partition).is_some() {
                layout.partitions.retain(|p| p.partition != part.partition);
                layout.partitions.push(part.clone());
            }
        }
    }
    layout
}

/// How the partition assignment screen ended.
enum Assigned {
    /// With a valid layout.
    Done(crate::config::ManualLayout),
    /// To open cfdisk again, keeping these choices.
    Cfdisk(crate::config::ManualLayout),
    /// Left without choosing.
    Left
}

/// How the disk is set up, as chosen in the menu.
#[derive(Clone, Copy, PartialEq, Eq)]
enum DiskMode {
    /// Erase a whole disk.
    Whole,
    /// Into a disk's free space, beside its systems.
    Beside,
    /// Partitioned by hand in cfdisk.
    Manual,
    /// Over an old system, keeping `/home`.
    Reinstall,
    /// Filesystems mounted at the target.
    PreMounted
}

/// What the guided installer ended with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Install the configuration, with the known security problems the user
    /// was shown.
    Install(Option<SecurityCheck>),
    /// Leave without installing.
    Abort
}

/// The guided installer's state.
struct Guided<'a> {
    /// The distribution.
    distro: &'a Distro,
    /// The answers so far.
    config: &'a mut InstallConfig,
    /// The passwords so far.
    credentials: &'a mut Credentials,
    /// Whether the machine started with UEFI.
    uefi: bool,
    /// Show advanced choices.
    advanced: bool,
    /// Where "Save configuration" writes.
    save_dir: PathBuf,
    /// Where the new system is assembled.
    target: PathBuf,
    /// The `zoi` to run.
    zoi: String,
    /// What the packages to install are looked at from.
    place: Vantage,
    /// The user chose the bootloader (or the configuration loaded had
    /// one): a change of profile or disk no longer replaces it.
    bootloader_chosen: bool,
    /// The user chose the keyboard layout (or the configuration loaded has
    /// one): a change of locale no longer changes it.
    keymap_chosen: bool,
    /// The same for the time zone, or the distribution has its own.
    timezone_chosen: bool,
    /// The user chose the profile: no desktop is suggested any more.
    profile_chosen: bool
}

impl Guided<'_> {
    /// Sets the default bootloader for the profile and disk
    /// ([`InstallConfig::default_bootloader`]) when there is none, or
    /// replaces it unless the user chose it or a layout made by hand was
    /// checked for it.
    fn default_bootloader(&mut self) {
        let keep = self.bootloader_chosen
            || matches!(self.config.disk, Some(DiskConfig::Manual(_)));
        if self.config.bootloader.is_none() || !keep {
            self.config.bootloader =
                Some(self.config.default_bootloader(self.distro, self.uefi));
        }
    }

    /// [`Guided::default_bootloader`] after the profile or encryption
    /// changed, once there is a bootloader (a disk was chosen).
    fn refresh_bootloader(&mut self) {
        if self.config.bootloader.is_some() {
            self.default_bootloader();
        }
    }

    /// Uses `keymap` in the new system, and for the rest of this session.
    fn set_keymap(&mut self, keymap: &str) {
        self.config.keymap = keymap.to_string();
        let _ = std::process::Command::new("loadkeys")
            .arg(keymap)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }

    /// Offers to ask the distribution's service for the time zone, and does
    /// when the user agrees. Whether the time zone is settled (or the user
    /// went back).
    fn ask_network_time_zone(&mut self, screen: &mut Screen) -> Result<bool> {
        let Some(url) = &self.distro.geoip_url else {
            return Ok(false);
        };
        let options = [
            "Choose it from the list".to_string(),
            "Find it from the network".to_string()
        ];
        let help = format!(
            "Finding it asks {}, which sees this machine's network address.",
            crate::geo::host(url)
        );
        match select(screen, "Timezone", &help, &options, 0)? {
            None => Ok(true),
            Some(0) => Ok(false),
            Some(_) => match crate::geo::time_zone_through(
                url,
                &timezones(),
                self.config.proxy.as_deref()
            ) {
                Ok(zone) => {
                    self.config.timezone = zone;
                    Ok(true)
                }
                Err(e) => {
                    message(
                        screen,
                        "Timezone",
                        &format!(
                            "It could not be found: {e:#}.\n\nChoose it from \
                             the list instead."
                        )
                    )?;
                    Ok(false)
                }
            }
        }
    }

    /// The menu's items, in order.
    fn items(&self) -> Vec<Item> {
        let mut items = vec![
            Item::Keymap,
            Item::Locale,
            Item::Disk,
            Item::Encryption,
            Item::Swap,
            Item::Bootloader,
            Item::SecureBoot,
            Item::AccessControl,
            Item::Hardening,
            Item::BootScreen,
            Item::Kernel,
            Item::FallbackKernel,
            Item::Hostname,
            Item::Root,
            Item::Users,
            Item::FirstBootUser,
            Item::Autologin,
            Item::Profile,
            Item::AppGroups,
            Item::Network,
            Item::Dns,
            Item::Firewall,
            Item::Tailscale,
            Item::ChargeLimit,
            Item::Packages,
            Item::PackageSource,
            Item::Timezone,
            Item::Ntp,
            Item::Firmware,
        ];
        if self
            .distro
            .app_groups_for(&self.config.profile)
            .next()
            .is_none()
        {
            items.retain(|i| *i != Item::AppGroups);
        }
        if self.distro.kernels.len() < 2 {
            items.retain(|i| !matches!(i, Item::Kernel | Item::FallbackKernel));
        }
        if !self.uefi || !self.distro.features.contains_key("secureboot") {
            items.retain(|i| *i != Item::SecureBoot);
        }
        if self.config.users.is_empty()
            || DisplayManager::installed(self.distro, self.config).is_none()
        {
            items.retain(|i| *i != Item::Autologin);
        }
        if !self.config.users.is_empty() {
            items.retain(|i| *i != Item::FirstBootUser);
        }
        if self.distro.access_controls().is_empty() {
            items.retain(|i| *i != Item::AccessControl);
        }
        if self.distro.hardening.is_empty() {
            items.retain(|i| *i != Item::Hardening);
        }
        if self.distro.boot_screens.is_empty() {
            items.retain(|i| *i != Item::BootScreen);
        }
        if !Firewall::offered(self.distro) {
            items.retain(|i| *i != Item::Firewall);
        }
        if !crate::tailscale::offered(self.config, self.distro) {
            items.retain(|i| *i != Item::Tailscale);
        }
        if !crate::machine::offers_charge_limit(self.config, self.distro)
            || !crate::machine::has_limited_battery()
        {
            items.retain(|i| *i != Item::ChargeLimit);
        }
        if self.advanced {
            if self.distro.features.contains_key("domain") {
                items.push(Item::Domain);
            }
            if self.distro.features.contains_key("iscsi") {
                items.insert(0, Item::NetworkDisks);
            }
            items.push(Item::Links);
            items.push(Item::Proxy);
            items.push(Item::Registries);
            items.push(Item::CustomCommands);
            items.push(Item::ErrorCommands);
            items.push(Item::LogServer);
        }
        items.extend([Item::Save, Item::Install, Item::Abort]);
        items
    }

    /// The whole disk being set up, if that is the disk configuration.
    fn whole_disk(&mut self) -> Option<&mut WholeDisk> {
        self.config.disk.as_mut().and_then(DiskConfig::layout_mut)
    }

    /// The label and current value of `item`.
    fn line(&self, item: Item) -> (String, String) {
        let c = &self.config;
        let unset = || "(not set)".to_string();
        let (label, value) = match item {
            Item::Keymap => ("Keyboard layout", c.keymap.clone()),
            Item::Locale => ("Locale", c.locale.clone()),
            Item::Disk => (
                "Disk configuration",
                match &c.disk {
                    None => unset(),
                    Some(DiskConfig::PreMounted) => {
                        "already mounted at the target".to_string()
                    }
                    Some(DiskConfig::Manual(m)) if m.keep_home => format!(
                        "replace the system on {}, keep /home",
                        m.device
                    ),
                    Some(DiskConfig::Manual(m)) => format!(
                        "partitioned by hand on {}: {}",
                        m.device,
                        m.partitions
                            .iter()
                            .map(|p| format!(
                                "{}{}",
                                p.mount.path(),
                                if p.format { " (format)" } else { "" }
                            ))
                            .collect::<Vec<_>>()
                            .join(", ")
                    ),
                    Some(
                        config @ (DiskConfig::WholeDisk(d)
                        | DiskConfig::Beside(d))
                    ) => format!(
                        "{} {}: {}{}{}{}",
                        if matches!(config, DiskConfig::Beside(_)) {
                            "beside the systems on"
                        } else {
                            "erase"
                        },
                        d.disks().join(" "),
                        d.filesystem.name(),
                        match (d.lvm, d.lvm_thin) {
                            (true, true) => " on thin LVM",
                            (true, false) => " on LVM",
                            _ => ""
                        },
                        d.raid.map_or_else(String::new, |r| format!(
                            ", {}",
                            r.label()
                        )),
                        if d.separate_home && !d.filesystem.divides_itself() {
                            format!(", / {} GiB + /home", d.root_size_gib)
                        } else if let Some(home) = &d.home_disk {
                            format!(", /home on {home}")
                        } else {
                            String::new()
                        }
                    )
                }
            ),
            Item::Encryption => (
                "Disk encryption",
                match c.disk.as_ref().and_then(DiskConfig::layout) {
                    Some(d) if d.encrypt => {
                        let unlock = match d.unlock {
                            Unlock::Passphrase => "LUKS2",
                            Unlock::Tpm2 => "LUKS2, TPM2 unlock",
                            Unlock::Fido2 => "LUKS2, FIDO2 unlock"
                        };
                        let key =
                            if c.recovery_key { ", recovery key" } else { "" };
                        let drive =
                            if d.opal.is_some() { ", OPAL" } else { "" };
                        format!("{unlock}{drive}{key}")
                    }
                    Some(_) => "none".to_string(),
                    None => match &c.disk {
                        Some(DiskConfig::Manual(m))
                            if m.encrypt && m.keep_home =>
                        {
                            "kept (LUKS2)".to_string()
                        }
                        Some(DiskConfig::Manual(m)) if m.encrypt => {
                            "LUKS2 on /".to_string()
                        }
                        Some(DiskConfig::Manual(_)) => "none".to_string(),
                        _ => "(with a whole disk)".to_string()
                    }
                }
            ),
            Item::Swap => (
                "Swap",
                match c.swap_size_gib.filter(|_| c.has_swap_file()) {
                    _ if c.hibernate => format!(
                        "{}swap file, {} GiB, to hibernate",
                        if c.swap.has_zram() { "zram, " } else { "" },
                        c.swap_file_gib(hardware::memory_kib()).unwrap_or(1)
                    ),
                    _ if c.swap == Swap::ZramAndFile => format!(
                        "zram ({}), and a swap file, {} GiB",
                        c.zram.unwrap_or_default().label(),
                        c.swap_file_gib(hardware::memory_kib()).unwrap_or(1)
                    ),
                    Some(gib) => format!("swap file, {gib} GiB"),
                    None => match c.zram.filter(|_| c.swap == Swap::Zram) {
                        Some(zram) => format!("zram, {}", zram.label()),
                        None => c.swap.label().to_string()
                    }
                }
            ),
            Item::Bootloader => (
                "Bootloader",
                c.bootloader.as_ref().map_or_else(unset, |b| {
                    format!(
                        "{}{}{}",
                        b.kind.label(),
                        if b.uki { ", unified kernel images" } else { "" },
                        if b.removable { " (removable)" } else { "" }
                    )
                })
            ),
            Item::SecureBoot => (
                "Secure Boot",
                crate::secureboot::Plan::new(
                    c.secure_boot.as_ref(),
                    zoi_system::secure_boot::firmware_state()
                )
                .summary()
                .to_string()
            ),
            Item::AccessControl => (
                "Access control",
                c.access_control(self.distro).label().to_string()
            ),
            Item::Hardening => (
                "Privacy and security",
                if c.hardening.is_empty() {
                    "the usual settings".to_string()
                } else {
                    c.hardening_titles(self.distro).join(", ")
                }
            ),
            Item::BootScreen => (
                "Boot screen",
                c.boot_screen(self.distro)
                    .map_or_else(unset, |s| s.title().to_string())
            ),
            Item::Kernel => (
                "Kernel",
                self.distro
                    .chosen_kernel(c.kernel.as_deref())
                    .map_or_else(unset, |k| k.name.clone())
            ),
            Item::FallbackKernel => (
                "Fallback kernel",
                c.fallback_kernel(self.distro)
                    .map_or_else(|| "none".to_string(), |k| k.name.clone())
            ),
            Item::Hostname => ("Hostname", c.hostname.clone()),
            Item::Root => (
                "Root account",
                format!(
                    "{}{}",
                    if self.credentials.root_password_hash.is_some() {
                        "password set"
                    } else {
                        "(locked)"
                    },
                    match c.root_ssh_keys.len() {
                        0 => String::new(),
                        1 => ", 1 SSH key".to_string(),
                        n => format!(", {n} SSH keys")
                    }
                )
            ),
            Item::Firewall => ("Firewall", c.firewall.name().to_string()),
            Item::Tailscale => (
                "SSH only through Tailscale",
                match &c.tailscale {
                    None => "no".to_string(),
                    Some(_) if self.credentials.tailscale_key.is_some() => {
                        "yes, joining with a key".to_string()
                    }
                    Some(_) => "yes, joining with a link".to_string()
                }
            ),
            Item::ChargeLimit => (
                "Battery charge limit",
                c.machine
                    .as_ref()
                    .and_then(|machine| machine.charge_limit)
                    .map_or_else(
                        || "none".to_string(),
                        |percent| format!("{percent} %")
                    )
            ),
            Item::Users => (
                "User accounts",
                if c.users.is_empty() {
                    "none".to_string()
                } else {
                    c.users
                        .iter()
                        .map(|u| {
                            if u.sudo {
                                format!("{} (sudo)", u.name)
                            } else {
                                u.name.clone()
                            }
                        })
                        .collect::<Vec<_>>()
                        .join(", ")
                }
            ),
            Item::Autologin => (
                "Log in automatically",
                c.autologin.clone().unwrap_or_else(|| "no".to_string())
            ),
            Item::Profile => ("Profile", c.profile.clone()),
            Item::AppGroups => (
                "Applications",
                if c.app_groups.is_empty() {
                    "none added".to_string()
                } else {
                    c.app_group_titles(self.distro).join(", ")
                }
            ),
            Item::Network => (
                "Network",
                match &c.network {
                    Network::Networkd => "systemd-networkd (DHCP)".to_string(),
                    Network::NetworkManager => "NetworkManager".to_string(),
                    Network::Static(n) => {
                        format!("{} on {}", n.address, n.interface)
                    }
                    Network::None => "none".to_string()
                }
            ),
            Item::Dns => ("DNS", self.dns_value()),
            Item::Packages => (
                "Additional packages",
                if c.packages.is_empty() {
                    "none".to_string()
                } else {
                    c.packages.join(" ")
                }
            ),
            Item::PackageSource => (
                "Packages from",
                c.offline_packages.as_ref().map_or_else(
                    || "the network (the registries)".to_string(),
                    |spec| format!("offline: {spec}")
                )
            ),
            Item::Timezone => ("Timezone", c.timezone.clone()),
            Item::Ntp => (
                "Automatic time sync (NTP)",
                if c.ntp { "yes" } else { "no" }.to_string()
            ),
            Item::Firmware => (
                "Firmware",
                match c.firmware {
                    Firmware::Detect => "what this machine needs".to_string(),
                    Firmware::All => "all".to_string(),
                    Firmware::None => "none".to_string()
                }
            ),
            Item::Registries => (
                "Additional registries",
                if c.registries.is_empty() {
                    "none".to_string()
                } else {
                    c.registries.join(" ")
                }
            ),
            Item::CustomCommands => {
                ("Custom commands", count_commands(&c.custom_commands))
            }
            Item::ErrorCommands => {
                ("Commands if it fails", count_commands(&c.error_commands))
            }
            Item::FirstBootUser => (
                "Ask for the user at the first start",
                if c.first_boot_user { "yes" } else { "no" }.to_string()
            ),
            Item::NetworkDisks => (
                "Network disks",
                match c.network_disks.len() {
                    0 => "none".to_string(),
                    n => format!("{n} attached")
                }
            ),
            Item::Domain => (
                "Join a domain",
                c.domain
                    .as_ref()
                    .map_or_else(|| "none".to_string(), |d| d.name.clone())
            ),
            Item::Links => (
                "VLANs, bonds, bridges",
                if c.links.is_empty() {
                    "none".to_string()
                } else {
                    crate::netlink::text(&c.links)
                }
            ),
            Item::Proxy => (
                "Proxy",
                c.proxy.clone().unwrap_or_else(|| "none".to_string())
            ),
            Item::LogServer => (
                "Send the log to",
                c.log_server
                    .clone()
                    .unwrap_or_else(|| "no other machine".to_string())
            ),
            Item::Save => ("Save configuration", String::new()),
            Item::Install => ("Install", String::new()),
            Item::Abort => ("Abort", String::new())
        };
        (label.to_string(), value)
    }

    /// Changes `item`. Returns the outcome when the menu should end.
    #[allow(clippy::too_many_lines)]
    fn edit(
        &mut self,
        screen: &mut Screen,
        item: Item
    ) -> Result<Option<Outcome>> {
        match item {
            Item::Keymap => {
                let options = keymaps();
                let current = options
                    .iter()
                    .position(|k| *k == self.config.keymap)
                    .unwrap_or(0);
                if let Some(i) =
                    select(screen, "Keyboard layout", "", &options, current)?
                    && let Some(keymap) = options.get(i)
                {
                    self.keymap_chosen = true;
                    self.set_keymap(keymap);
                }
            }
            Item::Locale => {
                let options = locales();
                let current = options
                    .iter()
                    .position(|l| *l == self.config.locale)
                    .unwrap_or(0);
                if let Some(i) =
                    select(screen, "Locale", "", &options, current)?
                    && let Some(locale) = options.get(i)
                {
                    self.config.locale.clone_from(locale);
                    if !self.keymap_chosen
                        && let Some(keymap) =
                            crate::guess::keymap(locale, &keymaps())
                    {
                        self.set_keymap(&keymap);
                    }
                }
            }
            Item::Disk => self.edit_disk(screen)?,
            Item::Encryption
                if matches!(self.config.disk, Some(DiskConfig::Manual(_))) =>
            {
                self.edit_manual_encryption(screen)?;
            }
            Item::Encryption => {
                if self.whole_disk().is_none() {
                    message(
                        screen,
                        "Disk encryption",
                        "Encryption is set up with \"Use a whole disk\". For \
                         filesystems you mounted yourself, open the LUKS \
                         volumes before installing; the installer unlocks \
                         them at boot."
                    )?;
                } else {
                    let options = [
                        "No encryption".to_string(),
                        "Encrypt / and /home (LUKS2)".to_string()
                    ];
                    if let Some(i) = select(
                        screen,
                        "Disk encryption",
                        "The passphrase is asked at every boot.",
                        &options,
                        0
                    )? {
                        let encrypt = i == 1;
                        if encrypt {
                            if let Some(passphrase) = new_password(
                                screen,
                                &self.distro.passwords,
                                "Encryption passphrase",
                                None
                            )? {
                                self.credentials.encryption_password =
                                    Some(passphrase);
                                let unlock = self.choose_unlock(screen)?;
                                let device = self
                                    .whole_disk()
                                    .map(|d| d.device.clone())
                                    .unwrap_or_default();
                                let opal =
                                    self.choose_opal(screen, &device)?;
                                if let Some(disk) = self.whole_disk() {
                                    disk.encrypt = true;
                                    disk.opal = opal;
                                    disk.unlock = unlock;
                                }
                                // GRUB cannot read an encrypted /boot.
                                let grub =
                                    self.config.bootloader.as_ref().is_none_or(
                                        |b| b.kind == Bootloader::Grub
                                    );
                                if grub {
                                    self.config.bootloader =
                                        Some(BootloaderConfig {
                                            kind: if self.uefi {
                                                Bootloader::SystemdBoot
                                            } else {
                                                Bootloader::Limine
                                            },
                                            removable: false,
                                            timeout: Some(3),
                                            uki: false
                                        });
                                }
                            }
                        } else {
                            self.credentials.encryption_password = None;
                            if let Some(disk) = self.whole_disk() {
                                disk.encrypt = false;
                                disk.opal = None;
                                disk.unlock = Unlock::Passphrase;
                            }
                            // A desktop's GRUB, which encryption replaced.
                            self.refresh_bootloader();
                        }
                    }
                }
            }
            Item::Swap => {
                let kinds =
                    [Swap::Zram, Swap::ZramAndFile, Swap::File, Swap::None];
                let options = [
                    "zram: compressed swap in RAM".to_string(),
                    "zram and a swap file, which is used once zram is full"
                        .to_string(),
                    "A swap file on the root filesystem (on btrfs, in its own \
                     subvolume)"
                        .to_string(),
                    "No swap".to_string()
                ];
                let current = kinds
                    .iter()
                    .position(|k| *k == self.config.swap)
                    .unwrap_or(0);
                if let Some(i) = select(screen, "Swap", "", &options, current)?
                    && let Some(kind) = kinds.get(i)
                {
                    self.config.swap = *kind;
                    if kind.has_zram() {
                        self.edit_zram(screen)?;
                    }
                    self.config.hibernate = *kind != Swap::None
                        && confirm(
                            screen,
                            "Set up hibernation (a swap file as large as the \
                             RAM; not with Secure Boot)?"
                        )?;
                    self.config.swap_size_gib = None;
                    if self.config.has_swap_file() {
                        let default = self
                            .config
                            .swap_file_gib(hardware::memory_kib())
                            .unwrap_or(1);
                        if let Some(size) = input(
                            screen,
                            "Swap file size (GiB)",
                            if self.config.hibernate {
                                "To hibernate with the memory full, as much as \
                                 the RAM."
                            } else {
                                "As much as the RAM (up to 8 GiB) unless \
                                 changed."
                            },
                            &default.to_string(),
                            false
                        )? && let Ok(size) = size.trim().parse::<u64>()
                        {
                            self.config.swap_size_gib = Some(size);
                        }
                    }
                }
            }
            Item::Bootloader => {
                let mut kinds = Vec::new();
                if self.uefi {
                    kinds.push(Bootloader::SystemdBoot);
                }
                kinds.push(Bootloader::Grub);
                kinds.push(Bootloader::Limine);
                let options: Vec<String> = kinds
                    .iter()
                    .map(|k| match k {
                        Bootloader::SystemdBoot => {
                            "systemd-boot (the ESP is /boot)".to_string()
                        }
                        Bootloader::Grub => {
                            if self.uefi {
                                "GRUB (the ESP is /boot/efi)".to_string()
                            } else {
                                "GRUB (BIOS)".to_string()
                            }
                        }
                        Bootloader::Limine => {
                            "Limine (/boot is a FAT partition)".to_string()
                        }
                    })
                    .collect();
                let help = if self.uefi {
                    "This machine started with UEFI."
                } else {
                    "This machine started in BIOS mode, so GRUB or Limine can \
                     boot it."
                };
                if let Some(i) =
                    select(screen, "Bootloader", help, &options, 0)?
                    && let Some(kind) = kinds.get(i)
                {
                    let mut removable = false;
                    if self.uefi && self.advanced {
                        removable = confirm(
                            screen,
                            "Install to the removable-media path, without an \
                             EFI boot entry?"
                        )?;
                    }
                    let uki = *kind == Bootloader::SystemdBoot
                        && self.distro.features.contains_key("uki")
                        && confirm(
                            screen,
                            "Boot unified kernel images (kernel, initramfs \
                             and command line in one EFI file, rebuilt on \
                             every update)?"
                        )?;
                    self.config.bootloader = Some(BootloaderConfig {
                        kind: *kind,
                        removable,
                        timeout: Some(3),
                        uki
                    });
                    self.bootloader_chosen = true;
                }
            }
            Item::SecureBoot => self.edit_secure_boot(screen)?,
            Item::AccessControl => {
                let offered = self.distro.access_controls();
                let options: Vec<String> =
                    offered.iter().map(|c| c.label().to_string()).collect();
                let details: Vec<String> = offered
                    .iter()
                    .map(|c| {
                        crate::config::access_control_help(*c).to_string()
                    })
                    .collect();
                let current = self.config.access_control(self.distro);
                if let Some(picked) = select_explained(
                    screen,
                    "What confines programs",
                    "",
                    &options,
                    &details,
                    offered.iter().position(|c| *c == current).unwrap_or(0)
                )?
                .and_then(|i| offered.get(i))
                {
                    self.config.access_control = Some(*picked);
                }
            }
            Item::Hardening => {
                let memory = crate::hardware::memory_kib();
                let mut current = 0;
                loop {
                    let offered = self.config.hardening_offered(self.distro);
                    let mut options: Vec<String> = offered
                        .iter()
                        .map(|h| {
                            let on = self.config.hardening.contains(&h.name);
                            format!(
                                "[{}] {}",
                                if on { 'x' } else { ' ' },
                                h.title()
                            )
                        })
                        .collect();
                    options.push("Done".to_string());
                    let details: Vec<String> =
                        offered.iter().map(|h| h.description_for(memory)).collect();
                    let Some(i) = select_explained(
                        screen,
                        "Privacy and security",
                        "Stricter than most computers need. Enter turns one \
                         on or off. They can be changed later as well.",
                        &options,
                        &details,
                        current
                    )?
                    else {
                        break;
                    };
                    let Some(option) = offered.get(i) else { break };
                    self.config.toggle_hardening(&option.name);
                    current = i;
                }
            }
            Item::BootScreen => {
                let offered = &self.distro.boot_screens;
                let options: Vec<String> =
                    offered.iter().map(|s| s.title().to_string()).collect();
                let details: Vec<String> =
                    offered.iter().map(|s| s.description.clone()).collect();
                let current = self.config.boot_screen(self.distro);
                if let Some(picked) = select_explained(
                    screen,
                    "Boot screen",
                    "What the computer shows while it starts.",
                    &options,
                    &details,
                    offered
                        .iter()
                        .position(|s| Some(s) == current)
                        .unwrap_or(0)
                )?
                .and_then(|i| offered.get(i))
                {
                    self.config.choose_boot_screen(self.distro, &picked.name);
                }
            }
            Item::Kernel => {
                let kernels = &self.distro.kernels;
                let options: Vec<String> = kernels
                    .iter()
                    .map(|k| {
                        if k.description.is_empty() {
                            k.name.clone()
                        } else {
                            format!("{}: {}", k.name, k.description)
                        }
                    })
                    .collect();
                let chosen = self
                    .distro
                    .chosen_kernel(self.config.kernel.as_deref())
                    .map(|k| k.name.clone());
                let current = kernels
                    .iter()
                    .position(|k| Some(&k.name) == chosen.as_ref())
                    .unwrap_or(0);
                if let Some(i) =
                    select(screen, "Kernel", "", &options, current)?
                    && let Some(kernel) = kernels.get(i)
                {
                    self.config.kernel = Some(kernel.name.clone());
                }
            }
            Item::FallbackKernel => {
                let kernel = self
                    .distro
                    .chosen_kernel(self.config.kernel.as_deref())
                    .map(|k| k.name.as_str());
                let mut names = vec![crate::config::NO_FALLBACK];
                names.extend(
                    self.distro
                        .kernels
                        .iter()
                        .map(|k| k.name.as_str())
                        .filter(|name| Some(*name) != kernel)
                );
                let options: Vec<String> =
                    names.iter().map(ToString::to_string).collect();
                let chosen = self
                    .config
                    .fallback_kernel(self.distro)
                    .map(|k| k.name.as_str());
                let current = names
                    .iter()
                    .position(|name| Some(*name) == chosen)
                    .unwrap_or(0);
                if let Some(i) = select(
                    screen,
                    "Fallback kernel",
                    "A second kernel, started by itself when the first one \
                     does not start.",
                    &options,
                    current
                )? && let Some(name) = names.get(i)
                {
                    self.config.fallback_kernel = Some((*name).to_string());
                }
            }
            Item::Hostname => {
                // Until one is typed, offer one made of the first user's
                // name and the machine's model.
                let suggested = (self.config.hostname
                    == self.distro.defaults.hostname)
                    .then(|| crate::guess::suggested_hostname(self.config))
                    .flatten();
                if let Some(name) = input(
                    screen,
                    "Hostname",
                    if suggested.is_some() {
                        "A suggestion, from the first user's name and this \
                         machine's model. The networks you join see it. \
                         Letters, digits and -."
                    } else {
                        "Letters, digits and -. The networks you join see it."
                    },
                    suggested.as_ref().unwrap_or(&self.config.hostname),
                    false
                )? {
                    self.config.hostname = name.trim().to_string();
                }
            }
            Item::Firewall => {
                let options = [
                    "firewalld: zones, as the profile sets them up".to_string(),
                    "ufw: refuses what comes in, but SSH when its server runs"
                        .to_string()
                ];
                let current = Firewall::ALL
                    .iter()
                    .position(|f| *f == self.config.firewall)
                    .unwrap_or(0);
                if let Some(i) =
                    select(screen, "Firewall", "", &options, current)?
                    && let Some(firewall) = Firewall::ALL.get(i)
                {
                    self.config.firewall = *firewall;
                }
            }
            Item::Root => {
                let options = [
                    "Set a password".to_string(),
                    "Lock root (use sudo instead)".to_string(),
                    "SSH keys that may log in as root".to_string()
                ];
                match select(screen, "Root account", "", &options, 0)? {
                    Some(2) => {
                        if let Some(keys) = Self::ask_ssh_keys(
                            screen,
                            "root",
                            &self.config.root_ssh_keys,
                            self.config.proxy.as_deref()
                        )? {
                            self.config.root_ssh_keys = keys;
                        }
                    }
                    Some(0) => {
                        if let Some(password) = new_password(
                            screen,
                            &self.distro.passwords,
                            "Root password",
                            Some("root")
                        )? {
                            self.credentials.root_password_hash = Some(
                                zoi_system::secret::hash_password(&password)?
                            );
                        }
                    }
                    Some(_) => self.credentials.root_password_hash = None,
                    None => {}
                }
            }
            Item::Users => self.edit_users(screen)?,
            Item::Autologin => {
                let mut names: Vec<String> =
                    self.config.users.iter().map(|u| u.name.clone()).collect();
                let current = names
                    .iter()
                    .position(|n| Some(n) == self.config.autologin.as_ref())
                    .map_or(0, |i| i + 1);
                names.insert(0, "No: ask for the password".to_string());
                if let Some(i) = select(
                    screen,
                    "Log in automatically",
                    "Whoever starts the computer is logged in as this user. \
                     The password is still asked to unlock the screen and \
                     saved passwords.",
                    &names,
                    current
                )? {
                    self.config.autologin =
                        (i > 0).then(|| names.get(i).cloned()).flatten();
                }
            }
            Item::Profile => {
                let profiles = &self.distro.profiles;
                let options: Vec<String> = profiles
                    .iter()
                    .map(|p| format!("{}: {}", p.name, p.description))
                    .collect();
                let current = profiles
                    .iter()
                    .position(|p| p.name == self.config.profile)
                    .unwrap_or(0);
                if let Some(i) =
                    select(screen, "Profile", "", &options, current)?
                    && let Some(profile) = profiles.get(i)
                {
                    // A profile's network (a desktop's NetworkManager)
                    // replaces the current choice; Network still changes it.
                    self.config.choose_profile(self.distro, &profile.name);
                    // So does its bootloader, unless one was chosen.
                    self.refresh_bootloader();
                }
            }
            Item::AppGroups => {
                let mut current = 0;
                loop {
                    let groups: Vec<&crate::distro::AppGroup> = self
                        .distro
                        .app_groups_for(&self.config.profile)
                        .collect();
                    let mut options: Vec<String> = groups
                        .iter()
                        .map(|g| {
                            let on = self.config.app_groups.contains(&g.name);
                            format!(
                                "[{}] {}: {}",
                                if on { 'x' } else { ' ' },
                                g.title(),
                                g.description
                            )
                        })
                        .collect();
                    options.push("Done".to_string());
                    let Some(i) = select(
                        screen,
                        "Applications",
                        "Enter adds a group or takes it out. They can be \
                         installed later as well.",
                        &options,
                        current
                    )?
                    else {
                        break;
                    };
                    let Some(group) = groups.get(i) else { break };
                    let name = group.name.clone();
                    self.config.toggle_app_group(&name);
                    current = i;
                }
            }
            Item::Network => {
                let options = [
                    "systemd-networkd: DHCP, and iwd for Wi-Fi".to_string(),
                    "NetworkManager (nmcli)".to_string(),
                    "A fixed address".to_string(),
                    "None: set it up after booting".to_string()
                ];
                let current = match self.config.network {
                    Network::Networkd => 0,
                    Network::NetworkManager => 1,
                    Network::Static(_) => 2,
                    Network::None => 3
                };
                match select(screen, "Network", "", &options, current)? {
                    Some(0) => self.config.network = Network::Networkd,
                    Some(1) => self.config.network = Network::NetworkManager,
                    Some(2) => self.edit_static(screen)?,
                    Some(_) => self.config.network = Network::None,
                    None => {}
                }
            }
            Item::Dns => {
                let chosen = self
                    .config
                    .dns
                    .clone()
                    .unwrap_or_else(|| self.distro.defaults.dns.clone());
                let mut choices = Dns::NAMED.to_vec();
                let current =
                    choices.iter().position(|d| *d == chosen).unwrap_or(3);
                let own = match chosen {
                    Dns::Custom(servers) => servers,
                    _ => Vec::new()
                };
                choices.push(Dns::Custom(own.clone()));
                let options: Vec<String> = choices
                    .iter()
                    .map(|d| format!("{}: {}", d.title(), d.description()))
                    .collect();
                if let Some(i) = select(
                    screen,
                    "DNS",
                    "Who looks up the addresses of websites. Quad9 and \
                     Cloudflare need port 853, which some company, school and \
                     hotel networks block.",
                    &options,
                    current
                )? {
                    match choices.get(i) {
                        Some(Dns::Custom(_)) => {
                            self.edit_dns(screen, &own)?;
                        }
                        named => self.config.dns = named.cloned()
                    }
                }
            }
            Item::Packages => {
                if let Some(list) = input(
                    screen,
                    "Additional packages",
                    "Space-separated, as zoi install takes them: @main/htop \
                     @core/rsync",
                    &self.config.packages.join(" "),
                    false
                )? {
                    self.config.packages =
                        list.split_whitespace().map(String::from).collect();
                }
            }
            Item::PackageSource => self.edit_package_source(screen)?,
            Item::Timezone => {
                if self.ask_network_time_zone(screen)? {
                    return Ok(None);
                }
                let options = timezones();
                let current = options
                    .iter()
                    .position(|t| *t == self.config.timezone)
                    .unwrap_or(0);
                if let Some(i) =
                    select(screen, "Timezone", "", &options, current)?
                    && let Some(zone) = options.get(i)
                {
                    self.config.timezone.clone_from(zone);
                }
            }
            Item::Ntp => {
                self.config.ntp = confirm(
                    screen,
                    "Synchronise the clock over the network (NTP)?"
                )?;
            }
            Item::Firmware => {
                let detected = hardware::detect_firmware(self.distro);
                let options = [
                    format!(
                        "What this machine needs: {}",
                        if detected.is_empty() {
                            "nothing".to_string()
                        } else {
                            detected.join(" ")
                        }
                    ),
                    "All firmware (for a disk that moves between machines)"
                        .to_string(),
                    "None (a virtual machine)".to_string(),
                    format!(
                        "Extra drivers from a USB stick: {}",
                        self.config.drivers.as_deref().unwrap_or("none")
                    )
                ];
                if let Some(i) = select(screen, "Firmware", "", &options, 0)? {
                    self.config.firmware = match i {
                        0 => Firmware::Detect,
                        1 => Firmware::All,
                        2 => Firmware::None,
                        _ => {
                            self.edit_drivers(screen)?;
                            return Ok(None);
                        }
                    };
                }
            }
            Item::Registries => {
                if let Some(list) = input(
                    screen,
                    "Additional registries",
                    "Space-separated registry URLs (zoi sync add takes them). \
                     Their signing keys are pinned on the first sync.",
                    &self.config.registries.join(" "),
                    false
                )? {
                    self.config.registries =
                        list.split_whitespace().map(String::from).collect();
                }
            }
            Item::CustomCommands => edit_commands(
                screen,
                &mut self.config.custom_commands,
                "Custom commands",
                "Run in order inside the new system, as root, once it is \
                 installed.",
                "systemctl enable fstrim.timer"
            )?,
            Item::ErrorCommands => edit_commands(
                screen,
                &mut self.config.error_commands,
                "Commands if it fails",
                "Run in order in this live system, as root, when the \
                 installation stops. $ZOIOS_ERROR says why, $ZOIOS_LOG is the \
                 log's path.",
                "cp \"$ZOIOS_LOG\" /run/media/usb/"
            )?,
            Item::FirstBootUser => {
                let options = [
                    "No: the users are made now".to_string(),
                    "Yes: whoever starts the computer first makes their own"
                        .to_string()
                ];
                if let Some(i) = select(
                    screen,
                    "Ask for the user at the first start",
                    "For a computer you sell or give away, or a disk you \
                     copy. If you encrypt the disk, its passphrase has to be \
                     passed on.",
                    &options,
                    usize::from(self.config.first_boot_user)
                )? {
                    self.config.first_boot_user = i == 1;
                }
            }
            Item::Domain => self.edit_domain(screen)?,
            Item::Tailscale => self.edit_tailscale(screen)?,
            Item::ChargeLimit => {
                use crate::machine::{
                    CHARGE_LIMIT, CHARGE_LIMIT_HELP, limit_charge, limits_charge
                };

                let options = [
                    "Charge the battery all the way".to_string(),
                    format!("Stop charging at {CHARGE_LIMIT} %")
                ];
                if let Some(i) = select(
                    screen,
                    "Battery charge limit",
                    CHARGE_LIMIT_HELP,
                    &options,
                    usize::from(limits_charge(self.config))
                )? {
                    limit_charge(self.config, i == 1);
                }
            }
            Item::NetworkDisks => self.edit_network_disks(screen)?,
            Item::Links => {
                let mut text = crate::netlink::text(&self.config.links);
                let mut help = crate::netlink::HELP.to_string();
                while let Some(answer) = input(
                    screen,
                    "VLANs, bonds, bridges",
                    &help,
                    &text,
                    false
                )? {
                    match crate::netlink::parse(&answer) {
                        Ok(links) => {
                            self.config.links = links;
                            break;
                        }
                        Err(e) => help = e
                    }
                    text = answer;
                }
            }
            Item::Proxy => {
                if let Some(proxy) = input(
                    screen,
                    "Proxy",
                    "What the network needs to reach the internet, used now \
                     and by the new system: http://proxy.example.org:3128. \
                     Empty for none.",
                    self.config.proxy.as_deref().unwrap_or_default(),
                    false
                )? {
                    let proxy = proxy.trim();
                    self.config.proxy =
                        (!proxy.is_empty()).then(|| proxy.to_string());
                }
            }
            Item::LogServer => {
                if let Some(server) = input(
                    screen,
                    "Send the log to",
                    "The name or address of a machine that takes syslog over \
                     TCP, and maybe a port (logs.lan:514): the log is sent as \
                     it is written, unencrypted. Empty for none.",
                    self.config.log_server.as_deref().unwrap_or_default(),
                    false
                )? {
                    let server = server.trim();
                    self.config.log_server =
                        (!server.is_empty()).then(|| server.to_string());
                }
            }
            Item::Save => {
                let Some(place) = self.ask_where_to_save(screen)? else {
                    return Ok(None);
                };
                let (options, text) = if matches!(place, Place::Drive(_)) {
                    (
                        [
                            "Not encrypted".to_string(),
                            "Encrypted with a password".to_string()
                        ],
                        "It holds the password hashes and the disk encryption \
                         passphrase, which whoever has the drive can read \
                         unless it is encrypted."
                    )
                } else {
                    (
                        [
                            "Readable by root only".to_string(),
                            "Also encrypted with a password".to_string()
                        ],
                        "It holds the password hashes and the disk encryption \
                         passphrase."
                    )
                };
                let suggested = usize::from(matches!(place, Place::Drive(_)));
                let Some(how) = select(
                    screen,
                    "The credentials file",
                    text,
                    &options,
                    suggested
                )?
                else {
                    return Ok(None);
                };
                let password = if how == 1 {
                    match new_password(
                        screen,
                        &self.distro.passwords,
                        "Credentials file password",
                        None
                    )? {
                        Some(p) => Some(p),
                        None => return Ok(None)
                    }
                } else {
                    None
                };
                let text = crate::report::save_config(
                    &place,
                    self.config,
                    self.credentials,
                    password.as_deref()
                )
                .unwrap_or_else(|e| format!("Could not save: {e:#}"));
                message(screen, "Save configuration", &text)?;
            }
            Item::Install => {
                let problems = self.config.problems(
                    self.credentials,
                    self.distro,
                    self.uefi
                );
                if problems.is_empty() {
                    return self.review_and_confirm(screen);
                }
                message(
                    screen,
                    "Not ready to install",
                    &format!("- {}", problems.join("\n- "))
                )?;
            }
            Item::Abort => {
                if confirm(screen, "Leave without installing?")? {
                    return Ok(Some(Outcome::Abort));
                }
            }
        }
        Ok(None)
    }

    /// Checks the machine, shows what the installation will do and has it
    /// confirmed (a typed disk name when a disk is erased), then counts
    /// down. `Some(Install)` when it should start.
    fn review_and_confirm(
        &mut self,
        screen: &mut Screen
    ) -> Result<Option<Outcome>> {
        working(
            screen,
            "Review",
            "Checking this computer, and the packages to install for known \
             security problems..."
        )?;
        let mut machine = Machine::detect(self.uefi, &self.target)
            .with_disk_details(self.config)
            .with_unknown_services(self.config, self.distro, &self.zoi);
        let mut findings = review::preflight(self.config, &machine);
        findings
            .extend(review::credential_findings(self.config, self.credentials));
        if review::has_errors(&findings) {
            let errors: Vec<&str> = findings
                .iter()
                .filter(|f| f.severity == Severity::Error)
                .map(|f| f.text.as_str())
                .collect();
            message(
                screen,
                "Cannot install on this machine",
                &format!("- {}", errors.join("\n- "))
            )?;
            return Ok(None);
        }
        machine.security = Some(crate::security::check(
            self.distro,
            self.config,
            self.credentials,
            &crate::install::Options {
                target: self.target.clone(),
                zoi: self.zoi.clone(),
                uefi: self.uefi,
                secure_boot: machine.secure_boot,
                security: None
            },
            self.place
        ));
        findings.extend(review::left_out_findings(&machine));
        let warnings: Vec<String> =
            findings.into_iter().map(|f| f.text).collect();
        let review = review::review(
            self.config,
            self.credentials,
            self.distro,
            &machine
        );
        let title = format!(" Install {}: review ", self.distro.name);
        if !review_screen(screen, &title, &review, &warnings)? {
            return Ok(None);
        }
        let what = match review.confirm_device() {
            Some((device, review::Destruction::Erase)) => {
                format!("Erasing {device} and installing")
            }
            Some((device, review::Destruction::AddPartitions)) => {
                format!("Adding partitions to {device} and installing")
            }
            Some((device, review::Destruction::Shrink)) => {
                format!("Shrinking a partition of {device} and installing")
            }
            Some((device, review::Destruction::Format)) => {
                format!("Formatting partitions of {device} and installing")
            }
            Some((device, review::Destruction::Replace)) => {
                format!("Replacing the system on {device}")
            }
            None => format!("Installing {}", self.distro.name)
        };
        if countdown(screen, &what, review::COUNTDOWN_SECS)? {
            Ok(Some(Outcome::Install(machine.security)))
        } else {
            message(screen, "Cancelled", "Nothing was changed.")?;
            Ok(None)
        }
    }

    /// Chooses the disk configuration.
    fn edit_disk(&mut self, screen: &mut Screen) -> Result<()> {
        let mut modes =
            vec![(DiskMode::Whole, "Use a whole disk (erases it)".to_string())];
        if self.uefi {
            modes.push((
                DiskMode::Beside,
                "Install beside the systems on a disk, in its free space \
                 (keeps them; dual boot)"
                    .to_string()
            ));
        }
        modes.push((
            DiskMode::Reinstall,
            format!(
                "Install {} again over the one on a disk, and keep /home",
                self.distro.name
            )
        ));
        modes.push((
            DiskMode::Manual,
            "Partition manually (cfdisk), then choose what each partition is \
             for"
            .to_string()
        ));
        modes.push((
            DiskMode::PreMounted,
            "Use filesystems already mounted at the target (partition and \
             mount them yourself)"
                .to_string()
        ));
        let options: Vec<String> =
            modes.iter().map(|(_, l)| l.clone()).collect();
        let mode = match select(screen, "Disk configuration", "", &options, 0)?
            .and_then(|i| modes.get(i))
        {
            Some((mode, _)) => *mode,
            None => return Ok(())
        };
        match mode {
            DiskMode::Whole | DiskMode::Beside => {}
            DiskMode::Manual => return self.edit_manual(screen),
            DiskMode::Reinstall => return self.edit_reinstall(screen),
            DiskMode::PreMounted => {
                self.config.disk = Some(DiskConfig::PreMounted);
                message(
                    screen,
                    "Already mounted",
                    "Partition with cfdisk, gdisk or parted, create the \
                     filesystems, open any LUKS volumes, and mount the new / \
                     at /mnt with the others under it (an EFI system \
                     partition at /mnt/boot for systemd-boot, or \
                     /mnt/boot/efi for GRUB). The installer writes /etc/fstab \
                     from what is mounted."
                )?;
                return Ok(());
            }
        }
        let disks = disk::list_disks().unwrap_or_default();
        if disks.is_empty() {
            message(
                screen,
                "Disk configuration",
                "No free disk was found (disks with something mounted are not \
                 offered)."
            )?;
            return Ok(());
        }
        let names: Vec<String> =
            disks.iter().map(disk::Disk::describe).collect();
        let (title, help) = if mode == DiskMode::Beside {
            (
                "The disk to install beside its systems on",
                "Its partitions are kept; the new system goes into its free \
                 space."
            )
        } else {
            ("The disk to erase", "Everything on it is lost.")
        };
        let Some(i) = select(screen, title, help, &names, 0)? else {
            return Ok(());
        };
        let Some(chosen) = disks.get(i) else {
            return Ok(());
        };
        let shrink = if mode == DiskMode::Beside {
            match self.show_free_space(screen, &chosen.path)? {
                Some(shrink) => shrink,
                None => return Ok(())
            }
        } else {
            None
        };
        let offered = Filesystem::offered(self.distro);
        let fs_names: Vec<String> =
            offered.iter().map(|f| f.label().to_string()).collect();
        let Some(f) = select(screen, "Filesystem", "", &fs_names, 0)? else {
            return Ok(());
        };
        let filesystem = offered.get(f).copied().unwrap_or(Filesystem::Btrfs);
        let mut separate_home = false;
        let mut root_size_gib = 40;
        if !filesystem.divides_itself()
            && confirm(screen, "A separate /home partition?")?
        {
            separate_home = true;
            if let Some(size) = input(
                screen,
                "Size of / (GiB)",
                "/home gets the rest of the disk.",
                "40",
                false
            )? && let Ok(size) = size.trim().parse::<u64>()
            {
                root_size_gib = size;
            }
        }
        let mut compress = true;
        if filesystem.compresses() {
            let options = [
                "zstd compression (less written, often faster)".to_string(),
                "No compression".to_string()
            ];
            match select(screen, "Compression", "", &options, 0)? {
                Some(i) => compress = i == 0,
                None => return Ok(())
            }
        }
        if filesystem == Filesystem::Btrfs {
            self.edit_snapshots(screen)?;
            self.edit_scrub(screen)?;
        } else {
            self.config.btrfs_scrub = None;
        }
        let others: Vec<&disk::Disk> =
            disks.iter().filter(|d| d.path != chosen.path).collect();
        let (raid, raid_disks, home_disk) = if mode == DiskMode::Whole
            && !others.is_empty()
        {
            match choose_more_disks(screen, &others, filesystem, separate_home)?
            {
                Some(extra) => extra,
                None => return Ok(())
            }
        } else {
            (None, Vec::new(), None)
        };
        let lvm = raid.is_none_or(RaidLevel::is_md)
            && !filesystem.is_pool()
            && self.advanced
            && confirm(
                screen,
                "Put / (and /home) on LVM logical volumes, to resize or add \
                 disks later?"
            )?;
        let lvm_thin = lvm
            && confirm(
                screen,
                "Make the volumes thin? They take room from a shared pool as \
                 it is written, for cheap snapshots."
            )?;
        // As chosen before, for a layout made by hand too.
        let encrypt = self.config.encrypts();
        let unlock = self.config.unlock();
        let options = WholeDisk {
            device: chosen.path.clone(),
            filesystem,
            separate_home,
            root_size_gib,
            encrypt,
            compress,
            lvm,
            lvm_thin,
            opal: self
                .whole_disk()
                .and_then(|d| d.opal)
                .filter(|_| crate::opal::supported(&chosen.path)),
            unlock,
            raid,
            raid_disks,
            home_disk,
            shrink
        };
        self.config.disk = Some(if mode == DiskMode::Beside {
            DiskConfig::Beside(options)
        } else {
            DiskConfig::WholeDisk(options)
        });
        self.default_bootloader();
        Ok(())
    }

    /// Shows what is on `device`, and asks whether the new system goes into
    /// its free space or a partition is shrunk for it; `None` when neither.
    #[allow(clippy::option_option)]
    fn show_free_space(
        &mut self,
        screen: &mut Screen,
        device: &str
    ) -> Result<Option<Option<Shrink>>> {
        let details = match crate::beside::inspect(device, true) {
            Ok(details) => details,
            Err(e) => {
                message(screen, "Install beside", &format!("{e:#}"))?;
                return Ok(None);
            }
        };
        let table = &details.table;
        let free = table.largest_free().map_or(0, |r| table.bytes(r.sectors));
        let others =
            crate::beside::other_loaders(&details.esp_files, &self.distro.id);
        let mut text = format!(
            "{device} holds {} partitions; its largest free space is {}.\n",
            table.partitions.len(),
            review::gib(free)
        );
        for (path, fstype, label) in &details.filesystems {
            if !fstype.is_empty() {
                let _ = writeln!(text, "  {path}: {fstype} {label}");
            }
        }
        let _ = writeln!(
            text,
            "\nSystems found on its EFI system partition: {}.",
            if others.is_empty() {
                "none".to_string()
            } else {
                others
                    .iter()
                    .map(|o| o.title.clone())
                    .collect::<Vec<_>>()
                    .join(", ")
            }
        );
        let free = crate::beside::probe(&details, None);
        let keep = match &free {
            Ok(plan) => {
                let _ = write!(
                    text,
                    "\nThe new system can go into that free space{}. Nothing \
                     else on the disk is changed then; the review before \
                     installing lists every partition.",
                    if plan.xbootldr.is_some() {
                        ", with a 1 GiB /boot of its own as the EFI system \
                         partition is small"
                    } else {
                        ""
                    }
                );
                Some("Install into the free space".to_string())
            }
            Err(e) => {
                let _ = write!(text, "\n{e:#}");
                None
            }
        };
        message(screen, "Install beside", &text)?;
        let mut options: Vec<String> = keep.into_iter().collect();
        let into_free = !options.is_empty();
        options.push(
            "Shrink a partition to make room (Windows, ext4 or btrfs)"
                .to_string()
        );
        Ok(
            match select(screen, "Room for the new system", "", &options, 0)? {
                None => None,
                Some(0) if into_free => Some(None),
                Some(_) => choose_shrink(screen, &details)?.map(Some)
            }
        )
    }

    /// Chooses the disk whose system is replaced, keeping `/home`: its
    /// passphrase when it is encrypted, then a look at the old system.
    fn edit_reinstall(&mut self, screen: &mut Screen) -> Result<()> {
        let title = "Install again, keeping /home";
        let disks = disk::list_disks().unwrap_or_default();
        if disks.is_empty() {
            message(
                screen,
                title,
                "No free disk was found (disks with something mounted are not \
                 offered)."
            )?;
            return Ok(());
        }
        let names: Vec<String> =
            disks.iter().map(disk::Disk::describe).collect();
        let Some(device) = select(
            screen,
            "The disk with the system to replace",
            "Its partitions stay, and /home with everything in it; the rest \
             of the system is replaced.",
            &names,
            0
        )?
        .and_then(|i| disks.get(i))
        .map(|d| d.path.clone()) else {
            return Ok(());
        };
        self.reinstall_on(screen, &device, true)?;
        Ok(())
    }

    /// Replaces the system on `device`, keeping `/home`, after asking for
    /// the passphrase when it is encrypted (and with `ask_unlock`, what
    /// opens it at boot). Whether it can be done, and was not left.
    fn reinstall_on(
        &mut self,
        screen: &mut Screen,
        device: &str,
        ask_unlock: bool
    ) -> Result<bool> {
        let title = "Install again, keeping /home";
        let own = self.distro.id.clone();
        let found = crate::beside::inspect(device, true)
            .map_err(|e| format!("{e:#}"))
            .and_then(|details| {
                let layout = crate::reinstall::layout(
                    &details,
                    Bootloader::SystemdBoot
                )?;
                Ok((details, layout))
            });
        let (details, mut layout) = match found {
            Ok(found) => found,
            Err(e) => {
                message(screen, title, &e)?;
                return Ok(false);
            }
        };
        let mut passphrase = None;
        if layout.encrypt {
            passphrase = input(
                screen,
                "The disk's passphrase",
                "The one typed at boot. It stays the disk's passphrase.",
                "",
                true
            )?;
            if passphrase.is_none() {
                return Ok(false);
            }
        }
        if let Err(e) = crate::reinstall::check(
            &layout,
            &details,
            passphrase.as_deref(),
            &own
        ) {
            message(screen, title, &format!("{e:#}"))?;
            return Ok(false);
        }
        if layout.encrypt && ask_unlock {
            layout.unlock = self.choose_unlock(screen)?;
        }
        self.credentials.encryption_password = passphrase;
        // The bootloader decides where the ESP is mounted.
        let unlock = layout.unlock;
        self.config.disk = Some(DiskConfig::Manual(layout));
        if !self.bootloader_chosen {
            let mut bootloader =
                self.config.default_bootloader(self.distro, self.uefi);
            if let Some(kind) =
                crate::reinstall::previous_bootloader(&details, self.uefi, &own)
            {
                bootloader.kind = kind;
            }
            self.config.bootloader = Some(bootloader);
        }
        let kind = self
            .config
            .bootloader
            .as_ref()
            .map_or(Bootloader::SystemdBoot, |b| b.kind);
        if let Ok(mut layout) = crate::reinstall::layout(&details, kind) {
            layout.unlock = unlock;
            self.config.disk = Some(DiskConfig::Manual(layout));
        }
        Ok(true)
    }

    /// Changes what unlocks a kept encrypted disk at boot.
    fn edit_kept_encryption(&mut self, screen: &mut Screen) -> Result<()> {
        let encrypted = matches!(
            &self.config.disk,
            Some(DiskConfig::Manual(m)) if m.encrypt
        );
        if !encrypted {
            return message(
                screen,
                "Disk encryption",
                "The disk keeps its volumes, which are not encrypted. To \
                 encrypt it, use the whole disk."
            );
        }
        let unlock = self.choose_unlock(screen)?;
        if let Some(DiskConfig::Manual(manual)) = &mut self.config.disk {
            manual.unlock = unlock;
        }
        Ok(())
    }

    /// Turns encryption of `/` on or off in a layout made by hand.
    fn edit_manual_encryption(&mut self, screen: &mut Screen) -> Result<()> {
        if matches!(&self.config.disk, Some(DiskConfig::Manual(m)) if m.keep_home)
        {
            return self.edit_kept_encryption(screen);
        }
        let options = [
            "No encryption".to_string(),
            "Encrypt / (LUKS2; it is formatted)".to_string()
        ];
        let Some(i) = select(screen, "Disk encryption", "", &options, 0)?
        else {
            return Ok(());
        };
        let (encrypt, unlock) = if i == 1 {
            let Some(passphrase) = new_password(
                screen,
                &self.distro.passwords,
                "Encryption passphrase",
                None
            )?
            else {
                return Ok(());
            };
            self.credentials.encryption_password = Some(passphrase);
            (true, self.choose_unlock(screen)?)
        } else {
            self.credentials.encryption_password = None;
            (false, Unlock::Passphrase)
        };
        if let Some(DiskConfig::Manual(manual)) = &mut self.config.disk {
            manual.encrypt = encrypt;
            manual.unlock = unlock;
            if encrypt
                && let Some(root) = manual
                    .partitions
                    .iter_mut()
                    .find(|p| p.mount == ManualMount::Root)
            {
                root.format = true;
            }
        }
        Ok(())
    }

    /// Partitioning by hand: the instructions, cfdisk, then each
    /// partition's use, until the layout is valid (or left).
    fn edit_manual(&mut self, screen: &mut Screen) -> Result<()> {
        let disks = disk::list_disks().unwrap_or_default();
        if disks.is_empty() {
            message(
                screen,
                "Partition manually",
                "No free disk was found (disks with something mounted are not \
                 offered)."
            )?;
            return Ok(());
        }
        let names: Vec<String> =
            disks.iter().map(disk::Disk::describe).collect();
        let Some(device) = select(
            screen,
            "The disk to partition",
            "Nothing changes on it until you write the table in cfdisk.",
            &names,
            0
        )?
        .and_then(|i| disks.get(i))
        .map(|d| d.path.clone()) else {
            return Ok(());
        };
        if self.config.bootloader.is_none() {
            self.config.bootloader =
                Some(self.config.default_bootloader(self.distro, self.uefi));
        }
        let previous = match &self.config.disk {
            Some(DiskConfig::Manual(m))
                if m.device == device && !m.keep_home =>
            {
                Some(m.clone())
            }
            _ => None
        };
        let encrypt = self.config.encrypts();
        let bootloader = self
            .config
            .bootloader
            .as_ref()
            .map_or(Bootloader::SystemdBoot, |b| b.kind);

        // The instructions, then cfdisk.
        let details = crate::beside::inspect(&device, true).ok();
        let text = crate::manual::instructions(&crate::manual::Situation {
            device: &device,
            uefi: self.uefi,
            bootloader,
            details: details.as_ref(),
            encrypt,
            own: &self.distro.id
        });
        message(screen, "Partition manually", &text)?;
        let options = [
            format!("Open cfdisk on {device}"),
            "It is partitioned already: choose what each partition is for"
                .to_string()
        ];
        match select(screen, "Partition manually", "", &options, 0)? {
            Some(0) => Self::run_cfdisk(screen, &device)?,
            Some(_) => {}
            None => return Ok(())
        }

        let mut layout: Option<crate::config::ManualLayout> = previous;
        loop {
            let details = match crate::beside::inspect(&device, true) {
                Ok(details) => details,
                Err(e) => {
                    message(
                        screen,
                        "Partition manually",
                        &format!(
                            "Cannot read the partition table of {device}: \
                             {e:#}\n\nOpen cfdisk again and write a GPT."
                        )
                    )?;
                    let options =
                        ["Open cfdisk again".to_string(), "Back".to_string()];
                    match select(screen, "Partition manually", "", &options, 0)?
                    {
                        Some(0) => {
                            Self::run_cfdisk(screen, &device)?;
                            continue;
                        }
                        _ => return Ok(())
                    }
                }
            };
            let current =
                first_uses(self.config, &details, bootloader, layout.as_ref());
            match self.assign_partitions(screen, &details, current)? {
                Assigned::Done(done) => {
                    let disk = DiskConfig::Manual(done);
                    let filesystem = disk.root_filesystem();
                    self.config.disk = Some(disk);
                    if filesystem == Some(Filesystem::Btrfs) {
                        self.edit_scrub(screen)?;
                    } else {
                        self.config.btrfs_scrub = None;
                    }
                    return Ok(());
                }
                Assigned::Cfdisk(kept) => {
                    layout = Some(kept);
                    Self::run_cfdisk(screen, &device)?;
                }
                Assigned::Left => return Ok(())
            }
        }
    }

    /// Runs cfdisk on `device` with the interface suspended, then has the
    /// kernel read the new table.
    fn run_cfdisk(screen: &mut Screen, device: &str) -> Result<()> {
        let Some(cfdisk) = find_program("cfdisk") else {
            message(
                screen,
                "cfdisk is missing",
                &format!(
                    "cfdisk is not on this live system. Partition {device} \
                     with fdisk, gdisk or parted on another console (Alt+F2), \
                     then come back: the table is read again."
                )
            )?;
            return Ok(());
        };
        let status = screen.suspend(|| {
            std::process::Command::new(&cfdisk).arg(device).status()
        })?;
        // The kernel learns of the new partitions, whatever cfdisk did.
        let _ = std::process::Command::new("partprobe").arg(device).status();
        let _ = std::process::Command::new("udevadm").arg("settle").status();
        if let Err(e) = status {
            message(screen, "cfdisk", &format!("cfdisk could not start: {e}"))?;
        }
        Ok(())
    }

    /// The screen giving each partition of `details` a use, starting from
    /// `layout`.
    fn assign_partitions(
        &mut self,
        screen: &mut Screen,
        details: &crate::beside::DiskDetails,
        mut layout: crate::config::ManualLayout
    ) -> Result<Assigned> {
        let bootloader = self
            .config
            .bootloader
            .as_ref()
            .map_or(Bootloader::SystemdBoot, |b| b.kind);
        let table = &details.table;
        let mut at = 0;
        loop {
            let mut rows: Vec<String> = table
                .partitions
                .iter()
                .map(|part| {
                    let (fstype, label) =
                        crate::manual::filesystem_of(details, part);
                    let use_of = layout.partitions.iter().find(|p| {
                        crate::manual::find(details, &p.partition)
                            .is_some_and(|t| t.node == part.node)
                    });
                    format!(
                        "{:<16} {:>9}  {:<20} {:<6} {:<10} -> {}",
                        part.node,
                        review::gib(table.bytes(part.size)),
                        crate::manual::type_name(&part.kind),
                        fstype,
                        label,
                        use_of.map_or_else(
                            || "not used".to_string(),
                            |p| format!(
                                "{}{}{}",
                                p.mount.path(),
                                p.filesystem
                                    .map(|f| format!(" {}", f.name()))
                                    .unwrap_or_default(),
                                if p.format { ", FORMAT" } else { ", keep" }
                            )
                        )
                    )
                })
                .collect();
            let count = rows.len();
            rows.push("Check and continue".to_string());
            rows.push("Open cfdisk again".to_string());
            let Some(i) = select(
                screen,
                "What is each partition for?",
                "Enter on a partition to change its use.",
                &rows,
                at
            )?
            else {
                return Ok(Assigned::Left);
            };
            at = i;
            if i == count + 1 {
                return Ok(Assigned::Cfdisk(layout));
            }
            if i == count {
                let findings = crate::manual::validate(
                    &layout,
                    details,
                    self.uefi,
                    bootloader,
                    &self.distro.id
                );
                let errors: Vec<&str> = findings
                    .iter()
                    .filter(|f| f.severity == Severity::Error)
                    .map(|f| f.text.as_str())
                    .collect();
                if !errors.is_empty() {
                    message(
                        screen,
                        "Fix these first",
                        &format!("- {}", errors.join("\n- "))
                    )?;
                    continue;
                }
                let warnings: Vec<&str> =
                    findings.iter().map(|f| f.text.as_str()).collect();
                if warnings.is_empty()
                    || confirm(
                        screen,
                        &format!("{} Go on?", warnings.join(" "))
                    )?
                {
                    return Ok(Assigned::Done(layout));
                }
                continue;
            }
            if let Some(part) = table.partitions.get(i) {
                self.assign_one(screen, details, part, &mut layout)?;
            }
        }
    }

    /// Asks what `part` is for, and whether to format it.
    fn assign_one(
        &mut self,
        screen: &mut Screen,
        details: &crate::beside::DiskDetails,
        part: &crate::beside::TablePartition,
        layout: &mut crate::config::ManualLayout
    ) -> Result<()> {
        let reference = crate::manual::reference(part);
        let mut options: Vec<String> = ManualMount::ALL
            .iter()
            .map(|m| m.path().to_string())
            .collect();
        options.push("not used".to_string());
        let Some(choice) =
            select(screen, &format!("{} is for", part.node), "", &options, 0)?
        else {
            return Ok(());
        };
        layout.partitions.retain(|p| {
            crate::manual::find(details, &p.partition)
                .is_none_or(|t| t.node != part.node)
        });
        let Some(mount) = ManualMount::ALL.get(choice).copied() else {
            return Ok(());
        };
        let (fstype, label) = crate::manual::filesystem_of(details, part);
        let mut filesystem = None;
        if mount.takes_filesystem() {
            let names: Vec<String> = Filesystem::ALL
                .iter()
                .map(|f| f.name().to_string())
                .collect();
            let current = Filesystem::ALL
                .iter()
                .position(|f| f.name() == fstype)
                .or_else(|| {
                    let suggested = Filesystem::suggested(mount);
                    Filesystem::ALL.iter().position(|f| *f == suggested)
                })
                .unwrap_or(0);
            let Some(f) = select(screen, "Filesystem", "", &names, current)?
            else {
                return Ok(());
            };
            filesystem = Filesystem::ALL.get(f).copied();
        }
        // A kept /var would hold an old system's record of its packages,
        // which the check of the layout refuses.
        let format = if fstype.is_empty() || mount == ManualMount::Var {
            true
        } else {
            confirm(
                screen,
                &format!(
                    "Format {}? It holds {fstype}{}, which formatting erases; \
                     No keeps it as it is.",
                    part.node,
                    if label.is_empty() {
                        String::new()
                    } else {
                        format!(" \"{label}\"")
                    }
                )
            )?
        };
        let is_esp = crate::parttype::is(&part.kind, crate::parttype::ESP);
        let loaders =
            crate::beside::other_loaders(&details.esp_files, &self.distro.id);
        let format_anyway = format
            && is_esp
            && !loaders.is_empty()
            && confirm(
                screen,
                &format!(
                    "{} holds the boot loaders of {}: formatting it makes \
                     them unbootable. Format it anyway?",
                    part.node,
                    loaders
                        .iter()
                        .map(|l| l.title.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            )?;
        layout.partitions.push(crate::config::ManualPartition {
            partition: reference,
            mount,
            filesystem,
            format,
            format_anyway
        });
        Ok(())
    }

    /// Asks how to set up Secure Boot, after showing the firmware's state.
    fn edit_secure_boot(&mut self, screen: &mut Screen) -> Result<()> {
        use crate::secureboot;

        let state = zoi_system::secure_boot::firmware_state();
        let shim = secureboot::ShimOffer::new(self.config, self.distro);
        let choices = secureboot::choices(state, shim);
        let help = format!(
            "The firmware's Secure Boot: {}. {}",
            state.label(),
            secureboot::advice(state, shim)
        );
        let names: Vec<String> =
            choices.iter().map(|c| c.title.to_string()).collect();
        let details: Vec<String> =
            choices.iter().map(|c| c.description.to_string()).collect();
        let current = secureboot::chosen(&choices, self.config.secure_boot);
        // The same choice again keeps what a configuration says.
        if let Some(i) = select_explained(
            screen,
            "Secure Boot",
            &help,
            &names,
            &details,
            current
        )? && i != current
            && let Some(choice) = choices.get(i)
        {
            self.config.secure_boot = choice.setup;
        }
        if self.config.secure_boot.is_none_or(|s| !s.shim) {
            self.credentials.mok_password = None;
            return Ok(());
        }
        // Typed twice, as a mistake only shows at the first start.
        let mut help = secureboot::MOK_PASSWORD_HELP;
        loop {
            let title = "One-time password for the key";
            let Some(password) = input(screen, title, help, "", true)? else {
                return Ok(());
            };
            if let Some(problem) = secureboot::mok_password_problem(&password) {
                help = problem;
                continue;
            }
            match input(screen, title, "The same again.", "", true)? {
                None => return Ok(()),
                Some(again) if again == password => {
                    self.credentials.mok_password = Some(password);
                    return Ok(());
                }
                Some(_) => help = "They were not the same. Type it again."
            }
        }
    }

    /// Asks what else unlocks the disk, of what the distribution supports
    /// (the passphrase only, when it supports neither TPM2 nor FIDO2).
    /// Then whether to make a recovery key.
    fn choose_unlock(&mut self, screen: &mut Screen) -> Result<Unlock> {
        let unlock = self.choose_unlock_method(screen)?;
        let options = [
            "No recovery key".to_string(),
            "Make a recovery key, shown once when the installation is done"
                .to_string()
        ];
        let picked = select(
            screen,
            "Recovery key",
            "A long random key that also opens the disk, for when the \
             passphrase is forgotten. Write it down and keep it safe: whoever \
             has it and the disk can read everything.",
            &options,
            usize::from(self.config.recovery_key)
        )?;
        if let Some(i) = picked {
            self.config.recovery_key = i == 1;
        }
        if self.advanced {
            self.choose_more_keys(screen)?;
        }
        Ok(unlock)
    }

    /// Asks for a second passphrase, and a company's certificate for the
    /// recovery key.
    fn choose_more_keys(&mut self, screen: &mut Screen) -> Result<()> {
        loop {
            let options = [
                "Done".to_string(),
                format!(
                    "A backup passphrase: {}",
                    if self.credentials.backup_passphrase.is_some() {
                        "set"
                    } else {
                        "none"
                    }
                ),
                format!(
                    "A company's certificate for the recovery key: {}",
                    self.config
                        .recovery_key_certificate
                        .as_deref()
                        .unwrap_or("none")
                )
            ];
            match select(
                screen,
                "What else opens the disk",
                "A backup passphrase opens it as the first one does. With a \
                 certificate, a recovery key is left in the new system, \
                 encrypted for the certificate's owner.",
                &options,
                0
            )? {
                Some(1) => {
                    let set = self.credentials.backup_passphrase.is_some();
                    let options =
                        ["Set another".to_string(), "Remove it".to_string()];
                    let picked = if set {
                        select(screen, "Backup passphrase", "", &options, 0)?
                    } else {
                        Some(0)
                    };
                    if picked == Some(1) {
                        self.credentials.backup_passphrase = None;
                    } else if picked == Some(0)
                        && let Some(passphrase) = new_password(
                            screen,
                            &self.distro.passwords,
                            "Backup passphrase",
                            None
                        )?
                    {
                        self.credentials.backup_passphrase = Some(passphrase);
                    }
                }
                Some(2) => self.edit_certificate(screen)?,
                _ => return Ok(())
            }
        }
    }

    /// Asks for the certificate the recovery key is encrypted for.
    fn edit_certificate(&mut self, screen: &mut Screen) -> Result<()> {
        const HELP: &str = "A PEM file, or its URL. Empty for none.";
        let mut help = HELP.to_string();
        let mut text = self
            .config
            .recovery_key_certificate
            .clone()
            .unwrap_or_default();
        loop {
            let Some(typed) =
                input(screen, "Certificate", &help, &text, false)?
            else {
                return Ok(());
            };
            text = typed.trim().to_string();
            if text.is_empty() {
                self.config.recovery_key_certificate = None;
                return Ok(());
            }
            match crate::recovery::certificate_through(
                &text,
                self.config.proxy.as_deref()
            ) {
                Ok(_) => {
                    self.config.recovery_key_certificate = Some(text);
                    return Ok(());
                }
                Err(e) => help = format!("{e:#}. {HELP}")
            }
        }
    }

    /// Asks whether the drive `device` encrypts too, if it can.
    fn choose_opal(
        &self,
        screen: &mut Screen,
        device: &str
    ) -> Result<Option<crate::config::Opal>> {
        use crate::config::Opal;
        if !self.advanced || !crate::opal::supported(device) {
            return Ok(None);
        }
        let options = [
            "Only the system encrypts (recommended)".to_string(),
            "The drive encrypts too".to_string(),
            "Only the drive encrypts: faster, and trusting its maker"
                .to_string()
        ];
        let picked = select(
            screen,
            "The drive's own encryption",
            "This drive can encrypt itself (OPAL). The passphrase becomes its \
             administrator password too, needed to erase the disk later.",
            &options,
            0
        )?;
        Ok(match picked {
            Some(1) => Some(Opal::WithSoftware),
            Some(2) => Some(Opal::Only),
            _ => None
        })
    }

    /// Asks what else unlocks the disk, of what the distribution supports.
    fn choose_unlock_method(&mut self, screen: &mut Screen) -> Result<Unlock> {
        let mut kinds = vec![Unlock::Passphrase];
        for kind in [Unlock::Tpm2, Unlock::Fido2] {
            if kind
                .feature()
                .is_some_and(|f| self.distro.features.contains_key(f))
            {
                kinds.push(kind);
            }
        }
        if kinds.len() < 2 {
            return Ok(Unlock::Passphrase);
        }
        let options: Vec<String> = kinds
            .iter()
            .map(|k| match k {
                Unlock::Passphrase => "Type the passphrase at every boot",
                Unlock::Tpm2 => {
                    "This machine's TPM2 unlocks it (the passphrase still can)"
                }
                Unlock::Fido2 => {
                    "A FIDO2 security key unlocks it (the passphrase still can)"
                }
            })
            .map(String::from)
            .collect();
        Ok(select(screen, "Unlocking at boot", "", &options, 0)?
            .and_then(|i| kinds.get(i).copied())
            .unwrap_or(Unlock::Passphrase))
    }

    /// Chooses where the packages come from: the registries over the
    /// network, or an offline package set found on a volume (or named).
    fn edit_package_source(&mut self, screen: &mut Screen) -> Result<()> {
        let candidates = crate::offline::detect(&self.target);
        let mut options =
            vec!["The network: download from the registries".to_string()];
        options.extend(
            candidates
                .iter()
                .map(|c| format!("Offline: {}", c.describe()))
        );
        options.push(
            "Offline: another folder, or LABEL=<volume label>[/<folder>]"
                .to_string()
        );
        let help = format!(
            "Offline install (packages from a folder or USB stick): a package \
             set made with 'zoi sync --output' and 'zoi download --deps --db' \
             on any machine with Zoi. Volumes labelled {} are looked at too.",
            crate::offline::LABEL
        );
        let Some(i) = select(screen, "Packages from", &help, &options, 0)?
        else {
            return Ok(());
        };
        if i == 0 {
            self.config.offline_packages = None;
            return Ok(());
        }
        let spec = if let Some(candidate) = candidates.get(i - 1) {
            let platform = zoi_core::utils::get_platform().unwrap_or_default();
            if let Err(e) = crate::offline::check(candidate, &platform) {
                message(screen, "Packages from", &format!("{e:#}"))?;
                return Ok(());
            }
            candidate.path.to_string_lossy().into_owned()
        } else {
            let Some(typed) = input(
                screen,
                "Package folder",
                "An absolute path, or LABEL=<label>[/<folder>] for a volume \
                 mounted when installing.",
                self.config.offline_packages.as_deref().unwrap_or_default(),
                false
            )?
            else {
                return Ok(());
            };
            typed.trim().to_string()
        };
        if !crate::offline::valid_spec(&spec) {
            message(
                screen,
                "Packages from",
                &format!("'{spec}' is neither an absolute path nor LABEL=...")
            )?;
            return Ok(());
        }
        self.config.offline_packages = Some(spec);
        Ok(())
    }

    /// Chooses when Zoi snapshots a btrfs `/`.
    fn edit_snapshots(&mut self, screen: &mut Screen) -> Result<()> {
        let choices = [
            (
                SnapshotPolicy::Upgrades,
                "Before system changes and updates (Zoi's default)"
            ),
            (
                SnapshotPolicy::Auto,
                "Before every system install, update and removal too"
            ),
            (SnapshotPolicy::ApplyOnly, "Only before zoi system apply"),
            (
                SnapshotPolicy::Off,
                "Never automatically (zoi system snapshot create)"
            )
        ];
        let options: Vec<String> =
            choices.iter().map(|(_, l)| (*l).to_string()).collect();
        let current = choices
            .iter()
            .position(|(p, _)| Some(*p) == self.config.snapshots)
            .unwrap_or(0);
        if let Some(i) = select(
            screen,
            "Snapshots of /",
            "Zoi snapshots / into @snapshots, and each snapshot can be booted \
             or rolled back to.",
            &options,
            current
        )? && let Some((policy, _)) = choices.get(i)
        {
            self.config.snapshots = Some(*policy);
        }
        Ok(())
    }

    /// Asks whether a btrfs disk is checked for damaged data every month.
    fn edit_scrub(&mut self, screen: &mut Screen) -> Result<()> {
        let options = ["Yes".to_string(), "No".to_string()];
        let current = usize::from(self.config.btrfs_scrub == Some(false));
        if let Some(i) = select(
            screen,
            "Check the disk for damaged data every month?",
            "Reads everything on it while the computer has nothing else to \
             do, and finds silent damage. On one disk it usually cannot \
             repair files: keep backups.",
            &options,
            current
        )? {
            self.config.btrfs_scrub = (i == 1).then_some(false);
        }
        Ok(())
    }

    /// Adds, changes and removes user accounts.
    fn edit_users(&mut self, screen: &mut Screen) -> Result<()> {
        loop {
            let mut options: Vec<String> = self
                .config
                .users
                .iter()
                .map(|u| user_line(u, self.credentials.has_password(&u.name)))
                .collect();
            options.push("Add a user".to_string());
            options.push("Done".to_string());
            let Some(i) = select(
                screen,
                "User accounts",
                "Choose a user to change or remove it.",
                &options,
                options.len().saturating_sub(2)
            )?
            else {
                return Ok(());
            };
            match i.cmp(&self.config.users.len()) {
                Ordering::Less => self.edit_user(screen, i)?,
                Ordering::Equal => self.add_user(screen)?,
                Ordering::Greater => return Ok(())
            }
        }
    }

    /// Changes one thing after the other of the user at `index`, or removes
    /// it. A question that is left changes nothing.
    fn edit_user(&mut self, screen: &mut Screen, index: usize) -> Result<()> {
        let mut cursor = 0;
        while let Some(mut user) = self.config.users.get(index).cloned() {
            let name = user.name.clone();
            let options =
                user_options(&user, self.credentials.has_password(&name));
            let Some(i) =
                select(screen, &format!("User {name}"), "", &options, cursor)?
            else {
                break;
            };
            cursor = i;
            match i {
                0 => {
                    if let Some(password) = new_password(
                        screen,
                        &self.distro.passwords,
                        &format!("Password for {name}"),
                        Some(&name)
                    )? {
                        self.credentials.users.insert(
                            name,
                            zoi_system::secret::hash_password(&password)?
                        );
                    }
                }
                1 => {
                    let now = user.full_name.as_deref().unwrap_or_default();
                    if let Some(full) = ask_full_name(screen, &name, now)? {
                        user.full_name =
                            Some(full).filter(|full| !full.is_empty());
                    }
                }
                2 => user.sudo = !user.sudo,
                3 => {
                    if let Some(groups) =
                        ask_groups(screen, &name, &user.groups)?
                    {
                        user.groups = groups;
                    }
                }
                4 => {
                    if let Some(keys) = Self::ask_ssh_keys(
                        screen,
                        &name,
                        &user.ssh_keys,
                        self.config.proxy.as_deref()
                    )? {
                        user.ssh_keys = keys;
                    }
                }
                5 => {
                    if confirm(screen, &format!("Remove {name}?"))? {
                        self.remove_user(&name);
                        break;
                    }
                }
                _ => break
            }
            if let Some(slot) = self.config.users.get_mut(index) {
                *slot = user;
            }
        }
        Ok(())
    }

    /// Removes the user `name`, with its password and automatic login.
    fn remove_user(&mut self, name: &str) {
        self.config.users.retain(|u| u.name != name);
        self.credentials.users.remove(name);
        if self.config.autologin.as_deref() == Some(name) {
            self.config.autologin = None;
        }
    }

    /// Asks for a new user. Nothing is added when its name or password is
    /// not given.
    fn add_user(&mut self, screen: &mut Screen) -> Result<()> {
        let Some(name) = input(
            screen,
            "User name",
            "Lowercase letters, digits, _ and -.",
            "",
            false
        )?
        else {
            return Ok(());
        };
        let name = name.trim().to_string();
        if !crate::config::valid_username(&name)
            || crate::config::system_account(&name)
        {
            return message(
                screen,
                "User name",
                &format!("'{name}' is not a user name to add.")
            );
        }
        if self.config.users.iter().any(|u| u.name == name) {
            return message(
                screen,
                "User name",
                &format!(
                    "There is a user {name} already: choose it in the list to \
                     change it."
                )
            );
        }
        let full_name = ask_full_name(screen, &name, "")?
            .filter(|full_name| !full_name.is_empty());
        let Some(password) = new_password(
            screen,
            &self.distro.passwords,
            &format!("Password for {name}"),
            Some(&name)
        )?
        else {
            return Ok(());
        };
        let sudo =
            confirm(screen, &format!("May {name} use sudo (administrator)?"))?;
        let groups = ask_groups(screen, &name, &[])?.unwrap_or_default();
        let ssh_keys = Self::ask_ssh_keys(
            screen,
            &name,
            &[],
            self.config.proxy.as_deref()
        )?
        .unwrap_or_default();
        self.credentials.users.insert(
            name.clone(),
            zoi_system::secret::hash_password(&password)?
        );
        self.config.users.push(User {
            name,
            sudo,
            shell: None,
            groups,
            full_name,
            ssh_keys
        });
        Ok(())
    }

    /// Asks for the size and compression of zram.
    fn edit_zram(&mut self, screen: &mut Screen) -> Result<()> {
        let current = self.config.zram.unwrap_or_default();
        let Some(size_gib) = ask_zram_size(
            screen,
            current.size_gib,
            crate::config::hibernation_gib(hardware::memory_kib())
        )?
        else {
            return Ok(());
        };
        let options: Vec<String> = ZramAlgorithm::ALL
            .iter()
            .map(|a| a.title().to_string())
            .collect();
        let index = ZramAlgorithm::ALL
            .iter()
            .position(|a| *a == current.algorithm)
            .unwrap_or(0);
        let algorithm =
            select(screen, "zram compression", "", &options, index)?
                .and_then(|i| ZramAlgorithm::ALL.get(i).copied())
                .unwrap_or(current.algorithm);
        let zram = Zram {
            size_gib,
            algorithm
        };
        self.config.zram = (zram != Zram::default()).then_some(zram);
        Ok(())
    }

    /// Asks where to save the configuration: a USB drive, or a directory.
    /// `None` when left.
    fn ask_where_to_save(&self, screen: &mut Screen) -> Result<Option<Place>> {
        // Without lsblk there is still the directory.
        let mut drives =
            crate::report::drives(&self.target).unwrap_or_default();
        if !drives.is_empty() {
            let mut options: Vec<String> = drives
                .iter()
                .map(|d| format!("USB drive {}", d.describe()))
                .collect();
            options.push("A directory".to_string());
            let Some(i) = select(
                screen,
                "Save configuration",
                "The live system forgets its files when it restarts; a USB \
                 drive keeps them.",
                &options,
                0
            )?
            else {
                return Ok(None);
            };
            if i < drives.len() {
                return Ok(Some(Place::Drive(drives.swap_remove(i))));
            }
        }
        let default = self.save_dir.to_string_lossy().into_owned();
        Ok(input(
            screen,
            "Save configuration",
            "The directory to save zoios-install.json and \
             zoios-credentials.json in.",
            &default,
            false
        )?
        .map(|dir| Place::Directory(PathBuf::from(dir.trim()))))
    }

    /// Asks for the SSH public keys that may log in as `name`, instead of
    /// those there `now`, fetched through `proxy` when there is one. `None`
    /// when it was left.
    fn ask_ssh_keys(
        screen: &mut Screen,
        name: &str,
        now: &[String],
        proxy: Option<&str>
    ) -> Result<Option<Vec<String>>> {
        let mut help = "To log in over SSH without the password: gh:NAME or \
                        gl:NAME (a GitHub or GitLab account's keys), a URL, a \
                        file, or a public key. Empty for none. The SSH server \
                        runs with the server profile, or with the service \
                        sshd.service."
            .to_string();
        if !now.is_empty() {
            let keys: Vec<String> =
                now.iter().map(|k| review::short_key(k)).collect();
            let _ = write!(
                help,
                " This replaces {} (Esc keeps them).",
                keys.join(", ")
            );
        }
        let mut source = String::new();
        loop {
            let Some(typed) = input(
                screen,
                &format!("SSH keys of {name}"),
                &help,
                &source,
                false
            )?
            else {
                return Ok(None);
            };
            if typed.trim().is_empty() {
                return Ok(Some(Vec::new()));
            }
            match crate::config::read_ssh_keys_through(&typed, proxy) {
                Ok(keys) => {
                    message(
                        screen,
                        "SSH keys",
                        &format!(
                            "{} may log in with:\n{}",
                            name,
                            keys.iter()
                                .map(|k| review::short_key(k))
                                .collect::<Vec<_>>()
                                .join("\n")
                        )
                    )?;
                    return Ok(Some(keys));
                }
                Err(e) => message(screen, "SSH keys", &format!("{e:#}"))?
            }
            source = typed;
        }
    }

    /// Who answers DNS queries, for the menu.
    fn dns_value(&self) -> String {
        match &self.config.network {
            Network::None => "not set up".to_string(),
            Network::Static(net) if !net.dns.is_empty() => net.dns.join(" "),
            _ => match self.config.dns_choice(self.distro) {
                Dns::Custom(servers) => servers.join(" "),
                named => named.title().to_string()
            }
        }
    }

    /// Asks for DNS servers of one's own, `own` being the ones given before,
    /// until they are right or the question is left.
    fn edit_dns(&mut self, screen: &mut Screen, own: &[String]) -> Result<()> {
        let mut text = own.join(" ");
        let mut hint = "Space-separated IP addresses. Add #NAME to ask one \
                        over TLS: 194.242.2.2#dns.mullvad.net"
            .to_string();
        while let Some(answer) =
            input(screen, "Your own DNS servers", &hint, &text, false)?
        {
            let servers = answer.split_whitespace().map(String::from).collect();
            match Dns::try_from(DnsSetting::Servers(servers)) {
                Ok(dns) => {
                    self.config.dns = Some(dns);
                    break;
                }
                Err(e) => hint = e.to_string()
            }
            text = answer;
        }
        Ok(())
    }

    /// Asks for a folder of drivers and loads them.
    fn edit_drivers(&mut self, screen: &mut Screen) -> Result<()> {
        let mut text = self
            .config
            .drivers
            .clone()
            .or_else(crate::drivers::detect)
            .unwrap_or_default();
        let mut help = crate::drivers::HELP.to_string();
        loop {
            let Some(typed) =
                input(screen, "Extra drivers", &help, &text, false)?
            else {
                return Ok(());
            };
            text = typed.trim().to_string();
            if text.is_empty() {
                self.config.drivers = None;
                return Ok(());
            }
            let loaded = if crate::offline::valid_spec(&text) {
                crate::drivers::load_quietly(&text)
            } else {
                Err(anyhow!("'{text}' names no folder"))
            };
            match loaded {
                Ok(()) => {
                    self.config.drivers = Some(text);
                    return Ok(());
                }
                Err(e) => {
                    help = format!("{e:#}. {}", crate::drivers::HELP);
                }
            }
        }
    }

    /// Asks for disks on the network and attaches them.
    fn edit_network_disks(&mut self, screen: &mut Screen) -> Result<()> {
        let title = "Network disks";
        let mut text = crate::netdisk::text(&self.config.network_disks);
        let mut help = crate::netdisk::HELP.to_string();
        loop {
            let Some(answer) = input(screen, title, &help, &text, false)?
            else {
                return Ok(());
            };
            text = answer;
            let disks = match crate::netdisk::parse(&text) {
                Ok(disks) => disks,
                Err(e) => {
                    help = format!("{e}. {}", crate::netdisk::HELP);
                    continue;
                }
            };
            let password = if disks.iter().any(|d| d.user.is_some()) {
                let Some(password) =
                    input(screen, title, "The disks' password.", "", true)?
                else {
                    return Ok(());
                };
                Some(password)
            } else {
                None
            };
            let done =
                match crate::netdisk::problem(&disks, password.as_deref()) {
                    Some(problem) => Err(anyhow!(problem)),
                    None => crate::netdisk::attach_quietly(
                        &disks,
                        self.config.iscsi_initiator.as_deref(),
                        password.as_deref()
                    )
                };
            if let Err(e) = done {
                help = format!("{e:#}. {}", crate::netdisk::HELP);
                continue;
            }
            self.config.network_disks = disks;
            self.credentials.network_disk_password = password;
            return Ok(());
        }
    }

    /// Asks for the domain to join, and who may add computers to it.
    fn edit_domain(&mut self, screen: &mut Screen) -> Result<()> {
        let old = self.config.domain.clone().unwrap_or_default();
        let title = "Join a domain";
        let Some(name) = input(
            screen,
            title,
            "The Active Directory domain's full name: ad.example.org. Empty \
             for none.",
            &old.name,
            false
        )?
        else {
            return Ok(());
        };
        if name.trim().is_empty() {
            self.config.domain = None;
            self.credentials.domain_password = None;
            return Ok(());
        }
        let Some(user) = input(
            screen,
            title,
            "An account that may add computers to it.",
            if old.user.is_empty() {
                "Administrator"
            } else {
                &old.user
            },
            false
        )?
        else {
            return Ok(());
        };
        let Some(password) = input(
            screen,
            title,
            "Its password. It is used once and not kept.",
            "",
            true
        )?
        else {
            return Ok(());
        };
        let computer_ou = input(
            screen,
            title,
            "Where the computer's account goes (OU=Laptops,DC=ad,...). Empty \
             for the domain's default.",
            old.computer_ou.as_deref().unwrap_or_default(),
            false
        )?
        .map(|ou| ou.trim().to_string())
        .filter(|ou| !ou.is_empty());
        self.config.domain = Some(crate::domain::Domain {
            name: name.trim().to_string(),
            user: user.trim().to_string(),
            computer_ou
        });
        self.credentials.domain_password = Some(password);
        Ok(())
    }

    /// Asks whether SSH is only reached through Tailscale, and how the
    /// computer joins that network.
    fn edit_tailscale(&mut self, screen: &mut Screen) -> Result<()> {
        use crate::tailscale::{HELP, KEY_HELP, SERVER_HELP, key_problem};

        let title = "Reach this server only through Tailscale";
        let options = [
            "No: SSH answers every network".to_string(),
            "Yes: SSH answers through Tailscale only".to_string()
        ];
        let current = usize::from(self.config.tailscale.is_some());
        match select(screen, title, HELP, &options, current)? {
            Some(1) => {}
            Some(_) => {
                self.config.tailscale = None;
                self.credentials.tailscale_key = None;
                return Ok(());
            }
            None => return Ok(())
        }
        let mut server = self
            .config
            .tailscale
            .as_ref()
            .and_then(|t| t.login_server.clone())
            .unwrap_or_default();
        let mut help = SERVER_HELP.to_string();
        loop {
            let Some(typed) = input(screen, title, &help, &server, false)?
            else {
                return Ok(());
            };
            server = typed.trim().to_string();
            match zoi_system::tailscale::login_server_problem(&server) {
                Some(problem) if !server.is_empty() => help = problem,
                _ => break
            }
        }
        let old = self.credentials.tailscale_key.clone().unwrap_or_default();
        let mut help = KEY_HELP;
        let key = loop {
            let Some(typed) = input(screen, title, help, &old, true)? else {
                return Ok(());
            };
            let typed = typed.trim().to_string();
            match key_problem(&typed) {
                Some(problem) if !typed.is_empty() => help = problem,
                _ => break typed
            }
        };
        self.config.tailscale = Some(zoi_system::config::TailscaleConfig {
            ssh_only: true,
            login_server: (!server.is_empty()).then_some(server)
        });
        self.credentials.tailscale_key = (!key.is_empty()).then_some(key);
        Ok(())
    }

    /// Asks for a fixed network configuration.
    fn edit_static(&mut self, screen: &mut Screen) -> Result<()> {
        let interfaces = hardware::interfaces();
        let interface = if interfaces.is_empty() {
            match input(screen, "Interface", "", "", false)? {
                Some(i) => i,
                None => return Ok(())
            }
        } else {
            match select(screen, "Interface", "", &interfaces, 0)?
                .and_then(|i| interfaces.get(i))
            {
                Some(i) => i.clone(),
                None => return Ok(())
            }
        };
        let Some(address) = input(
            screen,
            "Address",
            "With its prefix length: 192.168.1.15/24",
            "",
            false
        )?
        else {
            return Ok(());
        };
        let gateway = input(screen, "Gateway", "Empty for none.", "", false)?
            .filter(|g| !g.trim().is_empty());
        let dns = input(screen, "DNS servers", "Space-separated.", "", false)?
            .unwrap_or_default();
        self.config.network = Network::Static(StaticNetwork {
            interface,
            address: address.trim().to_string(),
            gateway: gateway.map(|g| g.trim().to_string()),
            dns: dns.split_whitespace().map(String::from).collect()
        });
        Ok(())
    }

    /// Runs the main menu until Install or Abort.
    fn run(&mut self, screen: &mut Screen) -> Result<Outcome> {
        let mut state = ListState::default();
        state.select(Some(0));
        loop {
            let items = self.items();
            let lines: Vec<(String, String)> =
                items.iter().map(|i| self.line(*i)).collect();
            let problems =
                self.config
                    .problems(self.credentials, self.distro, self.uefi);
            let title = format!(" {} installer ", self.distro.name);
            screen.terminal.draw(|f| {
                let status = if problems.is_empty() {
                    "Ready to install. Enter to change a choice, Install to \
                     start."
                        .to_string()
                } else {
                    format!("Still to do: {}", problems.join("; "))
                };
                let rows = Layout::default()
                    .direction(Direction::Vertical)
                    .constraints([
                        Constraint::Min(5),
                        Constraint::Length(box_height(
                            &status,
                            f.area().width,
                            4
                        ))
                    ])
                    .split(f.area());
                let width =
                    lines.iter().map(|(l, _)| l.len()).max().unwrap_or(0) + 2;
                let list_items: Vec<ListItem> = lines
                    .iter()
                    .map(|(label, value)| {
                        ListItem::new(Line::from(vec![
                            Span::styled(
                                format!("{label:<width$}"),
                                Style::default().add_modifier(Modifier::BOLD)
                            ),
                            Span::styled(
                                value.clone(),
                                Style::default().fg(Color::Yellow)
                            ),
                        ]))
                    })
                    .collect();
                let list = List::new(list_items)
                    .block(
                        Block::default()
                            .borders(Borders::ALL)
                            .title(title.clone())
                    )
                    .highlight_style(
                        Style::default().fg(Color::Black).bg(Color::Cyan)
                    )
                    .highlight_symbol("> ");
                if let Some(area) = rows.first() {
                    f.render_stateful_widget(list, *area, &mut state);
                }
                if let Some(area) = rows.get(1) {
                    f.render_widget(
                        Paragraph::new(status)
                            .wrap(Wrap { trim: true })
                            .block(Block::default().borders(Borders::ALL)),
                        *area
                    );
                }
            })?;
            let key = next_key()?;
            if is_interrupt(&key) {
                return Ok(Outcome::Abort);
            }
            match key.code {
                KeyCode::Down | KeyCode::Char('j') => {
                    let next = state.selected().map_or(0, |s| s + 1);
                    if next < items.len() {
                        state.select(Some(next));
                    }
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    state.select(Some(
                        state.selected().unwrap_or(0).saturating_sub(1)
                    ));
                }
                KeyCode::Enter => {
                    if let Some(item) =
                        state.selected().and_then(|s| items.get(s)).copied()
                        && let Some(outcome) = self.edit(screen, item)?
                    {
                        return Ok(outcome);
                    }
                }
                KeyCode::Esc | KeyCode::Char('q')
                    if confirm(screen, "Leave without installing?")? =>
                {
                    return Ok(Outcome::Abort);
                }
                _ => {}
            }
        }
    }
}

/// Runs the guided installer, filling in `config` and `credentials` for an
/// installation into `target` with the program `zoi`. `place` is what the
/// packages to install are looked at from.
///
/// # Errors
///
/// Returns an error if the terminal cannot be used.
pub fn guided(
    distro: &Distro,
    config: &mut InstallConfig,
    credentials: &mut Credentials,
    uefi: bool,
    advanced: bool,
    save_dir: PathBuf,
    target: PathBuf,
    zoi: String,
    place: Vantage
) -> Result<Outcome> {
    // Drivers loaded from a stick are not a configuration.
    let loaded = *config
        != InstallConfig {
            drivers: config.drivers.clone(),
            ..InstallConfig::defaults(distro)
        };
    let bootloader_chosen = config.bootloader.is_some();
    let mut screen = Screen::open()?;
    let status = hardware::live_status();
    let package_set =
        !status.online && !crate::offline::detect(&target).is_empty();
    let checks = crate::requirements::checks(&crate::requirements::Found::new(
        hardware::memory_kib(),
        &disk::list_disks().unwrap_or_default(),
        status,
        package_set
    ));
    if !crate::requirements::met(&checks) {
        message(
            &mut screen,
            "Before installing",
            &crate::requirements::unmet_text(&checks)
        )?;
    }
    let mut guided = Guided {
        distro,
        config,
        credentials,
        uefi,
        advanced,
        save_dir,
        target,
        zoi,
        place,
        bootloader_chosen,
        keymap_chosen: loaded,
        timezone_chosen: loaded || distro.defaults.timezone != "UTC",
        profile_chosen: loaded
    };
    // A configuration may have what the simple installation lacks.
    if !loaded && !advanced {
        if let Some(outcome) = guided.run_simple(&mut screen)? {
            return Ok(outcome);
        }
        guided.advanced = true;
    }
    guided.run(&mut screen)
}

/// Shows `text` on a screen of its own until a key is pressed.
///
/// # Errors
///
/// Returns an error if the terminal cannot be used.
pub fn tell(title: &str, text: &str) -> Result<()> {
    message(&mut Screen::open()?, title, text)
}

/// Asks a yes or no question on a screen of its own.
///
/// # Errors
///
/// Returns an error if the terminal cannot be used.
pub fn ask(question: &str) -> Result<bool> {
    confirm(&mut Screen::open()?, question)
}

/// Asks for a secret (shown as `*`) on a screen of its own; `None` on Esc.
///
/// # Errors
///
/// Returns an error if the terminal cannot be used.
pub fn ask_secret(title: &str, help: &str) -> Result<Option<String>> {
    let mut screen = Screen::open()?;
    input(&mut screen, title, help, "", true)
}

/// What to do once the system is installed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AfterInstall {
    /// Unmount the new system and restart into it.
    Reboot,
    /// Unmount the new system and power off.
    PowerOff,
    /// Open a shell inside the new system, then ask again.
    Chroot,
    /// Leave the installer, the new system still mounted.
    Exit
}

/// Shows the recovery key `key`, with its QR code beside it, until the user
/// says it is kept somewhere.
///
/// # Errors
///
/// Returns an error if the terminal cannot be used.
pub fn show_recovery_key(key: &str) -> Result<()> {
    let mut screen = Screen::open()?;
    let code = crate::recovery::qr(key)
        .map(|rows| crate::recovery::qr_text(&rows))
        .unwrap_or_default();
    let width = code.lines().next().map_or(0, |l| l.chars().count());
    let text = format!(
        "{}\n\nThis opens the encrypted disk when the passphrase is forgotten \
         or another key stops working.\n\nWrite it down, dashes included, or \
         scan the code, and keep it away from this computer. It is not shown \
         again.\n\nPress Enter when you have it.",
        crate::recovery::in_lines(key).join("-\n")
    );
    loop {
        screen.terminal.draw(|f| {
            let block = Block::default()
                .borders(Borders::ALL)
                .title("Your recovery key");
            let inner = block.inner(f.area());
            f.render_widget(block, f.area());
            let columns = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([
                    Constraint::Min(36),
                    Constraint::Length(u16::try_from(width).unwrap_or(0))
                ])
                .split(inner);
            if let Some(area) = columns.first() {
                f.render_widget(
                    Paragraph::new(text.as_str()).wrap(Wrap { trim: true }),
                    *area
                );
            }
            if let Some(area) = columns.get(1) {
                // White on black whatever the terminal's colours: scanners
                // need the light modules light.
                f.render_widget(
                    Paragraph::new(code.as_str()).style(
                        Style::default().fg(Color::White).bg(Color::Black)
                    ),
                    *area
                );
            }
        })?;
        if next_key()?.code == KeyCode::Enter
            && confirm(&mut screen, "Have you kept the recovery key?")?
        {
            return Ok(());
        }
    }
}

/// Says that the installation stopped with `error`, and offers to save its
/// log (at `log`) to a USB drive, but not one used for the installation
/// into `target`, and to try again: whether that was chosen.
///
/// # Errors
///
/// Returns an error if the terminal cannot be used.
pub fn installation_stopped(
    error: &str,
    log: &Path,
    target: &Path
) -> Result<bool> {
    let mut screen = Screen::open()?;
    loop {
        let drives = crate::report::drives(target).unwrap_or_default();
        let mut options: Vec<String> = drives
            .iter()
            .map(|d| format!("Save the log to {}", d.describe()))
            .collect();
        options.push(
            "Close the disks and go back to the menu, keeping the answers"
                .to_string()
        );
        options.push("Look for USB drives again".to_string());
        options.push("Leave the installer".to_string());
        let help = format!(
            "{error}\n\nThe live system forgets the log when it restarts.{}",
            if drives.is_empty() {
                " To keep it, plug in a USB drive that is not the live medium."
            } else {
                ""
            }
        );
        let Some(picked) = select(
            &mut screen,
            "The installation stopped",
            &help,
            &options,
            0
        )?
        else {
            return Ok(false);
        };
        let Some(drive) = drives.get(picked) else {
            match picked - drives.len() {
                0 => return Ok(true),
                1 => continue,
                _ => return Ok(false)
            }
        };
        let report = crate::report::text(log, error, &[]);
        match crate::report::save(drive, &report) {
            Ok(name) => {
                message(
                    &mut screen,
                    "The log is saved",
                    &format!(
                        "It is {name} on {}. You can unplug the drive.",
                        drive.describe()
                    )
                )?;
            }
            Err(e) => {
                message(
                    &mut screen,
                    "The log is not saved",
                    &format!("{e:#}")
                )?;
            }
        }
    }
}

/// Asks what to do after installing `distro_name`, as archinstall does, and
/// shows the `warnings` of the installation.
///
/// # Errors
///
/// Returns an error if the terminal cannot be used.
pub fn after_install(
    distro_name: &str,
    warnings: &[String]
) -> Result<AfterInstall> {
    let mut screen = Screen::open()?;
    let choices = [
        (
            AfterInstall::Reboot,
            "Reboot into the new system".to_string()
        ),
        (AfterInstall::PowerOff, "Power off".to_string()),
        (
            AfterInstall::Chroot,
            "Open a shell in the new system (chroot), to change anything first"
                .to_string()
        ),
        (
            AfterInstall::Exit,
            "Exit to the live system (the new system stays mounted)"
                .to_string()
        )
    ];
    let options: Vec<String> = choices.iter().map(|(_, l)| l.clone()).collect();
    let help: Vec<String> =
        warnings.iter().map(|w| format!("Warning: {w}")).collect();
    let picked = select(
        &mut screen,
        &format!("{distro_name} is installed"),
        &help.join("\n"),
        &options,
        0
    )?;
    Ok(picked
        .and_then(|i| choices.get(i))
        .map_or(AfterInstall::Exit, |(choice, _)| *choice))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The boxes under the lists grow with their text.
    #[test]
    fn a_box_is_as_high_as_its_wrapped_text() {
        assert_eq!(box_height("short", 80, 3), 3);
        assert_eq!(box_height("short", 80, 4), 4);
        // Ten columns inside the borders.
        assert_eq!(box_height("aaaa bbbbb", 12, 3), 3);
        assert_eq!(box_height("aaaa bbbbbb", 12, 3), 4);
        assert_eq!(box_height("one\n> two", 12, 3), 4);
        assert_eq!(box_height("aaaaaaaaaaaaaaa", 12, 3), 4);
    }

    /// The editor shows what each user has.
    #[test]
    fn a_users_lines_say_what_is_set() {
        let mut user = User {
            name: "ada".to_string(),
            sudo: false,
            shell: None,
            groups: Vec::new(),
            full_name: None,
            ssh_keys: Vec::new()
        };
        assert_eq!(user_line(&user, false), "ada, no password");
        let text = user_options(&user, false).join("\n");
        for line in [
            "Password: none",
            "Full name: none",
            "May use sudo (administrator): no",
            "Other groups: none",
            "SSH keys: none"
        ] {
            assert!(text.contains(line), "{line}\n{text}");
        }
        user.sudo = true;
        user.groups = vec!["video".to_string(), "docker".to_string()];
        user.full_name = Some("Ada Lovelace".to_string());
        assert_eq!(user_line(&user, true), "ada (sudo)");
        let text = user_options(&user, true).join("\n");
        for line in [
            "Password: set",
            "Full name: Ada Lovelace",
            "May use sudo (administrator): yes",
            "Other groups: video docker"
        ] {
            assert!(text.contains(line), "{line}\n{text}");
        }
    }

    #[test]
    fn a_word_that_is_no_group_name_is_named() {
        assert_eq!(
            parse_groups(" video  docker "),
            Ok(vec!["video".to_string(), "docker".to_string()])
        );
        assert_eq!(parse_groups(""), Ok(Vec::new()));
        assert_eq!(parse_groups("video Audio:"), Err("Audio:".to_string()));
    }

    /// Long lines of the review go on below, indented under their start.
    #[test]
    fn the_reviews_long_lines_are_wrapped() {
        assert_eq!(wrap_indented("Disk\n  a  b", 10), "Disk\n  a  b");
        assert_eq!(
            wrap_indented("  one two three", 11),
            "  one two\n      three"
        );
        assert_eq!(wrap_indented("  abcdefgh", 5), "  abcdefgh");
    }

    /// Some zones are two folders deep, and only go by their whole path.
    #[test]
    fn every_time_zone_listed_is_there() {
        let root = tempfile::tempdir().expect("tempdir");
        for zone in [
            "America/Argentina/Buenos_Aires",
            "America/Argentina/Salta",
            "America/New_York",
            "Europe/Berlin",
            "Etc/GMT+1",
            "posix/Europe/Berlin"
        ] {
            let path = root.path().join(zone);
            let folder = path.parent().expect("a folder");
            std::fs::create_dir_all(folder).expect("folder");
            std::fs::write(path, "").expect("zone");
        }
        let zones = timezones_in(root.path());
        assert_eq!(
            zones,
            [
                "America/Argentina/Buenos_Aires",
                "America/Argentina/Salta",
                "America/New_York",
                "Europe/Berlin",
                "UTC"
            ]
        );
        let table = "AR\t-3436-05827\tAmerica/Argentina/Buenos_Aires\n";
        assert_eq!(
            crate::guess::time_zone("es_AR.UTF-8", table, &zones).as_deref(),
            Some("America/Argentina/Buenos_Aires")
        );
    }

    #[test]
    fn locales_without_utf_8_in_their_name_are_offered() {
        let list = "en_US.UTF-8 UTF-8\nen_US ISO-8859-1\nhi_IN \
                    UTF-8\nsr_RS@latin UTF-8\n\n";
        assert_eq!(utf8_locales(list), ["en_US.UTF-8", "hi_IN", "sr_RS@latin"]);
    }

    /// A whole disk, `encrypt`ed or not.
    fn whole_disk(encrypt: bool) -> DiskConfig {
        DiskConfig::WholeDisk(WholeDisk {
            device: "/dev/vda".to_string(),
            filesystem: Filesystem::Ext4,
            separate_home: false,
            root_size_gib: 40,
            encrypt,
            compress: true,
            lvm: false,
            lvm_thin: false,
            opal: None,
            unlock: Unlock::Passphrase,
            raid: None,
            raid_disks: Vec::new(),
            home_disk: None,
            shrink: None
        })
    }

    /// The bootloader the guided installer has for `config` (with one
    /// `chosen` by the user or not) after the profile changed to `profile`.
    fn after_profile(
        distro: &Distro,
        config: &mut InstallConfig,
        uefi: bool,
        chosen: bool,
        profile: &str
    ) -> Option<Bootloader> {
        let mut credentials = Credentials::default();
        let mut guided = Guided {
            distro,
            config,
            credentials: &mut credentials,
            uefi,
            advanced: false,
            save_dir: PathBuf::new(),
            target: PathBuf::new(),
            zoi: "zoi".to_string(),
            place: Vantage::DryRun,
            bootloader_chosen: chosen,
            keymap_chosen: false,
            timezone_chosen: false,
            profile_chosen: false
        };
        // The disk was chosen first: its default is set.
        guided.default_bootloader();
        guided.config.profile = profile.to_string();
        guided.refresh_bootloader();
        guided.config.bootloader.as_ref().map(|b| b.kind)
    }

    /// Going from a whole disk to partitions made by hand, and back.
    #[test]
    fn encryption_is_kept_when_the_disk_is_set_up_another_way() {
        let distro = Distro::example();
        let mut config = InstallConfig::defaults(&distro);
        let details = crate::beside::DiskDetails {
            table: crate::beside::parse_sfdisk(
                r#"{"partitiontable": {"label": "gpt", "device": "/dev/vda",
                "firstlba": 2048, "lastlba": 209715166, "sectorsize": 512,
                "partitions": [
                  {"node": "/dev/vda1", "start": 2048, "size": 2097152,
                   "type": "C12A7328-F81F-11D2-BA4B-00A0C93EC93B"}]}}"#
            )
            .expect("table"),
            filesystems: Vec::new(),
            esp_free: 0,
            esp_files: Vec::new()
        };
        let uses = |config: &InstallConfig, old| {
            first_uses(config, &details, Bootloader::SystemdBoot, old)
        };
        assert!(!uses(&config, None).encrypt);
        config.disk = Some(whole_disk(true));
        if let Some(d) = config.disk.as_mut().and_then(DiskConfig::layout_mut) {
            d.unlock = Unlock::Tpm2;
        }
        let layout = uses(&config, None);
        assert!(layout.encrypt);
        assert_eq!(layout.unlock, Unlock::Tpm2);
        assert_eq!(uses(&config, Some(&layout)), layout);
        config.disk = Some(DiskConfig::Manual(layout));
        assert!(config.encrypts());
        assert_eq!(config.unlock(), Unlock::Tpm2);
    }

    #[test]
    fn a_profile_chosen_after_the_disk_sets_its_bootloader() {
        let distro = Distro::example();
        for (profile, uefi, encrypt, expected) in [
            ("plasma", true, false, Bootloader::Limine),
            ("plasma", false, false, Bootloader::Limine),
            ("gnome", true, true, Bootloader::Limine),
            ("gnome", false, true, Bootloader::Limine),
            ("minimal", true, false, Bootloader::SystemdBoot),
            ("minimal", false, false, Bootloader::Grub),
            ("server", true, false, Bootloader::SystemdBoot),
            ("server", false, false, Bootloader::Grub)
        ] {
            let mut config = InstallConfig::defaults(&distro);
            config.disk = Some(whole_disk(encrypt));
            // From a desktop back to another profile too.
            config.profile = "gnome".to_string();
            assert_eq!(
                after_profile(&distro, &mut config, uefi, false, profile),
                Some(expected),
                "{profile} {uefi} {encrypt}"
            );
        }
    }

    #[test]
    fn a_chosen_bootloader_is_kept() {
        let distro = Distro::example();
        let mut config = InstallConfig::defaults(&distro);
        config.disk = Some(whole_disk(false));
        config.bootloader = Some(BootloaderConfig {
            kind: Bootloader::SystemdBoot,
            removable: false,
            timeout: Some(5),
            uki: true
        });
        assert_eq!(
            after_profile(&distro, &mut config, true, true, "gnome"),
            Some(Bootloader::SystemdBoot)
        );
        assert!(config.bootloader.as_ref().is_some_and(|b| b.uki));
        // A layout made by hand keeps the bootloader it was checked for.
        let mut manual = InstallConfig::defaults(&distro);
        manual.disk = Some(DiskConfig::Manual(crate::config::ManualLayout {
            device: "/dev/vda".to_string(),
            partitions: Vec::new(),
            encrypt: false,
            unlock: Unlock::Passphrase,
            compress: true,
            keep_home: false
        }));
        manual.bootloader = config.bootloader.clone();
        assert_eq!(
            after_profile(&distro, &mut manual, true, false, "plasma"),
            Some(Bootloader::SystemdBoot)
        );
    }
}
