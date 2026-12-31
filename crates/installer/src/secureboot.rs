//! UEFI Secure Boot during an installation.
//!
//! With `secure_boot` in the configuration the new system gets its owner's
//! own keys, made with sbctl inside it (`sbctl create-keys`), and its boot
//! chain is signed with them: the unified kernel images, the bootloader
//! and fwupd (see [`zoi_system::secure_boot`]). When the firmware is in
//! setup mode the keys are enrolled too (`sbctl enroll-keys`, with
//! Microsoft's certificates unless turned off), so Secure Boot verifies
//! the system from the first boot. Otherwise the keys are only made: they
//! can be enrolled later, from setup mode.
//!
//! The order matters: the keys are made, everything is signed with them, the
//! bootloader is installed, and only then are the keys enrolled: firmware
//! that refuses them, or an installation that stops earlier, leaves nothing
//! that cannot start. LUKS is sealed to the TPM2 last. Enrolling keys changes
//! what PCR 7 measures from the next boot on, so a seal made now would not
//! open then: after an enrollment the seal is made at the first boot with
//! Secure Boot on ([`first_boot_tpm2_unit`]).
//!
//! On firmware whose keys stay, the system can start through shim instead
//! ([`zoi_system::shim`]): the key is given to shim with `mokutil --import`,
//! and confirmed once at the first start with a password chosen here.

use std::fmt::Write as _;
use std::path::Path;

use anyhow::Result;
use zoi_system::secure_boot::{SecureBootState, SigningKey};

use crate::config::{Bootloader, InstallConfig, SecureBootSetup};
use crate::distro::Distro;
use crate::run::Runner;

/// What the installation does about Secure Boot.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Plan {
    /// Nothing: not asked for.
    #[default]
    Off,
    /// Not possible: the machine started in BIOS mode or its firmware has
    /// no Secure Boot.
    Unsupported,
    /// Make keys and sign the boot chain; the firmware's keys are left
    /// alone (enrolled later, from setup mode).
    CreateKeys,
    /// Make keys, enroll them into the firmware (in setup mode), and sign.
    CreateAndEnroll,
    /// Make keys, sign, and start through shim, which asks for the key at the
    /// first start; the firmware's keys are left alone.
    Shim
}

impl Plan {
    /// The plan for `setup` on firmware in `state`.
    #[must_use]
    pub fn new(
        setup: Option<&SecureBootSetup>,
        state: SecureBootState
    ) -> Self {
        match (setup, state) {
            (None, _) => Self::Off,
            (Some(_), SecureBootState::Unsupported) => Self::Unsupported,
            (Some(setup), _) if setup.shim => Self::Shim,
            (Some(setup), SecureBootState::SetupMode) if setup.enroll => {
                Self::CreateAndEnroll
            }
            (Some(_), _) => Self::CreateKeys
        }
    }

    /// Whether the boot chain is signed.
    #[must_use]
    pub fn signs(self) -> bool {
        matches!(self, Self::CreateKeys | Self::CreateAndEnroll | Self::Shim)
    }

    /// Whether the TPM2 measures other keys from the next start on, so that a
    /// seal made during the installation would not open.
    #[must_use]
    pub fn changes_measurements(self) -> bool {
        matches!(self, Self::CreateAndEnroll | Self::Shim)
    }

    /// What it does, in a few words for a menu.
    #[must_use]
    pub fn summary(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Unsupported => "not supported by the firmware",
            Self::CreateKeys => "own keys, signed (enrolled later)",
            Self::CreateAndEnroll => "own keys, enrolled and signed",
            Self::Shim => "own key through shim, confirmed at the first start"
        }
    }

    /// What it does, for people.
    #[must_use]
    pub fn describe(self, state: SecureBootState) -> String {
        match self {
            Self::Off => "not set up".to_string(),
            Self::Unsupported => "not possible: the firmware has no Secure \
                                  Boot (or this machine started in BIOS mode)"
                .to_string(),
            Self::CreateAndEnroll => "new keys made and enrolled (the \
                                      firmware is in setup mode), the boot \
                                      chain signed: Secure Boot verifies the \
                                      system from the first boot"
                .to_string(),
            Self::Shim => "a new key made and the boot chain signed with it, \
                           started through shim: Secure Boot can stay on with \
                           the firmware's own keys. At the first start \
                           somebody in front of the computer confirms the key \
                           with the one-time password"
                .to_string(),
            Self::CreateKeys => format!(
                "new keys made and the boot chain signed, but not enrolled: {}",
                foreign_keys_advice(state)
            )
        }
    }
}

/// A way to set up Secure Boot, as both installers offer it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Choice {
    /// Its name.
    pub title: &'static str,
    /// What it means.
    pub description: &'static str,
    /// What it puts into the configuration.
    pub setup: Option<SecureBootSetup>
}

/// Whether starting through shim can be chosen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShimOffer {
    /// The distribution does not have it.
    Unknown,
    /// It can.
    Offered,
    /// Not with the bootloader that is chosen, for this reason.
    Refused(&'static str)
}

impl ShimOffer {
    /// Whether `config` can have it, with what `distro` packages.
    #[must_use]
    pub fn new(config: &InstallConfig, distro: &Distro) -> Self {
        if !distro.features.contains_key("shim") {
            return Self::Unknown;
        }
        config
            .bootloader
            .as_ref()
            .and_then(|boot| zoi_system::shim::why_not(loader(boot.kind)))
            .map_or(Self::Offered, Self::Refused)
    }
}

/// What the kernel pipeline calls the bootloader `kind`.
fn loader(kind: Bootloader) -> zoi_system::secure_boot::Loader {
    zoi_system::secure_boot::Loader::from_name(kind.system_lua_type())
}

/// What is wrong with `password` as the one-time password for shim's key: it
/// is typed before any keyboard layout is loaded, on a US one.
#[must_use]
pub fn mok_password_problem(password: &str) -> Option<&'static str> {
    if password.is_empty() {
        Some(
            "Secure Boot through shim needs a one-time password, to confirm \
             the key at the first start"
        )
    } else if !(8..=64).contains(&password.len())
        || !password.chars().all(|c| c.is_ascii_alphanumeric())
    {
        Some(
            "the one-time password for shim has to be 8 to 64 letters without \
             accents and digits: it is typed with a US keyboard layout"
        )
    } else {
        None
    }
}

/// What to say when asking for the one-time password.
pub const MOK_PASSWORD_HELP: &str =
    "At the first start a blue screen (MokManager) waits two minutes for you: \
     choose \"Enroll MOK\", then \"Continue\" and \"Yes\", and type this \
     password. It is used once. The keyboard has the US layout there, so 8 or \
     more digits are the safest.";

/// The ways to set up Secure Boot on firmware in `state`, with `shim` where it
/// is offered. The first is the default: a system does not need Secure Boot.
#[must_use]
pub fn choices(state: SecureBootState, shim: ShimOffer) -> Vec<Choice> {
    let setup = |enroll, microsoft| {
        Some(SecureBootSetup {
            enroll,
            microsoft,
            shim: false
        })
    };
    let mut choices = vec![Choice {
        title: "No Secure Boot",
        description: "The system is not signed.",
        setup: None
    }];
    if state == SecureBootState::SetupMode {
        choices.push(Choice {
            title: "Make keys and enroll them with Microsoft's",
            description: "Graphics cards and Windows keep starting.",
            setup: setup(true, true)
        });
        choices.push(Choice {
            title: "Make keys and enroll only them",
            description: "No Microsoft certificates.",
            setup: setup(true, false)
        });
    }
    if shim == ShimOffer::Offered && state != SecureBootState::Unsupported {
        choices.push(Choice {
            title: "Keep the firmware's keys and start through shim",
            description: "Confirm this system's key once, at the first start.",
            setup: Some(SecureBootSetup {
                shim: true,
                ..SecureBootSetup::default()
            })
        });
    }
    choices.push(Choice {
        title: "Make keys and sign the system; enroll them later",
        description: "Run sbctl enroll-keys --microsoft in the installed \
                      system.",
        setup: setup(false, true)
    });
    choices
}

/// Which of `choices` stands for `setup`: on firmware whose keys cannot be
/// changed, making keys stands for enrolling them.
#[must_use]
pub fn chosen(choices: &[Choice], setup: Option<SecureBootSetup>) -> usize {
    choices
        .iter()
        .position(|choice| choice.setup == setup)
        .or_else(|| {
            let kind = |setup: Option<SecureBootSetup>| setup.map(|s| s.shim);
            choices
                .iter()
                .position(|choice| kind(choice.setup) == kind(setup))
        })
        .unwrap_or(0)
}

/// What to know before choosing, on firmware in `state`, with `shim` offered or
/// not.
#[must_use]
pub fn advice(state: SecureBootState, shim: ShimOffer) -> String {
    let own = advice_for_own_keys(state);
    if state == SecureBootState::Unsupported {
        return own;
    }
    match shim {
        ShimOffer::Unknown => own,
        ShimOffer::Offered if state == SecureBootState::SetupMode => own,
        ShimOffer::Offered => format!(
            "The system runs without Secure Boot too. To keep it on with the \
             firmware's own keys, start through shim, a loader Microsoft \
             signed: somebody confirms this system's key once, in front of \
             the computer. {own}"
        ),
        ShimOffer::Refused(why) => format!(
            "{own} Secure Boot with the firmware's own keys needs another \
             bootloader, systemd-boot or GRUB: {why}."
        )
    }
}

/// What to know about enrolling keys into firmware in `state`.
fn advice_for_own_keys(state: SecureBootState) -> String {
    if state == SecureBootState::SetupMode {
        return "The system runs without Secure Boot too. No keys are \
                enrolled, so this machine's own can be: then only signed \
                systems start, which protects against a changed boot loader \
                or kernel. In return the kernel is locked down and \
                hibernation does not work. A TPM2 seal, if chosen, is made \
                at the first start."
            .to_string();
    }
    // The advice is written to follow a colon elsewhere.
    let mut chars = foreign_keys_advice(state).chars();
    chars.next().map_or_else(String::new, |first| {
        format!("{}{}.", first.to_uppercase(), chars.as_str())
    })
}

/// Why the keys are not enrolled on firmware in `state`, and what to do.
#[must_use]
pub fn foreign_keys_advice(state: SecureBootState) -> &'static str {
    match state {
        SecureBootState::Enabled => {
            "Secure Boot is on with keys this installer cannot sign for (the \
             manufacturer's), so the installed system will not start while it \
             is. Either turn Secure Boot off in the firmware settings, or \
             clear its keys there (setup mode), then run `sbctl enroll-keys \
             --microsoft` in the installed system and turn Secure Boot on"
        }
        SecureBootState::SetupMode => {
            "enrolling was turned off; run `sbctl enroll-keys --microsoft` in \
             the installed system while the firmware is in setup mode"
        }
        SecureBootState::Disabled | SecureBootState::Unsupported => {
            "to turn Secure Boot on, clear the firmware's keys in its settings \
             (setup mode), run `sbctl enroll-keys --microsoft` in the \
             installed system, and turn Secure Boot on"
        }
    }
}

/// The `secure_boot({...})` block of the new system's `system.lua`;
/// empty when the boot chain is not signed. With the keys enrolled
/// signing is required; otherwise it follows the firmware, also with shim,
/// which starts the system with Secure Boot on or off.
#[must_use]
pub fn system_lua_block(plan: Plan, setup: Option<&SecureBootSetup>) -> String {
    if !plan.signs() {
        return String::new();
    }
    let mut lua = String::from("secure_boot({\n");
    if plan == Plan::CreateAndEnroll {
        lua.push_str("\tenabled = true,\n");
    }
    lua.push_str("\tkeys = \"sbctl\",\n");
    if plan == Plan::Shim {
        lua.push_str("\tshim = true,\n})\n\n");
        return lua;
    }
    let microsoft = setup.is_none_or(|s| s.microsoft);
    let _ = writeln!(lua, "\tmicrosoft = {microsoft},");
    lua.push_str("})\n\n");
    lua
}

/// Runs `program` with `args` inside the new system at `target`.
fn in_target(
    runner: &mut Runner,
    zoi: &str,
    target: &Path,
    program: &str,
    args: &[&str]
) -> Result<()> {
    let target = target.to_string_lossy();
    let command = crate::run::command_line(program, args);
    runner.run(
        zoi,
        &["system", "distro", "chroot", &target, "--run", &command]
    )
}

/// Makes the new system's keys. Returns the key to sign with (paths inside
/// the system): sbctl's. [`enroll_keys`] enrolls them later.
///
/// # Errors
///
/// Returns an error if sbctl fails, or made no key.
pub fn set_up_keys(
    runner: &mut Runner,
    zoi: &str,
    target: &Path,
    plan: Plan
) -> Result<Option<SigningKey>> {
    if !plan.signs() {
        return Ok(None);
    }
    runner.stage("Setting up Secure Boot");
    let source = zoi_system::secure_boot::KeySource::Sbctl;
    if runner.dry_run()
        || zoi_system::secure_boot::find_key(target, &source).is_none()
    {
        in_target(runner, zoi, target, "sbctl", &["create-keys"])?;
    } else {
        runner.note("the new system already has sbctl keys: they are kept");
    }
    if runner.dry_run() {
        return Ok(Some(SigningKey {
            key: zoi_system::secure_boot::SBCTL_KEY.into(),
            cert: zoi_system::secure_boot::SBCTL_CERT.into()
        }));
    }
    zoi_system::secure_boot::find_key(target, &source)
        .map(Some)
        .ok_or_else(|| {
            anyhow::anyhow!(
                "sbctl made no key in {}{}",
                target.display(),
                zoi_system::secure_boot::SBCTL_KEY
            )
        })
}

/// The firmware's variables holding the keys, which `sbctl` writes. The
/// kernel protects those there already from being changed.
const KEY_VARIABLES: [&str; 3] = [
    "PK-8be4df61-93ca-11d2-aa0d-00e098032b8c",
    "KEK-8be4df61-93ca-11d2-aa0d-00e098032b8c",
    "db-d719b2cb-3d3a-4596-a3bc-dad00e67656f"
];

/// Enrolls the new system's keys into the firmware with
/// [`Plan::CreateAndEnroll`], once its signed bootloader is in place. A
/// firmware that refuses them does not stop the installation: the system
/// starts without Secure Boot, and what to do is told.
pub fn enroll_keys(
    runner: &mut Runner,
    zoi: &str,
    target: &Path,
    plan: Plan,
    setup: Option<&SecureBootSetup>
) {
    if plan != Plan::CreateAndEnroll {
        if plan.signs() {
            runner.note("the keys are not enrolled into the firmware");
        }
        return;
    }
    runner.stage("Enrolling the Secure Boot keys into the firmware");
    let mut args = vec!["enroll-keys"];
    if setup.is_none_or(|s| s.microsoft) {
        args.push("--microsoft");
    }
    for name in KEY_VARIABLES {
        let file = Path::new("/sys/firmware/efi/efivars").join(name);
        // sbctl says so itself when this was not enough.
        if !runner.dry_run() && file.exists() {
            let _ = runner.run("chattr", &["-i", &file.to_string_lossy()]);
        }
    }
    if let Err(e) = in_target(runner, zoi, target, "sbctl", &args) {
        tell_refused(runner, &e, &args, setup);
    }
}

/// How long `MokManager` waits at the first start, in seconds. It is 10 unless
/// it is told otherwise, which is over before the screen is on.
const MOK_WAIT: &str = "120";

/// Asks shim to take the new system's key at the first start, with
/// [`Plan::Shim`]. `password` confirms it there. When that fails the
/// installation goes on: the system starts with Secure Boot off, and what to
/// do is told, as is what to do at the first start.
pub fn import_into_shim(
    runner: &mut Runner,
    zoi: &str,
    target: &Path,
    plan: Plan,
    password: Option<&str>
) {
    if plan != Plan::Shim {
        return;
    }
    runner.stage("Asking shim to take the new key");
    let certificate = zoi_system::shim::CERTIFICATE;
    let command =
        crate::run::command_line("mokutil", &["--import", certificate]);
    let password = password.unwrap_or_default();
    // It asks for it twice.
    let imported = runner.run_with_secret(
        zoi,
        &[
            "system",
            "distro",
            "chroot",
            &target.to_string_lossy(),
            "--run",
            &command
        ],
        &format!("{password}\n{password}\n")
    );
    if let Err(e) = imported {
        runner.warn(&format!(
            "the key was not given to shim ({e:#}). The new system starts \
             with Secure Boot off; to turn it on, start it and {}",
            zoi_system::shim::enroll_advice()
        ));
        return;
    }
    // Only its comfort: 10 seconds are enough for who waits for it.
    if let Err(e) =
        in_target(runner, zoi, target, "mokutil", &["--timeout", MOK_WAIT])
    {
        runner.note(&format!("MokManager only waits 10 seconds: {e:#}"));
    }
    runner.warn(
        "at the first start, confirm this system's key: within two minutes, \
         press a key on the blue screen (MokManager), choose \"Enroll MOK\", \
         \"Continue\" and \"Yes\", type the one-time password and restart. \
         Until then the system does not start with Secure Boot on"
    );
}

/// Warns that the firmware did not take the keys, as `error` of `sbctl` with
/// `args` says, and tells how to enroll them later. It is shown again when the
/// installation is done.
fn tell_refused(
    runner: &mut Runner,
    error: &anyhow::Error,
    args: &[&str],
    setup: Option<&SecureBootSetup>
) {
    let mut told = format!(
        "the firmware did not take the Secure Boot keys ({error:#}). The new \
         system starts with Secure Boot off; to turn it on, clear all keys in \
         the firmware settings (setup mode) and run `sbctl {}` in it",
        args.join(" ")
    );
    if setup.is_some_and(|s| !s.microsoft) {
        told.push_str(
            ". Without Microsoft's keys, sbctl only enrolls them when it can \
             tell that no option ROM (of a graphics card, say) needs those: \
             the machine might not start any more. Unless you are sure of \
             that, run `sbctl enroll-keys --microsoft`"
        );
    }
    runner.warn(&told);
}

/// The key file sealing the LUKS volumes to the TPM2 at the first boot
/// uses, inside the new system (on its encrypted root, readable by root
/// only, and removed once used).
pub const TPM2_ENROLL_KEY: &str = "/var/lib/zoios-installer/tpm2-enroll.key";

/// The unit sealing the LUKS volumes to the TPM2 at the first boot.
pub const TPM2_ENROLL_UNIT: &str = "zoios-tpm2-enroll.service";

/// The systemd unit sealing the LUKS volumes with `uuids` (their LUKS
/// UUIDs) to the TPM2's PCR 7 at the first boot with Secure Boot on (the
/// keys enrolled during the installation are measured from then on): it
/// unlocks each with [`TPM2_ENROLL_KEY`], enrolls the TPM2, then removes
/// that key from the volume and the disk. A volume the key no longer opens
/// was done before the unit was interrupted.
#[must_use]
pub fn first_boot_tpm2_unit(uuids: &[String]) -> String {
    let mut script = String::from("set -e; ");
    for uuid in uuids {
        let device = format!("/dev/disk/by-uuid/{uuid}");
        let _ = write!(
            script,
            "test -e {device}; if cryptsetup open --test-passphrase \
             --key-file={TPM2_ENROLL_KEY} {device}; then systemd-cryptenroll \
             --unlock-key-file={TPM2_ENROLL_KEY} --wipe-slot=tpm2 \
             --tpm2-device=auto --tpm2-pcrs=7 {device}; cryptsetup \
             luksRemoveKey --batch-mode {device} {TPM2_ENROLL_KEY}; fi; "
        );
    }
    let _ = write!(script, "rm -f {TPM2_ENROLL_KEY}");
    // One string a line: a formatter that wraps them must not split a "\n".
    [
        "# zoios-installer: seal the LUKS volumes to the TPM2 at the first",
        "# boot with Secure Boot on, once the keys enrolled during the",
        "# installation are measured into PCR 7.",
        "[Unit]",
        "Description=Seal the LUKS volumes to the TPM2",
        "ConditionSecurity=uefi-secureboot",
        &format!("ConditionPathExists={TPM2_ENROLL_KEY}"),
        "After=local-fs.target",
        "",
        "[Service]",
        "Type=oneshot",
        &format!("ExecStart=/bin/sh -c '{script}'"),
        "",
        "[Install]",
        "WantedBy=multi-user.target",
        ""
    ]
    .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_secure_boot_is_the_default_everywhere() {
        use SecureBootState as S;

        for state in [S::SetupMode, S::Enabled, S::Disabled, S::Unsupported] {
            let choices = choices(state, ShimOffer::Offered);
            assert_eq!(chosen(&choices, None), 0, "{state:?}");
            assert_eq!(choices.first().map(|c| c.setup), Some(None));
            // Enrolling is offered in setup mode only.
            assert_eq!(
                choices
                    .iter()
                    .filter_map(|c| c.setup)
                    .any(|s| s.enroll && !s.shim),
                state == S::SetupMode
            );
            // A configuration that asks for keys is shown as one.
            let setup = Some(SecureBootSetup::default());
            let shown = choices.get(chosen(&choices, setup));
            assert!(
                shown.and_then(|c| c.setup).is_some_and(|shown| !shown.shim),
                "{state:?}"
            );
        }
        assert_eq!(
            choices(S::SetupMode, ShimOffer::Unknown)
                .get(1)
                .and_then(|choice| choice.setup),
            Some(SecureBootSetup::default())
        );
        let told = advice(S::SetupMode, ShimOffer::Unknown);
        for part in ["only signed", "locked down", "hibernation"] {
            assert!(told.contains(part), "{told}");
        }
    }

    #[test]
    fn shim_is_offered_where_it_starts_the_loader() {
        use SecureBootState as S;

        let distro = Distro::example();
        let mut config = InstallConfig::defaults(&distro);
        let mut offer = |kind| {
            config.bootloader = Some(crate::config::BootloaderConfig {
                kind,
                removable: false,
                timeout: None,
                uki: false
            });
            ShimOffer::new(&config, &distro)
        };
        assert_eq!(offer(Bootloader::SystemdBoot), ShimOffer::Offered);
        assert_eq!(offer(Bootloader::Grub), ShimOffer::Offered);
        let limine = offer(Bootloader::Limine);
        let has = |state, offer| {
            choices(state, offer)
                .iter()
                .any(|c| c.setup.is_some_and(|s| s.shim))
        };
        assert!(has(S::Enabled, ShimOffer::Offered));
        assert!(has(S::Disabled, ShimOffer::Offered));
        assert!(!has(S::Unsupported, ShimOffer::Offered));
        assert!(!has(S::Enabled, limine));
        assert!(!has(S::Enabled, ShimOffer::Unknown));
        let told = advice(S::Enabled, limine);
        assert!(told.contains("cannot start Limine"), "{told}");
        let setup = SecureBootSetup {
            shim: true,
            ..SecureBootSetup::default()
        };
        assert_eq!(Plan::new(Some(&setup), S::SetupMode), Plan::Shim);
        assert_eq!(Plan::new(Some(&setup), S::Enabled), Plan::Shim);
        assert_eq!(Plan::new(Some(&setup), S::Unsupported), Plan::Unsupported);
        assert!(Plan::Shim.signs() && Plan::Shim.changes_measurements());
    }

    #[test]
    fn the_one_time_password_can_be_typed_on_a_us_keyboard() {
        assert_eq!(mok_password_problem("12345678"), None);
        assert_eq!(mok_password_problem("Abcdefg9"), None);
        for bad in ["", "1234567", "pass word1", "pässword1", "a-b-c-d-e"] {
            assert!(mok_password_problem(bad).is_some(), "{bad}");
        }
    }

    #[test]
    fn what_to_do_at_the_first_start_is_told_at_the_end() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut runner = Runner::new(true, Some(dir.path()));
        import_into_shim(
            &mut runner,
            "zoi",
            Path::new("/mnt"),
            Plan::Shim,
            Some("24681357")
        );
        assert!(
            runner.warnings().iter().any(|w| w.contains("Enroll MOK")),
            "{:?}",
            runner.warnings()
        );
        let log = std::fs::read_to_string(dir.path().join("install.log"))
            .expect("log");
        assert!(log.contains("mokutil --import"), "{log}");
        assert!(!log.contains("24681357"), "{log}");
    }

    #[test]
    fn keys_are_enrolled_only_in_setup_mode() {
        use SecureBootState as S;

        let setup = SecureBootSetup::default();
        let no_enroll = SecureBootSetup {
            enroll: false,
            ..setup
        };
        assert_eq!(Plan::new(None, S::SetupMode), Plan::Off);
        assert_eq!(
            Plan::new(Some(&setup), S::SetupMode),
            Plan::CreateAndEnroll
        );
        assert_eq!(Plan::new(Some(&no_enroll), S::SetupMode), Plan::CreateKeys);
        assert_eq!(Plan::new(Some(&setup), S::Enabled), Plan::CreateKeys);
        assert_eq!(Plan::new(Some(&setup), S::Disabled), Plan::CreateKeys);
        assert_eq!(Plan::new(Some(&setup), S::Unsupported), Plan::Unsupported);
        assert!(!Plan::Unsupported.signs());
        assert!(
            Plan::CreateKeys
                .describe(S::Enabled)
                .contains("turn Secure Boot off")
        );
    }

    #[test]
    fn keys_the_firmware_refuses_are_told_at_the_end() {
        let args = ["enroll-keys"];
        let error = anyhow::anyhow!("not in setup mode");
        let mut runner = Runner::silent();
        tell_refused(&mut runner, &error, &args, None);
        let own = SecureBootSetup {
            microsoft: false,
            ..SecureBootSetup::default()
        };
        tell_refused(&mut runner, &error, &args, Some(&own));
        let [usual, own] = runner.warnings() else {
            panic!("one each: {:?}", runner.warnings());
        };
        for told in [usual, own] {
            assert!(told.contains("(not in setup mode)"), "{told}");
            assert!(told.contains("Secure Boot off"), "{told}");
            assert!(told.contains("run `sbctl enroll-keys` in it"), "{told}");
        }
        assert!(!usual.contains("option ROM"), "{usual}");
        assert!(own.contains("option ROM"), "{own}");
    }

    #[test]
    fn the_system_lua_block_requires_signing_once_enrolled() {
        let enrolled = system_lua_block(Plan::CreateAndEnroll, None);
        assert!(enrolled.contains("enabled = true"), "{enrolled}");
        assert!(enrolled.contains("microsoft = true"), "{enrolled}");
        let setup = SecureBootSetup {
            microsoft: false,
            ..SecureBootSetup::default()
        };
        let later = system_lua_block(Plan::CreateKeys, Some(&setup));
        assert!(!later.contains("enabled"), "{later}");
        assert!(later.contains("microsoft = false"), "{later}");
        assert_eq!(
            system_lua_block(Plan::Shim, Some(&setup)),
            "secure_boot({\n\tkeys = \"sbctl\",\n\tshim = true,\n})\n\n"
        );
        assert_eq!(system_lua_block(Plan::Off, None), "");
    }

    #[test]
    fn the_first_boot_seal_removes_its_key() {
        let unit =
            first_boot_tpm2_unit(&["1111".to_string(), "2222".to_string()]);
        // Interrupted after the first volume, it goes on with the second.
        for uuid in ["1111", "2222"] {
            let check = format!(
                "if cryptsetup open --test-passphrase \
                 --key-file={TPM2_ENROLL_KEY} /dev/disk/by-uuid/{uuid}; then"
            );
            assert!(unit.contains(&check), "{check}\n{unit}");
        }
        assert!(unit.contains("ConditionSecurity=uefi-secureboot"), "{unit}");
        assert!(
            unit.contains(
                "--tpm2-device=auto --tpm2-pcrs=7 /dev/disk/by-uuid/1111"
            ),
            "{unit}"
        );
        assert!(unit.contains("luksRemoveKey --batch-mode"), "{unit}");
        assert!(unit.contains(&format!("rm -f {TPM2_ENROLL_KEY}")), "{unit}");
        // Each setting is on a line of its own.
        assert!(!unit.contains('\\'), "{unit}");
        for line in [
            "ConditionSecurity=uefi-secureboot",
            &format!("ConditionPathExists={TPM2_ENROLL_KEY}"),
            "[Service]",
            "Type=oneshot",
            "[Install]"
        ] {
            assert!(unit.lines().any(|l| l == line), "{line}\n{unit}");
        }
    }
}
