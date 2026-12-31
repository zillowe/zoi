//! Whether what is mounted from `/etc/fstab` leaves a system that works.

use std::path::Path;

use super::{Finding, Severity, System, mount_option, param};
use crate::mount::generate_fstab;

/// The setting all of this is about.
const SETTING: &str = "filesystems";

/// An entry of an `/etc/fstab`.
struct Entry<'a> {
    /// The device.
    device: &'a str,
    /// Where it is mounted.
    target: &'a str,
    /// How.
    options: &'a str
}

impl Entry<'_> {
    /// Whether it has one of the options `names`.
    fn has(&self, names: &[&str]) -> bool {
        self.options
            .split(',')
            .any(|option| names.contains(&option))
    }
}

/// The entries of the text `fstab`.
fn entries(fstab: &str) -> Vec<Entry<'_>> {
    fstab
        .lines()
        .map(str::trim)
        .filter(|line| !line.starts_with('#'))
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let device = fields.next()?;
            let target = fields.next()?;
            Some(Entry {
                device,
                target,
                options: fields.nth(1).unwrap_or_default()
            })
        })
        .collect()
}

/// What applying the configuration breaks about what is mounted.
pub(super) fn check(system: &System) -> Vec<Finding> {
    // Without entries, /etc/fstab stays as it is.
    if system.config.filesystems.is_empty() {
        return Vec::new();
    }
    let old = system.text("etc/fstab");
    let new = generate_fstab(&system.config.filesystems);
    if old == new {
        return Vec::new();
    }
    let mut findings = Vec::new();
    if system.root == Path::new("/") {
        findings.extend(wrong_entries(&new));
    }
    let (old, new) = (entries(&old), entries(&new));
    findings.extend(dropped(system, &old, &new));
    findings.extend(read_only(system, &old, &new));
    findings.extend(no_subvolume(system, &old, &new));
    findings
}

/// What `findmnt` finds wrong with the text `fstab`.
fn wrong_entries(fstab: &str) -> Option<Finding> {
    let problems = crate::settings::verify_fstab(fstab).unwrap_or_default();
    (!problems.is_empty()).then(|| {
        Finding::new(
            SETTING,
            Severity::Breaks,
            &format!(
                "What cannot be mounted stops the start, which ends in a \
                 shell for repairs: {}.",
                problems.join("; ")
            ),
            "Correct these entries: `lsblk -f` shows the disks with their \
             types and UUIDs. One that need not be there gets the option \
             nofail."
        )
    })
}

/// What was mounted at a place that the system or its user needs is not any
/// more.
fn dropped(system: &System, old: &[Entry], new: &[Entry]) -> Vec<Finding> {
    const PLACES: &[(&str, Severity, &str)] = &[
        (
            "/usr",
            Severity::Breaks,
            "the programs of the system are there"
        ),
        (
            "/var",
            Severity::Breaks,
            "the packages that Zoi installed and the data of the services are \
             there"
        ),
        (
            "/home",
            Severity::Warning,
            "the files of the users are there, and seem to be gone"
        ),
        (
            "/boot",
            Severity::Warning,
            "the kernels and the boot menu are there, and updates no longer \
             reach them"
        ),
        (
            "/boot/efi",
            Severity::Warning,
            "the bootloader is there, and updates no longer reach it"
        ),
        (
            "/efi",
            Severity::Warning,
            "the bootloader is there, and updates no longer reach it"
        ),
        ("/.snapshots", Severity::Warning, "the snapshots are there")
    ];
    PLACES
        .iter()
        .filter_map(|(place, severity, why)| {
            let entry = old
                .iter()
                .find(|entry| entry.target == *place)
                .filter(|entry| !entry.has(&["noauto"]))?;
            let unit =
                format!("{}.mount", place.trim_matches('/').replace('/', "-"));
            let stays = new.iter().any(|entry| entry.target == *place)
                || system.keeps_unit(&unit);
            (!stays).then(|| {
                Finding::new(
                    SETTING,
                    *severity,
                    &format!(
                        "{place} is no longer mounted ({} is there now): \
                         {why}.",
                        entry.device
                    ),
                    &format!(
                        "Add the entry of {place} in /etc/fstab to \
                         filesystems({{...}})."
                    )
                )
            })
        })
        .collect()
}

/// `/` is mounted read-only at first, and only its entry makes it writable.
fn read_only(system: &System, old: &[Entry], new: &[Entry]) -> Option<Finding> {
    let has_root = |list: &[Entry]| list.iter().any(|e| e.target == "/");
    // Without one before either, something else does it.
    if !has_root(old) || has_root(new) {
        return None;
    }
    let mode = system
        .cmdline
        .split_whitespace()
        .rfind(|word| matches!(*word, "rw" | "ro"));
    // systemd mounts a root that it finds by itself writable.
    (mode != Some("rw") && param(&system.cmdline, "root").is_some()).then(
        || {
            Finding::new(
                SETTING,
                Severity::Breaks,
                "There is no entry for /, so it stays read-only after the \
                 start: no service can write anything, and nobody can log in \
                 to a desktop.",
                "Add the entry of / in /etc/fstab to filesystems({...}), or \
                 rw to kernel_params."
            )
        }
    )
}

/// An entry names a subvolume that is not there.
fn no_subvolume(system: &System, old: &[Entry], new: &[Entry]) -> Vec<Finding> {
    let Some(known) = &system.facts.subvolumes else {
        return Vec::new();
    };
    // The subvolumes are those of the filesystem / is on now.
    let Some(root) = old.iter().find(|entry| entry.target == "/") else {
        return Vec::new();
    };
    new.iter()
        .filter(|entry| entry.device == root.device && entry.target != "/")
        .filter(|entry| {
            !entry.has(&["nofail", "noauto", "x-systemd.automount"])
        })
        .filter_map(|entry| {
            let name = mount_option(entry.options, "subvol")?;
            let path = name.trim_matches('/');
            // One with an unusual character is written as a code.
            let there = path.is_empty()
                || path.contains('\\')
                || known.names.iter().any(|known| known == path);
            (!there).then(|| {
                Finding::new(
                    SETTING,
                    Severity::Breaks,
                    &format!(
                        "There is no subvolume {name} to mount at {}: the \
                         start stops there and ends in a shell for repairs.",
                        entry.target
                    ),
                    &format!(
                        "Correct subvol= (`sudo btrfs subvolume list /` lists \
                         them), or make it first with `sudo btrfs subvolume \
                         create` at the top of the filesystem. With the \
                         option nofail, the system starts without {}.",
                        entry.target
                    )
                )
            })
        })
        .collect()
}

#[cfg(all(test, unix))]
mod tests {
    use super::super::Subvolumes;
    use super::super::tests::{Machine, NOTHING, breaks, warns};

    /// The `/etc/fstab` of a computer.
    const FSTAB: &str = "# comment\nUUID=a1 / btrfs subvol=@ 0 1\nUUID=a1 \
                         /home btrfs subvol=@home 0 2\nUUID=a1 /var btrfs \
                         subvol=@var 0 2\nUUID=c3 /mnt ext4 defaults 0 2\n";

    /// A `filesystems` block with these mount points and options, all of the
    /// device of `/`.
    fn filesystems(list: &[(&str, &str)]) -> String {
        let entries: Vec<String> = list
            .iter()
            .map(|(mount, options)| {
                format!(
                    "{{ device = \"UUID=a1\", mount = \"{mount}\", type = \
                     \"btrfs\", options = \"{options}\" }}"
                )
            })
            .collect();
        format!("filesystems({{ {} }})", entries.join(", "))
    }

    #[test]
    fn what_is_needed_stays_mounted() {
        let machine = Machine::new("root=UUID=a1");
        let kernel = "system({ kernel_params = \"root=UUID=a1\" })\n";
        machine.put("etc/fstab", FSTAB);
        assert_eq!(machine.check(kernel), NOTHING);
        let check = |list: &[(&str, &str)]| {
            machine.check(&format!("{kernel}{}", filesystems(list)))
        };
        let (root, home) = (("/", "subvol=@"), ("/home", "subvol=@home"));
        let var = ("/var", "subvol=@var");
        assert_eq!(check(&[root, home, var]), NOTHING);
        assert_eq!(check(&[root, home]), breaks("filesystems"));
        assert_eq!(check(&[root, var]), warns("filesystems"));
        assert_eq!(check(&[home, var]), breaks("filesystems"));
        let writable = "system({ kernel_params = \"root=UUID=a1 rw\" })\n";
        assert_eq!(
            machine.check(&format!("{writable}{}", filesystems(&[home, var]))),
            NOTHING
        );
        machine.unit("home.mount", false);
        assert_eq!(check(&[root, var]), NOTHING);
    }

    #[test]
    fn the_subvolumes_are_there() {
        let mut machine = Machine::new("");
        machine.put("etc/fstab", FSTAB);
        let lua = |options: &str| {
            filesystems(&[
                ("/", "subvol=@"),
                ("/home", "subvol=/@home"),
                ("/var", "subvol=@var"),
                ("/srv", options)
            ])
        };
        assert_eq!(machine.check(&lua("subvol=@srv")), NOTHING, "not known");
        machine.facts.subvolumes = Some(Subvolumes {
            names: ["@", "@home", "@var"].map(str::to_string).to_vec(),
            top_is_default: true
        });
        assert_eq!(
            machine.check(&lua("compress=zstd,subvol=@srv")),
            breaks("filesystems")
        );
        assert_eq!(machine.check(&lua("nofail,subvol=@srv")), NOTHING);
        assert_eq!(machine.check(&lua("subvol=@var")), NOTHING);
    }
}
