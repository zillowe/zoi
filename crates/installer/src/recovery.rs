//! The recovery key of the encrypted disks (`"recovery_key": true`): a long
//! random passphrase that opens them when the usual one is forgotten or a
//! TPM2 or a security key no longer does.
//!
//! systemd makes it (`systemd-cryptenroll --recovery-key`), from letters
//! that every keyboard layout has in the same place. It is shown once, when
//! the installation is done, and is neither logged nor stored.

use anyhow::{Result, anyhow, bail};
use qrcode::{Color, EcLevel, QrCode};

use crate::disk::Layout;
use crate::run::Runner;

/// Adds one recovery key to every encrypted volume of `layout`, which
/// `passphrase` opens, and returns it. `None` when there is nothing to open
/// with it, and in a dry run.
///
/// # Errors
///
/// Returns an error if systemd-cryptenroll fails or prints no key.
pub fn enroll(
    runner: &mut Runner,
    layout: &Layout,
    passphrase: Option<&str>
) -> Result<Option<String>> {
    let mut devices = layout
        .luks
        .iter()
        .map(|v| format!("/dev/disk/by-uuid/{}", v.uuid));
    let Some(first) = devices.next() else {
        return Ok(None);
    };
    let Some(passphrase) = passphrase else {
        runner.note(
            "the encrypted volumes were opened before the installation, so \
             they get no recovery key (systemd-cryptenroll --recovery-key \
             DEVICE makes one)"
        );
        return Ok(None);
    };
    runner.stage("Making the recovery key");
    let unlock = "--unlock-key-file=/dev/stdin";
    let output = runner.run_for_secret(
        "systemd-cryptenroll",
        &[unlock, "--recovery-key", &first],
        &[],
        passphrase
    )?;
    let key = output.trim();
    if key.is_empty() && !runner.dry_run() {
        bail!("systemd-cryptenroll printed no recovery key");
    }
    // The same key for the other volumes (a RAID's): one to write down.
    for device in devices {
        runner.run_for_secret(
            "systemd-cryptenroll",
            &[unlock, "--password", &device],
            &[("NEWPASSWORD", key)],
            passphrase
        )?;
    }
    Ok((!key.is_empty()).then(|| key.to_string()))
}

/// `key` in two lines, as it is easier to write down.
#[must_use]
pub fn in_lines(key: &str) -> Vec<String> {
    let groups: Vec<&str> = key.split('-').collect();
    let half = groups.len().div_ceil(2).max(1);
    groups.chunks(half).map(|line| line.join("-")).collect()
}

/// `text` as a QR code: rows of modules, true where one is dark, with the
/// light border scanners need.
///
/// # Errors
///
/// Returns an error if `text` is too long for one.
pub fn qr(text: &str) -> Result<Vec<Vec<bool>>> {
    /// The width of the border, in modules.
    const BORDER: usize = 2;
    let code = QrCode::with_error_correction_level(text, EcLevel::L)
        .map_err(|e| anyhow!("no QR code for this text: {e}"))?;
    let width = code.width();
    let full = width + 2 * BORDER;
    let mut rows = vec![vec![false; full]; BORDER];
    for line in code.to_colors().chunks(width) {
        let mut row = vec![false; BORDER];
        row.extend(line.iter().map(|c| *c == Color::Dark));
        row.resize(full, false);
        rows.push(row);
    }
    rows.resize(full, vec![false; full]);
    Ok(rows)
}

/// A QR code's `rows` as text, two rows to a line. The blocks are the light
/// modules, for a terminal with a dark background.
#[must_use]
pub fn qr_text(rows: &[Vec<bool>]) -> String {
    let mut text = String::new();
    for pair in rows.chunks(2) {
        let empty = Vec::new();
        let top = pair.first().unwrap_or(&empty);
        let bottom = pair.get(1);
        for (x, dark) in top.iter().enumerate() {
            let below = bottom.is_none_or(|b| b.get(x) == Some(&true));
            text.push(match (dark, below) {
                (false, false) => '\u{2588}',
                (false, true) => '\u{2580}',
                (true, false) => '\u{2584}',
                (true, true) => ' '
            });
        }
        text.push('\n');
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A key as systemd prints them.
    const KEY: &str = "cbdefghi-jklnrtuv-cbdefghi-jklnrtuv-\
                       cbdefghi-jklnrtuv-cbdefghi-jklnrtuv";

    #[test]
    fn a_key_is_shown_in_two_lines() {
        let lines = in_lines(KEY);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines.join("-"), KEY);
        assert_eq!(in_lines("").len(), 1);
    }

    #[test]
    fn the_qr_code_fits_a_console_and_has_a_border() {
        let rows = qr(KEY).expect("code");
        assert!(rows.iter().all(|r| r.len() == rows.len()));
        assert!(rows.first().is_some_and(|r| !r.contains(&true)));
        assert!(rows.last().is_some_and(|r| !r.contains(&true)));
        let text = qr_text(&rows);
        // The live console has 25 lines at least.
        assert!(text.lines().count() <= 20, "{}", text.lines().count());
    }

    #[test]
    fn a_dry_run_shows_the_steps_and_makes_no_key() {
        let volume = |uuid: &str| crate::disk::LuksVolume {
            uuid: uuid.into(),
            name: "root".into()
        };
        let layout = Layout {
            luks: vec![volume("1111"), volume("2222")],
            ..Layout::default()
        };
        let dir = tempfile::tempdir().expect("dir");
        let mut runner = Runner::new(true, Some(dir.path()));
        assert_eq!(enroll(&mut runner, &layout, None).expect("none"), None);
        let key = enroll(&mut runner, &layout, Some("secret")).expect("steps");
        assert_eq!(key, None);
        let log = std::fs::read_to_string(dir.path().join("install.log"))
            .expect("log");
        assert!(
            log.contains("--recovery-key /dev/disk/by-uuid/1111"),
            "{log}"
        );
        assert!(log.contains("--password /dev/disk/by-uuid/2222"), "{log}");
        assert!(!log.contains("secret"), "{log}");
    }

    #[test]
    fn what_a_secret_command_prints_is_not_logged() {
        let dir = tempfile::tempdir().expect("dir");
        let mut runner = Runner::new(false, Some(dir.path()));
        let output = runner
            .run_for_secret(
                "sh",
                &["-c", "cat; echo $EXTRA; echo shown-on-a-terminal >&2"],
                &[("EXTRA", "from-env")],
                "from-stdin\n"
            )
            .expect("output");
        assert_eq!(output, "from-stdin\nfrom-env\n");
        let log = std::fs::read_to_string(dir.path().join("install.log"))
            .expect("log");
        for secret in ["from-stdin", "from-env\n", "shown-on-a-terminal\n"] {
            assert!(!log.contains(secret), "{log}");
        }
    }
}
