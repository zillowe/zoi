//! What the pages show besides the software on offer, read together with it
//! in the background: drawing must not read files.
//!
//! A page that needs more adds a field to [`Reads`] and reads it in
//! [`read`]. What takes long, or needs the administrator, is asked for when
//! its page is opened instead, and is a [`Load`](crate::app::Load) here
//! until then.

use zoi_core::alternatives::{self, AlternativeStatus};
use zoi_core::pin::{self, PinnedPackage};
use zoi_core::types::Scope;

/// What was read.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Reads {
    /// The versions held.
    pub held: Held,
    /// The commands that several packages have.
    pub alternatives: Vec<AlternativeStatus>
}

/// Reads all of it. What cannot be read is taken for empty.
#[must_use]
pub fn read() -> Reads {
    Reads {
        held: Held {
            mine: pin::get_pinned_packages().unwrap_or_default(),
            everyones: pin::get_system_pinned_packages().unwrap_or_default()
        },
        alternatives: alternatives::status().unwrap_or_default()
    }
}

/// The packages that updates leave alone, or not every version of which is
/// allowed.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Held {
    /// Those the user holds, wherever they are installed.
    pub mine: Vec<PinnedPackage>,
    /// Those the administrator holds, of the system's packages.
    pub everyones: Vec<PinnedPackage>
}

impl Held {
    /// Whether nothing is held.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.mine.is_empty() && self.everyones.is_empty()
    }

    /// What holds the package `name` that is installed in `scope`, and who
    /// lets it go: the user, or the administrator.
    #[must_use]
    pub fn of(
        &self,
        name: &str,
        scope: Scope
    ) -> Option<(&PinnedPackage, Scope)> {
        let everyones = self
            .everyones
            .iter()
            .filter(|_| scope == Scope::System)
            .map(|pin| (pin, Scope::System));
        let mine = self.mine.iter().map(|pin| (pin, Scope::User));
        everyones.chain(mine).find(|(pin, _)| pin.is_for(name))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_held_version_is_let_go_by_who_holds_it() {
        let pin = |name: &str| PinnedPackage {
            source: name.to_string(),
            version: "1.2".to_string(),
            kind: pin::LockKind::Keep
        };
        let held = Held {
            mine: vec![pin("btop"), pin("kate")],
            everyones: vec![pin("kate"), pin("curl")]
        };
        let by = |name, scope| held.of(name, scope).map(|(_, by)| by);
        assert_eq!(by("btop", Scope::User), Some(Scope::User));
        assert_eq!(by("btop", Scope::System), Some(Scope::User));
        assert_eq!(by("kate", Scope::System), Some(Scope::System));
        assert_eq!(by("curl", Scope::System), Some(Scope::System));
        assert_eq!(by("curl", Scope::User), None, "that is only the system's");
    }
}
