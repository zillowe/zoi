//! Reaching the new system through Tailscale, and over SSH only through it.
//!
//! The installer writes `tailscale({...})` into `system.lua` and, if there is
//! one, leaves the auth key where only root reads it. The rest is done by the
//! new system itself ([`zoi_system::tailscale`]): it joins the network at its
//! first start, and closes SSH for other networks once somebody has logged in
//! through Tailscale.

use std::path::Path;

use anyhow::{Context, Result};
use zoi_system::tailscale::{AUTH_KEY, login_server_problem};

use crate::config::{Credentials, Firewall, InstallConfig, Network};
use crate::disk::Layout;
use crate::distro::Distro;
use crate::run::Runner;

/// What it does, for who chooses it.
pub const HELP: &str = "The system joins your Tailscale network at its first \
                        start. SSH stays open for every network until \
                        somebody has logged in through Tailscale, and closes \
                        for the others then. The computer's own screen and \
                        keyboard always work.";

/// What to say when asking for the control server.
pub const SERVER_HELP: &str =
    "The address of your own control server, as \
     https://headscale.example.org. Empty for Tailscale's.";

/// What to say when asking for the auth key.
pub const KEY_HELP: &str = "An auth key joins the network without anybody's \
                            help. Make a one-off key, which works once: it is \
                            deleted from the new system after that. Empty to \
                            open a link instead, which the computer's screen \
                            shows at the first start.";

/// Whether to offer it for `config`: to a system with an SSH server, when
/// `distro` packages Tailscale and the firewall that closes SSH.
#[must_use]
pub fn offered(config: &InstallConfig, distro: &Distro) -> bool {
    config.tailscale.is_some()
        || (distro.features.contains_key("tailscale")
            && distro.features.contains_key(Firewall::Firewalld.name())
            && config.runs_ssh(distro))
}

/// What is wrong with `key` as an auth key.
#[must_use]
pub fn key_problem(key: &str) -> Option<&'static str> {
    (key.is_empty() || !key.chars().all(|c| c.is_ascii_graphic())).then_some(
        "the Tailscale auth key has to be one word, without spaces or accents"
    )
}

/// Why the system of `config` cannot be reached through Tailscale.
#[must_use]
pub fn problems(
    config: &InstallConfig,
    credentials: &Credentials,
    distro: &Distro
) -> Vec<String> {
    let Some(settings) = &config.tailscale else {
        return Vec::new();
    };
    let mut problems = Vec::new();
    if !distro.features.contains_key("tailscale") {
        problems.push(format!(
            "{} does not support Tailscale (its definition has no 'tailscale' \
             feature)",
            distro.name
        ));
    }
    if settings.ssh_only && config.firewall != Firewall::Firewalld {
        problems.push(format!(
            "SSH only through Tailscale needs firewalld, not {}",
            config.firewall.name()
        ));
    }
    if config.network == Network::None {
        problems.push(
            "Tailscale needs a network: choose how it is set up".to_string()
        );
    }
    problems.extend(settings.control_server().and_then(login_server_problem));
    problems.extend(
        credentials
            .tailscale_key
            .as_deref()
            .and_then(key_problem)
            .map(str::to_string)
    );
    problems
}

/// Leaves the auth key for the first start of the system in `target`, and has
/// what to do then told when the installation is done.
///
/// The key is in `/var/cache`, which snapshots of `/` leave out. Where that is
/// not so on btrfs, its directory becomes a subvolume.
///
/// # Errors
///
/// Returns an error if the key cannot be written.
pub fn set_up(
    runner: &mut Runner,
    config: &InstallConfig,
    credentials: &Credentials,
    layout: &Layout,
    target: &Path
) -> Result<()> {
    let Some(settings) = &config.tailscale else {
        return Ok(());
    };
    runner.stage("Preparing Tailscale");
    let mut todo = String::new();
    if let Some(key) = &credentials.tailscale_key {
        let path = target.join(AUTH_KEY.trim_start_matches('/'));
        let dir = path.parent().context("the auth key has a directory")?;
        let snapshots_have_it = layout.root_fstype == "btrfs"
            && !layout
                .filesystems
                .iter()
                .any(|fs| ["/var", "/var/cache"].contains(&fs.mount.as_str()));
        if snapshots_have_it {
            if let Some(parent) = dir.parent()
                && !runner.dry_run()
            {
                std::fs::create_dir_all(parent)?;
            }
            runner.run(
                "btrfs",
                &["subvolume", "create", &dir.to_string_lossy()]
            )?;
        } else if !runner.dry_run() {
            std::fs::create_dir_all(dir)?;
        }
        // Before the key is in it.
        #[cfg(unix)]
        if !runner.dry_run() {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(
                dir,
                std::fs::Permissions::from_mode(0o700)
            )?;
        }
        runner.write(&path, &format!("{key}\n"), 0o600)?;
    } else {
        todo.push_str(
            "at the first start, open the link on the computer's screen to \
             let it into your Tailscale network. "
        );
    }
    if settings.ssh_only {
        todo.push_str(
            "SSH stays open for every network until somebody has logged in \
             through Tailscale, and until \"key expiry\" is turned off for \
             this computer there. `sudo zoi system tailscale status` tells \
             how far it is"
        );
    }
    let todo = todo.trim().trim_end_matches('.');
    if !todo.is_empty() {
        runner.warn(todo);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use zoi_system::config::TailscaleConfig;

    use super::*;

    /// A server's configuration that uses Tailscale.
    fn server(distro: &Distro) -> InstallConfig {
        let mut config = InstallConfig::defaults(distro);
        config.choose_profile(distro, "server");
        config.tailscale = Some(TailscaleConfig {
            ssh_only: true,
            login_server: None
        });
        config
    }

    #[test]
    fn it_is_offered_to_systems_with_ssh() {
        let mut distro = Distro::example();
        let mut config = InstallConfig::defaults(&distro);
        config.choose_profile(&distro, "minimal");
        assert!(!offered(&config, &distro));
        config.services = vec!["sshd.service".to_string()];
        assert!(offered(&config, &distro));
        config.services.clear();
        config.choose_profile(&distro, "server");
        assert_eq!(config.tailscale, None, "off unless chosen");
        assert!(offered(&config, &distro));
        distro.features.remove("tailscale");
        assert!(!offered(&config, &distro));
    }

    #[test]
    fn what_cannot_work_is_told() {
        let mut distro = Distro::example();
        let mut config = server(&distro);
        let mut credentials = Credentials::default();
        let none: [String; 0] = [];
        assert_eq!(problems(&config, &credentials, &distro), none);
        credentials.tailscale_key = Some("tskey-auth-k1-abc".to_string());
        assert_eq!(problems(&config, &credentials, &distro), none);

        credentials.tailscale_key = Some("tskey auth".to_string());
        config.firewall = Firewall::Ufw;
        config.network = Network::None;
        config.tailscale = Some(TailscaleConfig {
            ssh_only: true,
            login_server: Some("headscale.example.org".to_string())
        });
        distro.features.remove("tailscale");
        let all = problems(&config, &credentials, &distro).join("\n");
        for part in [
            "'tailscale' feature",
            "firewalld, not ufw",
            "needs a network",
            "'headscale.example.org' is not",
            "one word"
        ] {
            assert!(all.contains(part), "{part}\n{all}");
        }
        assert!(!all.contains("tskey"), "{all}");
    }

    #[cfg(unix)]
    #[test]
    fn only_root_reads_the_key_and_the_log_has_none() {
        use std::os::unix::fs::PermissionsExt as _;

        let distro = Distro::example();
        let config = server(&distro);
        let credentials = Credentials {
            tailscale_key: Some("tskey-auth-secret".to_string()),
            ..Credentials::default()
        };
        let dir = tempfile::tempdir().expect("tempdir");
        let target = dir.path().join("mnt");
        let mut runner = Runner::new(false, Some(dir.path()));
        let layout = Layout {
            root_fstype: "ext4".to_string(),
            ..Layout::default()
        };
        set_up(&mut runner, &config, &credentials, &layout, &target)
            .expect("writes");
        let path = target.join(AUTH_KEY.trim_start_matches('/'));
        let text = std::fs::read_to_string(&path).expect("read");
        assert_eq!(text, "tskey-auth-secret\n");
        let mode = |path: &Path| {
            let meta = std::fs::metadata(path).expect("meta");
            meta.permissions().mode() & 0o777
        };
        assert_eq!(mode(&path), 0o600);
        assert_eq!(mode(path.parent().expect("directory")), 0o700);
        let log = std::fs::read_to_string(dir.path().join("install.log"))
            .expect("log");
        assert!(!log.contains("secret"), "{log}");
        assert!(log.contains("SSH stays open"), "{log}");
    }

    #[test]
    fn snapshots_never_have_the_key() {
        let distro = Distro::example();
        let config = server(&distro);
        let credentials = Credentials {
            tailscale_key: Some("tskey-auth-secret".to_string()),
            ..Credentials::default()
        };
        let mount = |mount: &str| crate::disk::MountedFs {
            device: "/dev/vda2".to_string(),
            mount: mount.to_string(),
            fstype: "btrfs".to_string(),
            options: String::new()
        };
        for (cache, subvolume) in [(true, false), (false, true)] {
            let mut filesystems = vec![mount("/")];
            if cache {
                filesystems.push(mount("/var/cache"));
            }
            let layout = Layout {
                filesystems,
                root_fstype: "btrfs".to_string(),
                ..Layout::default()
            };
            let dir = tempfile::tempdir().expect("tempdir");
            let mut runner = Runner::new(true, Some(dir.path()));
            set_up(
                &mut runner,
                &config,
                &credentials,
                &layout,
                Path::new("/mnt")
            )
            .expect("dry run");
            let log = std::fs::read_to_string(dir.path().join("install.log"))
                .expect("log");
            assert_eq!(log.contains("subvolume create"), subvolume, "{log}");
            assert!(!log.contains("secret"), "{log}");
        }
    }
}
