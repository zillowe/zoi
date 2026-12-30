//! Why packages cannot be installed together, for people.

use std::fmt::Write as _;
use std::sync::Arc;

use pubgrub::{DerivationTree, External, NoSolutionError, Ranges};
use rustc_hash::FxHashSet;

use crate::pubgrub::{PkgName, SemVersion, ZoiDependencyProvider};

/// The most reasons that are listed.
const MAX_REASONS: usize = 15;

/// What the solver found, but not how: what was asked for and what each
/// package needs, one per line. All of these cannot be true at once.
#[must_use]
pub(crate) fn conflict(
    tree: &NoSolutionError<ZoiDependencyProvider>
) -> String {
    let facts = facts(tree);
    let label = Labels::of(&facts);
    let mut lines: Vec<(u8, String)> = facts
        .iter()
        .filter_map(|fact| describe(fact, &facts, &label))
        .collect();
    lines.sort();
    lines.dedup();
    let more = lines.len().saturating_sub(MAX_REASONS);
    let mut text = "these do not go together:".to_string();
    for (_, line) in lines.iter().take(MAX_REASONS) {
        text.push_str("\n  - ");
        text.push_str(line);
    }
    if more > 0 {
        let _ = write!(text, "\n  and {more} more");
    }
    text
}

/// One thing the solver knows without concluding it from others.
type Fact = External<PkgName, Ranges<SemVersion>, String>;

/// What `tree` is made of. A part it has several times is read once.
fn facts(tree: &NoSolutionError<ZoiDependencyProvider>) -> Vec<&Fact> {
    let mut found = Vec::new();
    let mut seen = FxHashSet::default();
    let mut left = vec![tree];
    while let Some(tree) = left.pop() {
        match tree {
            DerivationTree::External(fact) => found.push(fact),
            DerivationTree::Derived(derived) => {
                for cause in [&derived.cause1, &derived.cause2] {
                    if seen.insert(Arc::as_ptr(cause)) {
                        left.push(cause);
                    }
                }
            }
        }
    }
    found
}

/// `fact` as a sentence, with its place among them. `None` for one that says
/// nothing on its own.
fn describe(
    fact: &Fact,
    facts: &[&Fact],
    label: &Labels
) -> Option<(u8, String)> {
    match fact {
        External::NotRoot(..) => None,
        // The solver notes each gap between versions. One is worth telling
        // when something needs a version from it.
        External::NoVersions(name, range) => {
            let wanted = facts.iter().find_map(|fact| match fact {
                External::FromDependencyOf(_, _, needed, wanted)
                    if needed == name && wanted.subset_of(range) =>
                {
                    Some(wanted)
                }
                _ => None
            })?;
            Some((2, format!("there is no {}", label.build(name, wanted))))
        }
        External::FromDependencyOf(name, range, needed, wanted) => {
            let needed = label.build(needed, wanted);
            Some(if name.is_root() {
                (0, format!("you asked for {needed}"))
            } else {
                (1, format!("{} needs {needed}", label.build(name, range)))
            })
        }
        External::Custom(name, range, reason) => {
            Some((2, format!("{}: {reason}", label.build(name, range))))
        }
    }
}

/// How the packages of a conflict are called.
struct Labels {
    /// Whether they come from several registries, which are named then.
    has_registries: bool
}

impl Labels {
    /// Those for the packages in `facts`.
    fn of(facts: &[&Fact]) -> Self {
        let registries: FxHashSet<&str> = facts
            .iter()
            .flat_map(|fact| match fact {
                External::NotRoot(..) => [None, None],
                External::NoVersions(name, _) | External::Custom(name, ..) => {
                    [Some(name), None]
                }
                External::FromDependencyOf(name, _, needed, _) => {
                    [Some(name), Some(needed)]
                }
            })
            .flatten()
            .filter(|name| {
                !name.is_root()
                    && !name.is_virtual()
                    && name.explicit_source.is_none()
            })
            .map(|name| name.registry.as_str())
            .collect();
        Self {
            has_registries: registries.len() > 1
        }
    }

    /// `name`, and `range` unless it is every version.
    fn build(&self, name: &PkgName, range: &Ranges<SemVersion>) -> String {
        let full = name.to_string();
        // `#registry@repo/name`
        let short = match full.split_once('@') {
            Some((registry, rest))
                if !self.has_registries && registry.starts_with('#') =>
            {
                format!("@{rest}")
            }
            _ => full
        };
        // The versions of a choice are the places of its packages.
        if name.is_virtual() || *range == Ranges::full() {
            short
        } else if *range == Ranges::empty() {
            format!("{short} in a version that cannot be")
        } else {
            format!("{short} {range}")
        }
    }
}
