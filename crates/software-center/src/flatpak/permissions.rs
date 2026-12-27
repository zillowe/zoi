//! What an application may do outside its sandbox, in plain words.

use std::collections::BTreeSet;

use crate::process::plain;

/// Something it may do, as its metadata has it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Grant {
    /// The list or section it is in (`filesystems`, `Session Bus Policy`).
    kind: String,
    /// What it is about (`home`, `org.freedesktop.secrets`).
    name: String,
    /// How far it goes (`ro`, `talk`); empty where there is nothing to tell.
    how: String
}

/// Everything an application may do outside its sandbox.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Permissions(BTreeSet<Grant>);

/// A permission in plain words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Allowed {
    /// The words.
    pub text: String,
    /// Whether it reaches the user's files, secrets or other programs, so
    /// that the sandbox holds little back.
    pub grave: bool
}

/// The keys of the metadata's `Context` that are no permissions.
const NOT_ASKED: [&str; 2] = ["persistent", "unset-environment"];

/// What every program with a window has, or what gives nothing away.
const USUAL: [(&str, &str); 7] = [
    ("shared", "ipc"),
    ("sockets", "wayland"),
    ("sockets", "inherit-wayland-socket"),
    ("devices", "dri"),
    ("features", "multiarch"),
    ("features", "per-app-dev-shm"),
    ("features", "devel")
];

/// What single permissions mean, by list and name, and whether that is
/// grave.
const WORDS: [(&str, &str, bool, &str); 19] = [
    ("shared", "network", false, "Use the network"),
    (
        "sockets",
        "x11",
        true,
        "See what you type, and what other windows show"
    ),
    (
        "sockets",
        "fallback-x11",
        false,
        "On a desktop without Wayland, see what you type and what other \
         windows show"
    ),
    (
        "sockets",
        "pulseaudio",
        false,
        "Play sound, and record with the microphone"
    ),
    (
        "sockets",
        "session-bus",
        true,
        "Control your other programs"
    ),
    (
        "sockets",
        "system-bus",
        true,
        "Talk to every service of the system"
    ),
    ("sockets", "ssh-auth", true, "Use your SSH keys"),
    ("sockets", "gpg-agent", true, "Use your GPG keys"),
    ("sockets", "pcsc", false, "Use smart cards"),
    ("sockets", "cups", false, "Print"),
    (
        "devices",
        "all",
        true,
        "Use every device, such as cameras and USB sticks"
    ),
    (
        "devices",
        "input",
        true,
        "Read what keyboards, game controllers and other devices send"
    ),
    ("devices", "usb", true, "Use every USB device"),
    ("devices", "kvm", false, "Run virtual machines"),
    ("devices", "shm", false, "Share memory with other programs"),
    ("features", "bluetooth", false, "Use Bluetooth"),
    ("features", "canbus", false, "Use CAN buses, as cars have"),
    (
        "filesystems",
        "host-os",
        false,
        "Read the programs of the system"
    ),
    (
        "filesystems",
        "host-etc",
        false,
        "Read the settings of the system"
    )
];

/// The user's folders, as Flatpak names them.
const FOLDERS: [(&str, &str); 8] = [
    ("xdg-desktop", "Desktop"),
    ("xdg-documents", "Documents"),
    ("xdg-download", "Downloads"),
    ("xdg-music", "Music"),
    ("xdg-pictures", "Pictures"),
    ("xdg-videos", "Videos"),
    ("xdg-public-share", "Public"),
    ("xdg-templates", "Templates")
];

/// Places that hold the settings, programs or keys of others.
const GRAVE_PLACES: [&str; 11] = [
    "/home",
    "/var/home",
    "/run",
    "/var",
    "xdg-config",
    "xdg-data",
    "~/.config",
    "~/.local",
    "~/.local/share",
    "~/.ssh",
    "~/.gnupg"
];

/// The services that are more than a program to talk to.
const SERVICES: [(&str, bool, &str); 4] = [
    (
        "org.freedesktop.Flatpak",
        true,
        "Run any program outside its sandbox"
    ),
    (
        "org.freedesktop.secrets",
        true,
        "Read and save passwords in your keyring"
    ),
    ("org.freedesktop.systemd1", true, "Start and stop services"),
    (
        "ca.desrt.dconf",
        false,
        "Read and change the settings of the desktop"
    )
];

/// `names` in a sentence, all of them.
fn all_of(names: &[String]) -> String {
    match names.split_last() {
        Some((last, rest)) if !rest.is_empty() => {
            format!("{} and {last}", rest.join(", "))
        }
        Some((last, _)) => last.clone(),
        None => String::new()
    }
}

/// What a list has as `item`: its name and how far it goes. `None` when it
/// takes something away.
fn item(kind: &str, item: &str) -> Option<(String, String)> {
    let item = plain(item.trim());
    if item.is_empty() || item.starts_with('!') {
        return None;
    }
    // Only given when something holds (since Flatpak 1.17).
    if let Some((name, when)) = item
        .strip_prefix("if:")
        .and_then(|rest| rest.split_once(':'))
    {
        return Some(if (name, when) == ("x11", "!has-wayland") {
            ("fallback-x11".to_string(), String::new())
        } else {
            (name.to_string(), String::new())
        });
    }
    if kind == "filesystems"
        && let Some((path, how)) = item.rsplit_once(':')
        && matches!(how, "ro" | "rw" | "create")
    {
        // Reading and changing is what it is without a word.
        let how = if how == "ro" { how } else { "" };
        return Some((path.to_string(), how.to_string()));
    }
    Some((item, String::new()))
}

/// Whether a policy for `pattern` is one for the service `name` too.
fn covers(pattern: &str, name: &str) -> bool {
    match pattern.strip_suffix('*') {
        Some(start) => name.starts_with(start),
        None => pattern == name
    }
}

/// The folder or file `path` as people know it.
fn place(path: &str) -> String {
    let (first, rest) = path.split_once('/').unwrap_or((path, ""));
    match FOLDERS.iter().find(|(name, _)| *name == first) {
        Some((_, folder)) if rest.is_empty() => format!("your {folder} folder"),
        Some((_, folder)) => format!("{rest} in your {folder} folder"),
        None => path.to_string()
    }
}

impl Permissions {
    /// Those in the metadata of an application, as `flatpak remote-info -m`
    /// and `flatpak info -m` print it.
    #[must_use]
    pub fn read(metadata: &str) -> Self {
        let mut section = "";
        let mut granted = BTreeSet::new();
        let mut grant = |kind: &str, name: String, how: String| {
            granted.insert(Grant {
                kind: plain(kind),
                name,
                how
            });
        };
        for line in metadata.lines().map(str::trim) {
            if let Some(name) =
                line.strip_prefix('[').and_then(|l| l.strip_suffix(']'))
            {
                section = name;
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let (key, value) = (key.trim(), value.trim());
            if section == "Context" && !NOT_ASKED.contains(&key) {
                for (name, how) in
                    value.split(';').filter_map(|one| item(key, one))
                {
                    grant(key, name, how);
                }
            } else if section.ends_with(" Bus Policy") && value != "none" {
                grant(section, plain(key), plain(value));
            } else if section == "USB Devices" && key == "enumerable-devices" {
                grant("usb", plain(value), String::new());
            } else if section.starts_with("Policy ") {
                grant(section, plain(key), plain(value));
            }
        }
        // It also has the older name then, which counts for less.
        let has_fallback = granted
            .iter()
            .any(|one| one.kind == "sockets" && one.name == "fallback-x11");
        if has_fallback {
            granted.retain(|one| !(one.kind == "sockets" && one.name == "x11"));
        }
        Self(granted)
    }

    /// Whether `held` allows `one` already, or more than that.
    fn has(held: &Grant, one: &Grant) -> bool {
        /// How far the word `how` goes.
        fn reach(how: &str) -> u8 {
            match how {
                "ro" | "see" => 0,
                "own" => 2,
                _ => 1
            }
        }
        if held.kind != one.kind || reach(&held.how) < reach(&one.how) {
            return false;
        }
        let in_home = |name: &str| {
            matches!(name, "home" | "~" | "~/")
                || name.starts_with("~/")
                || name.starts_with("xdg-") && !name.starts_with("xdg-run")
        };
        held.name == one.name
            || match (held.kind.as_str(), held.name.as_str()) {
                ("filesystems", "host" | "home" | "~" | "~/") => {
                    in_home(&one.name)
                }
                ("sockets", "x11") => one.name == "fallback-x11",
                ("devices", "all") => one.name != "shm",
                (kind, pattern) => {
                    kind.ends_with(" Bus Policy") && covers(pattern, &one.name)
                }
            }
    }

    /// Those that `before` does not allow.
    #[must_use]
    pub fn beyond(&self, before: &Self) -> Self {
        Self(
            self.0
                .iter()
                .filter(|one| !before.0.iter().any(|held| Self::has(held, one)))
                .cloned()
                .collect()
        )
    }

    /// Whether there are none worth telling.
    #[must_use]
    pub fn is_usual(&self) -> bool {
        self.in_words().is_empty()
    }

    /// Whether the sandbox holds the application back: none of them reaches
    /// the user's files, secrets or other programs.
    #[must_use]
    pub fn is_sandboxed(&self) -> bool {
        !self.in_words().iter().any(|one| one.grave)
    }

    /// They in plain words, the grave ones first. What has no words here is
    /// shown as Flatpak calls it, never left out.
    #[must_use]
    pub fn in_words(&self) -> Vec<Allowed> {
        let mut told = Vec::new();
        let mut tell = |grave: bool, text: String| {
            let one = Allowed { text, grave };
            if !told.contains(&one) {
                told.push(one);
            }
        };
        let is_usual = |one: &Grant| {
            USUAL.contains(&(one.kind.as_str(), one.name.as_str()))
        };
        for one in self.0.iter().filter(|one| !is_usual(one)) {
            let known = WORDS.iter().find(|(kind, name, ..)| {
                *kind == one.kind && *name == one.name
            });
            if let Some((_, _, grave, words)) = known {
                tell(*grave, (*words).to_string());
                continue;
            }
            match one.kind.as_str() {
                "usb" => tell(false, "Use some USB devices".to_string()),
                "filesystems" => {
                    if let Some((grave, words)) = Self::whole(one) {
                        tell(grave, words);
                    }
                }
                kind if kind.ends_with(" Bus Policy") => {
                    for (name, grave, words) in SERVICES {
                        if one.how != "see" && covers(&one.name, name) {
                            tell(grave, words.to_string());
                        }
                    }
                }
                kind if one.how.is_empty() => {
                    tell(false, format!("{kind}: {}", one.name));
                }
                kind => {
                    tell(false, format!("{kind}: {}={}", one.name, one.how));
                }
            }
        }
        self.tell_places(&mut tell);
        self.tell_services(&mut tell);
        told.sort_by_key(|one| !one.grave);
        told
    }

    /// The words for a place that holds much, and whether it is grave.
    fn whole(one: &Grant) -> Option<(bool, String)> {
        let does = if one.how == "ro" {
            "Read"
        } else {
            "Read and change"
        };
        let what = match one.name.as_str() {
            "host" | "host-root" | "/" => "all your files and those of others",
            "home" | "~" | "~/" => "everything in your home folder",
            name if GRAVE_PLACES.contains(&name.trim_end_matches('/'))
                || name.contains("flatpak") =>
            {
                return Some((true, format!("{does} {name}")));
            }
            _ => return None
        };
        Some((true, format!("{does} {what}")))
    }

    /// Tells of the other places, those that can be changed first.
    fn tell_places(&self, tell: &mut dyn FnMut(bool, String)) {
        for (how, does) in [("", "Read and change"), ("ro", "Read")] {
            let places: Vec<String> = self
                .0
                .iter()
                .filter(|one| one.kind == "filesystems" && one.how == how)
                .filter(|one| {
                    Self::whole(one).is_none()
                        && !matches!(one.name.as_str(), "host-os" | "host-etc")
                })
                .map(|one| place(&one.name))
                .collect();
            if !places.is_empty() {
                tell(false, format!("{does} {}", all_of(&places)));
            }
        }
    }

    /// Tells of the other programs and services it talks to.
    fn tell_services(&self, tell: &mut dyn FnMut(bool, String)) {
        for (kind, what) in [
            ("Session Bus Policy", "these programs"),
            ("System Bus Policy", "these services of the system"),
            (
                "Accessibility Bus Policy",
                "these programs for accessibility"
            )
        ] {
            let of = |sees: bool| -> Vec<String> {
                self.0
                    .iter()
                    .filter(|one| {
                        one.kind == kind
                            && (one.how == "see") == sees
                            && (sees
                                || !SERVICES
                                    .iter()
                                    .any(|(name, ..)| *name == one.name))
                    })
                    .map(|one| one.name.clone())
                    .collect()
            };
            // One for a whole family, such as `org.freedesktop.*`.
            let (wide, single): (Vec<String>, Vec<String>) =
                of(false).into_iter().partition(|name| {
                    name.ends_with('*') && name.split('.').count() < 4
                });
            for (grave, names, does) in [
                (true, wide, "Talk to"),
                (false, single, "Talk to"),
                (false, of(true), "See whether they run:")
            ] {
                if names.is_empty() {
                    continue;
                }
                let names = all_of(&names);
                tell(
                    grave,
                    if does.ends_with(':') {
                        format!("{does} {names}")
                    } else {
                        format!("{does} {what}: {names}")
                    }
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What an application with these lines of metadata may do.
    fn said(lines: &[&str]) -> Vec<(bool, String)> {
        Permissions::read(&lines.join("\n"))
            .in_words()
            .into_iter()
            .map(|one| (one.grave, one.text))
            .collect()
    }

    #[test]
    fn what_every_window_has_is_not_told() {
        let usual = [
            "[Application]",
            "name=org.example.App",
            "runtime=org.gnome.Platform/x86_64/51",
            "[Context]",
            "shared=ipc;",
            "sockets=wayland;",
            "devices=dri;",
            "persistent=.app;",
            "[Environment]",
            "A=b",
            "[Session Bus Policy]",
            "org.example.Other=none"
        ];
        assert!(Permissions::read(&usual.join("\n")).is_usual());
    }

    #[test]
    fn the_grave_ones_come_first() {
        assert_eq!(
            said(&[
                "[Context]",
                "shared=network;ipc;",
                "sockets=x11;wayland;",
                "filesystems=home;xdg-download;xdg-music/new:ro;!host;"
            ]),
            [
                (
                    true,
                    "Read and change everything in your home folder".into()
                ),
                (
                    true,
                    "See what you type, and what other windows show".into()
                ),
                (false, "Use the network".into()),
                (false, "Read and change your Downloads folder".into()),
                (false, "Read new in your Music folder".into())
            ]
        );
    }

    #[test]
    fn x11_as_a_fallback_is_no_x11() {
        for sockets in
            ["x11;wayland;fallback-x11;", "wayland;if:x11:!has-wayland;"]
        {
            let said = said(&["[Context]", &format!("sockets={sockets}")]);
            assert_eq!(said.len(), 1, "{said:?}");
            assert!(said.iter().all(|(grave, text)| {
                !grave && text.starts_with("On a desktop without Wayland")
            }));
        }
    }

    #[test]
    fn a_way_out_of_the_sandbox_is_grave() {
        for line in [
            "org.freedesktop.Flatpak=talk",
            "org.freedesktop.*=talk",
            "*=own"
        ] {
            let said = said(&["[Session Bus Policy]", line]);
            assert!(
                said.contains(&(
                    true,
                    "Run any program outside its sandbox".into()
                )),
                "{line}: {said:?}"
            );
        }
        let said = said(&["[Context]", "filesystems=xdg-data/flatpak:ro"]);
        assert_eq!(said, [(true, "Read xdg-data/flatpak".into())]);
    }

    #[test]
    fn other_programs_are_named() {
        assert_eq!(
            said(&[
                "[Session Bus Policy]",
                "org.a.One=talk",
                "org.a.Two=own",
                "org.a.Three=see"
            ]),
            [
                (
                    false,
                    "Talk to these programs: org.a.One and org.a.Two".into()
                ),
                (false, "See whether they run: org.a.Three".into())
            ]
        );
    }

    #[test]
    fn what_is_not_known_is_shown_as_it_is() {
        assert_eq!(
            said(&["[Context]", "devices=teleporter;", "new-things=one;"]),
            [
                (false, "devices: teleporter".into()),
                (false, "new-things: one".into())
            ]
        );
        assert_eq!(
            said(&["[Policy portal]", "camera=always"]),
            [(false, "Policy portal: camera=always".into())]
        );
    }

    #[test]
    fn only_what_goes_further_is_more() {
        let of = |line: &str| Permissions::read(&format!("[Context]\n{line}"));
        for (before, then, more) in [
            ("shared=ipc;", "shared=ipc;network;", true),
            ("filesystems=home:ro;", "filesystems=home;", true),
            ("filesystems=home;", "filesystems=home:ro;", false),
            ("filesystems=host;", "filesystems=xdg-music;", false),
            ("filesystems=xdg-music;", "filesystems=home;", true),
            ("filesystems=home;", "filesystems=xdg-run/a;", true),
            ("filesystems=home;", "filesystems=host;", true),
            ("sockets=x11;", "sockets=fallback-x11;wayland;", false),
            ("devices=all;", "devices=input;", false),
            ("devices=dri;", "devices=all;", true)
        ] {
            let beyond = of(then).beyond(&of(before));
            assert_eq!(!beyond.is_usual(), more, "{before} {then}");
        }
        let bus = |line: &str| {
            Permissions::read(&format!("[Session Bus Policy]\n{line}"))
        };
        let beyond = |then: &str, before: &str| {
            !bus(then).beyond(&bus(before)).is_usual()
        };
        assert!(beyond("org.a.B=talk", "org.a.B=see"));
        assert!(beyond("org.a.B=own", "org.a.B=talk"));
        assert!(!beyond("org.a.B=talk", "org.a.*=talk"));
    }

    #[test]
    fn a_sandbox_with_wide_holes_is_none() {
        for (line, is_one) in [
            ("shared=network;ipc;", true),
            ("sockets=wayland;fallback-x11;pulseaudio;", true),
            ("filesystems=xdg-music;", true),
            ("filesystems=home;", false),
            ("filesystems=home:ro;", false),
            ("filesystems=host;", false),
            ("filesystems=xdg-config;", false),
            ("sockets=session-bus;", false),
            ("devices=all;", false)
        ] {
            let permissions = Permissions::read(&format!("[Context]\n{line}"));
            assert_eq!(permissions.is_sandboxed(), is_one, "{line}");
        }
        let escape = "[Session Bus Policy]\norg.freedesktop.Flatpak=talk";
        assert!(!Permissions::read(escape).is_sandboxed());
    }

    #[test]
    fn the_order_in_the_file_does_not_matter() {
        let one = Permissions::read("[Context]\nshared=network;ipc;");
        let other = Permissions::read("[Context]\nshared=ipc;network;");
        assert_eq!(one, other);
        let more = Permissions::read("[Context]\nshared=ipc;network;new;");
        assert_ne!(one, more);
    }
}
