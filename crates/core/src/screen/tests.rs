//! The live lines on an emulated terminal.

use std::collections::HashMap;
use std::num::NonZeroU16;
use std::sync::atomic::AtomicUsize;

use super::*;

/// A terminal that keeps what is written to it.
struct Emulator {
    /// What it shows, with all that was scrolled out of it.
    parser: vt100::Parser,
    /// The size it says it has.
    size: Size,
    /// How often live lines were drawn.
    drawings: usize
}

/// The same terminal, for the screen and for a test.
#[derive(Clone)]
struct Shared(Arc<Mutex<Emulator>>);

/// One row of a terminal.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Line {
    /// Its text, without the spaces at the end.
    text: String,
    /// Whether it goes on in the next row.
    wrapped: bool
}

impl Shared {
    /// An empty one with `columns` and `rows`.
    fn new(columns: u16, rows: u16) -> Self {
        Self(Arc::new(Mutex::new(Emulator {
            parser: vt100::Parser::new(
                NonZeroU16::new(rows).expect("rows"),
                NonZeroU16::new(columns).expect("columns"),
                100_000
            ),
            size: Size { columns, rows },
            drawings: 0
        })))
    }

    /// Shows `text`, as the terminal's driver passes it on.
    fn write(&self, text: &str) {
        let text = text.replace('\n', "\r\n");
        lock(&self.0).parser.process(text.as_bytes());
    }

    /// All rows: those that were scrolled out, and those in it.
    fn rows(&self) -> Vec<Line> {
        let mut emulator = lock(&self.0);
        let (height, width) = emulator.parser.screen().size();
        let (height, width) = (height.get(), width.get());
        let screen = emulator.parser.screen_mut();
        screen.set_scrollback(usize::MAX);
        let mut all = Vec::new();
        for above in (0..=screen.scrollback()).rev() {
            screen.set_scrollback(above);
            // Above the screen, one row at a time.
            let count = if above == 0 { height } else { 1 };
            for (row, text) in
                (0..count).zip(screen.rows(0, width).collect::<Vec<_>>())
            {
                all.push(Line {
                    text: text.trim_end().to_string(),
                    wrapped: screen.row_wrapped(row)
                });
            }
        }
        while all.last().is_some_and(|line| line.text.is_empty()) {
            all.pop();
        }
        all
    }

    /// Where the cursor is: its row in the terminal, and its column.
    fn cursor(&self) -> (u16, u16) {
        lock(&self.0).parser.screen().cursor_position()
    }

    /// The rows in the terminal that begin with a spinner.
    fn live_rows(&self) -> Vec<u16> {
        let emulator = lock(&self.0);
        let screen = emulator.parser.screen();
        let (_, width) = screen.size();
        (0..)
            .zip(screen.rows(0, width.get()))
            .filter(|(_, text)| is_live(text))
            .map(|(row, _)| row)
            .collect()
    }
}

impl Terminal for Shared {
    fn size(&self) -> Size {
        lock(&self.0).size
    }

    fn draw(&mut self, text: &str, shown: bool) {
        self.write(text);
        if shown {
            lock(&self.0).drawings += 1;
        }
    }

    fn print(&mut self, _stream: Stream, text: &str) {
        self.write(text);
    }
}

/// Whether `row` is a live line.
fn is_live(row: &str) -> bool {
    SPINNER.iter().any(|spinner| row.starts_with(spinner))
}

/// A screen on a new terminal of that size.
fn screen(columns: u16, rows: u16) -> (Screen, Shared) {
    let terminal = Shared::new(columns, rows);
    (Screen::new(Box::new(terminal.clone()), false), terminal)
}

/// Packages of which `total` are installed, on `screen`.
fn packages(screen: &Screen, total: u64) -> Live {
    let stage = Stage::Download;
    Live::on(Some(screen.clone()), stage.label(), Some(stage), total)
}

/// Draws now, however short ago that was, and checks that there is exactly
/// one live line, which the cursor is at the beginning of. (Not while somebody
/// else has the terminal.)
fn draw_and_check(screen: &Screen, terminal: &Shared) {
    let mut state = lock(&screen.0.state);
    state.draw(Instant::now());
    if state.holder.is_none() {
        let (row, column) = terminal.cursor();
        assert_eq!(column, 0);
        assert_eq!(terminal.live_rows(), [row]);
    }
}

/// Prints `line` like `eprintln!`.
fn note(screen: &Screen, line: &str) {
    screen.print(Stream::Err, format!("{line}\n"));
}

/// Works on `count` packages in parallel on a terminal of that size, with
/// warnings and the output of programs in between, and checks every row that is
/// left.
fn many_packages(columns: u16, rows: u16, count: usize) {
    let (screen, terminal) = screen(columns, rows);
    let phase = packages(&screen, count as u64);
    let expected: Mutex<HashMap<String, usize>> = Mutex::default();
    let expect = |line: &str| {
        *lock(&expected).entry(line.to_string()).or_default() += 1;
    };
    let in_parallel = |work: &(dyn Fn(usize) + Sync)| {
        let next = AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    loop {
                        let index = next.fetch_add(1, Ordering::SeqCst);
                        if index >= count {
                            return;
                        }
                        work(index);
                    }
                });
            }
        });
    };

    in_parallel(&|index| {
        let step = phase.step(&format!("пакет-包-{index}:main"));
        step.count_bytes(true);
        step.set_length(9_000_000);
        step.set_row(true);
        for part in 1..=3 {
            step.set_position(part * 3_000_000);
            draw_and_check(&screen, &terminal);
        }
        if index % 7 == 0 {
            let line = format!(
                "Warning: {index:03} nobody signed the archive of this \
                 package, and that takes more than one row where it is narrow"
            );
            expect(&line);
            note(&screen, &line);
        }
        phase.passed(Stage::Download);
    });
    phase.enter(Stage::Check);
    draw_and_check(&screen, &terminal);
    let before = kept(&terminal);

    phase.enter(Stage::Install);
    in_parallel(&|index| {
        let _step = phase.step(&format!("package-{index}"));
        draw_and_check(&screen, &terminal);
        if index % 5 == 0 {
            let line = format!("installed {index:03} é");
            expect(&line);
            screen.print(Stream::Out, format!("{line}\n"));
        }
        if index % 10 == 0 {
            // A hook that writes to the terminal itself.
            let line = format!("hook {index:03}");
            let end = if index % 50 == 0 { " no end" } else { "\n" };
            expect(format!("{line}{end}").trim_end());
            screen.suspend(|| {
                assert_eq!(
                    terminal.live_rows(),
                    Vec::<u16>::new(),
                    "it is in the way"
                );
                terminal.write(&line);
                std::thread::yield_now();
                terminal.write(end);
            });
        }
        phase.passed(Stage::Install);
    });
    draw_and_check(&screen, &terminal);
    let after = kept(&terminal);
    assert_eq!(after.get(..before.len()), Some(before.as_slice()));

    drop(phase);
    assert_eq!(terminal.live_rows(), Vec::<u16>::new());
    let rows = terminal.rows();
    assert_eq!(rows, after, "the end changes nothing above");
    // It is where the next line begins.
    assert_eq!(terminal.cursor().1, 0);

    let mut lines: HashMap<String, usize> = HashMap::new();
    let mut line = String::new();
    for row in rows {
        line.push_str(&row.text);
        // The end of a line without a line break is found by going on in the
        // next row.
        if !row.wrapped || row.text.ends_with(" no end") {
            assert!(
                !row.wrapped || line.len() < usize::from(columns),
                "{line}"
            );
            *lines.entry(std::mem::take(&mut line)).or_default() += 1;
        } else if row.text.len() < usize::from(columns) {
            // The space the row ended with.
            line.push(' ');
        }
    }
    assert_eq!(lines, *lock(&expected));
}

/// The rows above the live lines.
fn kept(terminal: &Shared) -> Vec<Line> {
    terminal
        .rows()
        .into_iter()
        .take_while(|line| !is_live(&line.text))
        .collect()
}

#[test]
fn many_packages_in_a_wide_terminal() {
    many_packages(149, 30, 320);
}

#[test]
fn many_packages_in_a_usual_terminal() {
    many_packages(80, 24, 320);
}

#[test]
fn many_packages_in_a_small_terminal() {
    many_packages(40, 10, 320);
}

/// The text of the live lines on `terminal`.
fn shown(terminal: &Shared) -> Vec<String> {
    terminal
        .rows()
        .into_iter()
        .map(|line| line.text)
        .skip_while(|text| !is_live(text))
        .collect()
}

#[test]
fn it_says_what_is_done() {
    let (screen, terminal) = screen(80, 24);
    let live = packages(&screen, 4);
    let step = live.step("libxcb:main");
    step.count_bytes(true);
    step.set_length(4 * 1024 * 1024);
    step.set_position(1024 * 1024);
    step.set_row(true);
    live.passed(Stage::Download);
    draw_and_check(&screen, &terminal);
    let rows = shown(&terminal);
    let [all, download] = rows.as_slice() else {
        panic!("{rows:?}");
    };
    assert!(
        all.ends_with(" Downloading [#####---------------] 1/4"),
        "{all}"
    );
    assert!(
        download.starts_with("  libxcb:main ")
            && download.ends_with(" [#####---------------] 1.00 MiB/4.00 MiB"),
        "{download}"
    );
    drop(step);

    live.enter(Stage::Check);
    draw_and_check(&screen, &terminal);
    let rows = shown(&terminal);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert!(rows.iter().all(|row| row.ends_with(" Checking 4 packages")));

    // Late, as downloads and installs can overlap.
    live.enter(Stage::Install);
    live.passed(Stage::Download);
    live.enter(Stage::Download);
    let step = live.step("libxcb:main");
    step.set_message("post-install hook");
    draw_and_check(&screen, &terminal);
    let rows = shown(&terminal);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert!(
        rows.iter().all(|row| row.ends_with(
            " Installing [--------------------] 0/4 libxcb:main: post-install \
             hook"
        )),
        "{rows:?}"
    );
}

#[test]
fn a_single_download_needs_one_row() {
    let (screen, terminal) = screen(80, 24);
    let live = Live::on(Some(screen.clone()), "Downloading", None, 0);
    let step = live.step("zoi.tar.zst");
    step.count_bytes(true);
    step.set_length(2048);
    step.set_position(1024);
    step.set_row(true);
    draw_and_check(&screen, &terminal);
    let rows = shown(&terminal);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert!(
        rows.iter().all(|row| row.ends_with(
            " Downloading [##########----------] 1.00 KiB/2.00 KiB zoi.tar.zst"
        )),
        "{rows:?}"
    );
}

#[test]
fn the_rows_fit_every_terminal() {
    let screen = Screen::new(Box::new(Shared::new(80, 24)), false);
    let live = packages(&screen, 5000);
    let steps: Vec<Step> = (0..12)
        .map(|index| {
            let step = live
                .step(&format!("a-long-包裹-\x1b[31mname\x1b[2J\r\n-{index}"));
            step.set_message("waiting, 再試行 in 3 seconds");
            step.count_bytes(true);
            step.set_length(u64::MAX);
            step.set_position(u64::MAX / 2);
            step.set_row(true);
            step
        })
        .collect();
    let mut state = lock(&screen.0.state);
    let phase = state.phases.last_mut().expect("the packages");
    for width in 1..200 {
        for rows in 1..40 {
            let size = Size {
                columns: width,
                rows
            };
            let drawn = phase.rows(size, 3);
            assert!(drawn.len() <= 1 + usize::from(rows / 3), "{size:?}");
            for row in drawn {
                let row = clean(&row);
                let most = usize::from(width).saturating_sub(1).max(1);
                assert!(columns(&row) <= most, "{size:?}: {row:?}");
            }
        }
    }
    drop(state);
    drop(steps);
}

#[test]
fn resizing_leaves_one_live_line() {
    let (screen, terminal) = screen(149, 30);
    let live = packages(&screen, 20);
    let step = live.step("a-package-with-a-long-name-that-fills-the-row");
    step.set_message("and says a lot about what is done to it now");
    for (index, columns) in [149, 40, 80, 20, 149].into_iter().enumerate() {
        {
            let mut emulator = lock(&terminal.0);
            emulator.size.columns = columns;
            emulator.parser.screen_mut().set_size(
                NonZeroU16::new(30).expect("rows"),
                NonZeroU16::new(columns).expect("columns")
            );
        }
        draw_and_check(&screen, &terminal);
        note(&screen, &format!("line {index}"));
        draw_and_check(&screen, &terminal);
    }
    drop(live);
    let rows: Vec<String> =
        terminal.rows().into_iter().map(|line| line.text).collect();
    assert_eq!(rows, ["line 0", "line 1", "line 2", "line 3", "line 4"]);
}

#[test]
fn a_terminal_that_does_not_know_its_size_is_taken_for_a_usual_one() {
    let (screen, terminal) = screen(80, 24);
    lock(&terminal.0).size = Size {
        columns: 0,
        rows: 0
    };
    let live = packages(&screen, 2);
    let step = live.step(&"x".repeat(200));
    draw_and_check(&screen, &terminal);
    screen.suspend(|| terminal.write("a program\n"));
    note(&screen, "a line");
    draw_and_check(&screen, &terminal);
    drop((step, live));
    let rows: Vec<String> =
        terminal.rows().into_iter().map(|line| line.text).collect();
    assert_eq!(rows, ["a program", "a line"]);
}

#[test]
fn a_line_printed_in_pieces_stays_whole() {
    let (screen, terminal) = screen(80, 24);
    let live = packages(&screen, 2);
    screen.print(Stream::Out, "one ".to_string());
    lock(&screen.0.state).draw(Instant::now());
    assert_eq!(
        terminal.live_rows(),
        Vec::<u16>::new(),
        "it would write over the line"
    );
    screen.print(Stream::Out, "two\n".to_string());
    draw_and_check(&screen, &terminal);
    drop(live);
    let rows = terminal.rows();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows.first().map(|row| row.text.as_str()), Some("one two"));
}

#[test]
fn others_wait_while_a_question_is_asked() {
    let (screen, terminal) = screen(80, 24);
    let live = packages(&screen, 2);
    std::thread::scope(|scope| {
        screen.suspend(|| {
            terminal.write("Password: ");
            scope
                .spawn(|| note(&screen, "a warning"))
                .join()
                .expect("it does not wait");
            // The one that asks is not held up, not even by another question.
            screen.print(Stream::Out, "wrong\n".to_string());
            screen.suspend(|| terminal.write("Password: "));
            lock(&screen.0.state).draw(Instant::now());
            assert_eq!(terminal.live_rows(), Vec::<u16>::new());
        });
    });
    draw_and_check(&screen, &terminal);
    drop(live);
    let rows: Vec<String> =
        terminal.rows().into_iter().map(|line| line.text).collect();
    assert_eq!(rows, ["Password: wrong", "Password:", "a warning"]);
}

#[test]
fn the_line_stays_while_a_helper_says_nothing() {
    let (screen, terminal) = screen(80, 24);
    let live = packages(&screen, 3);
    live.enter(Stage::Install);
    for name in ["one", "two"] {
        let _step = live.step(name);
        screen.hold(
            |state| state.lend(true),
            || {
                let rows = shown(&terminal);
                assert_eq!(rows.len(), 1, "{rows:?}");
                assert!(rows.iter().all(|row| row.ends_with(name)), "{rows:?}");
            }
        );
        assert_eq!(terminal.live_rows(), [0]);
        assert_eq!(terminal.cursor(), (0, 0));
    }
    drop(live);
    assert_eq!(terminal.rows(), Vec::<Line>::new());
}

#[test]
fn a_helper_takes_the_line_away_before_it_asks() {
    for stays in [true, false] {
        let (screen, terminal) = screen(80, 24);
        let live = packages(&screen, 3);
        live.enter(Stage::Install);
        let _step = live.step("one");
        // Not a whole line, which must not be lost.
        screen.print(Stream::Out, "half".to_string());
        screen.hold(
            |state| state.lend(stays),
            || {
                assert_eq!(terminal.live_rows().len(), usize::from(stays));
                terminal.write(&format!("{ERASE}Warning: old\nSure? [y/N]: "));
                assert_eq!(terminal.live_rows(), Vec::<u16>::new());
                assert_eq!(terminal.cursor(), (2, 13));
                terminal.write("y\n");
            }
        );
        assert_eq!(terminal.live_rows(), [3]);
        drop(live);
        let texts: Vec<String> =
            terminal.rows().into_iter().map(|row| row.text).collect();
        assert_eq!(texts, ["half", "Warning: old", "Sure? [y/N]: y"]);
    }
}

#[test]
fn who_prints_a_lot_does_not_draw_as_often() {
    let (screen, terminal) = screen(80, 24);
    let began = Instant::now();
    let live = packages(&screen, 2);
    for index in 0..2000 {
        note(&screen, &format!("line {index}"));
    }
    let most = began.elapsed().as_millis() / INTERVAL.as_millis() + 1;
    let drawings = lock(&terminal.0).drawings;
    assert!(drawings as u128 <= most, "{drawings} drawings");
    drop(live);
}

#[test]
fn the_last_of_several_is_shown() {
    let (screen, terminal) = screen(80, 24);
    let live = packages(&screen, 2);
    let inner = Live::on(Some(screen.clone()), "Building", None, 3);
    draw_and_check(&screen, &terminal);
    assert!(shown(&terminal).iter().all(|row| row.contains("Building")));
    drop(inner);
    draw_and_check(&screen, &terminal);
    assert!(
        shown(&terminal)
            .iter()
            .all(|row| row.contains("Downloading"))
    );
    drop(live);
    assert_eq!(terminal.rows(), Vec::<Line>::new());
}

#[test]
fn text_is_shortened_to_the_room_there_is() {
    assert_eq!(fit("abc", 3), "abc");
    assert_eq!(fit("abcd", 3), "ab…");
    assert_eq!(fit("包裹包", 4), "包…");
    assert_eq!(fit("abc", 0), "");
    assert_eq!(clean("a\x1b[1;31mb\x1b[0m\r\nc\u{202e}d"), "ab cd");
    assert_eq!(bar(1, 2, 4), "[##--]");
    assert_eq!(bar(9, 2, 4), "[####]");
    assert_eq!(bar(0, 0, 4), "[----]");
}

#[test]
fn the_summary_counts() {
    let took = Duration::from_secs(72);
    let one = clean(&summary("Installed", 1, took));
    assert_eq!(one, ":: Installed 1 package in 1m 12s");
    let many = clean(&summary("Removed", 322, took));
    assert_eq!(many, ":: Removed 322 packages in 1m 12s");
}

#[test]
fn only_a_terminal_that_shows_progress_is_told() {
    let shows = |vars: &[(&str, &str)]| {
        shows_progress(|name| {
            vars.iter()
                .find(|(known, _)| *known == name)
                .map(|(_, value)| (*value).to_string())
        })
    };
    assert!(!shows(&[]));
    assert!(!shows(&[("TERM", "xterm-256color")]));
    assert!(!shows(&[("VTE_VERSION", "7800")]));
    assert!(shows(&[("VTE_VERSION", "8001")]));
    assert!(!shows(&[("VTE_VERSION", "8001"), ("TMUX", "/tmp/tmux")]));
    assert!(shows(&[("TERM_PROGRAM", "ghostty")]));
    assert!(shows(&[("WT_SESSION", "a")]));
}

/// A terminal that keeps the bytes it gets.
#[derive(Clone, Default)]
struct Raw(Arc<Mutex<String>>);

impl Terminal for Raw {
    fn size(&self) -> Size {
        UNKNOWN_SIZE
    }

    fn draw(&mut self, text: &str, _shown: bool) {
        lock(&self.0).push_str(text);
    }

    fn print(&mut self, _stream: Stream, text: &str) {
        lock(&self.0).push_str(text);
    }
}

#[test]
fn the_terminal_is_told_how_far_it_is_until_the_end() {
    for tells in [false, true] {
        let raw = Raw::default();
        let screen = Screen::new(Box::new(raw.clone()), false);
        lock(&screen.0.state).tells = tells;
        let live = packages(&screen, 4);
        lock(&screen.0.state).draw(Instant::now());
        live.advance();
        lock(&screen.0.state).draw(Instant::now());
        drop(live);
        let written = lock(&raw.0).clone();
        assert_eq!(written.contains("\x1b]9;4;1;0\x1b\\"), tells);
        assert_eq!(written.contains("\x1b]9;4;1;25\x1b\\"), tells);
        assert_eq!(written.ends_with(NO_PROGRESS), tells, "{written:?}");
    }
}
