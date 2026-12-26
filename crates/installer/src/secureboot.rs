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

use std::fmt::Write as _;
use std::path::Path;

use anyhow::Result;
use zoi_system::secure_boot::{SecureBootState, SigningKey};

use crate::config::SecureBootSetup;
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
    CreateAndEnroll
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
            (Some(setup), SecureBootState::SetupMode) if setup.enroll => {
                Self::CreateAndEnroll
            }
            (Some(_), _) => Self::CreateKeys
        }
    }

    /// Whether the boot chain is signed.
    #[must_use]
    pub fn signs(self) -> bool {
        matches!(self, Self::CreateKeys | Self::CreateAndEnroll)
    }

    /// What it does, in a few words for a menu.
    #[must_use]
    pub fn summary(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Unsupported => "not supported by the firmware",
            Self::CreateKeys => "own keys, signed (enrolled later)",
            Self::CreateAndEnroll => "own keys, enrolled and signed"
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

/// The ways to set up Secure Boot on firmware in `state`. The first is the
/// default: a system does not need Secure Boot.
#[must_use]
pub fn choices(state: SecureBootState) -> Vec<Choice> {
    let setup = |enroll, microsoft| Some(SecureBootSetup { enroll, microsoft });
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
            choices
                .iter()
                .position(|choice| choice.setup.is_some() == setup.is_some())
        })
        .unwrap_or(0)
}

/// What to know before choosing, on firmware in `state`.
#[must_use]
pub fn advice(state: SecureBootState) -> String {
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
/// signing is required; otherwise it follows the firmware.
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
            let choices = choices(state);
            assert_eq!(chosen(&choices, None), 0, "{state:?}");
            assert_eq!(choices.first().map(|c| c.setup), Some(None));
            // Enrolling is offered in setup mode only.
            assert_eq!(
                choices.iter().any(|c| c.setup.is_some_and(|s| s.enroll)),
                state == S::SetupMode
            );
            // A configuration that asks for keys is shown as one.
            let setup = Some(SecureBootSetup::default());
            let shown = choices.get(chosen(&choices, setup));
            assert!(shown.is_some_and(|c| c.setup.is_some()), "{state:?}");
        }
        assert_eq!(
            choices(S::SetupMode).get(1).and_then(|choice| choice.setup),
            Some(SecureBootSetup::default())
        );
        let told = advice(S::SetupMode);
        for part in ["only signed", "locked down", "hibernation"] {
            assert!(told.contains(part), "{told}");
        }
    }

    #[test]
    fn keys_are_enrolled_only_in_setup_mode() {
        use SecureBootState as S;

        let setup = SecureBootSetup::default();
        let no_enroll = SecureBootSetup {
            enroll: false,
            microsoft: true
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
            enroll: true,
            microsoft: false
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
            enroll: true,
            microsoft: false
        };
        let later = system_lua_block(Plan::CreateKeys, Some(&setup));
        assert!(!later.contains("enabled"), "{later}");
        assert!(later.contains("microsoft = false"), "{later}");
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
