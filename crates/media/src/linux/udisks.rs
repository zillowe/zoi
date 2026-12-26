//! The drives, from udisks2 over D-Bus.

use std::collections::HashMap;
use std::fs::{self, File};
use std::os::fd::{AsFd as _, AsRawFd as _};
use std::os::unix::fs::{FileExt as _, MetadataExt as _};
use std::path::{Path, PathBuf};
use std::time::Duration;

use nix::libc;
use zbus::{
    Connection, DynamicType, Message, OwnedFd, OwnedObjectPath, OwnedVariant,
    Variant
};

use super::disks::{Disks, holder, is_media};
use crate::drive::{
    Bus, Drive, DriveError, Drives, Identity, OpenDrive, refusal
};

/// The service.
const SERVICE: &str = "org.freedesktop.UDisks2";

/// The object that lists all others.
const ROOT: &str = "/org/freedesktop/UDisks2";

/// The object for questions about the service itself.
const MANAGER: &str = "/org/freedesktop/UDisks2/Manager";

/// Over this size, only a GPT can describe a whole drive.
const MBR_LIMIT: u64 = 2_000_000_000_000;

/// The properties of one of an object's interfaces.
type Properties = HashMap<String, OwnedVariant>;

/// What udisks2 knows: every object with its interfaces.
type Objects = HashMap<OwnedObjectPath, HashMap<String, Properties>>;

/// Options of a method: nothing but what is given.
type Options<'a> = HashMap<&'a str, Variant<'a>>;

/// The kernel's questions for block devices.
#[allow(missing_docs, clippy::missing_docs_in_private_items)]
mod ask {
    nix::ioctl_read!(size, 0x12, 114, u64);
    nix::ioctl_read!(sequence, 0x12, 128, u64);
}

/// The drives of this computer.
#[derive(Debug, Clone)]
pub struct Udisks {
    /// Another bus than the system's, for tests.
    bus: Option<String>,
    /// `/sys`.
    sys: PathBuf,
    /// `/proc`.
    proc: PathBuf,
    /// `/dev`.
    dev: PathBuf
}

impl Default for Udisks {
    fn default() -> Self {
        Self::new()
    }
}

/// What an error of D-Bus or udisks2 means.
fn explain(error: &zbus::Error) -> DriveError {
    let (name, text) = match error {
        zbus::Error::MethodError(name, text, _) => {
            (name.to_string(), text.clone().unwrap_or_default())
        }
        zbus::Error::FDO(error) => {
            use zbus::DBusError as _;
            (error.name().to_string(), error.to_string())
        }
        other => return DriveError::NoService(other.to_string())
    };
    let is = |end: &str| name.ends_with(end);
    let says = |part: &str| text.contains(part);
    if is(".ServiceUnknown") || is(".NameHasNoOwner") || is(".Spawn.Failed") {
        DriveError::NoService(text)
    } else if name.contains(".NotAuthorized") || is(".AccessDenied") {
        DriveError::NotAllowed
    } else if is(".DeviceBusy") || says("resource busy") || says("is mounted") {
        DriveError::InUse(text)
    } else if says("Read-only file system") {
        DriveError::ReadOnly
    } else if is(".UnknownObject")
        || says("No medium found")
        || says("No such device")
        || says("No such file")
    {
        DriveError::Gone
    } else {
        DriveError::Failed(if text.is_empty() { name } else { text })
    }
}

/// The error of an answer that is not as udisks2 describes it.
fn strange(what: impl std::fmt::Display) -> DriveError {
    DriveError::Failed(format!("udisks2 answered strangely: {what}"))
}

/// The property `name`, if it is there and of that type.
fn get<'a, T: TryFrom<&'a OwnedVariant>>(
    properties: &'a Properties,
    name: &str
) -> Option<T> {
    T::try_from(properties.get(name)?).ok()
}

/// The text `name`; empty when there is none.
fn text(properties: &Properties, name: &str) -> String {
    get::<&str>(properties, name)
        .unwrap_or_default()
        .trim()
        .to_string()
}

/// The object `name` points to; `None` for `/`, which is none.
fn object(properties: &Properties, name: &str) -> Option<String> {
    get::<&zbus::ObjectPath<'_>>(properties, name)
        .map(ToString::to_string)
        .filter(|path| path != "/")
}

/// A file name in bytes with a zero at their end, as udisks2 sends them.
fn path(value: &Variant<'_>) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStringExt as _;
    let mut bytes = Vec::<u8>::try_from(value.try_clone().ok()?).ok()?;
    while bytes.last() == Some(&0) {
        bytes.pop();
    }
    Some(std::ffi::OsString::from_vec(bytes).into())
}

/// Where the filesystem with `properties` is mounted.
fn places(properties: &Properties) -> Vec<PathBuf> {
    get::<&zbus::Array<'_>>(properties, "MountPoints")
        .map(|places| places.iter().filter_map(path).collect())
        .unwrap_or_default()
}

/// One of the block devices in [`Objects`].
struct Block<'a> {
    /// Its object.
    object: &'a str,
    /// All its interfaces.
    interfaces: &'a HashMap<String, Properties>,
    /// What it is as a block device.
    about: &'a Properties
}

impl<'a> Block<'a> {
    /// The properties of the interface `name` of udisks2.
    fn get(&self, name: &str) -> Option<&'a Properties> {
        self.interfaces.get(&format!("{SERVICE}.{name}"))
    }
}

/// The block devices in `objects`.
fn blocks(objects: &Objects) -> Vec<Block<'_>> {
    let block = format!("{SERVICE}.Block");
    objects
        .iter()
        .filter_map(|(object, interfaces)| {
            Some(Block {
                object: object.as_str(),
                interfaces,
                about: interfaces.get(&block)?
            })
        })
        .collect()
}

/// A drive, with the objects udisks2 has for it.
struct Found {
    /// The drive.
    drive: Drive,
    /// The number of its device.
    number: u64,
    /// Its object as a block device.
    block: String,
    /// Its object as a drive.
    object: String
}

impl Udisks {
    /// The drives of this computer.
    #[must_use]
    pub fn new() -> Self {
        Self {
            bus: None,
            sys: "/sys".into(),
            proc: "/proc".into(),
            dev: "/dev".into()
        }
    }

    /// The bus.
    async fn connect(&self) -> Result<Connection, DriveError> {
        match &self.bus {
            None => Connection::system().await,
            Some(address) => {
                zbus::connection::Builder::address(address.as_str())
                    .build()
                    .await
            }
        }
        .map_err(|e| DriveError::NoService(e.to_string()))
    }

    /// Everything udisks2 knows.
    async fn objects(bus: &Connection) -> Result<Objects, DriveError> {
        bus.call_method(
            Some(SERVICE),
            ROOT,
            Some("org.freedesktop.DBus.ObjectManager"),
            "GetManagedObjects",
            &()
        )
        .await
        .map_err(|e| explain(&e))?
        .body()
        .deserialize()
        .map_err(strange)
    }

    /// Calls `method` of the interface `interface` of udisks2.
    async fn call<B>(
        bus: &Connection,
        object: &str,
        interface: &str,
        method: &str,
        body: &B
    ) -> Result<Message, DriveError>
    where
        B: serde::Serialize + DynamicType
    {
        bus.call_method(
            Some(SERVICE),
            object,
            Some(format!("{SERVICE}.{interface}").as_str()),
            method,
            body
        )
        .await
        .map_err(|e| explain(&e))
    }

    /// `error`, or what the system made of the disk at `path` if that is why
    /// it is in use.
    fn held(&self, error: DriveError, path: &str) -> DriveError {
        let name = Path::new(path).file_name().unwrap_or_default();
        match error {
            DriveError::InUse(_) => holder(&self.sys, &name.to_string_lossy())
                .map_or(error, DriveError::Held),
            other => other
        }
    }

    /// Reads the file `file` of the disk `name` in `/sys`.
    fn sys_file(&self, name: &str, file: &str) -> Option<String> {
        fs::read_to_string(self.sys.join("class/block").join(name).join(file))
            .ok()
            .map(|text| text.trim().to_string())
    }

    /// The disks among `objects`. `image` is the file to be written.
    fn find(&self, objects: &Objects, image: Option<&Path>) -> Vec<Found> {
        let all = blocks(objects);
        let disks = Disks::read(&self.sys, &self.proc, &self.dev);
        // When it cannot be told what the system uses, it uses everything.
        let system = disks.as_ref().ok().and_then(|d| d.of_system().ok());
        let holding = match (image, &disks) {
            (Some(image), Ok(disks)) => disks.of_file(image).ok(),
            _ => Some(std::collections::BTreeSet::new())
        };
        let mut found: Vec<Found> = all
            .iter()
            .filter(|b| b.get("Partition").is_none())
            .filter_map(|b| {
                let device = path(b.about.get("Device")?)?;
                let name = device.file_name()?.to_string_lossy().into_owned();
                let drive = object(b.about, "Drive")?;
                let about = objects
                    .iter()
                    .find(|(path, _)| path.as_str() == drive)
                    .and_then(|(_, i)| i.get(&format!("{SERVICE}.Drive")))?;
                let bus = match text(about, "ConnectionBus").as_str() {
                    _ if get(about, "Optical").unwrap_or(false) => Bus::Other,
                    "usb" => Bus::Usb,
                    // eMMC, which is soldered in, says MMC here.
                    "sdio"
                        if self.sys_file(&name, "device/type").as_deref()
                            == Some("SD") =>
                    {
                        Bus::Card
                    }
                    _ => Bus::Other
                };
                let on_it = on_drive(&all, b.object);
                let in_use = on_it.iter().any(|part| {
                    // Of what is behind an encryption udisks2 always says
                    // so, whatever disk that is on.
                    let hint =
                        object(part.about, "CryptoBackingDevice").is_none();
                    (hint && get(part.about, "HintSystem").unwrap_or(true))
                        || part.get("Swapspace").is_some_and(|swap| {
                            get(swap, "Active").unwrap_or(true)
                        })
                        || part.get("Filesystem").is_some_and(|filesystem| {
                            places(filesystem).iter().any(|p| !is_media(p))
                        })
                });
                let is_in = |names: &Option<_>| {
                    names.as_ref().is_none_or(
                        |names: &std::collections::BTreeSet<String>| {
                            names.contains(&name)
                        }
                    )
                };
                Some(Found {
                    drive: Drive {
                        identity: Identity {
                            path: device.to_string_lossy().into_owned(),
                            sequence: self
                                .sys_file(&name, "diskseq")
                                .and_then(|text| text.parse().ok()),
                            vendor: text(about, "Vendor"),
                            model: text(about, "Model"),
                            serial: text(about, "Serial"),
                            size: get(b.about, "Size")?,
                            bus
                        },
                        removable: bus == Bus::Card
                            || self.sys_file(&name, "removable").as_deref()
                                == Some("1"),
                        read_only: get(b.about, "ReadOnly").unwrap_or(true)
                            || self.sys_file(&name, "ro").as_deref()
                                != Some("0"),
                        sector: self
                            .sys_file(&name, "queue/logical_block_size")
                            .and_then(|text| text.parse().ok())
                            .unwrap_or(0),
                        system: in_use || is_in(&system),
                        holds_image: is_in(&holding),
                        contents: labels(&on_it)
                    },
                    number: get(b.about, "DeviceNumber")?,
                    block: b.object.to_string(),
                    object: drive
                })
            })
            .collect();
        found.sort_by(|a, b| a.drive.identity.path.cmp(&b.drive.identity.path));
        found
    }

    /// The drive `wanted`, if it is there and may be written.
    async fn wanted(
        &self,
        bus: &Connection,
        wanted: &Identity
    ) -> Result<(Objects, Found), DriveError> {
        let objects = Self::objects(bus).await?;
        let found = self
            .find(&objects, None)
            .into_iter()
            .find(|found| found.drive.identity == *wanted)
            .ok_or(DriveError::Gone)?;
        // Asked before already, but nothing here goes further with a disk of
        // the system, whoever calls it.
        if let Some(refusal) = refusal(&found.drive) {
            return Err(DriveError::Failed(format!("{refusal:?}")));
        }
        Ok((objects, found))
    }

    /// Unmounts and locks everything on the drive `found`.
    async fn release(
        &self,
        bus: &Connection,
        objects: &Objects,
        found: &Found
    ) -> Result<(), DriveError> {
        let none = Options::new();
        let all = blocks(objects);
        let on_it = on_drive(&all, &found.block);
        for part in &on_it {
            for _ in part.get("Filesystem").map(places).unwrap_or_default() {
                Self::call(
                    bus,
                    part.object,
                    "Filesystem",
                    "Unmount",
                    &(&none,)
                )
                .await?;
            }
        }
        for part in &on_it {
            if part.get("Encrypted").is_some_and(|encrypted| {
                object(encrypted, "CleartextDevice").is_some()
            }) {
                Self::call(bus, part.object, "Encrypted", "Lock", &(&none,))
                    .await
                    .map_err(|e| self.held(e, &found.drive.identity.path))?;
            }
        }
        Ok(())
    }

    /// Ejects the drive `wanted`.
    async fn eject_now(&self, wanted: &Identity) -> Result<(), DriveError> {
        let bus = self.connect().await?;
        let (objects, found) = self.wanted(&bus, wanted).await?;
        self.release(&bus, &objects, &found).await?;
        Self::call(&bus, &found.object, "Drive", "Eject", &(Options::new(),))
            .await
            .map(|_| ())
    }
}

/// The block devices among `all` on the disk `disk`: itself, its partitions,
/// and what is behind the encryption of either.
fn on_drive<'a, 'b>(all: &'b [Block<'a>], disk: &str) -> Vec<&'b Block<'a>> {
    let mut found: Vec<&Block<'_>> = all
        .iter()
        .filter(|b| {
            b.object == disk
                || b.get("Partition").is_some_and(|partition| {
                    object(partition, "Table").as_deref() == Some(disk)
                })
        })
        .collect();
    let mut at = 0;
    while let Some(parent) = found.get(at).map(|b| b.object) {
        found.extend(all.iter().filter(|b| {
            object(b.about, "CryptoBackingDevice").as_deref() == Some(parent)
        }));
        at += 1;
    }
    found
}

/// The labels of the filesystems among `blocks`.
fn labels(blocks: &[&Block<'_>]) -> Vec<String> {
    let mut labels: Vec<String> = Vec::new();
    for block in blocks {
        let label = text(block.about, "IdLabel");
        if !label.is_empty() && !labels.contains(&label) {
            labels.push(label);
        }
    }
    labels.sort();
    labels
}

/// A drive that udisks2 opened.
struct Open {
    /// The drives.
    drives: Udisks,
    /// The open device.
    file: File
}

impl OpenDrive for Open {
    fn identity(&mut self) -> Result<Identity, DriveError> {
        let fd = self.file.as_raw_fd();
        let mut size = 0;
        // SAFETY: the descriptor is open, and BLKGETSIZE64 writes a u64.
        unsafe { ask::size(fd, &raw mut size) }
            .map_err(|e| DriveError::Failed(format!("its size: {e}")))?;
        let mut sequence = 0;
        // SAFETY: the descriptor is open, and BLKGETDISKSEQ writes a u64.
        let sequence = unsafe { ask::sequence(fd, &raw mut sequence) }
            .ok()
            .map(|_| sequence);
        let number = self.file.metadata()?.rdev();
        // The rest is what udisks2 says of the device with this number. The
        // open one cannot be another: the numbers are given out anew when a
        // drive is plugged in, but not while its device is open.
        zbus::block_on(async {
            let bus = self.drives.connect().await?;
            let objects = Udisks::objects(&bus).await?;
            let found = self
                .drives
                .find(&objects, None)
                .into_iter()
                .find(|found| found.number == number)
                .ok_or(DriveError::Gone)?;
            Ok(Identity {
                sequence,
                size,
                ..found.drive.identity
            })
        })
    }

    fn write_at(&mut self, offset: u64, data: &[u8]) -> std::io::Result<()> {
        self.file.write_all_at(data, offset)
    }

    fn read_at(
        &mut self,
        offset: u64,
        buffer: &mut [u8]
    ) -> std::io::Result<()> {
        self.file.read_exact_at(buffer, offset)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.file.sync_all()
    }
}

impl Drives for Udisks {
    fn list(&self, image: Option<&Path>) -> Result<Vec<Drive>, DriveError> {
        zbus::block_on(async {
            let bus = self.connect().await?;
            let objects = Self::objects(&bus).await?;
            Ok(self
                .find(&objects, image)
                .into_iter()
                .map(|found| found.drive)
                .collect())
        })
    }

    fn open_for_writing(
        &self,
        wanted: &Identity
    ) -> Result<Box<dyn OpenDrive>, DriveError> {
        zbus::block_on(async {
            let bus = self.connect().await?;
            let (objects, found) = self.wanted(&bus, wanted).await?;
            self.release(&bus, &objects, &found).await?;
            // For nobody else (which fails while anything on it is in use),
            // and past the system's cache, so that what is read back comes
            // from the drive.
            let flags = libc::O_EXCL | libc::O_DIRECT | libc::O_CLOEXEC;
            let options = Options::from([("flags", Variant::from(flags))]);
            let answer = Self::call(
                &bus,
                &found.block,
                "Block",
                "OpenDevice",
                &("rw", options)
            )
            .await
            .map_err(|e| self.held(e, &wanted.path))?;
            let fd: OwnedFd = answer.body().deserialize().map_err(strange)?;
            let file = File::from(fd.as_fd().try_clone_to_owned()?);
            Ok(Box::new(Open {
                drives: self.clone(),
                file
            }) as Box<dyn OpenDrive>)
        })
    }

    fn eject(&self, wanted: &Identity) -> Result<(), DriveError> {
        // Closing a written drive has the system look at it again, and the
        // desktop may mount what it finds at any moment.
        let mut result = Ok(());
        for _ in 0..5 {
            result = zbus::block_on(self.eject_now(wanted));
            if !matches!(
                result,
                Err(DriveError::InUse(_) | DriveError::Held(_))
            ) {
                break;
            }
            std::thread::sleep(Duration::from_millis(500));
        }
        result
    }

    fn format(&self, wanted: &Identity, label: &str) -> Result<(), DriveError> {
        zbus::block_on(async {
            let bus = self.connect().await?;
            let (_, found) = self.wanted(&bus, wanted).await?;
            let exfat =
                Self::call(&bus, MANAGER, "Manager", "CanFormat", &("exfat",))
                    .await
                    .ok()
                    .and_then(|answer| {
                        answer
                            .body()
                            .deserialize::<((bool, String),)>()
                            .ok()
                            .map(|((can, _),)| can)
                    })
                    .unwrap_or(false);
            let kind = if exfat { "exfat" } else { "vfat" };
            // An MBR where it can be: televisions, cars and old computers
            // read nothing else.
            let (table, partition) = if wanted.size > MBR_LIMIT {
                ("gpt", "ebd0a0a2-b9e5-4433-87c0-68b6b72699c7")
            } else if exfat {
                ("dos", "0x07")
            } else {
                ("dos", "0x0c")
            };
            Self::call(
                &bus,
                &found.block,
                "Block",
                "Format",
                &(table, Options::new())
            )
            .await?;
            Self::call(
                &bus,
                &found.block,
                "PartitionTable",
                "CreatePartitionAndFormat",
                &(
                    1024_u64 * 1024,
                    // To the end.
                    0_u64,
                    partition,
                    "",
                    Options::new(),
                    kind,
                    Options::from([("label", Variant::from(label))])
                )
            )
            .await?;
            Ok(())
        })
    }

    fn stay_awake(&self) -> Option<Box<dyn Send>> {
        zbus::block_on(async {
            let bus = self.connect().await.ok()?;
            let answer = bus
                .call_method(
                    Some("org.freedesktop.login1"),
                    "/org/freedesktop/login1",
                    Some("org.freedesktop.login1.Manager"),
                    "Inhibit",
                    &(
                        "sleep:idle",
                        "ZoiOS Media Writer",
                        "A USB drive is being written",
                        "block"
                    )
                )
                .await
                .ok()?;
            // The computer may sleep again when this is closed.
            let lock: OwnedFd = answer.body().deserialize().ok()?;
            Some(Box::new(lock) as Box<dyn Send>)
        })
    }
}

#[cfg(test)]
#[path = "bus_tests.rs"]
mod tests;
