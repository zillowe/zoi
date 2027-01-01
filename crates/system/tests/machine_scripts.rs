//! The scripts of `machine({...})`, run on a made-up system.
#![cfg(target_os = "linux")]

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use tempfile::TempDir;

/// A made-up system.
struct Computer(TempDir);

impl Computer {
    /// One with a hardware watchdog and a disk.
    fn new() -> Self {
        let computer = Self(TempDir::new().expect("tempdir"));
        computer.put("proc/cmdline", "root=/dev/sda2 rw\n");
        computer.put("proc/sys/kernel/panic", "0\n");
        computer.put("sys/class/watchdog/watchdog0/nowayout", "0\n");
        computer.program("stat", "echo ext2/ext3");
        computer.program("systemctl", "echo running");
        computer
    }

    /// Where `path` is.
    fn at(&self, path: &str) -> PathBuf {
        self.0.path().join(path)
    }

    /// Writes `text` into `path`.
    fn put(&self, path: &str, text: &str) {
        let path = self.at(path);
        fs::create_dir_all(path.parent().expect("parent")).expect("dir");
        fs::write(path, text).expect("write");
    }

    /// The text of `path`; empty without it.
    fn text(&self, path: &str) -> String {
        fs::read_to_string(self.at(path)).unwrap_or_default()
    }

    /// Has the program `name` do `what`.
    fn program(&self, name: &str, what: &str) {
        let path = format!("stubs/{name}");
        self.put(&path, &format!("#!/bin/sh\n{what}\n"));
        fs::set_permissions(self.at(&path), fs::Permissions::from_mode(0o755))
            .expect("mode");
    }

    /// Runs the script `name` with `args` and the day's length in seconds,
    /// and returns what it says.
    fn run(&self, name: &str, args: &[&str]) -> String {
        let script = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../daemon/machine")
            .join(name);
        let path = std::env::var("PATH").expect("PATH");
        let output = Command::new("sh")
            .arg(script)
            .args(args)
            .env("ZOI_MACHINE_ROOT", self.0.path())
            .env("ZOI_MACHINE_DAY", "0")
            .env("PATH", format!("{}:{path}", self.at("stubs").display()))
            .output()
            .expect("sh");
        let said = String::from_utf8_lossy(&output.stdout).into_owned();
        assert!(
            output.status.success() && output.stderr.is_empty(),
            "{said}{}",
            String::from_utf8_lossy(&output.stderr)
        );
        said
    }

    /// Starts the watchdog on a computer that loses power before it stops or
    /// a day is over.
    fn start_and_lose_power(&self) -> String {
        let ends = self.text(ENDS).trim().parse::<u32>().unwrap_or(0);
        let said = self.run("watchdog", &["start"]);
        if self.at(CONFIG).exists() {
            self.put(ENDS, &(ends + 1).to_string());
            fs::remove_dir_all(self.at("run")).expect("run");
            self.put("proc/sys/kernel/panic", "0\n");
        }
        said
    }
}

/// systemd's setting for the hardware's watchdog.
const CONFIG: &str = "run/systemd/system.conf.d/50-zoi-watchdog.conf";

/// How many starts ended without a stop.
const ENDS: &str = "var/lib/zoi/watchdog-ends";

/// Is there when it turned itself off.
const OFF: &str = "var/lib/zoi/watchdog-off";

/// The setting for a kernel panic.
const PANIC: &str = "proc/sys/kernel/panic";

#[test]
fn the_watchdog_runs_until_it_is_stopped() {
    let computer = Computer::new();
    // What is counted is on the disk before anything can restart it.
    let (ends, seen) = (computer.at(ENDS), computer.at("seen"));
    computer.program(
        "systemctl",
        &format!(
            "case $1 in daemon-reload) cat '{}' >>'{}' ;; *) echo running ;; \
             esac",
            ends.display(),
            seen.display()
        )
    );
    computer.run("watchdog", &["start"]);
    assert_eq!(computer.text("seen"), "1\n");
    assert!(computer.text(CONFIG).contains("RuntimeWatchdogSec=60"));
    assert_eq!(computer.text(PANIC), "60\n");
    // The day is over.
    assert!(!computer.at(ENDS).exists());

    computer.program("systemctl", "echo running");
    computer.run("watchdog", &["stop"]);
    assert!(!computer.at(CONFIG).exists());
    assert_eq!(computer.text(PANIC), "0\n");
}

#[test]
fn a_computer_that_stops_keeps_its_watchdog() {
    let computer = Computer::new();
    computer.run("watchdog", &["start"]);
    computer.put(ENDS, "1\n");
    computer.program("systemctl", "echo stopping");
    computer.run("watchdog", &["stop"]);
    assert!(computer.at(CONFIG).exists());
    assert!(!computer.at(ENDS).exists(), "this one ended well");
}

#[test]
fn the_watchdog_gives_up_after_three_restarts() {
    let computer = Computer::new();
    for _ in 0..3 {
        computer.start_and_lose_power();
        assert!(!computer.at(OFF).exists());
    }
    computer.start_and_lose_power();
    assert!(computer.text(OFF).contains("3 times in a row"));
    assert!(!computer.at(CONFIG).exists());
    assert_eq!(computer.text(PANIC), "0\n");
    computer.run("watchdog", &["start"]);
    assert!(!computer.at(CONFIG).exists());
    let note = computer.text("run/motd.d/50-zoi-watchdog");
    assert!(note.contains("delete /var/lib/zoi/watchdog-off"), "{note}");

    fs::remove_file(computer.at(OFF)).expect("remove");
    computer.run("watchdog", &["start"]);
    assert!(computer.at(CONFIG).exists());
}

#[test]
fn a_watchdog_that_cannot_be_counted_or_stopped_stays_off() {
    for kind in ["overlayfs", "tmpfs"] {
        let computer = Computer::new();
        computer.program("stat", &format!("echo {kind}"));
        computer.run("watchdog", &["start"]);
        assert!(!computer.at(CONFIG).exists(), "{kind}");
        assert_eq!(computer.text(PANIC), "0\n", "{kind}");
    }
    let computer = Computer::new();
    computer.put("sys/class/watchdog/watchdog0/nowayout", "1\n");
    computer.run("watchdog", &["start"]);
    assert!(!computer.at(CONFIG).exists());

    let computer = Computer::new();
    fs::remove_dir_all(computer.at("sys")).expect("remove");
    computer.run("watchdog", &["start"]);
    assert!(!computer.at(CONFIG).exists());
    assert_eq!(computer.text(PANIC), "60\n", "a panic is still noticed");
}

#[test]
fn settings_of_the_user_s_own_stay() {
    for (path, text) in [
        (
            "etc/systemd/system.conf.d/a.conf",
            " RuntimeWatchdogSec=off\n"
        ),
        (
            "etc/systemd/system.conf",
            "[Manager]\nRuntimeWatchdogSec = 20\n"
        ),
        ("proc/cmdline", "rw systemd.watchdog_sec=30\n")
    ] {
        let computer = Computer::new();
        computer.put(path, text);
        computer.run("watchdog", &["start"]);
        assert!(!computer.at(CONFIG).exists(), "{path}");
    }
    let computer = Computer::new();
    computer.put("etc/systemd/system.conf", "#RuntimeWatchdogSec=off\n");
    computer.run("watchdog", &["start"]);
    assert!(computer.at(CONFIG).exists());

    for (cmdline, sysctl, panic) in [
        ("rw panic=0", "", "0\n"),
        // What counts starts sets this one for the start only.
        ("rw panic=0 zoi.boot.panic=30", "", "60\n"),
        ("rw", "kernel.panic = 0\n", "0\n"),
        ("rw", "kernel.panic_on_oops = 1\n", "60\n")
    ] {
        let computer = Computer::new();
        computer.put("proc/cmdline", cmdline);
        computer.put("etc/sysctl.d/90-own.conf", sysctl);
        computer.run("watchdog", &["start"]);
        assert_eq!(computer.text(PANIC), panic, "{cmdline} {sysctl}");
    }
}

/// The note about a crash.
const CRASH: &str = "run/motd.d/51-zoi-crash";

/// The note about network cards.
const NETWORK: &str = "run/motd.d/52-zoi-network";

#[test]
fn a_crash_is_told_at_login() {
    let computer = Computer::new();
    computer.program("udevadm", "");
    computer.run("machine-notes", &[]);
    assert!(!computer.at(CRASH).exists());

    let dir = "var/lib/systemd/pstore";
    computer.put(
        &format!("{dir}/1700000000/001/dmesg.txt"),
        "Oops#1 Part2\n<4>x\n"
    );
    computer.run("machine-notes", &[]);
    assert!(
        computer
            .text(CRASH)
            .starts_with("A part of Linux failed on 2023-")
    );

    computer.put(
        &format!("{dir}/1700000000/002/dmesg.txt"),
        "Panic#2 Part3\n<0>x\n"
    );
    computer.run("machine-notes", &[]);
    let note = computer.text(CRASH);
    assert!(note.starts_with("Linux crashed on 2023-11-1"), "{note}");
    let file = format!("sudo less /{dir}/1700000000/002/dmesg.txt");
    assert!(note.contains(&file), "{note}");

    computer.put(
        &format!("{dir}/1700009000/001/dmesg.txt"),
        "Panic#1 Part3\n<0>x\n"
    );
    // A computer that shut down is no crash.
    computer.put(
        &format!("{dir}/1700009900/001/dmesg.txt"),
        "Shutdown#1 Part3\n<0>x\n"
    );
    computer.run("machine-notes", &[]);
    let note = computer.text(CRASH);
    assert!(note.starts_with("Linux crashed 2 times"), "{note}");
    assert!(note.contains("1700009000/001"), "{note}");

    // It is no news for ever.
    fs::remove_dir_all(computer.at(dir)).expect("remove");
    computer.run("machine-notes", &[]);
    assert!(!computer.at(CRASH).exists());
}

#[test]
fn a_network_card_without_a_driver_is_told_at_login() {
    let computer = Computer::new();
    computer.program(
        "udevadm",
        "[ $1 != info ] || printf 'ID_VENDOR_FROM_DATABASE=Example \
         Inc.\\nID_MODEL_FROM_DATABASE=Fast 1\\n'"
    );
    let pci = "sys/bus/pci/devices";
    for (slot, class) in [("a", "0x020000"), ("b", "0x030000")] {
        computer.put(&format!("{pci}/{slot}/class"), &format!("{class}\n"));
        computer.put(&format!("{pci}/{slot}/vendor"), "0x10ec\n");
        computer.put(&format!("{pci}/{slot}/device"), "0x8168\n");
    }
    computer.run("machine-notes", &[]);
    let note = computer.text(NETWORK);
    assert!(
        note.contains("Example Inc. Fast 1 (PCI 10ec:8168)"),
        "{note}"
    );
    assert_eq!(note.lines().count(), 1, "{note}");

    computer.put(&format!("{pci}/a/driver/name"), "");
    computer.run("machine-notes", &[]);
    assert!(!computer.at(NETWORK).exists());
}
