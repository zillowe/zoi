//! The lists of packages a command is about to install, update or remove.
//!
//! Every command that shows such a list builds a [`Listing`] and prints it:
//! tables of the packages that matter, columns for the many dependencies,
//! and the totals. The sub-packages of a package share one row of a table.
//!
//! The width of the columns comes from what is in them and from the terminal.
//! A name is never broken: where a table does not fit, its gaps shrink, then
//! the lists of sub-packages wrap, and at last the version and the size move
//! below the name. Without a terminal, the width is always the same.

use std::io::IsTerminal as _;

use colored::Colorize as _;
use unicode_width::UnicodeWidthStr as _;
use zoi_core::types::{Config, InstallManifest};
use zoi_install::resolver::InstallNode;
use zoi_install::space::FileSystemNeed;

/// The width of the lists when they are not shown in a terminal.
const PLAIN_WIDTH: usize = 100;

/// The narrowest list there is, however small the terminal.
const MIN_WIDTH: usize = 30;

/// How far everything below a heading is indented.
const INDENT: usize = 2;

/// How far a line that belongs to the one above is indented.
const DEEP: usize = 4;

/// The widest list of sub-packages that is not wrapped.
const MAX_SUBS: usize = 32;

/// The narrowest column for names. Below it, versions go below the names.
const MIN_NAMES: usize = 16;

/// Between the installed and the new version.
const ARROW: &str = " → ";

/// How a piece of text looks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ink {
    /// As the terminal shows text.
    Plain,
    /// Less important: repositories, sub-packages, headers, the sizes of
    /// dependencies.
    Dim,
    /// A heading or a total.
    Strong,
    /// The `::` of a heading.
    Sign,
    /// The name of a package that comes.
    Coming,
    /// The name of a package that goes.
    Going,
    /// Something good about a package.
    Good,
    /// Something that needs attention.
    Warning
}

/// A piece of a line.
type Span = (Ink, String);

/// A line, piece by piece.
type Line = Vec<Span>;

/// How many columns `line` takes.
fn width_of(line: &[Span]) -> usize {
    line.iter().map(|(_, text)| text.width()).sum()
}

/// `count` spaces.
fn space(count: usize) -> Span {
    (Ink::Plain, " ".repeat(count))
}

/// Fills `line` up to `width` with spaces.
fn fill(line: &mut Line, width: usize) {
    let missing = width.saturating_sub(width_of(line));
    if missing > 0 {
        line.push(space(missing));
    }
}

/// `line` as it is printed. Without a terminal, or with `NO_COLOR`, there
/// are no colours in it.
fn painted(line: &[Span]) -> String {
    line.iter()
        .map(|(ink, text)| match ink {
            Ink::Plain => text.clone(),
            Ink::Dim => text.dimmed().to_string(),
            Ink::Strong => text.bold().to_string(),
            Ink::Sign => text.blue().bold().to_string(),
            Ink::Coming | Ink::Good => text.green().to_string(),
            Ink::Going => text.red().to_string(),
            Ink::Warning => text.yellow().to_string()
        })
        .collect::<String>()
        .trim_end()
        .to_string()
}

/// A size as the lists show it: `481 KiB`, `14.2 MiB`.
#[must_use]
pub(crate) fn size(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    let bytes = bytes as f64;
    if bytes < KIB {
        format!("{bytes} B")
    } else if bytes < KIB * KIB {
        format!("{:.0} KiB", bytes / KIB)
    } else if bytes < KIB * KIB * KIB {
        format!("{:.1} MiB", bytes / KIB / KIB)
    } else {
        format!("{:.1} GiB", bytes / KIB / KIB / KIB)
    }
}

/// By how much the used space changes: `+0.4 MiB`, `-14.3 MiB`.
#[must_use]
pub(crate) fn size_change(bytes: i64) -> String {
    let sign = match bytes {
        0 => "",
        1.. => "+",
        _ => "-"
    };
    format!("{sign}{}", size(bytes.unsigned_abs()))
}

/// A (sub-)package in a list.
#[derive(Debug, Clone, Default)]
pub(crate) struct Package {
    /// The registry, when it is not the default one.
    handle: Option<String>,
    /// The repository, empty when there is none.
    repo: String,
    /// The name.
    name: String,
    /// The sub-package.
    sub: Option<String>,
    /// The full version that comes or goes.
    version: String,
    /// The full version that is installed, when it is replaced.
    installed: Option<String>,
    /// How many bytes it takes once it is installed, when that is known.
    size: Option<u64>,
    /// What is special about it, in a few words, and how that looks.
    marks: Vec<(Ink, String)>,
    /// What else there is to say about it, on lines of their own.
    notes: Vec<String>
}

impl Package {
    /// The package `node` installs, which takes `size` bytes (0 when that is
    /// not known).
    pub(crate) fn of_node(
        node: &InstallNode,
        size: u64,
        config: &Config
    ) -> Self {
        Self::new(
            &node.registry_handle,
            &node.pkg.repo,
            &node.pkg.name,
            node.sub_package.as_deref(),
            node.store_version(),
            size,
            config
        )
    }

    /// The installed package of `manifest`, which takes `size` bytes (0 when
    /// that is not known).
    pub(crate) fn of_manifest(
        manifest: &InstallManifest,
        size: u64,
        config: &Config
    ) -> Self {
        Self::new(
            &manifest.registry_handle,
            &manifest.repo,
            &manifest.name,
            manifest.sub_package.as_deref(),
            manifest.store_version(),
            size,
            config
        )
    }

    /// A package from its parts.
    fn new(
        handle: &str,
        repo: &str,
        name: &str,
        sub: Option<&str>,
        version: String,
        size: u64,
        config: &Config
    ) -> Self {
        // A package from a Git repository is installed as `local` from
        // `git/<name>`, and asked for as `#git@<name>`.
        let git = repo.strip_prefix("git/").filter(|_| handle == "local");
        let is_default = handle.is_empty()
            || handle == "local"
            || config
                .default_registry
                .as_ref()
                .is_some_and(|registry| registry.handle == handle);
        let handle = match git {
            Some(_) => Some("git".to_string()),
            None => (!is_default).then(|| handle.to_string())
        };
        Self {
            handle,
            repo: git.unwrap_or(repo).to_string(),
            name: name.to_string(),
            sub: sub.map(str::to_string),
            version,
            size: Some(size).filter(|&size| size > 0),
            ..Self::default()
        }
    }

    /// The same, replacing the installed full `version`.
    pub(crate) fn replacing(mut self, version: String) -> Self {
        self.installed = Some(version);
        self
    }

    /// The same with a mark, like `built from source`.
    pub(crate) fn marked(mut self, mark: impl Into<String>) -> Self {
        self.marks.push((Ink::Dim, mark.into()));
        self
    }

    /// The same with how many more advisories (fewer when negative) affect it
    /// than what it replaces, if that changes.
    pub(crate) fn with_advisories(mut self, change: i64) -> Self {
        let ink = if change < 0 { Ink::Good } else { Ink::Going };
        if change != 0 {
            self.marks.push((ink, format!("advisories {change:+}")));
        }
        self
    }

    /// The marks, one after the other.
    fn marks_line(&self) -> Line {
        let mut line = Line::new();
        for mark in &self.marks {
            if !line.is_empty() {
                line.push((Ink::Plain, ", ".to_string()));
            }
            line.push(mark.clone());
        }
        line
    }

    /// The same with a line below it.
    pub(crate) fn noted(mut self, note: impl Into<String>) -> Self {
        self.notes.push(note.into());
        self
    }

    /// What stands before the name: `#handle@repo/`.
    fn path(&self) -> String {
        let handle = self
            .handle
            .as_ref()
            .map(|handle| format!("#{handle}"))
            .unwrap_or_default();
        if self.repo.is_empty() {
            handle
        } else {
            format!("{handle}@{}/", self.repo)
        }
    }

    /// Orders packages by their names, the default registry's first, and the
    /// sub-packages of each with `main` first.
    fn order(&self) -> impl Ord + use<> {
        (
            self.handle.clone(),
            self.repo.to_lowercase(),
            self.name.to_lowercase(),
            self.sub.as_ref().map(|sub| (sub != "main", sub.clone())),
            self.version.clone()
        )
    }
}

/// What to add behind the size of `packages` when that of some of them is not
/// known: ` (without 2 of unknown size)`.
pub(crate) fn unknown_note<'a>(
    packages: impl IntoIterator<Item = &'a Package>
) -> String {
    match packages.into_iter().filter(|p| p.size.is_none()).count() {
        0 => String::new(),
        count => format!(" (without {count} of unknown size)")
    }
}

/// What a table lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    /// Packages that are installed or updated.
    Coming,
    /// Packages that are removed.
    Going
}

/// A row of a table: the sub-packages of one package.
struct Row {
    /// What all of them have in common, with the marks and notes.
    package: Package,
    /// The sub-packages, `main` first. Empty for a package without any.
    subs: Vec<String>,
    /// What they take together, unless that is not known for one of them.
    size: Option<u64>,
    /// How the name is shown.
    ink: Ink
}

impl Row {
    /// The rows of `packages`: those that only differ in the sub-package
    /// share one.
    fn of(packages: &[Package], kind: Kind) -> Vec<Self> {
        let mut packages: Vec<&Package> = packages.iter().collect();
        packages.sort_by_cached_key(|package| package.order());
        let ink = match kind {
            Kind::Coming => Ink::Coming,
            Kind::Going => Ink::Going
        };
        let mut rows: Vec<Self> = Vec::new();
        for package in packages {
            let same = rows.iter_mut().rev().find(|row| {
                let other = &row.package;
                package.sub.is_some()
                    && !row.subs.is_empty()
                    && other.handle == package.handle
                    && other.repo == package.repo
                    && other.name == package.name
                    && other.version == package.version
                    && other.installed == package.installed
                    && other.marks == package.marks
            });
            if let Some(row) = same {
                row.subs.extend(package.sub.clone());
                row.size = row.size.zip(package.size).map(|(a, b)| a + b);
                for note in &package.notes {
                    if !row.package.notes.contains(note) {
                        row.package.notes.push(note.clone());
                    }
                }
            } else {
                rows.push(Self {
                    package: package.clone(),
                    subs: package.sub.clone().into_iter().collect(),
                    size: package.size,
                    ink
                });
            }
        }
        rows
    }

    /// The name with its repository.
    fn name(&self) -> Line {
        vec![
            (Ink::Dim, self.package.path()),
            (self.ink, self.package.name.clone()),
        ]
    }

    /// What is in the column of installed versions of a list of updates.
    fn before(&self) -> &str {
        self.package
            .installed
            .as_deref()
            .unwrap_or(&self.package.version)
    }

    /// The size, or `-` when it is not known.
    fn size(&self) -> String {
        self.size.map_or_else(|| "-".to_string(), size)
    }
}

/// Puts `words` on lines of at most `width`; a longer word gets a line of its
/// own.
fn wrapped(words: &[String], width: usize) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for word in words {
        match lines.last_mut() {
            Some(line) if line.width() + 1 + word.width() <= width => {
                line.push(' ');
                line.push_str(word);
            }
            _ => lines.push(word.clone())
        }
    }
    lines
}

/// The `subs` of a row, each with the comma behind it.
fn listed(subs: &[String]) -> Vec<String> {
    let last = subs.len().saturating_sub(1);
    subs.iter()
        .enumerate()
        .map(|(index, sub)| {
            if index == last {
                sub.clone()
            } else {
                format!("{sub},")
            }
        })
        .collect()
}

/// The widths of the columns of the tables in a list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Columns {
    /// The names.
    name: usize,
    /// The sub-packages; 0 when there is no such column.
    sub: usize,
    /// The versions; of a list of updates, the installed ones.
    version: usize,
    /// The new versions of a list of updates, else 0.
    new: usize,
    /// The sizes.
    size: usize,
    /// Between two columns.
    gap: usize
}

impl Columns {
    /// The columns for `rows` in a list of `width`, or `None` when they do
    /// not fit next to each other.
    fn fit(rows: &[&Row], width: usize) -> Option<Self> {
        let most = |of: &dyn Fn(&Row) -> usize, header: &str| {
            rows.iter()
                .map(|row| of(row))
                .max()
                .unwrap_or(0)
                .max(header.width())
        };
        let has_subs = rows.iter().any(|row| !row.subs.is_empty());
        let updates = rows.iter().any(|row| row.package.installed.is_some());
        let natural = Self {
            name: most(&|row| width_of(&row.name()), "Package"),
            sub: most(
                &|row| listed(&row.subs).join(" ").width().min(MAX_SUBS),
                "Sub-package"
            ),
            version: if updates {
                most(&|row| row.before().width(), "Installed")
            } else {
                most(&|row| row.package.version.width(), "Version")
            },
            new: if updates {
                most(
                    &|row| {
                        row.package
                            .installed
                            .as_ref()
                            .map_or(0, |_| row.package.version.width())
                    },
                    "New"
                )
            } else {
                0
            },
            size: most(&|row| row.size().width(), "Size"),
            gap: 3
        };
        // The longest sub-package has to fit.
        let least_sub = most(
            &|row| {
                listed(&row.subs)
                    .iter()
                    .map(|sub| sub.width())
                    .max()
                    .unwrap_or(0)
            },
            "Sub-package"
        );
        let natural = Self {
            sub: natural.sub.max(least_sub),
            ..natural
        };

        for gap in [3, 2] {
            let columns = Self { gap, ..natural };
            if columns.total() <= width {
                return Some(columns);
            }
        }
        for gap in [2, 1] {
            let mut columns = Self { gap, ..natural };
            if has_subs {
                let over = columns.total().saturating_sub(width);
                columns.sub = columns.sub.saturating_sub(over).max(least_sub);
            } else {
                columns.sub = 0;
            }
            if columns.total() <= width {
                return Some(columns);
            }
            // A few long names stand alone, with the rest of their row below.
            let over = columns.total().saturating_sub(width);
            columns.name = columns.name.saturating_sub(over);
            let long = rows
                .iter()
                .filter(|row| width_of(&row.name()) > columns.name)
                .count();
            if columns.name >= MIN_NAMES && long * 3 <= rows.len() {
                return Some(columns);
            }
        }
        None
    }

    /// Where the column of versions begins.
    fn versions(&self) -> usize {
        let subs = if self.sub == 0 {
            0
        } else {
            self.sub + self.gap
        };
        INDENT + self.name + self.gap + subs
    }

    /// Where the column of sizes ends.
    fn total(&self) -> usize {
        let new = if self.new == 0 {
            0
        } else {
            ARROW.width() + self.new
        };
        self.versions() + self.version + new + self.gap + self.size
    }

    /// The names of the columns.
    fn header(&self) -> Line {
        let mut line = vec![space(INDENT), (Ink::Dim, "Package".to_string())];
        if self.sub > 0 {
            fill(&mut line, INDENT + self.name + self.gap);
            line.push((Ink::Dim, "Sub-package".to_string()));
        }
        fill(&mut line, self.versions());
        if self.new == 0 {
            line.push((Ink::Dim, "Version".to_string()));
        } else {
            line.push((Ink::Dim, "Installed".to_string()));
            fill(&mut line, self.versions() + self.version + ARROW.width());
            line.push((Ink::Dim, "New".to_string()));
        }
        fill(&mut line, self.total() - "Size".len());
        line.push((Ink::Dim, "Size".to_string()));
        line
    }

    /// The lines of `row`, in a list of `width`.
    fn lines(&self, row: &Row, width: usize) -> Vec<Line> {
        let mut lines = Vec::new();
        let mut line = vec![space(INDENT)];
        line.extend(row.name());
        if width_of(&line) > INDENT + self.name {
            lines.push(std::mem::take(&mut line));
        }
        let mut subs = wrapped(&listed(&row.subs), self.sub).into_iter();
        let begin = INDENT + self.name + self.gap;
        if let Some(first) = subs.next() {
            fill(&mut line, begin);
            line.push((Ink::Dim, first));
        }
        fill(&mut line, self.versions());
        if row.package.installed.is_some() {
            line.push((Ink::Dim, row.before().to_string()));
            fill(&mut line, self.versions() + self.version);
            line.push((Ink::Dim, ARROW.to_string()));
        }
        line.push((Ink::Plain, row.package.version.clone()));
        let size = row.size();
        fill(&mut line, self.total() - size.width());
        line.push((Ink::Plain, size));
        let marks = row.package.marks_line();
        let below = if marks.is_empty() {
            None
        } else if width_of(&line) + INDENT + width_of(&marks) <= width {
            line.push(space(INDENT));
            line.extend(marks);
            None
        } else {
            let mut below = vec![space(DEEP)];
            below.extend(marks);
            Some(below)
        };
        lines.push(line);
        lines.extend(subs.map(|sub| vec![space(begin), (Ink::Dim, sub)]));
        lines.extend(below);
        lines
    }
}

/// The lines of `row` in a list that is too narrow for a table: the version
/// and the size stand below the name.
fn stacked(row: &Row, width: usize) -> Vec<Line> {
    let mut lines = Vec::new();
    let mut line = vec![space(INDENT)];
    line.extend(row.name());
    let subs = listed(&row.subs);
    let joined = subs.join(" ");
    if !subs.is_empty() && width_of(&line) + INDENT + joined.width() <= width {
        line.push(space(INDENT));
        line.push((Ink::Dim, joined));
        lines.push(line);
    } else {
        lines.push(line);
        lines.extend(
            wrapped(&subs, width.saturating_sub(DEEP))
                .into_iter()
                .map(|subs| vec![space(DEEP), (Ink::Dim, subs)])
        );
    }

    let version = &row.package.version;
    let mut line = vec![space(DEEP)];
    if let Some(installed) = &row.package.installed {
        line.push((Ink::Dim, installed.clone()));
        if width_of(&line) + ARROW.width() + version.width() > width {
            lines.push(std::mem::replace(&mut line, vec![space(DEEP - 1)]));
        }
        line.push((Ink::Dim, ARROW.to_string()));
    }
    line.push((Ink::Plain, version.clone()));
    let size = row.size();
    if width_of(&line) + INDENT + size.width() > width {
        lines.push(std::mem::take(&mut line));
    }
    fill(&mut line, width.saturating_sub(size.width()));
    line.push((Ink::Plain, size));
    lines.push(line);
    let marks = row.package.marks_line();
    if !marks.is_empty() {
        let mut line = vec![space(DEEP)];
        line.extend(marks);
        lines.push(line);
    }
    lines
}

/// A package in the columns of a [`grid`].
struct Cell {
    /// The name.
    name: Line,
    /// The version and what is special about it. Empty for a package of
    /// another package manager.
    rest: Line,
    /// The size, empty when it is not known.
    size: String
}

impl Cell {
    /// The name and what stands behind it, without the size.
    fn text(&self) -> Line {
        let mut line = self.name.clone();
        if !self.rest.is_empty() {
            line.push(space(1));
            line.extend(self.rest.iter().cloned());
        }
        line
    }
}

/// Ends `line` at `end` with `size`, if there is one.
fn sized(line: &mut Line, size: &str, end: usize) {
    if !size.is_empty() {
        fill(line, end.saturating_sub(size.width()));
        line.push((Ink::Dim, size.to_string()));
    }
}

/// The lines of `cell` in a list of one column and of `width`, whose sizes
/// end at `end`. What does not fit next to the name stands below it.
fn alone(cell: &Cell, end: usize, width: usize) -> Vec<Line> {
    let (end, size) = if cell.size.is_empty() {
        (width, 0)
    } else {
        (end, INDENT + cell.size.width())
    };
    let mut line = vec![space(INDENT)];
    line.extend(cell.text());
    let mut lines = Vec::new();
    if width_of(&line) + size > end && !cell.rest.is_empty() {
        let mut name = vec![space(INDENT)];
        name.extend(cell.name.iter().cloned());
        lines.push(name);
        line = vec![space(DEEP)];
        line.extend(cell.rest.iter().cloned());
        if width_of(&line) + size > end {
            lines.push(std::mem::take(&mut line));
        }
    }
    sized(&mut line, &cell.size, end);
    lines.push(line);
    lines
}

/// Puts `cells` in as many aligned columns as `width` has room for, filled
/// downwards. In each, the names begin and the sizes end below each other.
fn grid(cells: &[Cell], width: usize) -> Vec<Line> {
    const GAP: usize = 3;

    let widths: Vec<(usize, usize)> = cells
        .iter()
        .map(|cell| (width_of(&cell.text()), cell.size.width()))
        .collect();
    // Where the sizes of a column end, and how wide it is: a package without
    // a size may be longer.
    let measure = |column: &[(usize, usize)]| {
        let sizes = column.iter().filter(|(_, size)| *size > 0);
        let (text, size) = sizes.fold((0, 0), |(text, size), cell| {
            (cell.0.max(text), cell.1.max(size))
        });
        let end = if size == 0 { 0 } else { text + GAP + size };
        let longest = column.iter().map(|(text, _)| *text).max();
        (end, longest.unwrap_or(0).max(end))
    };
    let count = cells.len();
    // The narrowest columns there can be are two wide.
    let most = count.min(width / 2).max(1);
    let fitting = (2..=most).rev().find_map(|columns| {
        let rows = count.div_ceil(columns).max(1);
        let columns: Vec<(usize, usize)> =
            widths.chunks(rows).map(measure).collect();
        let gaps = GAP * columns.len().saturating_sub(1);
        let total = INDENT
            + columns.iter().map(|(_, width)| width).sum::<usize>()
            + gaps;
        (total <= width).then_some((rows, columns))
    });
    let Some((rows, columns)) = fitting else {
        let end = (INDENT + measure(&widths).0).min(width);
        return cells
            .iter()
            .flat_map(|cell| alone(cell, end, width))
            .collect();
    };
    (0..rows)
        .map(|row| {
            let mut line = vec![space(INDENT)];
            let mut begin = INDENT;
            for (index, (end, column)) in columns.iter().enumerate() {
                if let Some(cell) = cells.get(index * rows + row) {
                    fill(&mut line, begin);
                    line.extend(cell.text());
                    sized(&mut line, &cell.size, begin + end);
                }
                begin += column + GAP;
            }
            line
        })
        .collect()
}

/// What stands below a heading.
enum Body {
    /// A row for each package.
    Table(Vec<Row>),
    /// Names, versions and sizes in columns.
    Grid(Vec<Cell>)
}

/// A heading and what stands below it.
struct Block {
    /// The heading.
    title: String,
    /// How many (sub-)packages there are.
    count: usize,
    /// The packages.
    body: Body
}

/// The list of what a command is about to do.
#[derive(Default)]
pub(crate) struct Listing {
    /// The packages, by heading.
    blocks: Vec<Block>,
    /// What stands at the end, each with its label.
    totals: Vec<(String, String)>
}

impl Listing {
    /// Adds a table of `packages`, unless there are none.
    pub(crate) fn table(
        &mut self,
        title: &str,
        kind: Kind,
        packages: &[Package]
    ) {
        if packages.is_empty() {
            return;
        }
        self.blocks.push(Block {
            title: title.to_string(),
            count: packages.len(),
            body: Body::Table(Row::of(packages, kind))
        });
    }

    /// Adds `packages` in columns, and behind them those of other package
    /// managers (`others`, like `npm:typescript`), unless there are none.
    pub(crate) fn columns(
        &mut self,
        title: &str,
        packages: &[Package],
        others: &[String]
    ) {
        let count = packages.len() + others.len();
        if count == 0 {
            return;
        }
        let mut packages: Vec<&Package> = packages.iter().collect();
        packages.sort_by_cached_key(|package| package.order());
        let mut others: Vec<&String> = others.iter().collect();
        others.sort();
        let cells = packages
            .into_iter()
            .map(|package| {
                let mut name = vec![
                    (Ink::Dim, package.path()),
                    (Ink::Plain, package.name.clone()),
                ];
                if let Some(sub) = &package.sub {
                    name.push((Ink::Dim, format!(":{sub}")));
                }
                let mut rest = vec![(Ink::Dim, package.version.clone())];
                if !package.marks.is_empty() {
                    rest.push((Ink::Plain, " (".to_string()));
                    rest.extend(package.marks_line());
                    rest.push((Ink::Plain, ")".to_string()));
                }
                Cell {
                    name,
                    rest,
                    size: package.size.map(size).unwrap_or_default()
                }
            })
            .chain(others.into_iter().map(|other| {
                let name = other.split_once(':').map_or_else(
                    || vec![(Ink::Plain, other.clone())],
                    |(manager, name)| {
                        vec![
                            (Ink::Dim, format!("{manager}:")),
                            (Ink::Plain, name.to_string()),
                        ]
                    }
                );
                Cell {
                    name,
                    rest: Line::new(),
                    size: String::new()
                }
            }))
            .collect();
        self.blocks.push(Block {
            title: title.to_string(),
            count,
            body: Body::Grid(cells)
        });
    }

    /// Adds a line at the end.
    pub(crate) fn total(&mut self, label: &str, value: impl Into<String>) {
        self.totals.push((label.to_string(), value.into()));
    }

    /// Adds a line for each file system that has to have room.
    pub(crate) fn needs(&mut self, needs: &[FileSystemNeed]) {
        for need in needs {
            self.total(
                "Needs",
                format!(
                    "{} on {}, {} free",
                    size(need.required),
                    need.path.display(),
                    size(need.available)
                )
            );
        }
    }

    /// The lines of the list, `width` wide.
    fn lines(&self, width: usize) -> Vec<Line> {
        // The tables of a list have the same columns.
        let mut lines = Vec::new();
        let columns = self.columns_for(width);
        let mut has_header = false;
        for block in &self.blocks {
            lines.push(Line::new());
            lines.push(vec![
                (Ink::Sign, ":: ".to_string()),
                (Ink::Strong, format!("{} ({})", block.title, block.count)),
            ]);
            let rows = match &block.body {
                Body::Grid(cells) => {
                    lines.extend(grid(cells, width));
                    continue;
                }
                Body::Table(rows) => rows
            };
            if let Some(columns) = &columns
                && !has_header
            {
                lines.push(columns.header());
                has_header = true;
            }
            for row in rows {
                lines.extend(columns.as_ref().map_or_else(
                    || stacked(row, width),
                    |columns| columns.lines(row, width)
                ));
                for note in &row.package.notes {
                    let words: Vec<String> =
                        note.split_whitespace().map(str::to_string).collect();
                    lines.extend(
                        wrapped(&words, width.saturating_sub(DEEP))
                            .into_iter()
                            .map(|text| {
                                vec![space(DEEP), (Ink::Warning, text)]
                            })
                    );
                }
            }
        }
        if self.totals.is_empty() {
            return lines;
        }
        let longest =
            lines.iter().map(|line| width_of(line)).max().unwrap_or(0);
        lines.push(Line::new());
        lines.push(vec![(Ink::Dim, "─".repeat(longest.min(width)))]);
        let labels = self
            .totals
            .iter()
            .map(|(label, _)| label.width())
            .max()
            .unwrap_or(0);
        for (label, value) in &self.totals {
            let mut line = vec![space(INDENT), (Ink::Plain, label.clone())];
            fill(&mut line, INDENT + labels + INDENT);
            line.push((Ink::Strong, value.clone()));
            lines.push(line);
        }
        lines
    }

    /// The columns of the tables, unless they do not fit in `width`.
    fn columns_for(&self, width: usize) -> Option<Columns> {
        let rows: Vec<&Row> = self
            .blocks
            .iter()
            .filter_map(|block| match &block.body {
                Body::Table(rows) => Some(rows),
                Body::Grid(_) => None
            })
            .flatten()
            .collect();
        Columns::fit(&rows, width)
    }

    /// Prints the list, as wide as the terminal has room for.
    pub(crate) fn print(&self) {
        let width = if std::io::stdout().is_terminal() {
            crossterm::terminal::size()
                .map(|(columns, _)| usize::from(columns))
                .ok()
                .filter(|&columns| columns > 0)
                .unwrap_or(PLAIN_WIDTH)
                .max(MIN_WIDTH)
        } else {
            PLAIN_WIDTH
        };
        for line in self.lines(width) {
            println!("{}", painted(&line));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A package of the default registry, as `repo/name[:sub]`.
    fn package(id: &str, version: &str, size: u64) -> Package {
        let (id, sub) = match id.split_once(':') {
            Some((id, sub)) => (id, Some(sub)),
            None => (id, None)
        };
        let (repo, name) = id.rsplit_once('/').expect("a repository");
        let version = version.to_string();
        Package::new("", repo, name, sub, version, size, &Config::default())
    }

    /// The list as text.
    fn text(list: &Listing, width: usize) -> String {
        let mut text = String::new();
        for line in list.lines(width) {
            let line: String =
                line.iter().map(|(_, text)| text.as_str()).collect();
            text.push_str(line.trim_end());
            text.push('\n');
        }
        text
    }

    /// The packages of an install.
    fn packages() -> Vec<Package> {
        vec![
            package("core/apparmor:utils", "5.0.2-5", 1_992_294),
            package("core/apparmor:profiles", "5.0.2-5", 902_144),
            package("core/apparmor:main", "5.0.2-5", 2_411_724),
            package("core/btrfs-progs", "7.3-2", 6_710_886),
            package("main/parlex/desktop:gnome-live", "2026.12-7", 0),
        ]
    }

    /// An install with dependencies.
    fn install() -> Listing {
        let mut list = Listing::default();
        list.table("Packages", Kind::Coming, &packages());
        let dependencies = [
            package("core/bash:main", "5.3.20-7", 8_912_896),
            package("core/acl:main", "2.4.0-6", 411_648),
            package("core/acl:libs", "2.4.0-6", 48_128),
            package("main/gnome/adwaita-icon-theme:cursors", "51.0-1", 0),
            package("core/coreutils", "9.12-10", 17_091_789)
        ];
        list.columns(
            "Dependencies",
            &dependencies,
            &["npm:typescript".to_string()]
        );
        list.total("Download", "12.0 MiB (1.0 MiB already downloaded)");
        list.total("Disk space", "30.0 MiB");
        list
    }

    /// An update that also removes packages.
    fn update() -> Listing {
        let mut list = Listing::default();
        list.table(
            "Updates",
            Kind::Coming,
            &[
                package("core/linux:main", "7.3.10.parlex.4-1", 203_633_459)
                    .replacing("7.3.10.parlex.3-1".to_string())
                    .with_advisories(-2),
                package("core/linux:headers", "7.3.10.parlex.4-1", 1024)
                    .replacing("7.3.10.parlex.2-1".to_string()),
                package("core/zoi:main", "1:2-1", 4096)
                    .replacing("1.42.0-1".to_string())
                    .noted("Updating it may affect: @core/a, @core/b")
            ]
        );
        list.columns(
            "New dependencies",
            &[package("main/libraqm:main", "0.10.5-1", 63_488)],
            &[]
        );
        list.table(
            "Removed, no longer needed",
            Kind::Going,
            &[
                package("main/cups:main", "2.4.21-2", 13_000_000),
                package("main/cups:libs", "2.4.21-2", 1_889_894)
            ]
        );
        list.total("Disk space", "-14.3 MiB");
        list
    }

    /// Many dependencies and long names.
    fn many() -> Listing {
        let mut list = Listing::default();
        let subs = ["zoo", "docs", "gtk", "headers", "main", "python", "tools"];
        let mut packages: Vec<Package> = subs
            .iter()
            .map(|sub| package(&format!("core/big:{sub}"), "1-1", 1 << 30))
            .collect();
        packages.extend([
            package("core/a", "1-1", 1),
            package("core/b", "2-1", 2),
            package("core/a-name-that-is/much/longer-than-others", "3-1", 3)
        ]);
        list.table("Packages", Kind::Coming, &packages);
        let dependencies: Vec<Package> = (1..=17)
            .map(|i| {
                let id = format!("main/dependency-{i:02}");
                package(&id, "1.0-1", 1 << i)
            })
            .collect();
        list.columns("Dependencies", &dependencies, &[]);
        list
    }

    #[test]
    fn the_sub_packages_of_a_package_share_a_row() {
        assert_eq!(
            text(&install(), 92),
            "
:: Packages (5)
  Package                Sub-package             Version        Size
  @core/apparmor         main, profiles, utils   5.0.2-5     5.1 MiB
  @core/btrfs-progs                              7.3-2       6.4 MiB
  @main/parlex/desktop   gnome-live              2026.12-7         -

:: Dependencies (6)
  @core/acl:main 2.4.0-6     402 KiB   @core/coreutils 9.12-10   16.3 MiB
  @core/acl:libs 2.4.0-6      47 KiB   @main/gnome/adwaita-icon-theme:cursors 51.0-1
  @core/bash:main 5.3.20-7   8.5 MiB   npm:typescript

────────────────────────────────────────────────────────────────────────────────────
  Download    12.0 MiB (1.0 MiB already downloaded)
  Disk space  30.0 MiB
"
        );
        assert_eq!(text(&install(), 136), "
:: Packages (5)
  Package                Sub-package             Version        Size
  @core/apparmor         main, profiles, utils   5.0.2-5     5.1 MiB
  @core/btrfs-progs                              7.3-2       6.4 MiB
  @main/parlex/desktop   gnome-live              2026.12-7         -

:: Dependencies (6)
  @core/acl:main 2.4.0-6   402 KiB   @core/bash:main 5.3.20-7    8.5 MiB   @main/gnome/adwaita-icon-theme:cursors 51.0-1
  @core/acl:libs 2.4.0-6    47 KiB   @core/coreutils 9.12-10    16.3 MiB   npm:typescript

────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────
  Download    12.0 MiB (1.0 MiB already downloaded)
  Disk space  30.0 MiB
");
    }

    #[test]
    fn an_update_shows_both_versions_and_what_goes() {
        assert_eq!(
            text(&update(), 80),
            "
:: Updates (3)
  Package       Sub-package   Installed           New                      Size
  @core/linux   main          7.3.10.parlex.3-1 → 7.3.10.parlex.4-1   194.2 MiB
    advisories -2
  @core/linux   headers       7.3.10.parlex.2-1 → 7.3.10.parlex.4-1       1 KiB
  @core/zoi     main          1.42.0-1          → 1:2-1                   4 KiB
    Updating it may affect: @core/a, @core/b

:: New dependencies (1)
  @main/libraqm:main 0.10.5-1   62 KiB

:: Removed, no longer needed (2)
  @main/cups    main, libs    2.4.21-2                                 14.2 MiB

───────────────────────────────────────────────────────────────────────────────
  Disk space  -14.3 MiB
"
        );
        assert_eq!(text(&update(), 100), "
:: Updates (3)
  Package       Sub-package   Installed           New                      Size
  @core/linux   main          7.3.10.parlex.3-1 → 7.3.10.parlex.4-1   194.2 MiB  advisories -2
  @core/linux   headers       7.3.10.parlex.2-1 → 7.3.10.parlex.4-1       1 KiB
  @core/zoi     main          1.42.0-1          → 1:2-1                   4 KiB
    Updating it may affect: @core/a, @core/b

:: New dependencies (1)
  @main/libraqm:main 0.10.5-1   62 KiB

:: Removed, no longer needed (2)
  @main/cups    main, libs    2.4.21-2                                 14.2 MiB

──────────────────────────────────────────────────────────────────────────────────────────────
  Disk space  -14.3 MiB
");
    }

    /// Below the width of a table, no name is broken and nothing is left out.
    #[test]
    fn narrow_lists_put_the_versions_below_the_names() {
        assert_eq!(
            text(&install(), 40),
            "
:: Packages (5)
  @core/apparmor  main, profiles, utils
    5.0.2-5                      5.1 MiB
  @core/btrfs-progs
    7.3-2                        6.4 MiB
  @main/parlex/desktop  gnome-live
    2026.12-7                          -

:: Dependencies (6)
  @core/acl:main 2.4.0-6      402 KiB
  @core/acl:libs 2.4.0-6       47 KiB
  @core/bash:main 5.3.20-7    8.5 MiB
  @core/coreutils 9.12-10    16.3 MiB
  @main/gnome/adwaita-icon-theme:cursors
    51.0-1
  npm:typescript

────────────────────────────────────────
  Download    12.0 MiB (1.0 MiB already downloaded)
  Disk space  30.0 MiB
"
        );
        assert_eq!(
            text(&update(), 40),
            "
:: Updates (3)
  @core/linux  main
    7.3.10.parlex.3-1
    → 7.3.10.parlex.4-1        194.2 MiB
    advisories -2
  @core/linux  headers
    7.3.10.parlex.2-1
    → 7.3.10.parlex.4-1            1 KiB
  @core/zoi  main
    1.42.0-1 → 1:2-1               4 KiB
    Updating it may affect: @core/a,
    @core/b

:: New dependencies (1)
  @main/libraqm:main 0.10.5-1   62 KiB

:: Removed, no longer needed (2)
  @main/cups  main, libs
    2.4.21-2                    14.2 MiB

────────────────────────────────────────
  Disk space  -14.3 MiB
"
        );
    }

    /// Long lists of sub-packages wrap in their column, and a single long
    /// name does not push the versions of the others below their names.
    #[test]
    fn long_names_and_many_sub_packages_are_not_broken() {
        assert_eq!(
            text(&many(), 80),
            "
:: Packages (10)
  Package                                       Sub-package     Version     \
             Size
  @core/a                                                       1-1          1 \
             B
  @core/b                                                       2-1          2 \
             B
  @core/big                                     main, docs,     1-1      7.0 \
             GiB
                                                gtk, headers,
                                                python, tools,
                                                zoo
  @core/a-name-that-is/much/longer-than-others                  3-1          3 \
             B

:: Dependencies (17)
  @main/dependency-01 1.0-1     2 B   @main/dependency-10 1.0-1     1 KiB
  @main/dependency-02 1.0-1     4 B   @main/dependency-11 1.0-1     2 KiB
  @main/dependency-03 1.0-1     8 B   @main/dependency-12 1.0-1     4 KiB
  @main/dependency-04 1.0-1    16 B   @main/dependency-13 1.0-1     8 KiB
  @main/dependency-05 1.0-1    32 B   @main/dependency-14 1.0-1    16 KiB
  @main/dependency-06 1.0-1    64 B   @main/dependency-15 1.0-1    32 KiB
  @main/dependency-07 1.0-1   128 B   @main/dependency-16 1.0-1    64 KiB
  @main/dependency-08 1.0-1   256 B   @main/dependency-17 1.0-1   128 KiB
  @main/dependency-09 1.0-1   512 B
"
        );
        assert_eq!(
            text(&many(), 54),
            "
:: Packages (10)
  Package                Sub-package  Version     Size
  @core/a                             1-1          1 B
  @core/b                             2-1          2 B
  @core/big              main, docs,  1-1      7.0 GiB
                         gtk,
                         headers,
                         python,
                         tools, zoo
  @core/a-name-that-is/much/longer-than-others
                                      3-1          3 B

:: Dependencies (17)
  @main/dependency-01 1.0-1       2 B
  @main/dependency-02 1.0-1       4 B
  @main/dependency-03 1.0-1       8 B
  @main/dependency-04 1.0-1      16 B
  @main/dependency-05 1.0-1      32 B
  @main/dependency-06 1.0-1      64 B
  @main/dependency-07 1.0-1     128 B
  @main/dependency-08 1.0-1     256 B
  @main/dependency-09 1.0-1     512 B
  @main/dependency-10 1.0-1     1 KiB
  @main/dependency-11 1.0-1     2 KiB
  @main/dependency-12 1.0-1     4 KiB
  @main/dependency-13 1.0-1     8 KiB
  @main/dependency-14 1.0-1    16 KiB
  @main/dependency-15 1.0-1    32 KiB
  @main/dependency-16 1.0-1    64 KiB
  @main/dependency-17 1.0-1   128 KiB
"
        );
    }

    #[test]
    fn every_line_fits() {
        for width in MIN_WIDTH + 14..200 {
            for list in [install(), update(), many()] {
                for line in list.lines(width) {
                    assert!(width_of(&line) <= width.max(51), "{line:?}");
                }
            }
        }
    }

    #[test]
    fn an_empty_list_has_no_heading() {
        let mut list = Listing::default();
        list.table("Packages", Kind::Coming, &[]);
        list.columns("Dependencies", &[], &[]);
        assert_eq!(text(&list, 80), "");
        list.table("Remove", Kind::Going, &[package("core/a", "1-1", 1)]);
        list.total("Frees", "1 B");
        assert_eq!(
            text(&list, 80),
            "
:: Remove (1)
  Package   Sub-package   Version   Size
  @core/a                 1-1        1 B

────────────────────────────────────────
  Frees  1 B
"
        );
    }

    /// Only a registry that is not the default one is named.
    #[test]
    fn other_registries_are_named() {
        let config: Config = serde_json::from_value(serde_json::json!({
            "default_registry": { "handle": "zoidberg", "url": "" }
        }))
        .expect("a configuration");
        let id = |handle: &str, repo: &str| {
            let version = "1-1".to_string();
            Package::new(handle, repo, "a", None, version, 1, &config).path()
        };
        assert_eq!(id("zoidberg", "core"), "@core/");
        assert_eq!(id("mine", "core/x"), "#mine@core/x/");
        assert_eq!(id("local", ""), "");
        assert_eq!(id("local", "git/tools"), "#git@tools/");
    }

    #[test]
    fn sizes_are_short() {
        assert_eq!(size(12), "12 B");
        assert_eq!(size(492_544), "481 KiB");
        assert_eq!(size(14_889_779), "14.2 MiB");
        assert_eq!(size(2_040_109_466), "1.9 GiB");
        assert_eq!(size_change(-14_994_636), "-14.3 MiB");
        assert_eq!(size_change(419_430), "+410 KiB");
        assert_eq!(size_change(0), "0 B");
    }
}
