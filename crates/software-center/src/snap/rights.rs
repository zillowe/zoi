//! What a snap may use besides its own files. snapd calls each of these an
//! interface: the snap has a plug for it, and what offers it, the system or
//! another snap, has a slot. Allowing it connects the two.

use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::Value;

use super::Order;
use super::answers::{is_name, line, some};

/// The interface with which snaps share files.
const CONTENT: &str = "content";

/// The most paths that are named.
const PATHS: usize = 6;

/// What must be the same on both sides, where both say it: connecting them
/// is refused otherwise.
const SAME: [&str; 5] = [CONTENT, "bus", "name", "posix-mq", "shared-memory"];

/// What there is to say of an interface.
struct Known {
    /// What snapd calls it.
    name: &'static str,
    /// What it is called here.
    title: &'static str,
    /// What it is for, or what it comes to.
    about: &'static str
}

/// `name`, with its words.
const fn known(
    name: &'static str,
    title: &'static str,
    about: &'static str
) -> Known {
    Known { name, title, about }
}

/// Those that applications have, in the order in which they are listed: what
/// is private first.
const KNOWN: [Known; 58] = [
    known(
        "home",
        "Your files",
        "Read and change everything in your home folder but hidden files."
    ),
    known("personal-files", "Some hidden files of yours", ""),
    known(
        "removable-media",
        "USB sticks and other drives",
        "Read and change what is on them."
    ),
    known("system-files", "Some files of the system", ""),
    known(
        "system-backup",
        "All files, to read",
        "Every file on this computer, of everyone."
    ),
    known("camera", "Cameras", "Use them without asking."),
    known("audio-record", "Microphone", "Record without asking."),
    known(
        "pulseaudio",
        "Sound and microphone",
        "Play sound, and record without asking."
    ),
    known(
        "pipewire",
        "Sound, microphone and screen",
        "Play and record without asking."
    ),
    known(
        "screencast-legacy",
        "Record the screen",
        "And sound, without asking."
    ),
    known("location-observe", "Where you are", "Without asking."),
    known(
        "password-manager-service",
        "Your saved passwords",
        "Read and change all that the desktop keeps for you."
    ),
    known(
        "ssh-keys",
        "SSH keys",
        "Log in to other computers with your keys."
    ),
    known(
        "ssh-public-keys",
        "Public SSH keys",
        "Read them. They are no secret."
    ),
    known("gpg-keys", "GPG keys", "Sign and decrypt with your keys."),
    known(
        "gpg-public-keys",
        "Public GPG keys",
        "Read them. They are no secret."
    ),
    known("contacts-service", "Your contacts", "Read and change them."),
    known(
        "calendar-service",
        "Your calendars",
        "Read and change them."
    ),
    known(
        "network",
        "Network",
        "The internet, and other computers at home."
    ),
    known(
        "network-bind",
        "Be reached over the network",
        "Other computers can connect to it."
    ),
    known(
        "avahi-observe",
        "Find devices on your network",
        "Such as printers and speakers."
    ),
    known("audio-playback", "Sound", "Play sound."),
    known(
        "alsa",
        "Sound cards",
        "Play and record without the desktop."
    ),
    known("joystick", "Game controllers", "Play with them."),
    known("cups", "Printers", "Print."),
    known(
        "cups-control",
        "Printers, all of them",
        "Print, add printers, and see what others print."
    ),
    known(
        "bluez",
        "Bluetooth",
        "Find Bluetooth devices, and use them."
    ),
    known(
        "bluetooth-control",
        "Bluetooth, directly",
        "Control the device itself."
    ),
    known("optical-drive", "CD and DVD drives", "Read discs."),
    known("raw-usb", "USB devices", "Use every one of them directly."),
    known("u2f-devices", "Security keys", "Log in with them."),
    known(
        "kvm",
        "Virtual machines",
        "Run other systems at full speed."
    ),
    known(
        "opengl",
        "Graphics card",
        "Games and videos are slow without it, or do not start."
    ),
    known(
        "wayland",
        "Windows",
        "Show windows on a desktop with Wayland."
    ),
    known(
        "x11",
        "Windows the old way",
        "X11. With it, an application can see what you type in others and \
         what those show."
    ),
    known(
        "desktop",
        "The desktop",
        "Its fonts, themes, file dialogs and notifications."
    ),
    known(
        "desktop-legacy",
        "Input methods and screen readers",
        "With it, an application can also learn what is in other windows."
    ),
    known(
        "unity7",
        "Menus of older desktops",
        "With it, an application can also learn what is in other windows."
    ),
    known(
        "gsettings",
        "Settings of the desktop",
        "Read and change them, and those of other applications."
    ),
    known(
        "browser-support",
        "What browsers need",
        "Such as keeping web pages apart from each other."
    ),
    known(
        "screen-inhibit-control",
        "Keep the screen on",
        "While you watch or present something."
    ),
    known("mpris", "Media players", "Control what plays."),
    known(
        "upower-observe",
        "Battery",
        "See how full it is, and whether it is charging."
    ),
    known(
        "login-session-observe",
        "Who is logged in",
        "See that, and since when."
    ),
    known("network-status", "Whether there is a network", "See that."),
    known(
        "network-observe",
        "See the network",
        "What this computer is connected to."
    ),
    known(
        "network-manager",
        "Change the network's connections",
        "Also read the passwords of Wi-Fi networks."
    ),
    known(
        "network-control",
        "Change the network",
        "All of its settings, directly."
    ),
    known(
        "hardware-observe",
        "See the hardware",
        "What this computer is made of."
    ),
    known(
        "mount-observe",
        "See the drives",
        "Which there are, and how full."
    ),
    known(
        "system-observe",
        "See what runs",
        "All programs, of everyone."
    ),
    known(
        "process-control",
        "Stop other programs",
        "Any of them, of everyone."
    ),
    known("log-observe", "Read the system's logs", ""),
    known("shutdown", "Turn the computer off", "Or restart it."),
    known(
        "block-devices",
        "Disks, directly",
        "Read and change everything on them, past all rules."
    ),
    known(
        "snapd-control",
        "Manage snaps",
        "Install, change and remove all of them. It can do everything with \
         this computer."
    ),
    known(
        "docker",
        "Docker",
        "Control all containers. It can do everything with this computer."
    ),
    known(
        "lxd",
        "LXD",
        "Control all containers. It can do everything with this computer."
    )
];

/// Both sides of what is allowed or not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    /// The plug of the snap.
    pub plug: String,
    /// The interface they are of.
    pub interface: String,
    /// The snap that offers it: `snapd` for the system.
    pub from: String,
    /// The slot of that.
    pub slot: String
}

impl Link {
    /// Whether another snap offers it, not the system.
    #[must_use]
    pub fn is_of_a_snap(&self) -> bool {
        !matches!(self.from.as_str(), "snapd" | "core" | "system")
    }

    /// What it is called.
    #[must_use]
    pub fn title(&self) -> String {
        title(&self.interface, Some(&self.from))
    }
}

/// Something that a snap may use, or wants to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Right {
    /// The snap's plug.
    pub plug: String,
    /// The interface.
    pub interface: String,
    /// What it comes to.
    pub about: String,
    /// What offers it, and whether it may use that. Empty when nothing on
    /// this computer does.
    pub ways: Vec<(Link, bool)>
}

impl Right {
    /// What it is called where nothing offers it.
    #[must_use]
    pub fn title(&self) -> String {
        title(&self.interface, None)
    }
}

/// What `interface` is called, offered by the snap `from`.
fn title(interface: &str, from: Option<&str>) -> String {
    if interface == CONTENT {
        return from.map_or_else(
            || "Files of another snap".to_string(),
            |from| format!("Files of {from}")
        );
    }
    KNOWN
        .iter()
        .find(|one| one.name == interface)
        .map_or(interface, |one| one.title)
        .to_string()
}

/// What snapd says of the snaps' plugs and slots.
#[derive(Deserialize)]
struct Told {
    /// The plugs.
    #[serde(default)]
    plugs: Value,
    /// The slots.
    #[serde(default)]
    slots: Value
}

/// A plug as snapd describes it.
#[derive(Deserialize)]
struct ToldPlug {
    /// The snap it is of.
    snap: String,
    /// Its name.
    plug: String,
    /// The interface.
    interface: String,
    /// More about it.
    attrs: Option<BTreeMap<String, Value>>,
    /// The slots it is connected to.
    connections: Option<Vec<ToldSlot>>
}

/// A slot as snapd describes it.
#[derive(Deserialize, Clone)]
struct ToldSlot {
    /// The snap it is of.
    snap: String,
    /// Its name.
    slot: String,
    /// The interface; not where a plug names it.
    #[serde(default)]
    interface: String,
    /// More about it.
    attrs: Option<BTreeMap<String, Value>>
}

/// An interface as snapd describes it.
#[derive(Deserialize)]
struct ToldInterface {
    /// Its name.
    name: String,
    /// What it is for.
    #[serde(default)]
    summary: String
}

/// Whether `name` is one that a plug, a slot or an interface can have.
pub(super) fn is_end(name: &str) -> bool {
    (1..=100).contains(&name.len())
        && !name.starts_with('-')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
}

impl ToldSlot {
    /// Whether its names are names.
    fn is_sound(&self) -> bool {
        is_name(&self.snap) && is_end(&self.slot)
    }

    /// Whether it is the same as `other`.
    fn is(&self, other: &Self) -> bool {
        self.snap == other.snap && self.slot == other.slot
    }
}

impl ToldPlug {
    /// Whether `slot` offers what it is for.
    fn fits(&self, slot: &ToldSlot) -> bool {
        if self.interface != slot.interface {
            return false;
        }
        let of = |attrs: &Option<BTreeMap<String, Value>>, name: &str| {
            attrs.as_ref().and_then(|all| all.get(name)).cloned()
        };
        SAME.into_iter().all(|name| {
            let mut mine = of(&self.attrs, name);
            let mut theirs = of(&slot.attrs, name);
            if name == CONTENT && self.interface == CONTENT {
                // Their names count where they do not say it.
                mine = mine.or_else(|| Some(self.plug.clone().into()));
                theirs = theirs.or_else(|| Some(slot.slot.clone().into()));
            }
            mine.is_none() || theirs.is_none() || mine == theirs
        })
    }

    /// The paths it is for, in words.
    fn paths(&self) -> Option<String> {
        let list = |name: &str| {
            let all = self.attrs.as_ref()?.get(name)?;
            let path = |path: &str| line(path).replace("$HOME/", "~/");
            let all = match all {
                Value::String(one) => vec![path(one)],
                Value::Array(all) => {
                    all.iter().filter_map(Value::as_str).map(path).collect()
                }
                _ => return None
            };
            let more = all.len().saturating_sub(PATHS);
            let mut named: Vec<String> = all.into_iter().take(PATHS).collect();
            if more > 0 {
                named.push(format!("{more} more"));
            }
            (!named.is_empty()).then(|| named.join(", "))
        };
        let reads = list("read").map(|paths| format!("Read {paths}."));
        let writes =
            list("write").map(|paths| format!("Read and change {paths}."));
        let says: Vec<String> = reads.into_iter().chain(writes).collect();
        (!says.is_empty()).then(|| says.join(" "))
    }

    /// What it comes to.
    fn about(&self, told: &BTreeMap<String, String>) -> String {
        match self.interface.as_str() {
            CONTENT => {
                return format!(
                    "Another snap shares them with it: {}.",
                    self.plug
                );
            }
            "personal-files" | "system-files" => {
                if let Some(paths) = self.paths() {
                    return paths;
                }
            }
            _ => {}
        }
        let known = KNOWN.iter().find(|one| one.name == self.interface);
        match (known, told.get(&self.interface)) {
            (Some(known), _) => known.about.to_string(),
            (None, Some(says)) => format!("Snap says: {says}."),
            (None, None) => "Zoi does not know what this is.".to_string()
        }
    }
}

/// Whether snapd has to be asked what one of `rights` is.
pub(super) fn is_unknown(right: &Right) -> bool {
    right.interface != CONTENT
        && KNOWN.iter().all(|one| one.name != right.interface)
}

/// What each interface in the list `told` is for.
pub(crate) fn summaries(
    told: Value
) -> serde_json::Result<BTreeMap<String, String>> {
    Ok(some(told)?
        .into_iter()
        .map(|one: ToldInterface| {
            let says = line(&one.summary);
            (one.name, says.trim_end_matches('.').to_string())
        })
        .filter(|(_, says)| !says.is_empty())
        .collect())
}

/// What the snap `name` may use or not, by all the plugs and slots in `told`
/// and the `summaries` of the interfaces.
pub(crate) fn rights(
    told: Value,
    summaries: &BTreeMap<String, String>,
    name: &str
) -> serde_json::Result<Vec<Right>> {
    let told: Told = serde_json::from_value(told)?;
    let mut slots: Vec<ToldSlot> = some(told.slots)?;
    slots.retain(ToldSlot::is_sound);
    let plugs: Vec<ToldPlug> = some(told.plugs)?;
    let mut found: Vec<Right> = plugs
        .into_iter()
        .filter(|plug| {
            plug.snap == name && is_end(&plug.plug) && is_end(&plug.interface)
        })
        .map(|plug| {
            let mut used = plug.connections.clone().unwrap_or_default();
            used.retain(ToldSlot::is_sound);
            let others = slots
                .iter()
                .filter(|slot| plug.fits(slot))
                .filter(|slot| !used.iter().any(|one| one.is(slot)));
            let link = |slot: &ToldSlot| Link {
                plug: plug.plug.clone(),
                interface: plug.interface.clone(),
                from: slot.snap.clone(),
                slot: slot.slot.clone()
            };
            Right {
                ways: used
                    .iter()
                    .map(|slot| (link(slot), true))
                    .chain(others.map(|slot| (link(slot), false)))
                    .collect(),
                about: plug.about(summaries),
                plug: plug.plug.clone(),
                interface: plug.interface.clone()
            }
        })
        .collect();
    let place = |right: &Right| {
        let at = KNOWN.iter().position(|one| one.name == right.interface);
        // What nobody has here is no choice.
        (
            right.ways.is_empty(),
            right.interface == CONTENT,
            at.unwrap_or(usize::MAX),
            right.plug.clone()
        )
    };
    found.sort_by_cached_key(place);
    Ok(found)
}

impl Order {
    /// Whether it lets a snap use something or takes that back; what.
    #[must_use]
    pub fn link(&self) -> Option<&Link> {
        match self {
            Self::Connect { link, .. } => Some(link),
            _ => None
        }
    }
}
