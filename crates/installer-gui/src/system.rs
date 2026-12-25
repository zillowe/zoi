//! What the installer does to the live system itself: the keyboard
//! layout, programs in a terminal window (cfdisk, a shell, the log), and
//! restarting.

use std::process::{Command, ExitStatus, Stdio};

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

/// Runs `program` with `args` in a terminal window, until it ends, and
/// returns how the terminal ended. Most pass on the program's own status,
/// which says nothing for a shell or a pager that was simply closed.
///
/// # Errors
///
/// Returns why not, for people, when no terminal is found or it cannot
/// start.
pub fn run_in_terminal(
    program: &str,
    args: &[&str]
) -> Result<ExitStatus, String> {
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
        .map_err(|e| format!("{} could not start: {e}", terminal.display()))
}

/// Runs `program` with `args`, whatever comes of it.
fn try_run(program: &str, args: &[&str]) {
    let _ = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// What `program` with `args` prints, if it succeeds.
fn output(program: &str, args: &[&str]) -> Option<String> {
    Command::new(program)
        .args(args)
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
}

/// Switches the live system to the console keymap `keymap`, as the TUI
/// does, and the desktop session the installer is shown in to the layout
/// systemd has for it. It waits for the programs doing that, so it is not
/// for the thread drawing the window.
pub fn load_keymap(keymap: &str) {
    try_run("loadkeys", &[keymap]);
    try_run("localectl", &["set-keymap", keymap]);
    // systemd knows which X11 layout the console keymap is.
    let Some((layout, variant)) =
        output("localectl", &["status"]).and_then(|text| x11_layout(&text))
    else {
        return;
    };
    let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    let owner = session_owner();
    for command in session_commands(&desktop, &layout, &variant) {
        let command = match &owner {
            Some(owner) => owner.run_as(command),
            None => command
        };
        if let Some((program, args)) = command.split_first() {
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            try_run(program, &args);
        }
    }
}

/// The X11 layout and variant (empty for none) in what `localectl status`
/// prints, if it has one.
#[must_use]
pub fn x11_layout(status: &str) -> Option<(String, String)> {
    let value = |name: &str| {
        status
            .lines()
            .find_map(|line| line.trim().strip_prefix(name))
            .map(str::trim)
            .filter(|v| {
                !v.is_empty()
                    && v.chars().all(|c| {
                        c.is_ascii_alphanumeric()
                            || matches!(c, ',' | '-' | '_')
                    })
            })
            .map(str::to_string)
    };
    let layout = value("X11 Layout:")?;
    Some((layout, value("X11 Variant:").unwrap_or_default()))
}

/// The commands that switch a session of `desktop`
/// (`XDG_CURRENT_DESKTOP`) to `layout` and `variant`, each a program and
/// its arguments. The desktops with a Wayland session of their own read
/// the layout from their settings; elsewhere the X server has it.
#[must_use]
pub fn session_commands(
    desktop: &str,
    layout: &str,
    variant: &str
) -> Vec<Vec<String>> {
    let command = |words: &[&str]| {
        words.iter().map(|w| (*w).to_string()).collect::<Vec<_>>()
    };
    let is =
        |name: &str| desktop.split(':').any(|d| d.eq_ignore_ascii_case(name));
    if is("KDE") {
        let write = |key: &str, value: &str| {
            command(&[
                "kwriteconfig6",
                "--file",
                "kxkbrc",
                "--group",
                "Layout",
                "--key",
                key,
                value
            ])
        };
        return vec![
            write("LayoutList", layout),
            write("VariantList", variant),
            write("Use", "true"),
            command(&[
                "dbus-send",
                "--session",
                "--type=signal",
                "/Layouts",
                "org.kde.keyboard.reloadConfig"
            ]),
        ];
    }
    if is("GNOME") {
        let mut variants = variant.split(',');
        let sources: Vec<String> = layout
            .split(',')
            .map(|layout| match variants.next().unwrap_or_default() {
                "" => format!("('xkb', '{layout}')"),
                variant => format!("('xkb', '{layout}+{variant}')")
            })
            .collect();
        let sources = format!("[{}]", sources.join(", "));
        return vec![command(&[
            "gsettings",
            "set",
            "org.gnome.desktop.input-sources",
            "sources",
            &sources
        ])];
    }
    vec![command(&[
        "setxkbmap",
        "-layout",
        layout,
        "-variant",
        variant
    ])]
}

/// The user whose desktop session the installer is shown in, when that is
/// not root.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Owner {
    /// The user's number.
    uid: u32,
    /// The user's name.
    name: String,
    /// The user's home.
    home: String
}

impl Owner {
    /// The user in `line` of the user database.
    fn parse(line: &str) -> Option<Self> {
        let mut fields = line.trim().split(':');
        let name = fields.next()?.to_string();
        let uid = fields.nth(1)?.parse().ok()?;
        let home = fields.nth(2)?.to_string();
        (!name.is_empty() && uid != 0).then_some(Self { uid, name, home })
    }

    /// `command`, run as this user in the session: its settings are the
    /// user's, reached over the session's bus.
    fn run_as(&self, command: Vec<String>) -> Vec<String> {
        let Self { uid, name, home } = self;
        ["runuser", "-u", name.as_str(), "--", "env"]
            .into_iter()
            .map(str::to_string)
            .chain([
                format!("HOME={home}"),
                format!("XDG_RUNTIME_DIR=/run/user/{uid}"),
                format!(
                    "DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/{uid}/bus"
                )
            ])
            .chain(command)
            .collect()
    }
}

/// Who started the installer through sudo or pkexec.
fn session_owner() -> Option<Owner> {
    let uid: u32 = ["SUDO_UID", "PKEXEC_UID"]
        .iter()
        .find_map(|name| std::env::var(name).ok()?.parse().ok())?;
    Owner::parse(&output("getent", &["passwd", &uid.to_string()])?)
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

/// Switching the session's keyboard layout.
#[cfg(test)]
mod tests {
    use super::{Owner, session_commands, x11_layout};

    /// What `localectl status` prints after `set-keymap de-latin1`.
    const STATUS: &str = "System Locale: LANG=en_US.UTF-8\n    VC Keymap: \
                          de-latin1\n   X11 Layout: de\n    X11 Model: \
                          pc105\n\x20 X11 Variant: nodeadkeys\n  X11 Options: \
                          terminate:ctrl_alt_bksp\n";

    /// The layout and variant are found; an unset layout is none.
    #[test]
    fn the_layout_is_read_from_localectl() {
        assert_eq!(
            x11_layout(STATUS),
            Some(("de".to_string(), "nodeadkeys".to_string()))
        );
        assert_eq!(
            x11_layout("   X11 Layout: us,ru\n"),
            Some(("us,ru".to_string(), String::new()))
        );
        assert_eq!(x11_layout("   X11 Layout: (unset)\n"), None);
        assert_eq!(x11_layout("    VC Keymap: us\n"), None);
    }

    /// Each desktop is told in its own way.
    #[test]
    fn each_desktop_gets_the_layout_its_way() {
        let lines = |desktop: &str, layout: &str, variant: &str| {
            session_commands(desktop, layout, variant)
                .iter()
                .map(|c| c.join(" "))
                .collect::<Vec<_>>()
        };
        let kde = lines("KDE", "de", "nodeadkeys");
        assert!(
            kde.iter().any(|c| c.ends_with("--key LayoutList de")),
            "{kde:?}"
        );
        assert!(
            kde.last().is_some_and(|c| c.starts_with("dbus-send")),
            "{kde:?}"
        );
        assert_eq!(
            lines("ubuntu:GNOME", "us,ru", ",phonetic"),
            [
                "gsettings set org.gnome.desktop.input-sources sources \
                 [('xkb', 'us'), ('xkb', 'ru+phonetic')]"
            ]
        );
        assert_eq!(lines("XFCE", "de", ""), ["setxkbmap -layout de -variant "]);
    }

    /// The commands run as the session's user, with its bus.
    #[test]
    fn the_session_s_user_runs_them() {
        let owner = Owner::parse("live:x:1000:1000:Live:/home/live:/bin/sh\n")
            .expect("a user");
        assert_eq!(
            owner.run_as(vec!["true".to_string()]).join(" "),
            "runuser -u live -- env HOME=/home/live \
             XDG_RUNTIME_DIR=/run/user/1000 \
             DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/1000/bus true"
        );
        assert_eq!(Owner::parse("root:x:0:0:root:/root:/bin/sh"), None);
    }
}
