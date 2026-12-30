//! The umask while the system is changed.
//!
//! Root may have a umask of 077, for its own files. What a system-scope
//! change creates is for everybody, as are the files its hooks create: with
//! that umask, a new directory in `/usr` would be closed to all users. So
//! the umask is 022 as long as a [`SystemUmask`] is kept, and the user's own
//! again afterwards, for the programs Zoi starts.

use crate::types::Scope;

/// How many guards are kept, and the umask from before the first.
#[cfg(unix)]
static HELD: std::sync::Mutex<(usize, Option<nix::sys::stat::Mode>)> =
    std::sync::Mutex::new((0, None));

/// Keeps the umask at 022. A process has one for all its threads: it stays
/// so until the last of these is dropped.
#[must_use = "the umask is restored when this is dropped"]
pub struct SystemUmask(());

impl SystemUmask {
    /// Sets the umask to 022.
    pub fn hold() -> Self {
        #[cfg(unix)]
        {
            let mut held = HELD
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if held.0 == 0 {
                held.1 = Some(nix::sys::stat::umask(
                    nix::sys::stat::Mode::from_bits_truncate(0o022)
                ));
            }
            held.0 += 1;
        }
        Self(())
    }

    /// [`Self::hold`] for a change in `scope`, if that is the system.
    pub fn for_scope(scope: Scope) -> Option<Self> {
        (scope == Scope::System).then(Self::hold)
    }
}

impl Drop for SystemUmask {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            let mut held = HELD
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            held.0 = held.0.saturating_sub(1);
            if held.0 == 0
                && let Some(before) = held.1.take()
            {
                nix::sys::stat::umask(before);
            }
        }
    }
}
