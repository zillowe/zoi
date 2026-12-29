//! The service on a real bus, asked by a real client: `pkgcli`, whose library
//! is the one GNOME Software and Discover use, on a private bus with the
//! policy that is shipped. A `PackageKit` before 1.3.4 only has `pkcon`.
//!
//! The service is this test binary run again ([`the_service`]), with a
//! `zoi` that only tells what a real one would, and a polkit that lets
//! everyone refresh the registries. Without `dbus-daemon` or a client nothing
//! is tested.

use std::io::{BufRead as _, BufReader};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use super::*;

/// Set for the test binary when it runs as the service: the directory it
/// works in.
const SERVICE_DIR: &str = "ZOI_TEST_PACKAGEKIT";

/// How long anything here may take.
const PATIENCE: Duration = Duration::from_secs(60);

/// The bus, around the shipped policy. The rest is what a system bus has.
const BUS_CONFIG: &str = r#"<!DOCTYPE busconfig PUBLIC
 "-//freedesktop//DTD D-BUS Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
  <type>custom</type>
  <listen>unix:path=@DIR@/bus</listen>
  <auth>EXTERNAL</auth>
  <policy context="default">
    <allow user="*"/>
    <deny own="*"/>
    <deny send_type="method_call"/>
    <allow send_type="signal"/>
    <allow send_requested_reply="true" send_type="method_return"/>
    <allow send_requested_reply="true" send_type="error"/>
    <allow receive_type="method_call"/>
    <allow receive_type="method_return"/>
    <allow receive_type="error"/>
    <allow receive_type="signal"/>
    <allow send_destination="org.freedesktop.DBus"/>
    <allow own="org.freedesktop.PolicyKit1"/>
    <allow send_destination="org.freedesktop.PolicyKit1"/>
  </policy>
  <include>@DIR@/shipped.conf</include>
</busconfig>
"#;

/// What the service runs as `zoi`: it hangs while there is a file `hang`, and
/// fails while there is a file `fail`.
const FAKE_ZOI: &str = r#"#!/bin/sh
cd "$ZOI_TEST_PACKAGEKIT" || exit 1
echo "$*" >> asked
echo "A message for people." >&2
echo '{"event":"start","format":1,"zoi":"1.40.0"}'
echo '{"event":"phase","phase":"sync","cancel":"now"}'
if [ -e hang ]; then
  trap 'echo > stopped; trap - TERM; kill -TERM $$' TERM
  echo > hanging
  while [ -e hang ]; do sleep 0.05; done
fi
if [ -e fail ]; then
  echo '{"event":"end","ok":false,"changed":"no","code":"offline","message":"No way out."}'
  exit 1
fi
echo '{"event":"end","ok":true,"changed":"no","percent":100}'
"#;

/// Ends the program when dropped.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A polkit that knows one action.
struct Polkit;

#[zbus::interface(name = "org.freedesktop.PolicyKit1.Authority")]
impl Polkit {
    /// Allows a refresh of the registries, without a password.
    #[zbus(name = "CheckAuthorization")]
    fn check_authorization(
        &self,
        _subject: (String, HashMap<String, OwnedVariant>),
        action_id: String,
        _details: HashMap<String, String>,
        _flags: u32,
        _cancellation_id: String
    ) -> ((bool, bool, HashMap<String, String>),) {
        let allowed = action_id == action::SYSTEM_SOURCES_REFRESH;
        ((allowed, false, HashMap::new()),)
    }
}

/// Not a test: the service the test below talks to.
#[test]
fn the_service() {
    let Some(dir) = std::env::var_os(SERVICE_DIR) else {
        return;
    };
    zoi_core::sysroot::set_sysroot(Path::new(&dir).join("root"));
    zoi_core::project_trust::ignore_projects();
    let _polkit = async_io::block_on(
        zbus::connection::Builder::system()
            .name(POLKIT_BUS_NAME)
            .serve_at(POLKIT_AUTHORITY_PATH, Polkit)
            .build()
    )
    .expect("polkit is on the bus");
    start_packagekit().expect("the service starts");
    // Until the test ends, however it does.
    let _ = std::io::copy(&mut std::io::stdin(), &mut std::io::sink());
}

/// Whether the program `name` can be run.
fn is_there(name: &str) -> bool {
    Command::new(name)
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok()
}

/// Waits until `done`.
fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < PATIENCE, "{what}: waited too long");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A command-line client of `PackageKit`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Client {
    /// `pkgcli`.
    Pkgcli,
    /// `pkcon`, which it replaces.
    Pkcon
}

impl Client {
    /// The program.
    fn name(self) -> &'static str {
        match self {
            Self::Pkgcli => "pkgcli",
            Self::Pkcon => "pkcon"
        }
    }

    /// Runs it with `args` on the bus in `dir`.
    fn start(self, dir: &Path, args: &[&str]) -> Running {
        let output = std::fs::File::create(dir.join("output")).expect("a file");
        let options: &[&str] = match self {
            Self::Pkgcli => &["--no-color", "--yes"],
            Self::Pkcon => &["--plain", "--noninteractive"]
        };
        let child = Command::new(self.name())
            .args(options)
            .args(args)
            .env("DBUS_SYSTEM_BUS_ADDRESS", bus_address(dir))
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .stdout(output.try_clone().expect("a handle"))
            .stderr(output)
            .spawn()
            .expect("the client runs");
        Running(child)
    }

    /// Whether it succeeds with `args` on the bus in `dir`, and what it
    /// prints.
    fn answer(self, dir: &Path, args: &[&str]) -> (bool, String) {
        let mut client = self.start(dir, args);
        let mut status = None;
        wait_until(&format!("{} {args:?}", self.name()), || {
            status = client.0.try_wait().expect("its state");
            status.is_some()
        });
        let output =
            std::fs::read_to_string(dir.join("output")).expect("its output");
        (status.is_some_and(|status| status.success()), output)
    }
}

/// The address of the bus in `dir`.
fn bus_address(dir: &Path) -> String {
    format!("unix:path={}/bus", dir.display())
}

/// Starts the bus and the service in `dir`.
fn start(dir: &Path) -> (Running, Running) {
    use std::os::unix::fs::PermissionsExt as _;

    let write = |name: &str, text: &str| {
        std::fs::write(dir.join(name), text).expect("a file");
    };
    write(
        "bus.conf",
        &BUS_CONFIG.replace("@DIR@", &dir.to_string_lossy())
    );
    // The tests need not run as root, which alone may own the name.
    let user = format!("user=\"{}\"", nix::unistd::geteuid());
    let shipped = include_str!("../../org.freedesktop.PackageKit.conf");
    assert!(shipped.contains("user=\"root\""));
    write("shipped.conf", &shipped.replace("user=\"root\"", &user));
    write("zoi", FAKE_ZOI);
    std::fs::set_permissions(
        dir.join("zoi"),
        std::fs::Permissions::from_mode(0o755)
    )
    .expect("it can be run");

    // One registry with one package.
    let etc = dir.join("root/etc/zoi");
    std::fs::create_dir_all(&etc).expect("a directory");
    std::fs::write(
        etc.join("config.yaml"),
        [
            "repos: [core]",
            "default_registry:",
            "  handle: testreg",
            "  url: /nowhere"
        ]
        .join("\n")
    )
    .expect("the configuration");
    let package = zoi_core::types::Package {
        name: "hello".to_string(),
        repo: "core".to_string(),
        version: Some("1.0".to_string()),
        revision: "1".to_string(),
        description: "Greets".to_string(),
        ..Default::default()
    };
    let index = zoi_db::open_connection_in(&dir.join("db"), "testreg")
        .expect("an index");
    zoi_db::update_package(&index, &package, "testreg", None, None, None)
        .expect("indexed");
    drop(index);

    let bus = Command::new("dbus-daemon")
        .arg(format!("--config-file={}/bus.conf", dir.display()))
        .arg("--nofork")
        .spawn()
        .expect("dbus-daemon runs");
    let bus = Running(bus);
    wait_until("the bus", || dir.join("bus").exists());

    let path = std::env::var("PATH").unwrap_or_default();
    let mut service =
        Command::new(std::env::current_exe().expect("the test binary"));
    service
        .args(["--exact", "--nocapture"])
        .arg("packagekit::bus_tests::the_service")
        .env(SERVICE_DIR, dir)
        .env("DBUS_SYSTEM_BUS_ADDRESS", bus_address(dir))
        .env("PATH", format!("{}:{path}", dir.display()))
        .env("HOME", dir)
        .env("ZOI_DB_DIR", dir.join("db"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    for name in ["CONFIG", "DATA", "CACHE", "STATE"] {
        service.env_remove(format!("XDG_{name}_HOME"));
    }
    let mut service = Running(service.spawn().expect("the service runs"));
    let output = service.0.stdout.take().expect("its output");
    let mut lines = BufReader::new(output).lines().map_while(Result::ok);
    assert!(
        lines.any(|line| line.contains("service ready")),
        "the service did not get its name"
    );
    // It must not wait for somebody to read the rest.
    std::thread::spawn(move || lines.for_each(drop));
    (bus, service)
}

#[test]
fn desktop_clients_are_served_on_the_bus() {
    let client = [Client::Pkgcli, Client::Pkcon]
        .into_iter()
        .find(|client| is_there(client.name()));
    let Some(client) = client.filter(|_| is_there("dbus-daemon")) else {
        eprintln!("skipped: it needs dbus-daemon and pkgcli or pkcon");
        return;
    };
    let is_pkgcli = client == Client::Pkgcli;
    let dir = tempfile::tempdir().expect("a directory");
    let dir = dir.path();
    let _running = start(dir);
    let answer = |args: &[&str]| client.answer(dir, args);
    let touch = |name: &str| {
        std::fs::write(dir.join(name), "").expect("a file");
    };
    let remove = |name: &str| {
        std::fs::remove_file(dir.join(name)).expect("it was there");
    };

    // The properties of the root object.
    let (_, backend) = answer(&[if is_pkgcli {
        "backend"
    } else {
        "backend-details"
    }]);
    assert!(backend.contains(BACKEND_DESCRIPTION), "{backend}");

    // Queries, with ids the library takes.
    let hello = if is_pkgcli {
        "hello 1.0.noarch [core]"
    } else {
        "hello-1.0.noarch (core)"
    };
    for query in [["resolve", "hello"], ["search", "hello"]] {
        let (_, found) = answer(&query);
        assert!(found.contains(hello), "{found}");
    }
    if is_pkgcli {
        // It says nothing when there are none.
        assert_eq!(answer(&["list-updates"]), (true, String::new()));
        // Something zoid does not do has an answer too.
        let (done, refused) = answer(&["search", "file", "bin/hello"]);
        assert!(!done && refused.contains("zoi provides"), "{refused}");
    } else {
        let (_, updates) = answer(&["get-updates"]);
        assert!(updates.contains("no updates"), "{updates}");
    }

    // What `zoi` does for a client: that it worked, and why it did not.
    let (done, refreshed) = answer(&["refresh"]);
    assert!(done, "{refreshed}");
    let result = if is_pkgcli { "refreshed" } else { "Results:" };
    assert!(refreshed.contains(result), "{refreshed}");
    let asked =
        std::fs::read_to_string(dir.join("asked")).expect("zoi was run");
    assert_eq!(asked.trim(), "--progress-fd 1 sync --yes --scope system");
    touch("fail");
    let (done, failed) = answer(&["refresh"]);
    assert!(!done, "{failed}");
    // Some versions of `pkcon` put the name of the error before the message.
    let error = if is_pkgcli {
        "Error: "
    } else {
        "Fatal error: "
    };
    assert!(failed.contains(error), "{failed}");
    assert!(failed.contains("No way out."), "{failed}");
    remove("fail");

    // Ctrl+C in a client cancels its transaction, and that ends `zoi`.
    // `pkgcli` ends without waiting for that, and its request to cancel can
    // be lost then, so `pkcon` is taken for it where it is there.
    let waits = is_there(Client::Pkcon.name());
    let interrupted = if waits { Client::Pkcon } else { client };
    touch("hang");
    let mut running = interrupted.start(dir, &["refresh"]);
    wait_until("zoi", || dir.join("hanging").exists());
    let pid = i32::try_from(running.0.id()).expect("a process ID");
    nix::sys::signal::kill(
        nix::unistd::Pid::from_raw(pid),
        nix::sys::signal::Signal::SIGINT
    )
    .expect("the client is told");
    if waits {
        wait_until("zoi to be stopped", || dir.join("stopped").exists());
    }
    wait_until("the client", || {
        running.0.try_wait().expect("its state").is_some()
    });
    remove("hang");
    let (done, again) = answer(&["refresh"]);
    assert!(done, "{again}");
}
