//! A system whose user is made by whoever starts it first: for a computer
//! that is sold or given away, or a disk that is copied to several.
//!
//! The desktops ask for the user themselves (Plasma Setup, GNOME's initial
//! setup). Elsewhere a script asks on the first console, before the login
//! prompt.

use std::path::Path;

use anyhow::Result;

use crate::config::InstallConfig;
use crate::distro::Distro;
use crate::run::Runner;

/// Units that ask for the first user on a system without one.
const DESKTOP_SETUPS: &[&str] = &["plasma-setup.service", "gdm.service"];

/// The unit running [`SCRIPT`].
const UNIT_NAME: &str = "zoios-first-boot.service";

/// Where [`SCRIPT`] is in the new system.
const SCRIPT_PATH: &str = "/usr/local/lib/zoios/first-boot";

/// Runs the script on the first console until there is a user.
const UNIT: &str = include_str!("../files/first-boot.service");

/// Asks for the first user.
const SCRIPT: &str = include_str!("../files/first-boot");

/// Whether the profile's desktop asks for the first user itself.
#[must_use]
pub fn desktop_asks(distro: &Distro, config: &InstallConfig) -> bool {
    distro.profile(&config.profile).is_some_and(|p| {
        p.services
            .iter()
            .any(|unit| DESKTOP_SETUPS.contains(&unit.as_str()))
    })
}

/// Prepares the new system under `target` to ask for its user, when the
/// configuration says so.
///
/// # Errors
///
/// Returns an error if a file cannot be written or the unit not be enabled.
pub fn set_up(
    runner: &mut Runner,
    distro: &Distro,
    config: &InstallConfig,
    target: &Path
) -> Result<()> {
    if !config.first_boot_user {
        return Ok(());
    }
    runner.stage("Leaving the first user to the first start");
    // Each copy of the disk makes an identity of its own. An empty file, not
    // a missing one, which would also reset which services are enabled.
    let machine_id = target.join("etc/machine-id");
    if runner.dry_run() || machine_id.exists() {
        runner.write(&machine_id, "", 0o444)?;
    }
    if desktop_asks(distro, config) {
        return Ok(());
    }
    runner.write(
        &target.join(SCRIPT_PATH.trim_start_matches('/')),
        SCRIPT,
        0o755
    )?;
    runner.write(
        &target.join("etc/systemd/system").join(UNIT_NAME),
        UNIT,
        0o644
    )?;
    runner.run(
        "systemctl",
        &[&format!("--root={}", target.display()), "enable", UNIT_NAME]
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_systems_without_a_desktop_ask_on_the_console() {
        let distro = Distro::builtin().expect("distro");
        for (profile, asks) in
            [("plasma", true), ("gnome", true), ("server", false)]
        {
            let mut config = InstallConfig::defaults(&distro);
            config.profile = profile.to_string();
            config.first_boot_user = true;
            assert_eq!(desktop_asks(&distro, &config), asks, "{profile}");

            let target = tempfile::tempdir().expect("temp dir");
            let mut runner = Runner::new(true, Some(target.path()));
            set_up(&mut runner, &distro, &config, target.path())
                .expect("set up");
            let log =
                std::fs::read_to_string(runner.log_path().expect("a log"))
                    .expect("log");
            assert!(log.contains("etc/machine-id"), "{log}");
            assert_eq!(log.contains(UNIT_NAME), !asks, "{log}");
        }
        assert!(UNIT.contains(&format!("ExecStart={SCRIPT_PATH}\n")));
    }

    /// An account whose password was never set is asked for again.
    #[cfg(target_os = "linux")]
    #[test]
    fn an_account_without_a_password_is_not_finished() {
        let start = SCRIPT.find("accounts() {").expect("the function");
        let function = SCRIPT
            .get(start..)
            .and_then(|text| text.split_inclusive("\n}\n").next())
            .expect("its end");
        let dir = tempfile::tempdir().expect("temp dir");
        let write = |name: &str, text: &str| {
            std::fs::write(dir.path().join(name), text).expect("write");
        };
        write(
            "passwd",
            "root:x:0:0::/root:/bin/bash\nalex:x:1000:1000::/home/alex:/bin/\
             bash\nsam:x:1001:1001::/home/sam:/bin/bash\nnobody:x:65534:\
             65534::/:/sbin/nologin\n"
        );
        write(
            "shadow",
            "root:!*:1::::::\nalex:!:1:0:99999:7:::\nsam:$y$j9T$abc:1:0:99999:\
             7:::\nnobody:!*:1::::::\n"
        );
        let output = std::process::Command::new("bash")
            .arg("-c")
            .arg(format!("{function}accounts passwd shadow"))
            .current_dir(dir.path())
            .output()
            .expect("bash");
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            "unfinished alex /home/alex\nready sam /home/sam\n"
        );
    }
}
