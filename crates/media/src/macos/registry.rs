//! The drives in the I/O registry, and which of them the running system
//! uses. Only reads what it is given, so that every system can test it.
//!
//! Everything that is made of a disk hangs below it in the registry: its
//! partitions, and also the disks that APFS, Core Storage and RAID put
//! together from them.

// Other systems compile this for its tests alone.
#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::drive::{Bus, Drive, Identity};

/// Where macOS mounts drives that are not the system's.
const MEDIA: &str = "/Volumes";

/// A value of a property list.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Value {
    /// `<dict>`.
    Dict(BTreeMap<String, Value>),
    /// `<array>`.
    Array(Vec<Value>),
    /// `<string>`.
    Text(String),
    /// `<integer>`, if it is not negative.
    Number(u64),
    /// `<true/>` or `<false/>`.
    Flag(bool),
    /// Anything else.
    Other
}

impl Value {
    /// The value in the XML element `node`.
    fn read(node: roxmltree::Node<'_, '_>) -> Self {
        let text = || node.text().unwrap_or_default();
        let children = || node.children().filter(roxmltree::Node::is_element);
        match node.tag_name().name() {
            "dict" => {
                let mut dict = BTreeMap::new();
                let mut children = children();
                while let (Some(key), Some(value)) =
                    (children.next(), children.next())
                {
                    let key = key.text().unwrap_or_default().to_string();
                    dict.insert(key, Self::read(value));
                }
                Self::Dict(dict)
            }
            "array" => Self::Array(children().map(Self::read).collect()),
            "string" => Self::Text(text().trim().to_string()),
            "integer" => {
                text().trim().parse().map_or(Self::Other, Self::Number)
            }
            "true" => Self::Flag(true),
            "false" => Self::Flag(false),
            _ => Self::Other
        }
    }

    /// What `key` is in a dictionary.
    fn get(&self, key: &str) -> Option<&Self> {
        match self {
            Self::Dict(dict) => dict.get(key),
            _ => None
        }
    }

    /// The text `key`; empty when there is none.
    fn text(&self, key: &str) -> &str {
        match self.get(key) {
            Some(Self::Text(text)) => text,
            _ => ""
        }
    }

    /// The number `key`.
    fn number(&self, key: &str) -> Option<u64> {
        match self.get(key) {
            Some(Self::Number(number)) => Some(*number),
            _ => None
        }
    }

    /// The flag `key`.
    fn flag(&self, key: &str) -> Option<bool> {
        match self.get(key) {
            Some(Self::Flag(flag)) => Some(*flag),
            _ => None
        }
    }

    /// The registry's entries below this one.
    fn below(&self) -> &[Self] {
        match self.get("IORegistryEntryChildren") {
            Some(Self::Array(entries)) => entries,
            _ => &[]
        }
    }
}

/// Where a filesystem is mounted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Mount {
    /// What is mounted, such as `/dev/disk4s1`.
    pub source: String,
    /// Where.
    pub place: PathBuf
}

/// A disk that is really there, or an image that is attached as one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Disk {
    /// Its name: `disk4`.
    pub name: String,
    /// The major and minor number of its device.
    pub number: (u64, u64),
    /// The numbers of the disks that are made of it, and its own.
    all: BTreeSet<u64>,
    /// Whether it is no hardware, but an image.
    image: bool,
    /// Which one it is.
    pub identity: Identity,
    /// Whether its medium can be taken out.
    removable: bool,
    /// Whether it can be written.
    writable: bool,
    /// The size of its sectors.
    pub sector: u32
}

/// The number of the disk that the device `name` (`disk3s1s1`) is on: 3.
fn number_of(name: &str) -> Option<u64> {
    let digits = name.strip_prefix("disk")?;
    let end = digits
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(digits.len());
    let (number, rest) = digits.split_at(end);
    // Slices, and slices of them.
    if !(rest.is_empty() || rest.starts_with('s')) {
        return None;
    }
    number.parse().ok()
}

/// The device a mount's source names, without `/dev/`. `None` when it is no
/// device, as for the network. A snapshot is `NAME@/dev/disk3s5`.
fn device(source: &str) -> Option<&str> {
    let source = source.rsplit_once('@').map_or(source, |(_, after)| {
        if after.starts_with("/dev/") {
            after
        } else {
            source
        }
    });
    source.strip_prefix("/dev/")
}

/// Whether something mounted at `place` is a drive that people plugged in.
fn is_media(place: &Path) -> bool {
    place.starts_with(MEDIA) && place != Path::new(MEDIA)
}

/// The entries below `entry` that have a name in `/dev`, the upper ones
/// first.
fn media<'a>(entry: &'a Value, found: &mut Vec<&'a Value>) {
    if !entry.text("BSD Name").is_empty() {
        found.push(entry);
    }
    for below in entry.below() {
        media(below, found);
    }
}

/// The disk of the storage device `device`; `None` without a medium, or one
/// that is not described as it should be.
fn disk(device: &Value) -> Option<Disk> {
    let mut found = Vec::new();
    media(device, &mut found);
    let whole = *found
        .iter()
        .find(|entry| entry.flag("Whole") == Some(true))?;
    let name = whole.text("BSD Name").to_string();
    let empty = Value::Other;
    let about = device.get("Device Characteristics").unwrap_or(&empty);
    let protocol = device.get("Protocol Characteristics").unwrap_or(&empty);
    let how = protocol.text("Physical Interconnect");
    let place = protocol.text("Physical Interconnect Location");
    let bus = match how {
        "USB" => Bus::Usb,
        "Secure Digital" => Bus::Card,
        _ => Bus::Other
    };
    Some(Disk {
        number: (whole.number("BSD Major")?, whole.number("BSD Minor")?),
        all: found
            .iter()
            .filter_map(|entry| number_of(entry.text("BSD Name")))
            .collect(),
        // The disk of a virtual Mac does not say how it is connected, only
        // that it is inside.
        image: how == "Virtual Interface"
            || place == "File"
            || (how.is_empty() && place != "Internal"),
        identity: Identity {
            path: format!("/dev/{name}"),
            // It is what tells two sticks of a kind apart.
            sequence: Some(whole.number("IORegistryEntryID")?),
            vendor: about.text("Vendor Name").to_string(),
            model: about.text("Product Name").to_string(),
            serial: about.text("Serial Number").to_string(),
            size: whole.number("Size")?,
            bus
        },
        removable: whole.flag("Removable").unwrap_or(false),
        writable: whole.flag("Writable").unwrap_or(false),
        sector: u32::try_from(whole.number("Preferred Block Size")?).ok()?,
        name
    })
}

/// The disks in `xml`, which is what `ioreg -a -l -r -c IOBlockStorageDevice`
/// says.
///
/// # Errors
///
/// Returns an error if it is no list of them, or an empty one: every
/// computer has a disk.
pub(super) fn read(xml: &str) -> Result<Vec<Disk>, String> {
    let options = roxmltree::ParsingOptions {
        // Apple's property lists begin with one.
        allow_dtd: true,
        ..Default::default()
    };
    let document = roxmltree::Document::parse_with_options(xml, options)
        .map_err(|e| e.to_string())?;
    let list = document
        .root_element()
        .children()
        .find(roxmltree::Node::is_element)
        .map(Value::read);
    let Some(Value::Array(devices)) = list else {
        return Err("ioreg answered strangely".to_string());
    };
    let disks: Vec<Disk> = devices.iter().filter_map(disk).collect();
    if disks.is_empty() {
        return Err("ioreg knows no disk".to_string());
    }
    Ok(disks)
}

impl Disk {
    /// Whether `source` of a mount is on this disk.
    pub(super) fn has(&self, source: &str) -> bool {
        device(source)
            .and_then(number_of)
            .is_some_and(|number| self.all.contains(&number))
    }
}

/// The names of the disks the running system uses: those of everything that
/// is mounted but the drives people plugged in, and of `home`, which is what
/// is mounted where the user's files are.
///
/// `None` when that cannot be told: a mounted device is on no known disk, or
/// `/` is on none that is really there.
fn of_system(
    disks: &[Disk],
    mounts: &[Mount],
    home: &str
) -> Option<BTreeSet<String>> {
    let root = mounts.iter().find(|m| m.place == Path::new("/"))?;
    if !disks.iter().any(|d| !d.image && d.has(&root.source)) {
        return None;
    }
    let mut found = BTreeSet::new();
    let sources = mounts
        .iter()
        .filter(|mount| !is_media(&mount.place))
        .map(|mount| mount.source.as_str())
        .chain([home])
        .filter(|source| device(source).is_some());
    for source in sources {
        let mut known = false;
        for disk in disks.iter().filter(|disk| disk.has(source)) {
            known = true;
            found.insert(disk.name.clone());
        }
        if !known {
            return None;
        }
    }
    Some(found)
}

/// What the image to be written is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Image<'a> {
    /// There is no image.
    None,
    /// The source of the mount it is on.
    On(&'a str),
    /// That cannot be told.
    Unknown
}

/// What is known about where things are.
pub(super) struct Places<'a> {
    /// What is mounted, and where.
    pub mounts: &'a [Mount],
    /// The source of the mount the user's files are on, if it can be told.
    pub home: Option<&'a str>,
    /// What the image is on.
    pub image: Image<'a>
}

/// `disks` with everything that decides whether they may be written.
pub(super) fn judge(disks: &[Disk], places: &Places<'_>) -> Vec<Drive> {
    let system = places
        .home
        .and_then(|home| of_system(disks, places.mounts, home));
    disks
        .iter()
        .map(|disk| Drive {
            identity: disk.identity.clone(),
            removable: disk.removable || disk.identity.bus == Bus::Card,
            read_only: !disk.writable,
            sector: disk.sector,
            // When it cannot be told what the system uses, it uses
            // everything.
            system: system
                .as_ref()
                .is_none_or(|names| names.contains(&disk.name)),
            holds_image: match places.image {
                Image::None => false,
                Image::On(source) => disk.has(source),
                Image::Unknown => true
            },
            contents: places
                .mounts
                .iter()
                .filter(|m| is_media(&m.place) && disk.has(&m.source))
                .filter_map(|m| m.place.file_name())
                .map(|name| name.to_string_lossy().into_owned())
                .collect()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::drive::{Refusal, refusal};

    /// An entry of the registry with a name in `/dev`, and `below` below it.
    fn entry(name: &str, minor: u64, whole: bool, below: &str) -> String {
        format!(
            "<dict><key>BSD Name</key><string>{name}</string><key>BSD \
             Major</key><integer>1</integer><key>BSD \
             Minor</key><integer>{minor}</integer><key>Whole</key><{whole}/\
             ><key>Removable</key><true/><key>Writable</key><true/><key>Size</\
             key><integer>16000000000</integer><key>Preferred Block \
             Size</key><integer>512</integer><key>IORegistryEntryID</\
             key><integer>{}</integer><key>IORegistryEntryChildren</\
             key><array>{below}</array></dict>",
            4_294_970_000 + minor
        )
    }

    /// A storage device connected by `how`, with `below` below its driver.
    fn storage(how: &str, model: &str, below: &str) -> String {
        format!(
            "<dict><key>Device Characteristics</key><dict><key>Product \
             Name</key><string>{model} </string><key>Vendor \
             Name</key><string>Some</string></dict><key>Protocol \
             Characteristics</key><dict><key>Physical \
             Interconnect</key><string>{how}</string></\
             dict><key>IORegistryEntryChildren</\
             key><array><dict><key>IOPropertyMatch</key><data>AA==</\
             data><key>IORegistryEntryChildren</key><array>{below}</array></\
             dict></array></dict>"
        )
    }

    /// What `ioreg` said on a virtual Mac with macOS 15, without what is not
    /// read. The system is on `disk0`, whose APFS containers are `disk1` and
    /// `disk2`; `disk3` is an image that `hdiutil` attached.
    const REAL: &str = include_str!("../../testdata/macos-ioreg.plist");

    /// [`REAL`], with `more` devices after its own.
    fn with(more: &[String]) -> String {
        let (start, end) = REAL.rsplit_once("</array>").expect("a list");
        format!("{start}{}</array>{end}", more.concat())
    }

    /// The Mac of [`REAL`] with a stick (`disk4`), and a reader without a
    /// card. Those two are made up.
    fn mac() -> Vec<Disk> {
        let stick = entry("disk4", 17, true, &entry("disk4s1", 18, false, ""));
        read(&with(&[
            storage("USB", "Stick", &stick),
            storage("USB", "Reader", "")
        ]))
        .expect("it is an answer")
    }

    /// `source` mounted at `place`.
    fn mount(source: &str, place: &str) -> Mount {
        Mount {
            source: source.to_string(),
            place: place.into()
        }
    }

    /// The mounts of [`mac`].
    fn mounts() -> Vec<Mount> {
        vec![
            // What the same Mac said.
            mount("/dev/disk2s1s1", "/"),
            mount("devfs", "/dev"),
            mount("/dev/disk2s6", "/System/Volumes/VM"),
            mount("/dev/disk2s2", "/System/Volumes/Preboot"),
            mount("/dev/disk2s4", "/System/Volumes/Update"),
            mount("/dev/disk1s2", "/System/Volumes/xarts"),
            mount("/dev/disk1s1", "/System/Volumes/iSCPreboot"),
            mount("/dev/disk1s3", "/System/Volumes/Hardware"),
            mount("/dev/disk2s5", "/System/Volumes/Data"),
            mount("map auto_home", "/System/Volumes/Data/home"),
            // And what is made up.
            mount("/dev/disk3", "/private/var/run/cryptex"),
            mount("/dev/disk4s1", "/Volumes/PHOTOS"),
            mount("//me@nas/share", "/Volumes/share"),
        ]
    }

    /// The names of the drives in `mounts` that may be written.
    fn free(mounts: &[Mount], home: Option<&str>) -> Vec<String> {
        let places = Places {
            mounts,
            home,
            image: Image::None
        };
        judge(&mac(), &places)
            .into_iter()
            .filter(|drive| refusal(drive).is_none())
            .map(|drive| drive.identity.path)
            .collect()
    }

    /// Where the user's files are on [`mac`].
    const HOME: Option<&str> = Some("/dev/disk2s5");

    #[test]
    fn only_the_stick_may_be_written() {
        let mounts = mounts();
        let places = Places {
            mounts: &mounts,
            home: HOME,
            image: Image::None
        };
        let drives = judge(&mac(), &places);
        let found: Vec<_> = drives.iter().map(refusal).collect();
        assert_eq!(found, [Some(Refusal::System), Some(Refusal::System), None]);
        let stick = drives.get(2).expect("the stick");
        assert_eq!(stick.identity.name(), "Some Stick");
        assert_eq!(stick.identity.sequence, Some(4_294_970_017));
        assert_eq!(stick.identity.size, 16_000_000_000);
        assert_eq!(stick.contents, ["PHOTOS"]);
        assert!(stick.removable && !stick.read_only);
    }

    #[test]
    fn an_image_and_what_is_not_known_are_no_sticks() {
        // Nothing uses the image, as nobody mounted it.
        let mut mounts = mounts();
        mounts.retain(|mount| mount.source != "/dev/disk3");
        assert_eq!(free(&mounts, HOME), ["/dev/disk4"]);
    }

    #[test]
    fn a_stick_the_system_uses_is_not_free() {
        assert_eq!(free(&mounts(), HOME), ["/dev/disk4"]);
        // Mounted where people's drives are not, or with the user's files.
        let mut used = mounts();
        used.push(mount("/dev/disk4s1", "/opt/tools"));
        assert_eq!(free(&used, HOME), Vec::<String>::new());
        let home = Some("/dev/disk4s1");
        assert_eq!(free(&mounts(), home), Vec::<String>::new());
        // A Mac that was started from it.
        let mut started = mounts();
        started.push(mount("/dev/disk2s1s1", "/Volumes/Macintosh HD"));
        started.first_mut().expect("the root").source =
            "/dev/disk4s1".to_string();
        assert_eq!(free(&started, HOME), Vec::<String>::new());
    }

    #[test]
    fn when_in_doubt_nothing_is_free() {
        let none = Vec::<String>::new();
        // The user's files cannot be found.
        assert_eq!(free(&mounts(), None), none);
        // No root, one that is on no disk, and one on an image.
        assert_eq!(free(mounts().get(1..).expect("more"), HOME), none);
        for source in ["/dev/disk9s1", "apfs", "/dev/disk3"] {
            let mut strange = mounts();
            strange.first_mut().expect("the root").source = source.to_string();
            assert_eq!(free(&strange, HOME), none, "{source}");
        }
        // Something of the system is on a disk nobody knows.
        let mut unknown = mounts();
        unknown.push(mount("/dev/disk9s1", "/opt"));
        assert_eq!(free(&unknown, HOME), none);
        // The network and snapshots are no reason.
        let mut fine = mounts();
        fine.push(mount("//me@nas/home", "/opt/home"));
        fine.push(mount("com.apple.os@/dev/disk2s5", "/opt/before"));
        assert_eq!(free(&fine, Some("//me@nas/home")), ["/dev/disk4"]);
    }

    #[test]
    fn the_images_drive_is_known() {
        let mounts = mounts();
        let holding = |image| {
            let places = Places {
                mounts: &mounts,
                home: HOME,
                image
            };
            judge(&mac(), &places)
                .iter()
                .map(|drive| drive.holds_image)
                .collect::<Vec<_>>()
        };
        assert_eq!(holding(Image::None), [false; 3]);
        assert_eq!(holding(Image::On("/dev/disk4s1")), [false, false, true]);
        assert_eq!(holding(Image::On("//me@nas/share")), [false; 3]);
        assert_eq!(holding(Image::Unknown), [true; 3]);
    }

    #[test]
    fn a_strange_answer_is_an_error() {
        for text in [
            "",
            "<plist/>",
            "<plist><dict/></plist>",
            "<plist><array/></plist>",
            "<plist><array><dict/></array></plist>",
            "<plist><array>"
        ] {
            assert!(read(text).is_err(), "{text}");
        }
        // One that cannot be told apart from another is left out.
        let stick = entry("disk4", 17, true, "");
        let known = |stick| {
            let text = with(&[storage("USB", "Stick", stick)]);
            read(&text).expect("the others").len()
        };
        assert_eq!(known(&stick), 3);
        assert_eq!(known(&stick.replace("IORegistryEntryID", "No")), 2);
    }

    #[test]
    fn an_image_is_told_from_a_disk() {
        let images = |text: &str| {
            let disks = read(text).expect("it is an answer");
            disks.iter().map(|disk| disk.image).collect::<Vec<_>>()
        };
        assert_eq!(images(REAL), [false, true]);
        // One that says neither how nor where it is connected may be one.
        let strange = REAL.replace("<string>Internal</string>", "<true/>");
        assert_eq!(images(&strange), [true, true]);
        for part in ["Virtual Interface", "File"] {
            let half = REAL.replace(part, "Internal");
            assert_eq!(images(&half), [false, true], "{part}");
        }
        // A Mac that is no virtual one.
        let disk = [storage(
            "Apple Fabric",
            "APPLE SSD",
            &entry("disk4", 17, true, "")
        )];
        assert_eq!(images(&with(&disk)), [false, true, false]);
    }

    #[test]
    fn names_lead_to_their_disks() {
        assert_eq!(number_of("disk3s1s1"), Some(3));
        assert_eq!(number_of("disk12"), Some(12));
        for name in ["disk", "disks1", "disk1x", "rdisk1", "sda"] {
            assert_eq!(number_of(name), None, "{name}");
        }
        assert_eq!(device("a@/dev/disk3s5"), Some("disk3s5"));
        assert_eq!(device("//me@nas/share"), None);
    }
}
