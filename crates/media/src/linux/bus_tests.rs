//! [`Udisks`] with a made-up udisks2 on a bus of its own, and a `/sys` and
//! `/proc` that are plain files. This computer's udisks2 is never asked.
//!
//! Without `dbus-daemon` nothing is tested.

// The interfaces take what udisks2's do, by value, and need not use it.
#![allow(clippy::needless_pass_by_value, clippy::used_underscore_binding)]

use std::io::{BufRead as _, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tempfile::TempDir;

use super::*;
use crate::drive::{Holder, Refusal};

/// A bus that lets everyone do everything.
const BUS_CONFIG: &str = r#"<!DOCTYPE busconfig PUBLIC
 "-//freedesktop//DTD D-BUS Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
  <listen>unix:path=@DIR@/bus</listen>
  <auth>EXTERNAL</auth>
  <policy context="default">
    <allow user="*"/>
    <allow own="*"/>
    <allow send_type="method_call"/>
    <allow send_destination="*"/>
    <allow receive_type="method_call"/>
    <allow receive_type="method_return"/>
    <allow receive_type="error"/>
    <allow receive_type="signal"/>
    <allow send_requested_reply="true" send_type="method_return"/>
    <allow send_requested_reply="true" send_type="error"/>
    <allow send_type="signal"/>
  </policy>
</busconfig>
"#;

/// A made-up block device.
#[derive(Clone)]
struct Part {
    /// Its name, such as `sdb1`.
    name: &'static str,
    /// The disk it is a partition of.
    disk: Option<&'static str>,
    /// The encrypted device it is behind.
    behind: Option<&'static str>,
    /// The device behind its encryption, while that is open.
    opens: Option<&'static str>,
    /// Its label.
    label: &'static str,
    /// Where it is mounted.
    places: Vec<&'static str>,
    /// Whether it is swap that is used.
    swap: bool,
    /// udisks2's hint that it is the system's.
    hint_system: bool
}

/// A device of which there is only the name.
fn part(name: &'static str) -> Part {
    Part {
        name,
        disk: None,
        behind: None,
        opens: None,
        label: "",
        places: Vec::new(),
        swap: false,
        hint_system: false
    }
}

/// What the made-up udisks2 has and does.
struct State {
    /// The bus the drive is connected with.
    bus: &'static str,
    /// Whether it is a disc.
    optical: bool,
    /// Its size.
    size: u64,
    /// Whether exFAT can be made.
    exfat: bool,
    /// The devices; the first is the whole drive.
    parts: Vec<Part>,
    /// Every call that changes something.
    calls: Vec<String>,
    /// The error the next `OpenDevice` gives, by its name and text.
    refuses: Option<(&'static str, &'static str)>,
    /// How often ejecting finds the drive in use.
    busy: usize
}

/// The state, shared with the service.
type Shared = Arc<Mutex<State>>;

/// Locks the state.
fn lock(state: &Shared) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The object of the device `name`.
fn object_of(name: &str) -> OwnedObjectPath {
    let name = name.replace('-', "_2d");
    OwnedObjectPath::try_from(format!("{ROOT}/block_devices/{name}"))
        .expect("a path")
}

/// The object of the drive.
fn drive_object() -> OwnedObjectPath {
    OwnedObjectPath::try_from(format!("{ROOT}/drives/stick")).expect("a path")
}

/// A value for a property.
fn value<'a>(value: impl Into<Variant<'a>>) -> OwnedVariant {
    OwnedVariant::try_from(value.into()).expect("a value")
}

/// A file name as udisks2 sends it.
fn bytes(name: &str) -> Vec<u8> {
    name.bytes().chain([0]).collect()
}

/// The error `name` of udisks2.
fn failure(name: &str, text: &str) -> zbus::fdo::Error {
    // Any name but those of D-Bus itself cannot be sent this way, so the
    // text carries what matters.
    match name {
        "denied" => zbus::fdo::Error::AccessDenied(text.to_string()),
        _ => zbus::fdo::Error::Failed(text.to_string())
    }
}

/// The interfaces of the root object.
struct Root(Shared);

#[zbus::interface(name = "org.freedesktop.DBus.ObjectManager")]
impl Root {
    /// Everything there is.
    #[zbus(name = "GetManagedObjects")]
    fn get_managed_objects(&self) -> (Objects,) {
        let state = lock(&self.0);
        let none = || value(zbus::ObjectPath::try_from("/").expect("a path"));
        let link = |name: Option<&str>| {
            name.map_or_else(none, |name| {
                value(zbus::ObjectPath::from(object_of(name)))
            })
        };
        let mut objects: Objects = state
            .parts
            .iter()
            .enumerate()
            .map(|(at, part)| {
                let is_drive = part.behind.is_none();
                let block = Properties::from([
                    (
                        "Device".to_string(),
                        value(bytes(&format!("/dev/{}", part.name)))
                    ),
                    ("DeviceNumber".to_string(), value(16 + at as u64)),
                    ("Size".to_string(), value(state.size)),
                    ("ReadOnly".to_string(), value(false)),
                    ("IdLabel".to_string(), value(part.label)),
                    ("HintSystem".to_string(), value(part.hint_system)),
                    ("CryptoBackingDevice".to_string(), link(part.behind)),
                    (
                        "Drive".to_string(),
                        if is_drive {
                            value(zbus::ObjectPath::from(drive_object()))
                        } else {
                            none()
                        }
                    )
                ]);
                let mut all =
                    HashMap::from([(format!("{SERVICE}.Block"), block)]);
                let mut add = |name: &str, properties| {
                    all.insert(
                        format!("{SERVICE}.{name}"),
                        Properties::from(properties)
                    );
                };
                if part.disk.is_some() {
                    add("Partition", [("Table".to_string(), link(part.disk))]);
                }
                if part.swap {
                    add("Swapspace", [("Active".to_string(), value(true))]);
                } else if part.opens.is_some() || part.label == "LUKS" {
                    add(
                        "Encrypted",
                        [("CleartextDevice".to_string(), link(part.opens))]
                    );
                } else {
                    let places: Vec<Vec<u8>> =
                        part.places.iter().map(|p| bytes(p)).collect();
                    add(
                        "Filesystem",
                        [("MountPoints".to_string(), value(places))]
                    );
                }
                (object_of(part.name), all)
            })
            .collect();
        objects.insert(
            drive_object(),
            HashMap::from([(
                format!("{SERVICE}.Drive"),
                Properties::from([
                    ("Vendor".to_string(), value("SanDisk")),
                    ("Model".to_string(), value("Ultra")),
                    ("Serial".to_string(), value("4C53")),
                    ("ConnectionBus".to_string(), value(state.bus)),
                    ("Optical".to_string(), value(state.optical))
                ])
            )])
        );
        (objects,)
    }
}

/// The device `.1` as a filesystem.
struct Filesystem(Shared, &'static str);

#[zbus::interface(name = "org.freedesktop.UDisks2.Filesystem")]
impl Filesystem {
    /// Unmounts it from one place.
    fn unmount(&self, _options: HashMap<String, OwnedVariant>) {
        let mut state = lock(&self.0);
        state.calls.push(format!("Unmount {}", self.1));
        if let Some(part) = state.parts.iter_mut().find(|p| p.name == self.1) {
            part.places.pop();
        }
    }
}

/// The device `.1` as an encrypted one.
struct Encrypted(Shared, &'static str);

#[zbus::interface(name = "org.freedesktop.UDisks2.Encrypted")]
impl Encrypted {
    /// Closes it.
    fn lock(
        &self,
        _options: HashMap<String, OwnedVariant>
    ) -> zbus::fdo::Result<()> {
        let mut state = lock(&self.0);
        state.calls.push(format!("Lock {}", self.1));
        if let Some(("lock", text)) = state.refuses {
            return Err(failure("", text));
        }
        let behind = |p: &Part| p.behind == Some(self.1);
        if state
            .parts
            .iter()
            .any(|p| behind(p) && !p.places.is_empty())
        {
            return Err(failure("", "Device or resource busy"));
        }
        state.parts.retain(|p| !behind(p));
        for part in &mut state.parts {
            if part.name == self.1 {
                part.opens = None;
                part.label = "LUKS";
            }
        }
        Ok(())
    }
}

/// The whole drive as a block device.
struct Whole(Shared);

#[zbus::interface(name = "org.freedesktop.UDisks2.Block")]
impl Whole {
    /// Opens it, if nothing uses it.
    fn open_device(
        &self,
        mode: &str,
        options: HashMap<String, OwnedVariant>
    ) -> zbus::fdo::Result<OwnedFd> {
        let mut state = lock(&self.0);
        let flags: i32 = get(&options, "flags").unwrap_or_default();
        state.calls.push(format!("OpenDevice {mode} {flags:#x}"));
        if let Some((name, text)) = state.refuses {
            return Err(failure(name, text));
        }
        if state
            .parts
            .iter()
            .any(|p| !p.places.is_empty() || p.opens.is_some())
        {
            return Err(failure("", "Device or resource busy"));
        }
        let file =
            tempfile::tempfile().map_err(|e| failure("", &e.to_string()))?;
        Ok(std::os::fd::OwnedFd::from(file).into())
    }

    /// Makes a partition table.
    fn format(&self, kind: &str, _options: HashMap<String, OwnedVariant>) {
        lock(&self.0).calls.push(format!("Format {kind}"));
    }
}

/// The whole drive as a partition table.
struct Table(Shared);

#[zbus::interface(name = "org.freedesktop.UDisks2.PartitionTable")]
impl Table {
    /// Makes a partition with a filesystem.
    fn create_partition_and_format(
        &self,
        offset: u64,
        size: u64,
        kind: &str,
        _name: &str,
        _options: HashMap<String, OwnedVariant>,
        filesystem: &str,
        format_options: HashMap<String, OwnedVariant>
    ) -> OwnedObjectPath {
        let label = text(&format_options, "label");
        lock(&self.0).calls.push(format!(
            "CreatePartition {offset} {size} {kind} {filesystem} {label}"
        ));
        object_of("sdb1")
    }
}

/// The drive.
struct Stick(Shared);

#[zbus::interface(name = "org.freedesktop.UDisks2.Drive")]
impl Stick {
    /// Ejects it.
    fn eject(
        &self,
        _options: HashMap<String, OwnedVariant>
    ) -> zbus::fdo::Result<()> {
        let mut state = lock(&self.0);
        state.calls.push("Eject".to_string());
        if state.busy > 0 {
            state.busy -= 1;
            return Err(failure("", "Device or resource busy"));
        }
        Ok(())
    }
}

/// The service itself.
struct Manager(Shared);

#[zbus::interface(name = "org.freedesktop.UDisks2.Manager")]
impl Manager {
    /// Whether a filesystem can be made.
    fn can_format(&self, kind: &str) -> ((bool, String),) {
        let can = kind == "exfat" && lock(&self.0).exfat;
        ((can, String::new()),)
    }
}

/// The bus with its udisks2.
struct World {
    /// Its state.
    state: Shared,
    /// The drives as the program sees them.
    drives: Udisks,
    /// The daemon.
    daemon: Child,
    /// Keeps the service running until it is dropped.
    stop: Option<std::sync::mpsc::Sender<()>>,
    /// The files.
    dir: TempDir
}

impl Drop for World {
    fn drop(&mut self) {
        self.stop.take();
        self.daemon.kill().ok();
        self.daemon.wait().ok();
    }
}

/// A stick with a folder of photos and an encrypted part, both open, as
/// people leave them.
fn stick() -> State {
    State {
        bus: "usb",
        optical: false,
        size: 32_000_000_000,
        exfat: true,
        parts: vec![
            part("sdb"),
            Part {
                disk: Some("sdb"),
                label: "PHOTOS",
                places: vec!["/run/media/me/PHOTOS", "/mnt/photos"],
                ..part("sdb1")
            },
            Part {
                disk: Some("sdb"),
                opens: Some("dm-1"),
                ..part("sdb2")
            },
            Part {
                behind: Some("sdb2"),
                label: "SECRET",
                places: vec!["/run/media/me/SECRET"],
                // As the real one says of everything encrypted.
                hint_system: true,
                ..part("dm-1")
            },
        ],
        calls: Vec::new(),
        refuses: None,
        busy: 0
    }
}

impl World {
    /// Starts a bus with `state`; `None` when there is no `dbus-daemon`.
    /// `served` is whether udisks2 is on it.
    fn start(state: State, served: bool) -> Option<Self> {
        let dir = tempfile::tempdir().expect("a folder");
        let root = dir.path();
        let config = root.join("bus.conf");
        fs::write(
            &config,
            BUS_CONFIG.replace("@DIR@", &root.display().to_string())
        )
        .expect("the bus's config");
        let mut daemon = Command::new("dbus-daemon")
            .arg(format!("--config-file={}", config.display()))
            .args(["--nofork", "--print-address"])
            .stdout(Stdio::piped())
            .spawn()
            .ok()?;
        let mut address = String::new();
        BufReader::new(daemon.stdout.take().expect("its output"))
            .read_line(&mut address)
            .expect("its address");
        let address = address.trim().to_string();

        for (file, content) in [
            ("proc/swaps", "Filename\n"),
            ("proc/self/mountinfo", "1 1 8:0 / / rw - ext4 /dev/sda rw\n"),
            ("sys/devices/sda/size", "1"),
            ("sys/devices/sdb/diskseq", "9\n"),
            ("sys/devices/sdb/removable", "1\n"),
            ("sys/devices/sdb/ro", "0\n"),
            ("sys/devices/sdb/queue/logical_block_size", "512\n"),
            ("dev/sda", "")
        ] {
            let path = root.join(file);
            fs::create_dir_all(path.parent().expect("a folder"))
                .expect("a folder");
            fs::write(path, content).expect("a file");
        }
        for (folder, link, disk) in [
            ("sys/class/block", "sda", "sda"),
            ("sys/class/block", "sdb", "sdb"),
            ("sys/dev/block", "8:0", "sda"),
            ("sys/dev/block", "8:16", "sdb")
        ] {
            fs::create_dir_all(root.join(folder)).expect("a folder");
            std::os::unix::fs::symlink(
                root.join("sys/devices").join(disk),
                root.join(folder).join(link)
            )
            .expect("a link");
        }

        let drives = Udisks {
            bus: Some(address.clone()),
            sys: root.join("sys"),
            proc: root.join("proc"),
            dev: root.join("dev")
        };
        let state = Arc::new(Mutex::new(state));
        let stop = served.then(|| serve(&state, address));
        Some(Self {
            state,
            drives,
            daemon,
            stop,
            dir
        })
    }

    /// The one drive.
    fn drive(&self) -> Drive {
        let all = self.drives.list(None).expect("the drives");
        assert_eq!(all.len(), 1, "{all:?}");
        all.into_iter().next().expect("the drive")
    }

    /// The calls so far, which are forgotten.
    fn calls(&self) -> Vec<String> {
        std::mem::take(&mut lock(&self.state).calls)
    }

    /// Writes a file of `/sys` or `/proc`.
    fn write(&self, file: &str, content: &str) {
        let path = self.dir.path().join(file);
        fs::create_dir_all(path.parent().expect("a folder")).expect("a folder");
        fs::write(path, content).expect("a file");
    }
}

/// Serves `state` as udisks2 on the bus at `address`, on a thread of its own
/// that runs until the returned end is dropped.
fn serve(state: &Shared, address: String) -> std::sync::mpsc::Sender<()> {
    let (stop, stopped) = std::sync::mpsc::channel::<()>();
    let (ready, is_ready) = std::sync::mpsc::channel();
    let state = Arc::clone(state);
    std::thread::spawn(move || {
        zbus::block_on(async {
            let names: Vec<_> =
                lock(&state).parts.iter().map(|p| p.name).collect();
            let mut builder =
                zbus::connection::Builder::address(address.as_str())
                    .name(SERVICE)
                    .serve_at(ROOT, Root(Arc::clone(&state)))
                    .serve_at(MANAGER, Manager(Arc::clone(&state)))
                    .serve_at(drive_object(), Stick(Arc::clone(&state)))
                    .serve_at(object_of("sdb"), Whole(Arc::clone(&state)))
                    .serve_at(object_of("sdb"), Table(Arc::clone(&state)));
            for name in names {
                let object = object_of(name);
                builder = builder
                    .serve_at(
                        object.clone(),
                        Filesystem(Arc::clone(&state), name)
                    )
                    .serve_at(object, Encrypted(Arc::clone(&state), name));
            }
            let _bus = builder.build().await.expect("the service");
            ready.send(()).expect("the test waits");
            // The bus works only while something waits on it here.
            while matches!(
                stopped.try_recv(),
                Err(std::sync::mpsc::TryRecvError::Empty)
            ) {
                async_io::Timer::after(Duration::from_millis(5)).await;
            }
        });
    });
    is_ready.recv().expect("the service started");
    stop
}

#[test]
fn a_stick_is_listed_with_what_is_on_it() {
    let Some(world) = World::start(stick(), true) else {
        return;
    };
    let drive = world.drive();
    assert_eq!(
        drive,
        Drive {
            identity: Identity {
                path: "/dev/sdb".to_string(),
                sequence: Some(9),
                vendor: "SanDisk".to_string(),
                model: "Ultra".to_string(),
                serial: "4C53".to_string(),
                size: 32_000_000_000,
                bus: Bus::Usb
            },
            removable: true,
            read_only: false,
            sector: 512,
            system: false,
            holds_image: false,
            contents: vec!["PHOTOS".to_string(), "SECRET".to_string()]
        }
    );
    assert_eq!(world.calls(), Vec::<String>::new());
}

/// Whatever says that the system is on a drive, it is refused, and nothing
/// on it is unmounted.
#[test]
fn a_drive_the_system_uses_is_never_touched() {
    let cases: [(&str, fn(&World)); 8] = [
        ("a live system", |w| {
            w.write(
                "proc/self/mountinfo",
                "1 1 0:9 / / rw - overlay o rw\n2 1 8:16 / \
                 /run/initramfs/live ro - iso9660 /dev/sdb ro\n"
            );
        }),
        ("mounted at home", |w| {
            if let Some(part) = lock(&w.state).parts.get_mut(1) {
                part.places.push("/home/me/usb");
            }
        }),
        ("encrypted, with the system in it", |w| {
            if let Some(part) = lock(&w.state).parts.get_mut(3) {
                part.places = vec!["/var"];
            }
        }),
        ("swap", |w| {
            if let Some(part) = lock(&w.state).parts.get_mut(1) {
                part.swap = true;
            }
        }),
        ("udisks2's hint", |w| {
            if let Some(part) = lock(&w.state).parts.get_mut(2) {
                part.hint_system = true;
            }
        }),
        ("mounts that cannot be read", |w| {
            w.write("proc/self/mountinfo", "");
        }),
        ("only a part of the mounts", |w| {
            w.write(
                "proc/self/mountinfo",
                "1 1 8:0 / /home rw - ext4 /dev/sda rw\n"
            );
        }),
        ("a root that cannot be found", |w| {
            w.write(
                "proc/self/mountinfo",
                "1 1 9:9 / / rw - ext4 /dev/root rw\n"
            );
        })
    ];
    for (what, change) in cases {
        let Some(world) = World::start(stick(), true) else {
            return;
        };
        let wanted = world.drive().identity;
        change(&world);
        let drive = world.drive();
        assert_eq!(refusal(&drive), Some(Refusal::System), "{what}");
        assert!(world.drives.open_for_writing(&wanted).is_err(), "{what}");
        assert!(world.drives.format(&wanted, "USB").is_err(), "{what}");
        assert!(world.drives.eject(&wanted).is_err(), "{what}");
        assert_eq!(world.calls(), Vec::<String>::new(), "{what}");
    }
}

#[test]
fn only_usb_and_memory_cards_are_offered() {
    for (bus, kind, optical, is) in [
        ("usb", None, false, Bus::Usb),
        ("usb", None, true, Bus::Other),
        ("sdio", Some("SD"), false, Bus::Card),
        ("sdio", Some("MMC"), false, Bus::Other),
        ("sdio", None, false, Bus::Other),
        ("", None, false, Bus::Other),
        ("ieee1394", None, false, Bus::Other)
    ] {
        let mut state = stick();
        state.bus = bus;
        state.optical = optical;
        let Some(world) = World::start(state, true) else {
            return;
        };
        if let Some(kind) = kind {
            fs::create_dir(world.dir.path().join("sys/devices/sdb/device"))
                .expect("a folder");
            world.write("sys/devices/sdb/device/type", kind);
        }
        assert_eq!(world.drive().identity.bus, is, "{bus} {kind:?}");
    }
}

#[test]
fn what_the_kernel_says_of_a_drive_counts() {
    let Some(world) = World::start(stick(), true) else {
        return;
    };
    world.write("sys/devices/sdb/ro", "1");
    assert_eq!(refusal(&world.drive()), Some(Refusal::ReadOnly));
    world.write("sys/devices/sdb/ro", "0");
    world.write("sys/devices/sdb/queue/logical_block_size", "4096");
    assert_eq!(refusal(&world.drive()), Some(Refusal::Sectors));
    world.write("sys/devices/sdb/queue/logical_block_size", "512");
    world.write("sys/devices/sdb/removable", "0");
    let drive = world.drive();
    assert!(!drive.removable && refusal(&drive).is_none());

    // The disk with the image, wherever that is mounted.
    let place = world.dir.path().join("photos");
    fs::create_dir(&place).expect("a folder");
    let image = place.join("a.iso");
    fs::write(&image, "").expect("a file");
    let place = fs::canonicalize(place).expect("its path");
    world.write(
        "proc/self/mountinfo",
        &format!(
            "1 1 8:0 / / rw - ext4 /dev/sda rw\n2 1 8:16 / {} rw - vfat \
             /dev/sdb rw\n",
            place.display()
        )
    );
    let all = world.drives.list(Some(&image)).expect("the drives");
    assert!(all.iter().all(|drive| drive.holds_image));
}

#[test]
fn everything_on_a_drive_is_closed_before_it_is_opened() {
    let Some(world) = World::start(stick(), true) else {
        return;
    };
    let wanted = world.drive().identity;
    let mut open = world.drives.open_for_writing(&wanted).expect("open");
    let mut calls = world.calls();
    let last = calls.pop().expect("a call");
    let flags = libc::O_EXCL | libc::O_DIRECT | libc::O_CLOEXEC;
    assert_eq!(last, format!("OpenDevice rw {flags:#x}"));
    assert_eq!(calls.pop().as_deref(), Some("Lock sdb2"));
    calls.sort();
    assert_eq!(calls, ["Unmount dm-1", "Unmount sdb1", "Unmount sdb1"]);
    // What is open here is a file and no drive, which it notices.
    assert!(open.identity().is_err());

    // Another drive by that name is not even unmounted.
    world.write("sys/devices/sdb/diskseq", "10");
    assert_eq!(
        world.drives.open_for_writing(&wanted).err(),
        Some(DriveError::Gone)
    );
    assert_eq!(world.calls(), Vec::<String>::new());
}

#[test]
fn what_the_system_made_of_a_drive_is_named() {
    let Some(world) = World::start(stick(), true) else {
        return;
    };
    let wanted = world.drive().identity;
    let refused = |method| {
        lock(&world.state).refuses = Some((method, "Device or resource busy"));
        world.drives.open_for_writing(&wanted).err()
    };
    // Nothing is known: some program has it open.
    assert!(matches!(refused("lock"), Some(DriveError::InUse(_))));
    world.write("sys/devices/sdb/sdb2/partition", "2");
    world.write("sys/class/block/sdb2/holders/dm-1", "");
    world.write("sys/class/block/dm-1/dm/uuid", "CRYPT-LUKS2-1-luks-1\n");
    world.write("sys/class/block/dm-1/dm/name", "luks-1\n");
    let held = Some(DriveError::Held(Holder::Encryption("luks-1".into())));
    assert_eq!(refused("lock"), held);
    world.write("sys/class/block/dm-1/dm/uuid", "LVM-abc\n");
    world.write("sys/class/block/dm-1/dm/name", "vgs-lv\n");
    let held = Some(DriveError::Held(Holder::Volumes("vgs".into())));
    assert_eq!(refused("open"), held);
}

#[test]
fn errors_are_told_apart() {
    let Some(world) = World::start(stick(), true) else {
        return;
    };
    let wanted = world.drive().identity;
    let refused = |name, text| {
        lock(&world.state).refuses = Some((name, text));
        world.drives.open_for_writing(&wanted).err()
    };
    assert_eq!(refused("denied", ""), Some(DriveError::NotAllowed));
    assert!(matches!(
        refused("", "Error opening /dev/sdb: Device or resource busy"),
        Some(DriveError::InUse(_))
    ));
    assert_eq!(
        refused("", "Error opening /dev/sdb: Read-only file system"),
        Some(DriveError::ReadOnly)
    );
    assert_eq!(
        refused("", "Error opening /dev/sdb: No medium found"),
        Some(DriveError::Gone)
    );
    assert!(matches!(
        refused("", "Something else"),
        Some(DriveError::Failed(_))
    ));
    // udisks2's own names.
    let named = |name: &str| {
        explain(&zbus::Error::MethodError(
            zbus::names::OwnedErrorName::try_from(name.to_string())
                .expect("a name"),
            Some("text".to_string()),
            Message::method_call(
                zbus::ObjectPath::from_static_str_unchecked("/"),
                zbus::names::MemberName::from_static_str_unchecked("A")
            )
            .build(&())
            .expect("a message")
        ))
    };
    for name in [
        "org.freedesktop.UDisks2.Error.NotAuthorized",
        "org.freedesktop.UDisks2.Error.NotAuthorizedCanObtain",
        "org.freedesktop.UDisks2.Error.NotAuthorizedDismissed"
    ] {
        assert_eq!(named(name), DriveError::NotAllowed);
    }
    assert!(matches!(
        named("org.freedesktop.UDisks2.Error.DeviceBusy"),
        DriveError::InUse(_)
    ));

    let Some(empty) = World::start(stick(), false) else {
        return;
    };
    assert!(matches!(
        empty.drives.list(None),
        Err(DriveError::NoService(_))
    ));
}

#[test]
fn a_normal_drive_has_one_partition_everything_reads() {
    for (size, exfat, table, partition) in [
        (32_000_000_000, true, "dos", "0x07 exfat"),
        (32_000_000_000, false, "dos", "0x0c vfat"),
        (
            4_000_000_000_000,
            true,
            "gpt",
            "ebd0a0a2-b9e5-4433-87c0-68b6b72699c7 exfat"
        )
    ] {
        let mut state = stick();
        state.size = size;
        state.exfat = exfat;
        let Some(world) = World::start(state, true) else {
            return;
        };
        let wanted = world.drive().identity;
        world.drives.format(&wanted, "USB").expect("formatted");
        assert_eq!(
            world.calls(),
            [
                format!("Format {table}"),
                format!("CreatePartition 1048576 0 {partition} USB")
            ]
        );
    }
}

#[test]
fn ejecting_waits_for_the_desktop() {
    let mut state = stick();
    // Mounted again as soon as it was written, and looked at.
    state.parts.truncate(2);
    state.busy = 1;
    let Some(world) = World::start(state, true) else {
        return;
    };
    let wanted = world.drive().identity;
    world.drives.eject(&wanted).expect("ejected");
    assert_eq!(
        world.calls(),
        ["Unmount sdb1", "Unmount sdb1", "Eject", "Eject"]
    );
}
