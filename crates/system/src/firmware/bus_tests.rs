//! [`Fwupd`] with a made-up fwupd on a bus of its own and a made-up server.
//! This computer's fwupd is never asked.
//!
//! Without `dbus-daemon` nothing is tested.

#![allow(
    clippy::unused_self,
    reason = "a D-Bus property is a method, also when it is always the same"
)]
// The interface takes what fwupd's does, by value.
#![allow(clippy::needless_pass_by_value)]

use std::io::{BufRead as _, BufReader};
use std::net::TcpListener;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tempfile::TempDir;
use zbus::object_server::SignalEmitter;

use super::super::Warning;
use super::super::remote::tests::jcat;
use super::*;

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

/// The ID of the system's firmware.
const BIOS: &str = "a45df35ac0e948ee180fe216a5f703f32dda163f";

/// The ID of a mouse.
const MOUSE: &str = "b414204b250a1db8ed73e60e1005f8dfe2513dae";

/// What the server has as firmware.
const CAB: &[u8] = b"MSCF the firmware";

/// What the server has as its list.
const LIST: &[u8] = b"<components/>";

/// The errors of fwupd that are used here, under their real names.
#[derive(Debug, Clone, zbus::DBusError)]
#[zbus(prefix = "org.freedesktop.fwupd")]
enum Refusal {
    /// An error of D-Bus.
    #[zbus(error)]
    ZBus(zbus::Error),
    /// There is nothing.
    NothingToDo(String),
    /// polkit said no.
    AuthFailed(String),
    /// The power is not plugged in.
    AcPowerRequired(String),
    /// The signature is wrong.
    SignatureInvalid(String)
}

/// One thing fwupd describes.
type Thing = HashMap<String, OwnedVariant>;

/// A value.
fn value<'a>(value: impl Into<Variant<'a>>) -> OwnedVariant {
    OwnedVariant::try_from(value.into()).expect("a value")
}

/// A thing with `facts`.
fn thing<const N: usize>(facts: [(&str, OwnedVariant); N]) -> Thing {
    facts
        .into_iter()
        .map(|(key, value)| (key.to_string(), value))
        .collect()
}

/// What the made-up fwupd has and does.
#[derive(Default)]
struct State {
    /// The devices.
    devices: Vec<Thing>,
    /// The updates of each device.
    upgrades: HashMap<String, Vec<Thing>>,
    /// The remotes.
    remotes: Vec<Thing>,
    /// The history.
    history: Vec<Thing>,
    /// The computer's battery.
    battery: u32,
    /// The error the next installation or new list gives.
    refuses: Option<Refusal>,
    /// The features the client said it has.
    features: u64,
    /// Every call that changes something, with the contents of its files.
    calls: Vec<String>
}

/// The state, shared with the service.
type Shared = Arc<Mutex<State>>;

/// Locks the state.
fn lock(state: &Shared) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

/// All of the file behind `fd`, as text.
fn contents(fd: zbus::OwnedFd) -> String {
    let mut text = Vec::new();
    File::from(std::os::fd::OwnedFd::from(fd))
        .read_to_end(&mut text)
        .expect("the file");
    String::from_utf8_lossy(&text).into_owned()
}

/// The service.
struct Service(Shared);

#[zbus::interface(name = "org.freedesktop.fwupd")]
impl Service {
    /// The version.
    #[zbus(property)]
    fn daemon_version(&self) -> String {
        "2.1.10".to_string()
    }

    /// The computer's name.
    #[zbus(property)]
    fn host_product(&self) -> String {
        "Testbook".to_string()
    }

    /// How full the battery is.
    #[zbus(property)]
    fn battery_level(&self) -> u32 {
        lock(&self.0).battery
    }

    /// How full it has to be.
    #[zbus(property)]
    fn battery_threshold(&self) -> u32 {
        10
    }

    /// Takes note of what the client can do.
    fn set_feature_flags(&self, flags: u64) {
        lock(&self.0).features = flags;
    }

    /// The devices.
    fn get_devices(&self) -> Vec<Thing> {
        copy(&lock(&self.0).devices)
    }

    /// The newer versions for the device `id`.
    fn get_upgrades(
        &self,
        id: &str
    ) -> std::result::Result<Vec<Thing>, Refusal> {
        let state = lock(&self.0);
        match state.upgrades.get(id) {
            Some(releases) if !releases.is_empty() => Ok(copy(releases)),
            _ => Err(Refusal::NothingToDo("No upgrades".to_string()))
        }
    }

    /// The remotes.
    fn get_remotes(&self) -> Vec<Thing> {
        copy(&lock(&self.0).remotes)
    }

    /// What was installed before.
    fn get_history(&self) -> std::result::Result<Vec<Thing>, Refusal> {
        let state = lock(&self.0);
        if state.history.is_empty() {
            return Err(Refusal::NothingToDo("No history".to_string()));
        }
        Ok(copy(&state.history))
    }

    /// Takes a new list.
    fn update_metadata(
        &self,
        id: &str,
        list: zbus::OwnedFd,
        signature: zbus::OwnedFd
    ) -> std::result::Result<(), Refusal> {
        let signed = !contents(signature).is_empty();
        let list = contents(list);
        let mut state = lock(&self.0);
        state
            .calls
            .push(format!("UpdateMetadata {id} {list} {signed}"));
        state.refuses.take().map_or(Ok(()), Err)
    }

    /// Installs firmware, as fwupd tells of it.
    async fn install(
        &self,
        id: &str,
        file: zbus::OwnedFd,
        options: HashMap<String, OwnedVariant>,
        #[zbus(connection)] bus: &Connection
    ) -> std::result::Result<(), Refusal> {
        let refusal = {
            let mut state = lock(&self.0);
            let options = Facts(options);
            state.calls.push(format!(
                "Install {id} {} {} {}",
                contents(file),
                options.text("reason"),
                options.u64("install-flags")
            ));
            state.refuses.take()
        };
        let emitter = SignalEmitter::new(bus, OBJECT)?;
        let changed = |key: &str, number: u32| {
            (SERVICE, thing([(key, value(number))]), Vec::<String>::new())
        };
        let properties = "org.freedesktop.DBus.Properties";
        for (key, number) in [("Status", 11), ("Status", 5), ("Percentage", 50)]
        {
            emitter
                .emit(properties, "PropertiesChanged", &changed(key, number))
                .await?;
        }
        if let Some(refusal) = refusal {
            return Err(refusal);
        }
        let request = thing([
            ("DeviceId", value(id)),
            ("UpdateMessage", value("Press the button"))
        ]);
        emitter.emit(SERVICE, "DeviceRequest", &(request,)).await?;
        // The device says that it needs a restart only once it is updated.
        let device = {
            let mut state = lock(&self.0);
            state.upgrades.remove(id);
            let device = state
                .devices
                .iter_mut()
                .find(|d| Facts(copy_one(d)).text("DeviceId") == id)
                .expect("the device");
            if id == BIOS {
                device.insert("UpdateState".to_string(), value(4_u32));
            }
            copy_one(device)
        };
        emitter.emit(SERVICE, "DeviceChanged", &(device,)).await?;
        Ok(())
    }
}

/// A copy of `thing`.
fn copy_one(thing: &Thing) -> Thing {
    thing
        .iter()
        .map(|(key, value)| (key.clone(), value.try_clone().expect("a copy")))
        .collect()
}

/// A copy of `things`.
fn copy(things: &[Thing]) -> Vec<Thing> {
    things.iter().map(copy_one).collect()
}

/// Remembers what it is told.
#[derive(Default)]
struct Seen(Mutex<Vec<Step>>);

impl Observer for Seen {
    fn step(&self, step: Step) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(step);
    }
}

/// The bus with its fwupd, and the server.
struct World {
    /// Its state.
    state: Shared,
    /// fwupd as the program sees it.
    fwupd: Fwupd,
    /// The daemon of the bus.
    daemon: Child,
    /// Keeps the service running until it is dropped.
    stop: Option<std::sync::mpsc::Sender<()>>,
    /// What was asked of the server, with the name of who asked.
    asked: Arc<Mutex<Vec<String>>>,
    /// The folder of the bus.
    _dir: TempDir
}

impl Drop for World {
    fn drop(&mut self) {
        self.stop.take();
        self.daemon.kill().ok();
        self.daemon.wait().ok();
    }
}

/// The checksum of `data`.
fn sha256(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

/// Starts a server with the firmware, the list and its signature. It ends
/// with the tests.
fn web_server() -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a port");
    let address = format!("http://{}", listener.local_addr().expect("ours"));
    let asked = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&asked);
    let signature = jcat(&format!(
        r#"{{"Items":[{{"Id":"list-2.xml","AliasIds":["list.xml"],
        "Blobs":[{{"Kind":1,"Flags":1,"Data":"{}"}}]}}]}}"#,
        sha256(LIST)
    ));
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut lines = BufReader::new(&stream).lines();
            let path = lines
                .next()
                .and_then(std::result::Result::ok)
                .and_then(|l| l.split(' ').nth(1).map(str::to_string))
                .unwrap_or_default();
            let mut agent = String::new();
            for line in lines.map_while(std::result::Result::ok) {
                if line.is_empty() {
                    break;
                }
                if let Some((name, value)) = line.split_once(": ")
                    && name.eq_ignore_ascii_case("user-agent")
                {
                    agent = value.to_string();
                }
            }
            log.lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(format!("{path} {agent}"));
            let body = match path.as_str() {
                "/files/bios.cab" => CAB,
                "/list-2.xml" => LIST,
                "/list.xml.jcat" => &signature,
                _ => b""
            };
            let status = if body.is_empty() {
                "404 Not Found"
            } else {
                "200 OK"
            };
            let head = format!(
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: \
                 close\r\n\r\n",
                body.len()
            );
            let _ = stream
                .write_all(head.as_bytes())
                .and_then(|()| stream.write_all(body));
        }
    });
    (address, asked)
}

/// A laptop whose system firmware has an update, and a mouse without one.
fn laptop(server: &str) -> State {
    State {
        battery: 80,
        devices: vec![
            thing([
                ("DeviceId", value(MOUSE)),
                ("Name", value("Mouse")),
                ("Version", value("1.0")),
                ("Flags", value(1_u64 << 1 | 1 << 5 | 1 << 29))
            ]),
            thing([
                ("DeviceId", value(BIOS)),
                ("Name", value("System\u{1b}[2J Firmware")),
                ("Vendor", value("Test Inc.")),
                ("Version", value("1.2.3")),
                ("Plugin", value("uefi_capsule")),
                ("Protocol", value("org.uefi.capsule")),
                ("Guid", value(vec!["230c8b18-8d9b-53ec-838b-6cfc0383493a"])),
                ("Flags", value(1_u64 | 1 << 1 | 1 << 3 | 1 << 5 | 1 << 8))
            ]),
            thing([
                ("DeviceId", value("1".repeat(40))),
                ("Name", value("CPU")),
                ("Flags", value(1_u64))
            ]),
        ],
        upgrades: HashMap::from([(
            BIOS.to_string(),
            vec![thing([
                ("Version", value("1.3.0")),
                ("Description", value("<p>Fixes &amp; more.</p>")),
                ("Urgency", value(3_u32)),
                ("Issues", value(vec!["CVE-2026-0001"])),
                ("RemoteId", value("lvfs")),
                (
                    "Locations",
                    value(vec!["https://elsewhere.example/bios.cab"])
                ),
                (
                    "Checksum",
                    value(format!("{},{}", "0".repeat(40), sha256(CAB)))
                )
            ])]
        )]),
        remotes: vec![thing([
            ("RemoteId", value("lvfs")),
            ("Title", value("Test server")),
            ("Type", value(1_u32)),
            ("Enabled", value(true)),
            ("Uri", value(format!("{server}/list.xml"))),
            ("FirmwareBaseUri", value(format!("{server}/files"))),
            ("ModificationTime", value(u64::MAX)),
            ("RefreshInterval", value(86_400_u64))
        ])],
        ..State::default()
    }
}

impl World {
    /// Starts a bus with a laptop that `change` was made to; `None` when
    /// there is no `dbus-daemon`. `served` is whether fwupd is on it.
    fn start(served: bool, change: impl FnOnce(&mut State)) -> Option<Self> {
        let dir = tempfile::tempdir().expect("a folder");
        let config = dir.path().join("bus.conf");
        std::fs::write(
            &config,
            BUS_CONFIG.replace("@DIR@", &dir.path().display().to_string())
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
        let (web, asked) = web_server();
        let mut state = laptop(&web);
        change(&mut state);
        let state = Arc::new(Mutex::new(state));
        let stop = served.then(|| serve(&state, address.clone()));
        Some(Self {
            state,
            fwupd: Fwupd::on_bus(address),
            daemon,
            stop,
            asked,
            _dir: dir
        })
    }

    /// The one update.
    fn update(&self) -> Update {
        let found = self.fwupd.updates().expect("the updates");
        assert_eq!(found.unchecked, []);
        let [update] = found.updates.as_slice() else {
            panic!("not one update: {:?}", found.updates);
        };
        update.clone()
    }

    /// The calls that changed something so far.
    fn calls(&self) -> Vec<String> {
        lock(&self.state).calls.clone()
    }

    /// What was asked of the server so far.
    fn asked(&self) -> Vec<String> {
        self.asked
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

/// Serves `state` as fwupd on the bus at `address`, on a thread of its own
/// that runs until the returned end is dropped.
fn serve(state: &Shared, address: String) -> std::sync::mpsc::Sender<()> {
    let (stop, stopped) = std::sync::mpsc::channel::<()>();
    let (ready, is_ready) = std::sync::mpsc::channel();
    let state = Arc::clone(state);
    std::thread::spawn(move || {
        zbus::block_on(async {
            let _bus = zbus::connection::Builder::address(address.as_str())
                .name(SERVICE)
                .serve_at(OBJECT, Service(state))
                .build()
                .await
                .expect("the service");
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
fn without_fwupd_it_says_so() {
    let nowhere = Fwupd::on_bus("unix:path=/nonexistent/bus".to_string());
    assert!(matches!(nowhere.devices(), Err(FirmwareError::NoFwupd)));
    assert_eq!(nowhere.count(Duration::from_secs(5)), None);
    let Some(world) = World::start(false, |_| {}) else {
        return;
    };
    for result in [
        world.fwupd.devices().map(|_| ()),
        world.fwupd.updates().map(|_| ()),
        world.fwupd.history().map(|_| ()),
        world.fwupd.refresh(&Seen::default()).map(|_| ())
    ] {
        assert!(matches!(result, Err(FirmwareError::NoFwupd)), "{result:?}");
    }
    assert_eq!(world.fwupd.count(Duration::from_secs(5)), None);
}

#[test]
fn devices_and_updates_are_read() {
    let Some(world) = World::start(true, |_| {}) else {
        return;
    };
    let devices = world.fwupd.devices().expect("the devices");
    let names: Vec<_> = devices.iter().map(|d| d.name.as_str()).collect();
    assert_eq!(names, ["Mouse", "System[2J Firmware", "CPU"]);
    assert_eq!(lock(&world.state).features, FEATURES);
    let host = world.fwupd.host().expect("the computer");
    assert_eq!(host.product, "Testbook");
    let battery = Battery {
        level: 80,
        needed: Some(10)
    };
    assert_eq!(host.battery, Some(battery));

    let update = world.update();
    assert_eq!(update.device.version, "1.2.3");
    assert!(
        update
            .device
            .is_called("230c8b18-8d9b-53ec-838b-6cfc0383493a")
    );
    assert!(!update.is_blocked());
    let release = update.release().expect("a version");
    assert_eq!(release.version, "1.3.0");
    assert_eq!(release.notes, "Fixes & more.");
    assert_eq!(release.urgency, Urgency::High);
    assert_eq!(release.fixes, ["CVE-2026-0001"]);
    let warnings = update.warnings(&host);
    for warning in [Warning::Unlock, Warning::PlugIn(battery), Warning::Restart]
    {
        assert!(warnings.contains(&warning), "{warnings:?}");
    }
    assert_eq!(world.fwupd.count(Duration::from_secs(30)), Some(1));
    // Asking installs and downloads nothing.
    assert_eq!(world.calls(), Vec::<String>::new());
    assert_eq!(world.asked(), Vec::<String>::new());
}

#[test]
fn no_updates_and_no_history_are_no_errors() {
    let Some(world) = World::start(true, |s| s.upgrades.clear()) else {
        return;
    };
    assert_eq!(
        world.fwupd.updates().expect("the updates"),
        Updates::default()
    );
    assert_eq!(world.fwupd.count(Duration::from_secs(30)), Some(0));
    assert_eq!(world.fwupd.history().expect("the history"), []);
}

#[test]
fn an_update_is_downloaded_checked_and_installed() {
    let Some(world) = World::start(true, |_| {}) else {
        return;
    };
    let update = world.update();
    let seen = Seen::default();
    assert_eq!(
        world.fwupd.install(&update, &seen).expect("installed"),
        Outcome::Installed(Finish::Restart)
    );
    assert_eq!(
        world.calls(),
        [format!("Install {BIOS} MSCF the firmware user-action 0")]
    );
    assert_eq!(
        world.asked(),
        [format!(
            "/files/bios.cab zoi/{} fwupd/2.1.10",
            env!("CARGO_PKG_VERSION")
        )]
    );
    let steps = seen.0.lock().expect("the steps").clone();
    let total = CAB.len() as u64;
    for step in [
        Step::Downloading { done: total, total },
        Step::Authorising,
        Step::Installing {
            action: "Writing",
            percent: Some(50)
        },
        Step::Ask("Press the button".to_string())
    ] {
        assert!(steps.contains(&step), "{step:?} in {steps:?}");
    }
    // A second time there is nothing to do.
    assert_eq!(
        world.fwupd.install(&update, &seen).expect("nothing"),
        Outcome::AlreadyDone
    );
    assert_eq!(world.calls().len(), 1);
}

#[test]
fn a_mouse_needs_no_restart() {
    let Some(world) = World::start(true, |state| {
        let releases = state.upgrades.remove(BIOS).expect("the update");
        state.upgrades.insert(MOUSE.to_string(), releases);
    }) else {
        return;
    };
    assert_eq!(
        world
            .fwupd
            .install(&world.update(), &Seen::default())
            .expect("installed"),
        Outcome::Installed(Finish::Nothing)
    );
}

#[test]
fn refusals_say_why() {
    let Some(world) = World::start(true, |_| {}) else {
        return;
    };
    let update = world.update();
    let try_with = |refusal| {
        lock(&world.state).refuses = Some(refusal);
        world
            .fwupd
            .install(&update, &Seen::default())
            .expect_err("refused")
    };
    let error = try_with(Refusal::AuthFailed("Failed to obtain auth".into()));
    assert!(
        matches!(&error, FirmwareError::Refused(text)
            if text == "Failed to obtain auth"),
        "{error:?}"
    );
    let error = try_with(Refusal::AcPowerRequired("no AC".into()));
    assert!(matches!(error, FirmwareError::Power(_)), "{error:?}");
    let error = try_with(Refusal::SignatureInvalid("not trusted".into()));
    assert!(matches!(error, FirmwareError::Failed(_)), "{error:?}");
    // It is still there.
    assert_eq!(world.update(), update);
}

#[test]
fn firmware_with_another_checksum_never_reaches_fwupd() {
    let Some(world) = World::start(true, |state| {
        for release in state.upgrades.values_mut().flatten() {
            release.insert("Checksum".to_string(), value("f".repeat(64)));
        }
    }) else {
        return;
    };
    let update = world.update();
    let error = world
        .fwupd
        .install(&update, &Seen::default())
        .expect_err("another file");
    assert!(
        matches!(&error, FirmwareError::Checksum { actual, .. }
            if *actual == sha256(CAB)),
        "{error:?}"
    );
    // Neither does one whose checksum is missing or too weak.
    for release in lock(&world.state).upgrades.values_mut().flatten() {
        release.insert("Checksum".to_string(), value("f".repeat(40)));
    }
    let before = world.asked().len();
    world
        .fwupd
        .install(&update, &Seen::default())
        .expect_err("no checksum");
    assert_eq!(world.asked().len(), before);
    assert_eq!(world.calls(), Vec::<String>::new());
}

#[test]
fn a_device_held_back_without_a_problem_flag_says_why() {
    let Some(world) = World::start(true, |state| {
        for device in &mut state.devices {
            if device.contains_key("Plugin") {
                device.insert("Flags".to_string(), value(1_u64 | 1 << 37));
                device.insert(
                    "UpdateError".to_string(),
                    value("No vendor ID set")
                );
            }
        }
    }) else {
        return;
    };
    let devices = world.fwupd.devices().expect("the devices");
    let device = devices.iter().find(|d| d.id == BIOS).expect("it");
    assert!(device.updatable && device.is_blocked());
    assert_eq!(device.problems, ["No vendor ID set"]);
}

#[test]
fn a_device_that_needs_power_is_not_updated() {
    let Some(world) = World::start(true, |state| {
        state.battery = 5;
        for device in &mut state.devices {
            if device.contains_key("Plugin") {
                // As fwupd does it: no longer updatable, but for its problems.
                device.insert(
                    "Flags".to_string(),
                    value(1_u64 | 1 << 3 | 1 << 5 | 1 << 8 | 1 << 37)
                );
                device.insert("Problems".to_string(), value(1_u64 | 1 << 4));
            }
        }
    }) else {
        return;
    };
    let update = world.update();
    assert!(update.is_blocked());
    assert_eq!(
        update.device.problems,
        [
            "the computer's battery is too low: 5%, and it needs 10%",
            "the power has to be plugged in"
        ]
    );
    let error = world
        .fwupd
        .install(&update, &Seen::default())
        .expect_err("no power");
    assert!(matches!(error, FirmwareError::Power(_)), "{error:?}");
    assert_eq!(world.calls(), Vec::<String>::new());
    assert_eq!(world.asked(), Vec::<String>::new());
}

#[test]
fn an_unplugged_device_and_a_stop_install_nothing() {
    /// Stops at once.
    struct Stop;
    impl Observer for Stop {
        fn step(&self, _step: Step) {}
        fn stopped(&self) -> bool {
            true
        }
    }
    let Some(world) = World::start(true, |_| {}) else {
        return;
    };
    let update = world.update();
    assert!(matches!(
        world.fwupd.install(&update, &Stop),
        Err(FirmwareError::Stopped)
    ));
    lock(&world.state).devices.clear();
    assert!(matches!(
        world.fwupd.install(&update, &Seen::default()),
        Err(FirmwareError::NeedsUser(_))
    ));
    assert_eq!(world.calls(), Vec::<String>::new());
}

#[test]
fn old_lists_are_renewed_with_their_signature() {
    let Some(world) = World::start(true, |_| {}) else {
        return;
    };
    let seen = Seen::default();
    let problems = world.fwupd.refresh(&seen).expect("renewed");
    assert!(problems.is_empty(), "{problems:?}");
    assert_eq!(
        world.calls(),
        ["UpdateMetadata lvfs <components/> true".to_string()]
    );
    let asked = world.asked();
    assert!(
        asked
            .first()
            .is_some_and(|a| a.starts_with("/list.xml.jcat ")),
        "{asked:?}"
    );
    assert!(
        asked.get(1).is_some_and(|a| a.starts_with("/list-2.xml ")),
        "{asked:?}"
    );

    // One that fwupd does not trust is a problem of that server.
    lock(&world.state).refuses =
        Some(Refusal::SignatureInvalid("not trusted".into()));
    let problems = world.fwupd.refresh(&seen).expect("tried");
    let [(server, error)] = problems.as_slice() else {
        panic!("no problem: {problems:?}");
    };
    assert_eq!(server, "Test server");
    assert_eq!(error.to_string(), "not trusted");

    // One that is new enough is left alone.
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("a time")
        .as_secs();
    for remote in &mut lock(&world.state).remotes {
        remote.insert("ModificationTime".to_string(), value(now));
    }
    let before = world.asked().len();
    assert!(world.fwupd.refresh(&seen).expect("nothing").is_empty());
    assert_eq!(world.asked().len(), before);
}

#[test]
fn the_history_has_the_latest_first() {
    let past = |name: &str, time: u64, state: u32| {
        thing([
            ("DeviceId", value(BIOS)),
            ("Name", value(name)),
            ("Version", value("1.0")),
            ("Modified", value(time)),
            ("UpdateState", value(state)),
            ("UpdateError", value("it broke")),
            (
                "Release",
                value(vec![HashMap::from([(
                    "Version".to_string(),
                    Variant::from("1.1")
                )])])
            )
        ])
    };
    let Some(world) = World::start(true, |state| {
        state.history = vec![past("Dock", 10, 3), past("Mouse", 20, 2)];
    }) else {
        return;
    };
    let history = world.fwupd.history().expect("the history");
    let names: Vec<_> = history.iter().map(|p| p.device.as_str()).collect();
    assert_eq!(names, ["Mouse", "Dock"]);
    let dock = history.get(1).expect("the dock");
    assert_eq!((dock.from.as_str(), dock.to.as_str()), ("1.0", "1.1"));
    assert_eq!(dock.state, super::super::State::Failed);
    assert_eq!(dock.error, "it broke");
}
