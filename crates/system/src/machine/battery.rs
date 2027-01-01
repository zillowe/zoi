//! A battery that is not charged all the way, and lives longer:
//! `machine({ charge_limit = 80 })`.

use std::fs;
use std::path::{Path, PathBuf};

use super::works;

/// The rule that sets the limit when a battery is there, or says something:
/// some drivers add the attribute later, and some batteries can be changed.
pub(super) const FILE: &str = "/etc/udev/rules.d/90-zoi-battery.rules";

/// The attribute of a battery that holds the limit, in percent.
const LIMIT: &str = "charge_control_end_threshold";

/// Where the kernel lists batteries.
pub const BATTERIES: &str = "/sys/class/power_supply";

/// The rule for a limit of `percent`. It only writes another value, as some
/// computers keep the limit in a memory that wears out.
pub(super) fn rule(percent: u8) -> String {
    format!(
        "# Written by Zoi from machine({{ charge_limit = {percent} }}) in \
         system.lua.\nACTION!=\"remove\", SUBSYSTEM==\"power_supply\", \
         ATTR{{type}}==\"Battery\", TEST==\"{LIMIT}\", \
         ATTR{{{LIMIT}}}!=\"{percent}\", ATTR{{{LIMIT}}}=\"{percent}\"\n"
    )
}

/// The batteries under `dir` ([`BATTERIES`]) whose charging can be limited:
/// the file with the limit of each.
fn limits(dir: &Path) -> Vec<PathBuf> {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|battery| {
            fs::read_to_string(battery.join("type"))
                .is_ok_and(|kind| kind.trim() == "Battery")
        })
        .map(|battery| battery.join(LIMIT))
        .filter(|limit| limit.exists())
        .collect()
}

/// Whether the charging of a battery under `dir` ([`BATTERIES`]) can be
/// limited.
#[must_use]
pub fn can_limit(dir: &Path) -> bool {
    !limits(dir).is_empty()
}

/// Sets the limit of the running system's batteries, or with no rule `there`
/// any more has them charged all the way again. Returns what to tell.
pub(super) fn reload(there: bool) -> Option<String> {
    let limits = limits(Path::new(BATTERIES));
    let read = works("udevadm", &["control", "--reload"]);
    if !there {
        let full = limits.iter().all(|limit| fs::write(limit, "100").is_ok());
        return (!full).then(|| {
            "The battery may keep its charge limit until the next start"
                .to_string()
        });
    }
    if limits.is_empty() {
        return Some(
            "machine({ charge_limit = ... }) does nothing here: this computer \
             has no battery whose charging Linux can limit"
                .to_string()
        );
    }
    let args = [
        "trigger",
        "--subsystem-match=power_supply",
        "--action=change"
    ];
    (!(read && works("udevadm", &args))).then(|| {
        "The battery's charge limit is set at the next start".to_string()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_battery_with_a_limit_can_be_limited() {
        let dir = tempfile::tempdir().expect("tempdir");
        let put = |path: &str, text: &str| {
            let path = dir.path().join(path);
            fs::create_dir_all(path.parent().expect("parent")).expect("dir");
            fs::write(path, text).expect("write");
        };
        assert!(!can_limit(&dir.path().join("none")));
        put("AC/type", "Mains\n");
        put(&format!("AC/{LIMIT}"), "100\n");
        put("BAT0/type", "Battery\n");
        assert!(!can_limit(dir.path()));
        put(&format!("BAT0/{LIMIT}"), "100\n");
        assert!(can_limit(dir.path()));
    }

    #[test]
    fn the_rule_is_one_line_for_udev() {
        let rule = rule(80);
        assert_eq!(
            rule.lines().nth(1),
            Some(
                "ACTION!=\"remove\", SUBSYSTEM==\"power_supply\", \
                 ATTR{type}==\"Battery\", \
                 TEST==\"charge_control_end_threshold\", \
                 ATTR{charge_control_end_threshold}!=\"80\", \
                 ATTR{charge_control_end_threshold}=\"80\""
            )
        );
        assert_eq!(rule.lines().count(), 2);
    }
}
