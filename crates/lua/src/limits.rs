//! Limits on Lua code that only describes something.
//!
//! Recipes are evaluated when a registry is synced or searched, and a
//! `zoi.lua` when Zoi runs in its directory: one that loops forever or keeps
//! allocating must fail instead of hanging Zoi or using up the memory.
//! Builds have no limits.

use std::cell::Cell;
use std::time::{Duration, Instant};

use mlua::{Lua, VmState};

/// How long an evaluation may compute.
const TIME_LIMIT: Duration = Duration::from_secs(30);

/// How much memory an evaluation may use.
const MEMORY_LIMIT: usize = 1024 * 1024 * 1024;

/// The most that one step between two checks counts for. Lua is checked at
/// every loop turn and call, so a longer step is a function of Zoi's own
/// waiting for something, a download say, which is not computing.
const LONGEST_STEP: Duration = Duration::from_millis(100);

/// Makes what `lua` runs from now on fail once it computed for too long or
/// uses too much memory.
///
/// # Errors
///
/// Returns an error if the memory limit cannot be set.
pub fn limit_evaluation(lua: &Lua) -> mlua::Result<()> {
    limit(lua, TIME_LIMIT, MEMORY_LIMIT)
}

/// [`limit_evaluation`] with the given limits.
///
/// # Errors
///
/// Returns an error if the memory limit cannot be set.
fn limit(lua: &Lua, time: Duration, memory: usize) -> mlua::Result<()> {
    lua.set_memory_limit(memory)?;
    let last = Cell::new(Instant::now());
    let spent = Cell::new(Duration::ZERO);
    lua.set_interrupt(move |_| {
        let now = Instant::now();
        let step = now.duration_since(last.replace(now)).min(LONGEST_STEP);
        spent.set(spent.get().saturating_add(step));
        // Stays true: catching the error with `pcall` does not help.
        if spent.get() > time {
            return Err(mlua::Error::RuntimeError(format!(
                "it ran for more than {} seconds without finishing",
                time.as_secs()
            )));
        }
        Ok(VmState::Continue)
    });
    Ok(())
}

/// Evaluations that would never end.
#[cfg(test)]
mod tests {
    use super::*;

    /// An endless loop fails, also when it catches the error.
    #[test]
    fn an_endless_loop_is_stopped() {
        for code in [
            "while true do end",
            "while true do pcall(function() while true do end end) end"
        ] {
            let lua = Lua::new();
            limit(&lua, Duration::from_millis(200), MEMORY_LIMIT)
                .expect("limits");
            let error = lua.load(code).exec().expect_err("must be stopped");
            assert!(error.to_string().contains("without finishing"));
        }
    }

    /// Allocating without end fails.
    #[test]
    fn endless_allocation_is_stopped() {
        let lua = Lua::new();
        limit(&lua, TIME_LIMIT, 16 * 1024 * 1024).expect("limits");
        lua.load(
            "local t = {} while true do t[#t + 1] = string.rep('x', 1000) .. \
             #t end"
        )
        .exec()
        .expect_err("must be stopped");
    }
}
