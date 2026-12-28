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
    pub grave: bool,
    /// Whether it is known what it means. Otherwise the text is what Flatpak
    /// calls it.
    pub known: bool
}

/// What the sandbox of an application is worth.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sandbox {
    /// It holds the application back.
    Holds,
    /// The application can reach far beyond it.
    Open,
    /// The application has permissions nobody here knows.
    Unknown
}

/// How far a place reaches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reach {
    /// Not beyond what is in it.
    Plain,
    /// It holds keys or passwords.
    Secrets,
    /// Programs outside the sandbox start or trust what is in it.
    Trusted,
    /// It holds much, or what controls other programs.
    Far,
    /// Nobody here knows.
    Unknown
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

/// The folders for settings and the like, and where they are.
const HIDDEN: [(&str, &str); 4] = [
    ("xdg-config", "~/.config"),
    ("xdg-data", "~/.local/share"),
    ("xdg-cache", "~/.cache"),
    ("xdg-state", "~/.local/state")
];

/// Places with keys and passwords, which are grave to read too.
const SECRETS: [&str; 14] = [
    "~/.ssh",
    "~/.gnupg",
    "~/.pki",
    "~/.netrc",
    "~/.aws",
    "~/.kube",
    "~/.docker",
    "~/.password-store",
    "~/.mozilla",
    "~/.thunderbird",
    "~/.local/share/keyrings",
    "~/.local/share/kwalletd",
    "~/.config/google-chrome",
    "~/.config/chromium"
];

/// Whole places that hold the settings, programs or sockets of others:
/// grave to read too.
const WIDE: [&str; 8] = [
    "/var",
    "/tmp",
    "~/.config",
    "~/.local",
    "~/.local/share",
    "~/.var",
    "~/.var/app",
    "xdg-run"
];

/// Places below `xdg-run` that give no more than what they are for.
const HARMLESS: [&str; 6] = [
    "pipewire-0",
    "app",
    "gvfs",
    "gvfsd",
    "dconf",
    "speech-dispatcher"
];

/// Places below `xdg-run` that control other programs or hold keys.
const CONTROL: [&str; 11] = [
    "bus",
    "systemd",
    "keyring",
    "gnupg",
    "gcr",
    "ssh-agent",
    "podman",
    "docker.sock",
    "dbus-1",
    "flatpak",
    "doc"
];

/// The names for the system's own programs and settings.
const SYSTEM: [&str; 2] = ["host-os", "host-etc"];

/// The socket for sound and cameras.
const PIPEWIRE: &str = "xdg-run/pipewire-0";

/// The lists of who may be talked to, and what those are.
const BUSES: [(&str, &str); 3] = [
    ("Session Bus Policy", "these programs"),
    ("System Bus Policy", "these services of the system"),
    (
        "Accessibility Bus Policy",
        "these programs for accessibility"
    )
];

/// The services that are more than a program to talk to.
const SERVICES: [(&str, bool, &str); 7] = [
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
    (
        "org.kde.kwalletd5",
        true,
        "Read and save passwords in KDE's wallet"
    ),
    (
        "org.kde.kwalletd6",
        true,
        "Read and save passwords in KDE's wallet"
    ),
    (
        "org.freedesktop.impl.portal.PermissionStore",
        true,
        "Change what applications are allowed to do"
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
        return Some((tidy(path), how.to_string()));
    }
    if kind == "filesystems" {
        return Some((tidy(&item), String::new()));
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

/// `path` as Flatpak takes it: `home/.ssh/` is `~/.ssh`.
pub(super) fn tidy(path: &str) -> String {
    let path = path.replace('\\', "");
    let mut parts: Vec<&str> = path
        .split('/')
        .enumerate()
        .filter(|(at, part)| *at == 0 || !matches!(*part, "" | "."))
        .map(|(_, part)| part)
        .collect();
    if parts.len() == 1 {
        return match parts.first().copied() {
            Some("~") => "home".to_string(),
            // Only slashes: everything.
            Some("") => "/".to_string(),
            one => one.unwrap_or_default().to_string()
        };
    }
    if let Some(first) = parts.first_mut()
        && *first == "home"
    {
        *first = "~";
    }
    parts.join("/")
}

/// Whether `path` is `place` or in it.
fn is_in(path: &str, place: &str) -> bool {
    path.strip_prefix(place)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// `path` with the folders for settings where they usually are.
fn real(path: &str) -> String {
    HIDDEN
        .iter()
        .find(|(name, _)| is_in(path, name))
        .map_or_else(
            || path.to_string(),
            |(name, at)| path.replacen(name, at, 1)
        )
}

/// How far the place `path` reaches, which can be changed if `writes`.
fn reach_of(path: &str, writes: bool) -> Reach {
    let path = real(path);
    let path = path.as_str();
    if SECRETS.iter().any(|place| is_in(path, place)) {
        return Reach::Secrets;
    }
    if WIDE.contains(&path) || path.contains("flatpak") {
        return Reach::Far;
    }
    if let Some(socket) = path.strip_prefix("xdg-run/") {
        let is = |names: &[&str]| names.iter().any(|name| is_in(socket, name));
        return if is(&CONTROL) {
            Reach::Far
        } else if is(&HARMLESS) || socket.starts_with("discord-ipc-") {
            Reach::Plain
        } else {
            Reach::Unknown
        };
    }
    if let Some(below) = path.strip_prefix("~/") {
        return if writes && (below.starts_with('.') || is_in(below, "bin")) {
            Reach::Trusted
        } else {
            Reach::Plain
        };
    }
    if path.starts_with('/') {
        let is = |places: &[&str]| places.iter().any(|one| is_in(path, one));
        return if is(&["/mnt", "/media", "/run/media", "/srv"]) {
            Reach::Plain
        } else if is(&["/home", "/var/home", "/root", "/run", "/var/run"])
            || is(&["/dev", "/proc", "/sys"])
            || path.starts_with("/tmp/.")
        {
            // Everybody's files, or what controls the system. A socket can
            // be talked to where it can only be read.
            Reach::Far
        } else if is(&["/tmp"]) || !writes {
            Reach::Plain
        } else {
            Reach::Trusted
        };
    }
    let first = path.split('/').next().unwrap_or(path);
    if FOLDERS.iter().any(|(name, _)| *name == first) {
        Reach::Plain
    } else {
        Reach::Unknown
    }
}

/// Folders of the user's that hold what runs outside the sandbox, or that say
/// what an application may do. Reading all of them is much too.
const LEAD_OUT: [&str; 5] = [
    "~",
    "~/.config",
    "~/.local",
    "~/.local/share",
    "~/.local/share/flatpak"
];

/// Single places in them that are started, or say what is. What is in them
/// is as well.
const STARTED: [&str; 20] = [
    "~/.local/share/flatpak",
    "~/.local/share/applications",
    "~/.local/share/dbus-1",
    "~/.local/share/systemd",
    "~/.local/bin",
    "~/bin",
    "~/.config/autostart",
    "~/.config/systemd",
    "~/.config/environment.d",
    "~/.config/plasma-workspace",
    "~/.config/fish",
    "~/.bashrc",
    "~/.bash_profile",
    "~/.bash_login",
    "~/.profile",
    "~/.xprofile",
    "~/.zshrc",
    "~/.zshenv",
    "~/.zprofile",
    "~/.zlogin"
];

/// What an application reaches in files and folders that lead out of its
/// sandbox when it can change them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Access {
    /// Which, in words.
    what: String,
    /// Whether it can change them, not only read them.
    pub writes: bool,
    /// Whether what Flatpak allows it is there too.
    has_overrides: bool
}

impl Access {
    /// That of `path`, which can be changed unless `how` is `ro`. `None` when
    /// it does not lead out.
    #[must_use]
    pub fn of(path: &str, how: &str) -> Option<Self> {
        let writes = how != "ro";
        if matches!(path, "host" | "host-root" | "/home" | "/var/home") {
            return Some(Self {
                what: "all your files".to_string(),
                writes,
                has_overrides: false
            });
        }
        let shown = real(path);
        // A home folder by its whole path.
        let below = ["/home/", "/var/home/"]
            .iter()
            .find_map(|place| path.strip_prefix(place))
            .map(|rest| match rest.split_once('/') {
                Some((_, rest)) => format!("~/{rest}"),
                None => "~".to_string()
            });
        let place = match (path, below) {
            ("home", _) => "~".to_string(),
            (_, Some(below)) => below,
            _ => shown.clone()
        };
        let is_wide = LEAD_OUT.contains(&place.as_str());
        let is_started = STARTED.iter().any(|one| is_in(&place, one));
        let leads_out = is_wide || (writes && is_started);
        if !leads_out {
            return None;
        }
        Some(Self {
            what: if path == "home" {
                "everything in your home folder".to_string()
            } else if is_wide {
                format!("everything in {shown}")
            } else {
                shown
            },
            writes,
            has_overrides: is_in(&place, "~/.local/share/flatpak")
        })
    }

    /// What it lets an application do.
    #[must_use]
    pub fn in_words(&self) -> String {
        let what = &self.what;
        if !self.writes {
            return format!("Read {what}");
        }
        let more = if self.has_overrides {
            "allow itself more and "
        } else {
            ""
        };
        format!(
            "Read and change {what}, and through that {more}run programs \
             outside the sandbox"
        )
    }
}

/// The folder or file `path` as people know it.
fn place(path: &str) -> String {
    let (first, rest) = path.split_once('/').unwrap_or((path, ""));
    match FOLDERS.iter().find(|(name, _)| *name == first) {
        Some((_, folder)) if rest.is_empty() => format!("your {folder} folder"),
        Some((_, folder)) => format!("{rest} in your {folder} folder"),
        None => real(path)
    }
}

impl Permissions {
    /// Those in the metadata of an application, as `flatpak remote-info -m`
    /// and `flatpak info -m` print it.
    #[must_use]
    pub fn read(metadata: &str) -> Self {
        // What it may do with its own folder is no permission.
        let own = metadata
            .lines()
            .find_map(|line| line.trim().strip_prefix("name="))
            .map(|id| format!("~/.var/app/{}", id.trim()));
        let is_own = |kind: &str, name: &str| {
            kind == "filesystems"
                && own.as_ref().is_some_and(|own| is_in(name, own))
        };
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
                    if !is_own(key, &name) {
                        grant(key, name, how);
                    }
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
            name == "home"
                || name.starts_with("~/")
                || name.starts_with("xdg-") && !name.starts_with("xdg-run")
        };
        held.name == one.name
            || match (held.kind.as_str(), held.name.as_str()) {
                ("filesystems", "host" | "home") => in_home(&one.name),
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

    /// What the sandbox is worth with them: it holds only if each is known,
    /// and none reaches the user's files, secrets or other programs.
    #[must_use]
    pub fn sandbox(&self) -> Sandbox {
        let all = self.in_words();
        if all.iter().any(|one| one.grave) {
            Sandbox::Open
        } else if all.iter().all(|one| one.known) {
            Sandbox::Holds
        } else {
            Sandbox::Unknown
        }
    }

    /// They in plain words, the grave ones first. What has no words here is
    /// shown as Flatpak calls it, never left out.
    #[must_use]
    pub fn in_words(&self) -> Vec<Allowed> {
        let mut told = Vec::new();
        let mut add = |one: Allowed| {
            if !told.contains(&one) {
                told.push(one);
            }
        };
        self.tell(&mut |grave, text| {
            add(Allowed {
                text,
                grave,
                known: true
            });
        });
        for text in self.unknown() {
            add(Allowed {
                text,
                grave: false,
                known: false
            });
        }
        told.sort_by_key(|one| !one.grave);
        told
    }

    /// Tells of those that are known.
    fn tell(&self, tell: &mut dyn FnMut(bool, String)) {
        let is_usual = |one: &Grant| {
            USUAL.contains(&(one.kind.as_str(), one.name.as_str()))
        };
        for one in self.0.iter().filter(|one| !is_usual(one)) {
            if one.kind == "filesystems" && one.name == PIPEWIRE {
                tell(
                    false,
                    "Play sound, and use the microphone and perhaps cameras, \
                     without asking"
                        .to_string()
                );
                continue;
            }
            // Those can only be read with this word.
            if one.kind == "filesystems"
                && SYSTEM.contains(&one.name.as_str())
                && one.how != "ro"
            {
                tell(true, Self::far(one).unwrap_or_default());
                continue;
            }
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
                    if let Some(words) = Self::far(one) {
                        tell(true, words);
                    }
                }
                kind if kind.ends_with(" Bus Policy") => {
                    for (name, grave, words) in SERVICES {
                        if one.how != "see" && covers(&one.name, name) {
                            tell(grave, words.to_string());
                        }
                    }
                }
                _ => {}
            }
        }
        self.tell_places(tell);
        self.tell_services(tell);
    }

    /// What has no words here, as Flatpak calls it.
    fn unknown(&self) -> Vec<String> {
        self.0
            .iter()
            .filter(|one| {
                let (kind, name) = (one.kind.as_str(), one.name.as_str());
                match kind {
                    "usb" => false,
                    "filesystems" => {
                        Self::far(one).is_none()
                            && !SYSTEM.contains(&name)
                            && reach_of(name, one.how != "ro") == Reach::Unknown
                    }
                    kind if kind.ends_with(" Bus Policy") => {
                        !BUSES.iter().any(|(bus, _)| *bus == kind)
                    }
                    kind => {
                        !USUAL.contains(&(kind, name))
                            && !WORDS.iter().any(|(other, named, ..)| {
                                *other == kind && *named == name
                            })
                    }
                }
            })
            .map(|one| {
                if one.how.is_empty() {
                    format!("{}: {}", one.kind, one.name)
                } else {
                    format!("{}: {}={}", one.kind, one.name, one.how)
                }
            })
            .collect()
    }

    /// The words for a place that is grave.
    fn far(one: &Grant) -> Option<String> {
        let writes = one.how != "ro";
        let does = if writes { "Read and change" } else { "Read" };
        let what = match one.name.as_str() {
            "host" | "host-root" | "/" => {
                "all your files and those of others".to_string()
            }
            "home" => "everything in your home folder".to_string(),
            "host-os" if writes => "the programs of the system".to_string(),
            "host-etc" if writes => "the settings of the system".to_string(),
            "host-os" | "host-etc" => return None,
            name => match reach_of(name, writes) {
                Reach::Plain | Reach::Unknown => return None,
                Reach::Far => real(name),
                Reach::Secrets => {
                    format!("{}, which can hold keys or passwords", real(name))
                }
                Reach::Trusted => format!(
                    "{}, which programs outside the sandbox start or trust",
                    real(name)
                )
            }
        };
        Some(format!("{does} {what}"))
    }

    /// Tells of the other places, those that can be changed first.
    fn tell_places(&self, tell: &mut dyn FnMut(bool, String)) {
        for (how, does) in [("", "Read and change"), ("ro", "Read")] {
            let places: Vec<String> = self
                .0
                .iter()
                .filter(|one| one.kind == "filesystems" && one.how == how)
                .filter(|one| {
                    !SYSTEM.contains(&one.name.as_str())
                        && one.name != PIPEWIRE
                        && Self::far(one).is_none()
                        && reach_of(&one.name, one.how != "ro") == Reach::Plain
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
        for (kind, what) in BUSES {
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

#[cfg(all(test, target_os = "linux"))]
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
    fn what_can_be_changed_leads_out_and_what_is_read_does_not() {
        let says = |path: &str, how: &str| {
            Access::of(&tidy(path), how).map(|access| access.in_words())
        };
        for (path, what) in [
            ("~", "everything in your home folder"),
            ("home", "everything in your home folder"),
            ("host", "all your files"),
            ("host-root", "all your files"),
            ("/home", "all your files"),
            ("/home/me", "everything in /home/me"),
            ("/var/home/me/.config", "everything in /var/home/me/.config"),
            ("xdg-config", "everything in ~/.config"),
            ("~/.config/", "everything in ~/.config"),
            ("xdg-data", "everything in ~/.local/share"),
            ("~/.local", "everything in ~/.local")
        ] {
            for how in ["rw", "create"] {
                let out = format!(
                    "Read and change {what}, and through that run programs \
                     outside the sandbox"
                );
                assert_eq!(says(path, how), Some(out), "{path}:{how}");
            }
            // It cannot get out by reading, so that is not said.
            assert_eq!(says(path, "ro"), Some(format!("Read {what}")));
        }
        // There it can change what it is allowed itself.
        for path in ["~/.local/share/flatpak", "xdg-data/flatpak"] {
            let out = says(path, "rw").expect("it leads out");
            assert!(out.contains("allow itself more"), "{out}");
            let read = "Read everything in ~/.local/share/flatpak";
            assert_eq!(says(path, "ro").as_deref(), Some(read));
        }
        for path in [
            "~/.local/share/flatpak/overrides",
            "~/.bashrc",
            "xdg-config/autostart",
            "/home/me/.profile"
        ] {
            let out = says(path, "rw").expect("it leads out");
            assert!(out.contains("outside the sandbox"), "{out}");
            assert_eq!(says(path, "ro"), None, "{path}");
        }
        for path in ["~/Games", "xdg-music", "xdg-config/gtk-3.0", "/srv"] {
            assert_eq!(says(path, "rw"), None, "{path}");
        }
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
        assert_eq!(said, [(true, "Read ~/.local/share/flatpak".into())]);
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

    /// What the sandbox is worth with this in the `Context`.
    fn sandbox(line: &str) -> Sandbox {
        Permissions::read(&format!(
            "[Application]\nname=org.a.App\n[Context]\n{line}"
        ))
        .sandbox()
    }

    #[test]
    fn a_sandbox_that_holds_is_one() {
        for line in [
            "shared=network;ipc;",
            "sockets=wayland;fallback-x11;pulseaudio;",
            "filesystems=xdg-music;xdg-download/a;~/Games;/mnt;/run/media;",
            "filesystems=xdg-config/kdeglobals:ro;xdg-config/gtk-3.0:ro;",
            "filesystems=~/.config/fontconfig:ro;xdg-data/themes:ro;",
            "filesystems=~/.var/app/org.a.App;home/.var/app/org.a.App/x;",
            "filesystems=host-os:ro;host-etc:ro;/etc/fonts:ro;/usr/share:ro;",
            "filesystems=xdg-run/pipewire-0;xdg-run/discord-ipc-0;"
        ] {
            assert_eq!(sandbox(line), Sandbox::Holds, "{line}");
        }
    }

    #[test]
    fn a_sandbox_with_a_way_out_is_none() {
        for places in [
            "home",
            "home:ro",
            "~",
            "home/",
            "host",
            "host:ro",
            // What the desktop starts or reads.
            "xdg-config",
            "xdg-config:ro",
            "xdg-config/autostart",
            "xdg-config/systemd/user:create",
            "xdg-config/kdeglobals",
            "~/.config/environment.d",
            "home/.config/autostart",
            "~//.config/./autostart/",
            "xdg-data/applications",
            "xdg-data/dbus-1/services",
            "~/.local/share/applications",
            "~/.local/bin",
            "~/bin",
            "~/.bashrc",
            "~/.profile",
            "~/.mozilla",
            "~/.var/app",
            "~/.var/app/org.a.Other",
            "~/.var/app/org.a.App2",
            "xdg-cache/thumbnails",
            // Keys, also to read.
            "~/.ssh:ro",
            "~/.ssh/id_ed25519:ro",
            "~/.gnupg/x:ro",
            "xdg-data/keyrings:ro",
            "~/.mozilla/firefox:ro",
            // The system, and what controls it.
            "/etc",
            "/etc/profile.d",
            "/usr",
            "/usr/local/bin",
            "/opt/x",
            "host-os",
            "host-etc",
            "/run/docker.sock:ro",
            "/home/me/Music",
            "/tmp",
            "/tmp/.X11-unix:ro",
            "xdg-run",
            "xdg-run/bus",
            "xdg-run/systemd/private",
            "xdg-data/flatpak:ro"
        ] {
            let line = format!("filesystems={places};");
            assert_eq!(sandbox(&line), Sandbox::Open, "{line}");
        }
        for line in ["sockets=session-bus;", "devices=all;", "devices=input;"] {
            assert_eq!(sandbox(line), Sandbox::Open, "{line}");
        }
        for name in ["org.freedesktop.Flatpak", "org.kde.kwalletd6"] {
            let line = format!("[Session Bus Policy]\n{name}=talk");
            let sandbox = Permissions::read(&line).sandbox();
            assert_eq!(sandbox, Sandbox::Open, "{line}");
        }
    }

    #[test]
    fn nothing_is_claimed_of_what_is_not_known() {
        for line in [
            "sockets=telepathy;",
            "devices=teleporter;",
            "features=wings;",
            "shared=dreams;",
            "new-things=one;",
            "filesystems=xdg-run/something;",
            "filesystems=xdg-new;"
        ] {
            assert_eq!(sandbox(line), Sandbox::Unknown, "{line}");
            assert_eq!(
                sandbox(&format!("{line}\ndevices=all;")),
                Sandbox::Open
            );
        }
        let policy = Permissions::read("[Policy portal]\ncamera=always");
        assert_eq!(policy.sandbox(), Sandbox::Unknown);
        let bus = Permissions::read("[New Bus Policy]\norg.a.B=talk");
        assert_eq!(bus.sandbox(), Sandbox::Unknown);
    }

    #[test]
    fn a_place_says_why_it_is_grave() {
        assert_eq!(
            said(&[
                "[Context]",
                "filesystems=xdg-config/autostart;~/.ssh:ro;xdg-run/\
                 pipewire-0;xdg-config/kdeglobals:ro;"
            ]),
            [
                (
                    true,
                    "Read and change ~/.config/autostart, which programs \
                     outside the sandbox start or trust"
                        .into()
                ),
                (true, "Read ~/.ssh, which can hold keys or passwords".into()),
                (
                    false,
                    "Play sound, and use the microphone and perhaps cameras, \
                     without asking"
                        .into()
                ),
                (false, "Read ~/.config/kdeglobals".into())
            ]
        );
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
