//! The known security problems this run may install packages with
//! (`--accept-advisory`).

use std::sync::{PoisonError, RwLock};

/// Accepts every advisory, in place of an ID.
pub const ALL: &str = "all";

/// The IDs of this run.
static ACCEPTED: RwLock<Vec<String>> = RwLock::new(Vec::new());

/// Sets the IDs of the advisories that are accepted, or [`ALL`]. They replace
/// the ones set before.
pub fn set_accepted(ids: &[String]) {
    *ACCEPTED.write().unwrap_or_else(PoisonError::into_inner) = ids.to_vec();
}

/// The IDs set with [`set_accepted`], to hand them to another Zoi.
#[must_use]
pub fn accepted() -> Vec<String> {
    ACCEPTED
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

/// Whether the advisory `id` is accepted.
#[must_use]
pub fn accepts(id: &str) -> bool {
    ACCEPTED
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .any(|accepted| {
            accepted.eq_ignore_ascii_case(ALL)
                || accepted.eq_ignore_ascii_case(id)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One test, as the IDs are for the whole process.
    #[test]
    fn only_what_is_named_is_accepted() {
        assert!(!accepts("ZSA-2026-1"));
        set_accepted(&["zsa-2026-1".to_string()]);
        assert!(accepts("ZSA-2026-1"));
        assert!(!accepts("ZSA-2026-10"));
        set_accepted(&[ALL.to_string()]);
        assert!(accepts("ZSA-2026-10"));
        set_accepted(&[]);
        assert!(!accepts("ZSA-2026-1"));
    }
}
