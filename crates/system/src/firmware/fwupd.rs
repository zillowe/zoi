//! The fwupd daemon, over D-Bus.
//!
//! The names and numbers are those of fwupd 2.1's interface
//! (`org.freedesktop.fwupd.xml`) and of the enums in its library.

use std::collections::HashMap;
use std::fs::File;
use std::future::{Future as _, poll_fn};
use std::io::{Read as _, Seek as _, Write as _};
use std::os::fd::AsFd as _;
use std::path::Path;
use std::pin::{Pin, pin};
use std::task::Poll;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256, Sha512};
// zbus's streams are read with this trait, which it re-exports for its
// macros.
use zbus::export::futures_core::Stream as _;
use zbus::{
    Connection, DynamicType, Fd, MatchRule, Message, MessageStream,
    OwnedVariant, Variant
};

use super::remote::{Kind, Remote, read_signature, web};
use super::{
    Battery, Device, Finish, FirmwareError, Host, Observer, Outcome, Past,
    RELEASE_IS_COMMUNITY, Release, Result, State, Step, Unchecked, Update,
    Updates, Urgency, device_flag, notes
};

/// The service, which is also the name of its interface.
const SERVICE: &str = "org.freedesktop.fwupd";

/// Its only object.
const OBJECT: &str = "/";

/// What fwupd may expect of this program (`FwupdFeatureFlags`): that it shows
/// what the user has to do (detach-action, update-action, requests and
/// requests-non-generic), warns of locked disks (fde-warning) and of firmware
/// by the community (community-text), and shows devices with problems
/// (show-problems). Without them fwupd hides updates or adds to their notes.
const FEATURES: u64 =
    1 << 1 | 1 << 2 | 1 << 4 | 1 << 5 | 1 << 6 | 1 << 7 | 1 << 9;

/// The most a server's signature file may have.
const SIGNATURE_LIMIT: u64 = 4 * 1024 * 1024;

/// The problems that are about power: the computer's battery, the device's,
/// and the power that is not plugged in.
const POWER_PROBLEMS: u64 = 1 | 1 << 2 | 1 << 4;

/// The fwupd daemon of this computer.
///
/// It is started by D-Bus when it is asked something, so the first answer can
/// take some seconds.
#[derive(Debug, Clone, Default)]
pub struct Fwupd {
    /// Another bus than the system's, for tests.
    bus: Option<String>
}

/// What fwupd says of one thing.
struct Facts(HashMap<String, OwnedVariant>);

impl Facts {
    /// The value `key`.
    fn get(&self, key: &str) -> Option<&Variant<'_>> {
        let mut value: &Variant<'_> = self.0.get(key)?;
        while let Variant::Variant(inner) = value {
            value = inner;
        }
        Some(value)
    }

    /// The text `key`; none when it is empty.
    fn some_text(&self, key: &str) -> Option<String> {
        self.get(key)
            .and_then(|v| <&str>::try_from(v).ok())
            .map(notes::clean)
            .filter(|text| !text.is_empty())
    }

    /// The text `key`; empty when there is none.
    fn text(&self, key: &str) -> String {
        self.some_text(key).unwrap_or_default()
    }

    /// The number `key` of 32 bits.
    fn u32(&self, key: &str) -> Option<u32> {
        self.get(key).and_then(|v| u32::try_from(v).ok())
    }

    /// The number `key` of 64 bits; 0 when there is none.
    fn u64(&self, key: &str) -> u64 {
        self.get(key)
            .and_then(|v| u64::try_from(v).ok())
            .unwrap_or_default()
    }

    /// Whether `key` is true.
    fn is(&self, key: &str) -> bool {
        self.get(key).and_then(|v| bool::try_from(v).ok()) == Some(true)
    }

    /// The list of texts `key`.
    fn list(&self, key: &str) -> Vec<String> {
        self.get(key)
            .and_then(|v| <&zbus::Array<'_>>::try_from(v).ok())
            .map(|list| {
                list.iter()
                    .filter_map(|v| <&str>::try_from(v).ok())
                    .map(notes::clean)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The things in the list `key`.
    fn things(&self, key: &str) -> Vec<Self> {
        self.get(key)
            .and_then(|v| <&zbus::Array<'_>>::try_from(v).ok())
            .map(|list| {
                list.iter()
                    .filter_map(|v| v.try_clone().ok())
                    .filter_map(|v| HashMap::try_from(v).ok())
                    .map(Self)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The values in the text `key`, which has commas between them.
    fn split(&self, key: &str, comma: char) -> Vec<String> {
        self.text(key)
            .split(comma)
            .filter(|part| !part.is_empty())
            .map(str::to_string)
            .collect()
    }

    /// The device this is.
    fn device(&self, host: &Host) -> Device {
        let flags = self.u64("Flags");
        let problem_flags = self.u64("Problems");
        let battery = Battery::new(
            self.u32("BatteryLevel"),
            self.u32("BatteryThreshold")
        );
        let error = self.text("UpdateError");
        let mut problems = problems(problem_flags, host.battery, battery);
        // Not every reason has a flag, such as an SSD without a vendor ID.
        if problems.is_empty()
            && !error.is_empty()
            && flags & device_flag::UPDATABLE_HIDDEN != 0
        {
            problems.push(error.clone());
        }
        Device {
            id: self.text("DeviceId"),
            guids: self.list("Guid"),
            name: self.text("Name"),
            vendor: self.text("Vendor"),
            summary: self.text("Summary"),
            version: self.text("Version"),
            plugin: self.text("Plugin"),
            protocols: self.split("Protocol", '|'),
            updatable: flags
                & (device_flag::UPDATABLE | device_flag::UPDATABLE_HIDDEN)
                != 0,
            supported: flags & device_flag::SUPPORTED != 0,
            problems,
            error,
            state: State::from_number(
                self.u32("UpdateState").unwrap_or_default()
            ),
            battery,
            composite: self.text("CompositeId"),
            flags,
            problem_flags
        }
    }

    /// The release this is.
    fn release(&self) -> Release {
        let mut locations = self.list("Locations");
        // The older name, for one place only.
        locations.extend(
            self.some_text("Uri")
                .filter(|_| !self.0.contains_key("Locations"))
        );
        Release {
            version: self.text("Version"),
            summary: self.text("Summary"),
            notes: self
                .get("Description")
                .and_then(|v| <&str>::try_from(v).ok())
                .map(notes::plain)
                .unwrap_or_default(),
            urgency: Urgency::from_number(
                self.u32("Urgency").unwrap_or_default()
            ),
            fixes: self.list("Issues"),
            vendor: self.text("Vendor"),
            details: self
                .some_text("DetailsUrl")
                .or_else(|| self.some_text("Homepage"))
                .unwrap_or_default(),
            published: self.u64("Created"),
            size: self.u64("Size"),
            duration: self.u32("InstallDuration").unwrap_or_default(),
            community: self.u64("TrustFlags") & RELEASE_IS_COMMUNITY != 0,
            remote: self.text("RemoteId"),
            locations,
            checksums: self.split("Checksum", ',')
        }
    }

    /// The remote this is.
    fn remote(&self) -> Remote {
        let flags = self.u64("Flags");
        let id = self.text("RemoteId");
        Remote {
            title: self.some_text("Title").unwrap_or_else(|| id.clone()),
            id,
            kind: match self.u32("Type") {
                Some(1) => Kind::Download,
                Some(2) => Kind::Local,
                Some(3) => Kind::Directory,
                _ => Kind::Unknown
            },
            enabled: self.is("Enabled") || flags & 1 != 0,
            needs_login: flags & 1 << 7 != 0,
            uri: self.text("Uri"),
            firmware_uri: self.some_text("FirmwareBaseUri"),
            cache: self.text("FilenameCache"),
            checksum: self.some_text("Checksum"),
            username: self.some_text("Username"),
            password: self.some_text("Password"),
            modified: self.u64("ModificationTime"),
            interval: self.u64("RefreshInterval")
        }
    }
}

/// The problems `flags` (`FwupdDeviceProblem`) of a device with the battery
/// `own` in a computer with the battery `computer`.
fn problems(
    flags: u64,
    computer: Option<Battery>,
    own: Option<Battery>
) -> Vec<String> {
    let low = |what: &str, battery: Option<Battery>| match battery {
        Some(Battery {
            level,
            needed: Some(needed)
        }) => format!("{what} is too low: {level}%, and it needs {needed}%"),
        _ => format!("{what} is too low")
    };
    (0..u64::BITS)
        .filter(|bit| flags & 1 << bit != 0)
        .map(|bit| {
            match bit {
                0 => return low("the computer's battery", computer),
                1 => "it cannot be reached, or is out of range",
                2 => return low("its battery", own),
                3 => "an update is waiting to be finished",
                4 => "the power has to be plugged in",
                5 => "the lid has to be open",
                6 => "it is emulated",
                7 => "it needs a licence for updates",
                8 => "another program holds updates back",
                9 => "it is being updated",
                10 => "it is in use",
                11 => "a display has to be connected",
                12 => "it is updated in another way",
                13 => "the system is signed with a key that is not secure",
                14 => "its firmware is locked, by a setting of the firmware",
                _ => "fwupd holds its updates back"
            }
            .to_string()
        })
        .collect()
}

/// What fwupd does to the device in its status `number` (`FwupdStatus`);
/// `None` for one that is not about a device.
fn action(number: u32) -> Option<&'static str> {
    Some(match number {
        2 | 3 => "Preparing",
        4 => "Restarting the device",
        5 => "Writing",
        6 => "Verifying",
        7 => "Preparing the next start",
        9 => "Reading",
        10 => "Erasing",
        12 => "Waiting for the device",
        13 => "Shutting down",
        14 => "Waiting for you",
        _ => return None
    })
}

/// fwupd's status for waiting until the user gave the password.
const STATUS_WAITING_FOR_AUTH: u32 = 11;

/// The name and text of an error a method answered with; `None` for an error
/// of the connection itself.
fn answer(error: &zbus::Error) -> Option<(String, String)> {
    match error {
        zbus::Error::MethodError(name, text, _) => {
            Some((name.to_string(), text.clone().unwrap_or_default()))
        }
        zbus::Error::FDO(error) => {
            use zbus::DBusError as _;
            let text = error.description().unwrap_or_default().to_string();
            Some((error.name().to_string(), text))
        }
        _ => None
    }
}

/// What an error of D-Bus or fwupd means.
fn explain(error: &zbus::Error) -> FirmwareError {
    let Some((name, text)) = answer(error) else {
        return FirmwareError::NotRunning(error.to_string());
    };
    let text = notes::clean(&text);
    let text = if text.is_empty() { name.clone() } else { text };
    if let Some(own) = name.strip_prefix("org.freedesktop.fwupd.") {
        return match own {
            "AuthFailed" | "AuthExpired" | "PermissionDenied" => {
                FirmwareError::Refused(text)
            }
            "AcPowerRequired" | "BatteryLevelTooLow" => {
                FirmwareError::Power(text)
            }
            "NeedsUserAction" => FirmwareError::NeedsUser(text),
            _ => FirmwareError::Failed(text)
        };
    }
    match name.strip_prefix("org.freedesktop.DBus.Error.") {
        Some("ServiceUnknown" | "NameHasNoOwner") => FirmwareError::NoFwupd,
        Some("AccessDenied" | "InteractiveAuthorizationRequired") => {
            FirmwareError::Refused(text)
        }
        Some("NoReply" | "TimedOut" | "Timeout" | "Disconnected") => {
            FirmwareError::NotRunning(text)
        }
        Some(other) if other.starts_with("Spawn.") => {
            FirmwareError::NotRunning(text)
        }
        // systemd, when it cannot start the service.
        None if name.starts_with("org.freedesktop.systemd1.") => {
            FirmwareError::NotRunning(text)
        }
        _ => FirmwareError::Failed(text)
    }
}

/// The error of an answer that is not as fwupd describes it.
fn strange(what: impl std::fmt::Display) -> FirmwareError {
    FirmwareError::Failed(format!("fwupd answered strangely: {what}"))
}

/// The error of a file of our own that cannot be used.
fn file_error(error: impl std::fmt::Display) -> FirmwareError {
    FirmwareError::Failed(format!("a temporary file: {error}"))
}

/// Whether fwupd's error says that there is nothing, such as no update for a
/// device or no history.
fn is_nothing(error: &zbus::Error) -> bool {
    answer(error).is_some_and(|(name, _)| {
        matches!(
            name.strip_prefix("org.freedesktop.fwupd."),
            Some("NothingToDo" | "NotSupported" | "NotFound")
        )
    })
}

/// Calls `method` of fwupd.
async fn call<B>(
    bus: &Connection,
    method: &str,
    body: &B
) -> zbus::Result<Message>
where
    B: serde::Serialize + DynamicType
{
    bus.call_method(Some(SERVICE), OBJECT, Some(SERVICE), method, body)
        .await
}

/// The things in the answer `message`.
fn things(message: &Message) -> Result<Vec<Facts>> {
    let all: Vec<HashMap<String, OwnedVariant>> =
        message.body().deserialize().map_err(strange)?;
    Ok(all.into_iter().map(Facts).collect())
}

/// The computer, as fwupd describes it.
async fn host(bus: &Connection) -> Result<Host> {
    let answer = bus
        .call_method(
            Some(SERVICE),
            OBJECT,
            Some("org.freedesktop.DBus.Properties"),
            "GetAll",
            &(SERVICE,)
        )
        .await
        .map_err(|e| explain(&e))?;
    let facts = Facts(answer.body().deserialize().map_err(strange)?);
    Ok(Host {
        product: facts.text("HostProduct"),
        fwupd: facts.text("DaemonVersion"),
        battery: Battery::new(
            facts.u32("BatteryLevel"),
            facts.u32("BatteryThreshold")
        )
    })
}

/// All devices.
async fn devices(bus: &Connection, host: &Host) -> Result<Vec<Device>> {
    let answer = call(bus, "GetDevices", &())
        .await
        .map_err(|e| explain(&e))?;
    Ok(things(&answer)?.iter().map(|f| f.device(host)).collect())
}

/// The versions newer than that of the device `id`.
async fn upgrades(bus: &Connection, id: &str) -> Result<Vec<Release>> {
    match call(bus, "GetUpgrades", &(id,)).await {
        Ok(answer) => Ok(things(&answer)?.iter().map(Facts::release).collect()),
        Err(e) if is_nothing(&e) => Ok(Vec::new()),
        Err(e) => Err(explain(&e))
    }
}

/// The places firmware comes from.
async fn remotes(bus: &Connection) -> Result<Vec<Remote>> {
    let answer = call(bus, "GetRemotes", &())
        .await
        .map_err(|e| explain(&e))?;
    Ok(things(&answer)?.iter().map(Facts::remote).collect())
}

/// The checksum fwupd gives for a file, and the function to check it with.
///
/// The best of `checksums` is taken. SHA-1 is not good enough.
fn best(checksums: &[String]) -> Option<(String, fn(&Path) -> Result<String>)> {
    let of_length = |length: usize| {
        checksums
            .iter()
            .find(|sum| sum.len() == length)
            .map(|sum| sum.to_lowercase())
    };
    if let Some(sum) = of_length(128) {
        return Some((sum, hash_file::<Sha512>));
    }
    of_length(64).map(|sum| (sum, hash_file::<Sha256> as _))
}

/// The checksum of the file `path`.
fn hash_file<D: Digest>(path: &Path) -> Result<String> {
    let mut file = File::open(path).map_err(file_error)?;
    let mut hasher = D::new();
    let mut buffer = vec![0; 64 * 1024];
    loop {
        let read = file.read(&mut buffer).map_err(file_error)?;
        if read == 0 {
            return Ok(hex::encode(hasher.finalize()));
        }
        hasher.update(buffer.get(..read).unwrap_or_default());
    }
}

/// Checks that the file `path` has the checksum among `checksums`. With
/// `needed`, there has to be one.
fn check(path: &Path, checksums: &[String], needed: bool) -> Result<()> {
    let name = path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let Some((expected, hash)) = best(checksums) else {
        return if needed {
            Err(FirmwareError::Failed(format!(
                "fwupd gives no checksum for {name} that can be checked"
            )))
        } else {
            Ok(())
        };
    };
    let actual = hash(path)?;
    if actual == expected {
        Ok(())
    } else {
        Err(FirmwareError::Checksum {
            file: name,
            expected,
            actual
        })
    }
}

/// Tells an [`Observer`] of a download.
struct Download<'a>(&'a dyn Observer);

impl zoi_core::download::Observer for Download<'_> {
    fn progress(&self, done: u64, total: u64) {
        self.0.step(Step::Downloading { done, total });
    }

    fn message(&self, _text: String) {}

    fn stopped(&self) -> bool {
        self.0.stopped()
    }
}

/// What an error of a download means.
fn download_error(error: anyhow::Error) -> FirmwareError {
    if error.is::<zoi_core::download::Stopped>() {
        FirmwareError::Stopped
    } else {
        FirmwareError::Download(error)
    }
}

/// Gets files from the servers.
struct Web(reqwest::blocking::Client);

impl Web {
    /// A client for the servers of the fwupd on `host`. The LVFS wants to know
    /// its version, as it has firmware that needs a newer one.
    fn new(host: &Host) -> Result<Self> {
        if zoi_core::offline::is_offline() {
            return Err(FirmwareError::Offline);
        }
        let name =
            format!("zoi/{} fwupd/{}", env!("CARGO_PKG_VERSION"), host.fwupd);
        zoi_core::utils::build_download_client(&name)
            .map(Self)
            .map_err(FirmwareError::Download)
    }

    /// Downloads `url` to the file `path`.
    fn fetch(
        &self,
        url: &reqwest::Url,
        path: &Path,
        observer: &dyn Observer
    ) -> Result<()> {
        zoi_core::download::download_file_observed(
            &self.0,
            url.as_str(),
            path,
            &Download(observer),
            None
        )
        .map_err(|e| match download_error(e) {
            FirmwareError::Download(e) => {
                FirmwareError::Download(without_login(&e, url))
            }
            other => other
        })
    }
}

/// `error` without the user and password that `url` may have.
fn without_login(error: &anyhow::Error, url: &reqwest::Url) -> anyhow::Error {
    let mut public = url.clone();
    let _ = public.set_password(None);
    let _ = public.set_username("");
    anyhow::anyhow!(
        "{}",
        format!("{error:#}").replace(url.as_str(), public.as_str())
    )
}

/// A list of firmware that is newer than fwupd's.
struct List {
    /// The list.
    list: File,
    /// Its signature.
    signature: File
}

/// Fetches the list of `remote`; `None` when fwupd has the newest already.
fn fetch_list(
    web: &Web,
    remote: &Remote,
    observer: &dyn Observer
) -> Result<Option<List>> {
    /// Does not show the progress of a small file.
    struct Quiet<'a>(&'a dyn Observer);
    impl Observer for Quiet<'_> {
        fn step(&self, _step: Step) {}
        fn stopped(&self) -> bool {
            self.0.stopped()
        }
    }

    let folder = tempfile::tempdir().map_err(file_error)?;
    let path = folder.path().join("signature");
    web.fetch(&remote.signature_url()?, &path, &Quiet(observer))?;
    let mut signature = Vec::new();
    File::open(&path)
        .and_then(|f| f.take(SIGNATURE_LIMIT).read_to_end(&mut signature))
        .map_err(file_error)?;
    if let Some(sum) = &remote.checksum
        && check(&path, std::slice::from_ref(sum), true).is_ok()
    {
        return Ok(None);
    }
    let signed = read_signature(&signature, &remote.uri)?;
    let path = folder.path().join("list");
    web.fetch(&remote.list_url(&signed.name)?, &path, observer)?;
    check(&path, signed.checksum.as_slice(), false)?;
    let mut signature_file = tempfile::tempfile().map_err(file_error)?;
    signature_file
        .write_all(&signature)
        .and_then(|()| signature_file.rewind())
        .map_err(file_error)?;
    Ok(Some(List {
        list: File::open(&path).map_err(file_error)?,
        signature: signature_file
    }))
}

/// Gets the file of `release` from `remote`, checked; `folder` is for a
/// download.
fn fetch_firmware(
    host: &Host,
    remote: Option<&Remote>,
    release: &Release,
    folder: &Path,
    observer: &dyn Observer
) -> Result<File> {
    let open = |path: &Path, needed: bool| {
        check(path, &release.checksums, needed)?;
        File::open(path).map_err(file_error)
    };
    if let Some(remote) = remote
        && let Some(file) = release
            .locations
            .first()
            .and_then(|location| remote.local_file(location))
    {
        return open(&file, false);
    }
    // Asked before the download, not after it.
    if best(&release.checksums).is_none() {
        return Err(FirmwareError::Failed(
            "fwupd gives no checksum for this firmware that can be checked"
                .to_string()
        ));
    }
    let client = Web::new(host)?;
    let mut last = FirmwareError::Failed(
        "fwupd does not say where this firmware can be downloaded".to_string()
    );
    for location in &release.locations {
        let url = match remote {
            Some(remote) => remote.firmware_url(location),
            None => web(location)
        };
        let path = folder.join("firmware.cab");
        match url.and_then(|url| client.fetch(&url, &path, observer)) {
            Ok(()) => return open(&path, true),
            Err(FirmwareError::Stopped) => return Err(FirmwareError::Stopped),
            Err(e) => last = e
        }
        let _ = std::fs::remove_file(&path);
    }
    Err(last)
}

/// Follows fwupd's signals while it installs an update of a device.
struct Follower<'a> {
    /// Who is told.
    observer: &'a dyn Observer,
    /// The device's ID.
    device: &'a str,
    /// What fwupd does.
    status: u32,
    /// How far it is.
    percent: Option<u32>,
    /// What finishes the update, as far as the device said while it was there.
    finish: Finish
}

impl Follower<'_> {
    /// Takes note of the signal `message`.
    fn take(&mut self, message: &Message) {
        let header = message.header();
        let Some(member) = header.member() else {
            return;
        };
        let body = message.body();
        match member.as_str() {
            "PropertiesChanged" => {
                type Changed =
                    (String, HashMap<String, OwnedVariant>, Vec<String>);
                let Ok((_, changed, _)) = body.deserialize::<Changed>() else {
                    return;
                };
                let facts = Facts(changed);
                let status = facts.u32("Status");
                let percent = facts.u32("Percentage");
                if status.is_none() && percent.is_none() {
                    return;
                }
                if let Some(status) = status {
                    // What it does next starts from nothing.
                    if status != self.status {
                        self.percent = None;
                    }
                    self.status = status;
                }
                if let Some(percent) = percent {
                    self.percent =
                        Some(percent).filter(|p| (1..=100).contains(p));
                }
                self.tell();
            }
            "DeviceChanged" => {
                let Ok(facts) = body.deserialize().map(Facts) else {
                    return;
                };
                let device = facts.device(&Host::default());
                if device.id == self.device {
                    self.finish = self.finish.max(device.finish());
                }
            }
            "DeviceRequest" => {
                let Ok(facts) = body.deserialize().map(Facts) else {
                    return;
                };
                if let Some(text) = facts.some_text("UpdateMessage") {
                    self.observer.step(Step::Ask(text));
                }
            }
            _ => {}
        }
    }

    /// Tells the observer what fwupd does.
    fn tell(&self) {
        if self.status == STATUS_WAITING_FOR_AUTH {
            self.observer.step(Step::Authorising);
        } else if let Some(action) = action(self.status) {
            self.observer.step(Step::Installing {
                action,
                percent: self.percent
            });
        }
    }
}

/// Has fwupd install `file` on `device`.
async fn install(
    bus: &Connection,
    device: &Device,
    file: &File,
    observer: &dyn Observer
) -> Result<Finish> {
    let rule = MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .sender(SERVICE)
        .path(OBJECT)
        .build()
        .map_err(|e| explain(&e))?;
    let mut signals = MessageStream::for_match_rule(rule, bus, None)
        .await
        .map_err(|e| explain(&e))?;
    let mut follower = Follower {
        observer,
        device: &device.id,
        status: 0,
        percent: None,
        finish: device.finish()
    };
    // As fwupd's own client calls it. No flags: nothing older, nothing twice
    // and nothing forced.
    let options = HashMap::from([
        ("reason", Variant::from("user-action")),
        ("install-flags", Variant::from(0_u64))
    ]);
    let body = (device.id.as_str(), Fd::from(file.as_fd()), options);
    let mut installed = pin!(call(bus, "Install", &body));
    poll_fn(|context| {
        while let Poll::Ready(Some(signal)) =
            Pin::new(&mut signals).poll_next(context)
        {
            if let Ok(signal) = signal {
                follower.take(&signal);
            }
        }
        installed.as_mut().poll(context)
    })
    .await
    .map_err(|e| explain(&e))?;
    let mut finish = follower.finish;
    // The device can be away for a moment, and other parts of it may have
    // been updated with it. The update is installed, so what fails here is
    // no failure of it.
    if let Ok(after) = devices(bus, &Host::default()).await {
        for part in after {
            let sibling = !device.composite.is_empty()
                && part.composite == device.composite
                && part.state == State::NeedsRestart;
            if part.id == device.id || sibling {
                finish = finish.max(part.finish());
            }
        }
    }
    Ok(finish)
}

impl Fwupd {
    /// The fwupd of this computer.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The fwupd on the bus at `address`, for tests.
    #[must_use]
    pub fn on_bus(address: String) -> Self {
        Self { bus: Some(address) }
    }

    /// The bus, on which fwupd knows what this program can do.
    async fn connect(&self) -> Result<Connection> {
        // Without a system bus there is no fwupd either.
        let bus = match &self.bus {
            None => Connection::system().await,
            Some(address) => {
                zbus::connection::Builder::address(address.as_str())
                    .build()
                    .await
            }
        }
        .map_err(|_| FirmwareError::NoFwupd)?;
        call(&bus, "SetFeatureFlags", &(FEATURES,))
            .await
            .map_err(|e| explain(&e))?;
        Ok(bus)
    }

    /// The computer, for [`Update::warnings`].
    ///
    /// # Errors
    ///
    /// Returns an error if fwupd is not there or does not answer.
    pub fn host(&self) -> Result<Host> {
        zbus::block_on(async { host(&self.connect().await?).await })
    }

    /// The devices fwupd knows, those it can update first.
    ///
    /// # Errors
    ///
    /// Returns an error if fwupd is not there or does not answer.
    pub fn devices(&self) -> Result<Vec<Device>> {
        zbus::block_on(async {
            let bus = self.connect().await?;
            let host = host(&bus).await?;
            let mut devices = devices(&bus, &host).await?;
            devices.sort_by(|a, b| {
                b.updatable
                    .cmp(&a.updatable)
                    .then_with(|| a.name.cmp(&b.name))
                    .then_with(|| a.id.cmp(&b.id))
            });
            Ok(devices)
        })
    }

    /// The updates in the lists fwupd has; [`Self::refresh`] renews those.
    ///
    /// # Errors
    ///
    /// Returns an error if fwupd is not there or does not answer. An error
    /// about one device is in [`Updates::unchecked`].
    pub fn updates(&self) -> Result<Updates> {
        zbus::block_on(async {
            let bus = self.connect().await?;
            let host = host(&bus).await?;
            let mut found = Updates::default();
            for device in devices(&bus, &host).await? {
                if !device.updatable || !device.supported {
                    continue;
                }
                match upgrades(&bus, &device.id).await {
                    Ok(releases) if releases.is_empty() => {}
                    Ok(releases) => {
                        found.updates.push(Update { device, releases });
                    }
                    Err(FirmwareError::Failed(error)) => {
                        found.unchecked.push(Unchecked { device, error });
                    }
                    Err(e) => return Err(e)
                }
            }
            found
                .updates
                .sort_by(|a, b| a.device.name.cmp(&b.device.name));
            Ok(found)
        })
    }

    /// How many devices have an update in the lists fwupd has, if it answers
    /// within `limit`. Nothing is downloaded.
    #[must_use]
    pub fn count(&self, limit: Duration) -> Option<usize> {
        let (send, receive) = std::sync::mpsc::channel();
        let fwupd = self.clone();
        // Left behind when it takes longer.
        std::thread::Builder::new()
            .name("fwupd".to_string())
            .spawn(move || {
                let _ = send.send(fwupd.updates().map(|u| u.updates.len()));
            })
            .ok()?;
        receive.recv_timeout(limit).ok()?.ok()
    }

    /// The updates that were installed, or tried, before: the latest first.
    ///
    /// # Errors
    ///
    /// Returns an error if fwupd is not there or does not answer.
    pub fn history(&self) -> Result<Vec<Past>> {
        zbus::block_on(async {
            let bus = self.connect().await?;
            let answer = match call(&bus, "GetHistory", &()).await {
                Ok(answer) => answer,
                Err(e) if is_nothing(&e) => return Ok(Vec::new()),
                Err(e) => return Err(explain(&e))
            };
            let mut past: Vec<Past> = things(&answer)?
                .iter()
                .map(|facts| {
                    let device = facts.device(&Host::default());
                    let to = facts
                        .things("Release")
                        .first()
                        .map(|release| release.text("Version"));
                    Past {
                        device: device.name,
                        device_id: device.id,
                        from: device.version,
                        to: to.unwrap_or_default(),
                        state: device.state,
                        error: device.error,
                        time: match facts.u64("Modified") {
                            0 => facts.u64("Created"),
                            time => time
                        }
                    }
                })
                .collect();
            past.sort_by_key(|past| std::cmp::Reverse(past.time));
            Ok(past)
        })
    }

    /// Renews the lists of updates that are older than their servers want
    /// (a day for the LVFS), and returns what went wrong with single ones, by
    /// their names.
    ///
    /// # Errors
    ///
    /// Returns an error if fwupd is not there or does not answer, if Zoi is
    /// offline while a list is old, and if `observer` stopped it.
    pub fn refresh(
        &self,
        observer: &dyn Observer
    ) -> Result<Vec<(String, FirmwareError)>> {
        let (host, remotes) = zbus::block_on(async {
            let bus = self.connect().await?;
            Ok((host(&bus).await?, remotes(&bus).await?))
        })?;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |time| time.as_secs());
        let old: Vec<&Remote> =
            remotes.iter().filter(|r| r.is_old(now)).collect();
        if old.is_empty() {
            return Ok(Vec::new());
        }
        let web = Web::new(&host)?;
        let mut problems = Vec::new();
        for remote in old {
            observer.step(Step::Refreshing(remote.title.clone()));
            let renewed = fetch_list(&web, remote, observer).and_then(|new| {
                new.map_or(Ok(()), |new| self.give_list(remote, &new))
            });
            match renewed {
                Ok(()) => {}
                Err(FirmwareError::Stopped) => {
                    return Err(FirmwareError::Stopped);
                }
                Err(e) => problems.push((remote.title.clone(), e))
            }
        }
        Ok(problems)
    }

    /// Gives fwupd the list `new` of `remote`. It checks the signature.
    fn give_list(&self, remote: &Remote, new: &List) -> Result<()> {
        zbus::block_on(async {
            let bus = self.connect().await?;
            let body = (
                remote.id.as_str(),
                Fd::from(new.list.as_fd()),
                Fd::from(new.signature.as_fd())
            );
            call(&bus, "UpdateMetadata", &body)
                .await
                .map(|_| ())
                .map_err(|e| explain(&e))
        })
    }

    /// Downloads and installs the first release of `update`, which the user
    /// agreed to after [`Update::warnings`].
    ///
    /// fwupd asks for the user's password itself where one is needed, and
    /// checks the firmware's signature.
    ///
    /// # Errors
    ///
    /// Returns an error if the device cannot be updated now, the firmware
    /// cannot be downloaded or has another checksum than fwupd names, the user
    /// may not install it, or installing it fails.
    pub fn install(
        &self,
        update: &Update,
        observer: &dyn Observer
    ) -> Result<Outcome> {
        let id = update.device.id.as_str();
        let wanted = update
            .release()
            .ok_or_else(|| strange("an update without a version"))?;
        // Anew: much can have happened since the user was asked.
        let (host, device, releases, remotes) = zbus::block_on(async {
            let bus = self.connect().await?;
            let host = host(&bus).await?;
            let device = devices(&bus, &host)
                .await?
                .into_iter()
                .find(|device| device.id == id)
                .ok_or_else(|| {
                    FirmwareError::NeedsUser(
                        "the device is not connected any more".to_string()
                    )
                })?;
            let releases = upgrades(&bus, id).await?;
            Ok((host, device, releases, remotes(&bus).await?))
        })?;
        if releases.is_empty() {
            return Ok(Outcome::AlreadyDone);
        }
        if device.is_blocked() {
            let why = if device.problems.is_empty() {
                "fwupd cannot update it now".to_string()
            } else {
                device.problems.join("; ")
            };
            return Err(if device.problem_flags & POWER_PROBLEMS != 0 {
                FirmwareError::Power(why)
            } else {
                FirmwareError::NeedsUser(why)
            });
        }
        let release = releases
            .iter()
            .find(|release| release.version == wanted.version)
            .ok_or_else(|| {
                FirmwareError::Failed(format!(
                    "version {} is not offered any more",
                    wanted.version
                ))
            })?;
        let remote = remotes.iter().find(|r| r.id == release.remote);
        let folder = tempfile::tempdir().map_err(file_error)?;
        let file =
            fetch_firmware(&host, remote, release, folder.path(), observer)?;
        if observer.stopped() {
            return Err(FirmwareError::Stopped);
        }
        zbus::block_on(async {
            let bus = self.connect().await?;
            install(&bus, &device, &file, observer).await
        })
        .map(Outcome::Installed)
    }
}

#[cfg(test)]
#[path = "bus_tests.rs"]
mod tests;
