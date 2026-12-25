//! Holding off a shutdown or suspend while Zoi changes the system: cut short,
//! that can leave one that does not boot.
//!
//! logind is asked through `systemd-inhibit`, which holds its lock for as long
//! as the program it runs. That is `cat`, reading a pipe only this process
//! has the other end of: however Zoi ends, the lock goes with it.
//!
//! Only as root: that needs no question, and other users' packages are not
//! what a system boots with. Without systemd nothing is held off, and nothing
//! fails.

#[cfg(target_os = "linux")]
use std::process::{Child, Command, Stdio};
#[cfg(target_os = "linux")]
use std::sync::{Mutex, PoisonError};

/// How many [`Awake`] there are, and the program that holds the lock for all
/// of them.
#[cfg(target_os = "linux")]
static HELD: Mutex<(usize, Option<Child>)> = Mutex::new((0, None));

/// While it lives, the machine does not shut down or suspend by itself or
/// for a user.
#[must_use = "dropping it lets the machine shut down"]
pub struct Awake(());

/// Holds off a shutdown until what this returns, and every other one, is
/// dropped.
pub fn hold() -> Awake {
    #[cfg(target_os = "linux")]
    {
        let mut held = HELD.lock().unwrap_or_else(PoisonError::into_inner);
        if held.0 == 0 {
            held.1 = applies().then(|| start(&mut inhibit())).flatten();
        }
        held.0 += 1;
    }
    Awake(())
}

impl Drop for Awake {
    fn drop(&mut self) {
        #[cfg(target_os = "linux")]
        {
            let mut held = HELD.lock().unwrap_or_else(PoisonError::into_inner);
            held.0 = held.0.saturating_sub(1);
            if held.0 == 0
                && let Some(holder) = held.1.take()
            {
                end(holder);
            }
        }
    }
}

/// Whether there is a logind to ask, and it does as this user says.
#[cfg(target_os = "linux")]
fn applies() -> bool {
    nix::unistd::geteuid().is_root()
        && std::path::Path::new("/run/systemd/system").is_dir()
}

/// The command that holds the lock until its standard input ends.
#[cfg(target_os = "linux")]
fn inhibit() -> Command {
    let mut cmd = Command::new("systemd-inhibit");
    cmd.args([
        "--what=shutdown:sleep",
        "--who=Zoi",
        "--why=Software is being installed or removed",
        "--mode=block",
        "cat"
    ]);
    cmd
}

/// Starts `cmd` away from the terminal, so that Ctrl+C, after which Zoi still
/// has things to undo, does not reach it. `None` when it cannot be started.
#[cfg(target_os = "linux")]
fn start(cmd: &mut Command) -> Option<Child> {
    use std::os::unix::process::CommandExt as _;

    cmd.stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .ok()
}

/// Ends what [`start`] started.
#[cfg(target_os = "linux")]
fn end(mut holder: Child) {
    // `wait` closes its standard input first.
    let _ = holder.wait();
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::{end, start};

    #[test]
    fn the_holder_lives_until_it_is_ended() {
        let mut holder =
            start(&mut std::process::Command::new("cat")).expect("cat runs");
        assert!(
            holder.try_wait().expect("its state").is_none(),
            "it waits for the end of its input"
        );
        end(holder);
        assert!(
            start(&mut std::process::Command::new("/no/such/program"))
                .is_none()
        );
    }
}
