//! What the installer does to the live system itself: the keyboard
//! layout, programs in a terminal window (cfdisk, a shell, the log), and
//! restarting.

use std::process::{Command, Stdio};

use zoios_installer::tui::find_program;

/// Terminal emulators, in the order looked for, with the arguments that
/// run a command in them and wait for it.
const TERMINALS: &[(&str, &[&str])] = &[
    ("konsole", &["--nofork", "-e"]),
    ("kgx", &["--wait", "--"]),
    ("gnome-terminal", &["--wait", "--"]),
    ("foot", &[]),
    ("xterm", &["-e"])
];

/// The terminal emulator found, and how to run a command in it.
#[must_use]
pub fn terminal() -> Option<(std::path::PathBuf, &'static [&'static str])> {
    TERMINALS
        .iter()
        .find_map(|(name, args)| find_program(name).map(|path| (path, *args)))
}

/// Runs `program` with `args` in a terminal window, until it ends.
///
/// # Errors
///
/// Returns why not, for people, when no terminal is found or it cannot
/// start.
pub fn run_in_terminal(program: &str, args: &[&str]) -> Result<(), String> {
    let Some((terminal, prefix)) = terminal() else {
        return Err(format!(
            "No terminal emulator was found (konsole, kgx, gnome-terminal, \
             foot or xterm) to run {program} in."
        ));
    };
    let program = find_program(program).map_or_else(
        || program.to_string(),
        |p| p.to_string_lossy().into_owned()
    );
    Command::new(&terminal)
        .args(prefix)
        .arg(&program)
        .args(args)
        .stdin(Stdio::null())
        .status()
        .map(|_| ())
        .map_err(|e| format!("{} could not start: {e}", terminal.display()))
}

/// Switches the live system to the console keymap `keymap`, as the TUI
/// does, and the graphical session's layout where systemd can.
pub fn load_keymap(keymap: &str) {
    for (program, args) in [
        ("loadkeys", vec![keymap]),
        ("localectl", vec!["set-keymap", keymap])
    ] {
        let _ = Command::new(program)
            .args(args)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

/// Unmounts `target`, so everything is written, then runs `systemctl
/// action` (`reboot`, `poweroff`).
///
/// # Errors
///
/// Returns why not, for people.
pub fn unmount_and(target: &str, action: &str) -> Result<(), String> {
    // systemd closes the LUKS volumes on the way down.
    let unmounted = Command::new("umount")
        .args(["-R", target])
        .status()
        .is_ok_and(|s| s.success());
    if !unmounted {
        return Err(format!(
            "Could not unmount {target}; see what still uses it (fuser -vm \
             {target})."
        ));
    }
    match Command::new("systemctl").arg(action).status() {
        Ok(status) if status.success() => Ok(()),
        Ok(status) => Err(format!("systemctl {action} failed ({status}).")),
        Err(e) => Err(format!("systemctl could not start: {e}"))
    }
}
