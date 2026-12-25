//! The recovery key of the encrypted disks (`"recovery_key": true`): a long
//! random passphrase that opens them when the usual one is forgotten or a
//! TPM2 or a security key no longer does.
//!
//! systemd makes it (`systemd-cryptenroll --recovery-key`), from letters
//! that every keyboard layout has in the same place. It is shown once, when
//! the installation is done, and is neither logged nor stored.
//!
//! A company can keep the keys of its computers instead
//! (`"recovery_key_certificate"`): the key is left in the new system
//! ([`ESCROW_FILE`]), encrypted for whoever has the certificate's private
//! key. And a second passphrase of one's own can open the disks too
//! (`"backup_passphrase"` in the credentials).

use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};
use openssl::cms::{CMSOptions, CmsContentInfo};
use openssl::stack::Stack;
use openssl::symm::Cipher;
use openssl::x509::X509;
use qrcode::{Color, EcLevel, QrCode};

use crate::config::{Credentials, InstallConfig};
use crate::disk::Layout;
use crate::run::Runner;

/// Where a company's recovery key is left in the new system.
pub const ESCROW_FILE: &str = "/root/recovery-key.cms";

/// The certificate in the PEM file (or at the URL) `source`.
///
/// # Errors
///
/// Returns an error if it cannot be read, or has expired.
pub fn certificate(source: &str) -> Result<X509> {
    certificate_through(source, None)
}

/// [`certificate`], a URL being fetched through the HTTP proxy `proxy` when
/// there is one.
///
/// # Errors
///
/// Returns an error if it cannot be read, is not one, or has expired.
pub fn certificate_through(source: &str, proxy: Option<&str>) -> Result<X509> {
    let text = crate::config::read_text_through(source, proxy)?;
    let certificate = X509::from_pem(text.as_bytes())
        .with_context(|| format!("{source} is not a PEM certificate"))?;
    let now = openssl::asn1::Asn1Time::days_from_now(0)?;
    if certificate.not_after() < now {
        bail!("the certificate {source} expired");
    }
    Ok(certificate)
}

/// The text `contents` encrypted for whoever has the private key of
/// `certificate`: CMS in PEM, which `openssl cms -decrypt -inform PEM -inkey
/// KEY` opens.
///
/// # Errors
///
/// Returns an error if the certificate's key cannot encrypt.
pub fn escrow(certificate: &X509, contents: &str) -> Result<String> {
    let mut recipients = Stack::new()?;
    recipients.push(certificate.clone())?;
    let sealed = CmsContentInfo::encrypt(
        &recipients,
        contents.as_bytes(),
        Cipher::aes_256_cbc(),
        CMSOptions::BINARY
    )
    .context("encrypting the recovery key for the certificate")?;
    Ok(String::from_utf8(sealed.to_pem()?)?)
}

/// The escrow file's contents: `key`, and which computer and volumes of
/// `layout` it opens.
fn escrow_contents(key: &str, hostname: &str, layout: &Layout) -> String {
    let serial = std::fs::read_to_string("/sys/class/dmi/id/product_serial")
        .unwrap_or_default();
    let volumes: Vec<&str> =
        layout.luks.iter().map(|v| v.uuid.as_str()).collect();
    let value = serde_json::json!({
        "hostname": hostname,
        "serial": serial.trim(),
        "volumes": volumes,
        "recovery_key": key
    });
    format!("{value:#}\n")
}

/// Adds what else opens the encrypted disks of `layout`, as `config` and
/// `credentials` ask: a backup passphrase and a recovery key, which
/// `certificate` encrypts into the new system at `target`. Returns the key
/// if it is to be shown.
///
/// # Errors
///
/// Returns an error if one cannot be added.
pub fn set_up(
    runner: &mut Runner,
    config: &InstallConfig,
    credentials: &Credentials,
    layout: &Layout,
    certificate: Option<&X509>,
    target: &Path
) -> Result<Option<String>> {
    let passphrase = credentials.encryption_password.as_deref();
    if let (Some(backup), Some(passphrase)) =
        (credentials.backup_passphrase.as_deref(), passphrase)
        && !layout.luks.is_empty()
    {
        runner.stage("Adding the backup passphrase");
        for volume in &layout.luks {
            add_passphrase(runner, &by_uuid(&volume.uuid), passphrase, backup)?;
        }
    }
    if !config.recovery_key && certificate.is_none() {
        return Ok(None);
    }
    let key = enroll(runner, layout, passphrase)?;
    if let (Some(certificate), Some(key)) = (certificate, &key) {
        let contents = escrow_contents(key, &config.hostname, layout);
        let path = target.join(ESCROW_FILE.trim_start_matches('/'));
        runner.write(&path, &escrow(certificate, &contents)?, 0o600)?;
        runner.note(&format!(
            "the recovery key is in {ESCROW_FILE} of the new system, \
             encrypted for the certificate's owner"
        ));
    }
    Ok(key.filter(|_| config.recovery_key))
}

/// The device of the LUKS volume `uuid`.
fn by_uuid(uuid: &str) -> String {
    format!("/dev/disk/by-uuid/{uuid}")
}

/// Makes `new` open the LUKS volume `device` too, which `passphrase` opens.
fn add_passphrase(
    runner: &mut Runner,
    device: &str,
    passphrase: &str,
    new: &str
) -> Result<()> {
    runner.run_for_secret(
        "systemd-cryptenroll",
        &["--unlock-key-file=/dev/stdin", "--password", device],
        &[("NEWPASSWORD", new)],
        passphrase
    )?;
    Ok(())
}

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
    let mut devices = layout.luks.iter().map(|v| by_uuid(&v.uuid));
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
        add_passphrase(runner, &device, passphrase, key)?;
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

    /// A certificate for `key`, valid until `days` from now.
    fn certificate_of(
        key: &openssl::pkey::PKey<openssl::pkey::Private>,
        days: u32
    ) -> X509 {
        use openssl::asn1::Asn1Time;
        let mut name = openssl::x509::X509Name::builder().expect("name");
        name.append_entry_by_text("CN", "Example keys").expect("CN");
        let name = name.build();
        let serial = openssl::bn::BigNum::from_u32(1)
            .and_then(|n| n.to_asn1_integer())
            .expect("serial");
        let mut builder = X509::builder().expect("builder");
        builder.set_version(2).expect("version");
        builder.set_serial_number(&serial).expect("serial");
        builder.set_subject_name(&name).expect("subject");
        builder.set_issuer_name(&name).expect("issuer");
        builder.set_pubkey(key).expect("key");
        let start = Asn1Time::from_unix(0).expect("start");
        let end = if days == 0 {
            Asn1Time::from_unix(86400).expect("end")
        } else {
            Asn1Time::days_from_now(days).expect("end")
        };
        builder.set_not_before(&start).expect("start");
        builder.set_not_after(&end).expect("end");
        builder
            .sign(key, openssl::hash::MessageDigest::sha256())
            .expect("sign");
        builder.build()
    }

    #[test]
    fn only_the_certificates_owner_reads_an_escrowed_key() {
        let rsa = openssl::rsa::Rsa::generate(2048).expect("rsa");
        let key = openssl::pkey::PKey::from_rsa(rsa).expect("key");
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("keys.pem");
        let pem = certificate_of(&key, 30).to_pem().expect("pem");
        std::fs::write(&path, pem).expect("write");
        let source = path.to_string_lossy();
        let owner = certificate(&source).expect("certificate");
        let layout = Layout {
            luks: vec![crate::disk::LuksVolume {
                uuid: "1111".into(),
                name: "root".into()
            }],
            ..Layout::default()
        };
        let contents = escrow_contents(KEY, "desk-7", &layout);
        let sealed = escrow(&owner, &contents).expect("sealed");
        assert!(sealed.starts_with("-----BEGIN CMS-----"), "{sealed}");
        assert!(!sealed.contains(KEY));
        let opened = CmsContentInfo::from_pem(sealed.as_bytes())
            .and_then(|c| c.decrypt(&key, &owner))
            .expect("opened");
        let opened = String::from_utf8(opened).expect("text");
        for part in [KEY, "desk-7", "1111"] {
            assert!(opened.contains(part), "{opened}");
        }
        // An expired one, and what is none.
        let pem = certificate_of(&key, 0).to_pem().expect("pem");
        std::fs::write(&path, pem).expect("write");
        assert!(certificate(&source).is_err());
        std::fs::write(&path, "no certificate").expect("write");
        assert!(certificate(&source).is_err());
    }

    #[test]
    fn a_backup_passphrase_is_added_to_every_volume() {
        let volume = |uuid: &str| crate::disk::LuksVolume {
            uuid: uuid.into(),
            name: "root".into()
        };
        let layout = Layout {
            luks: vec![volume("1111"), volume("2222")],
            ..Layout::default()
        };
        let credentials = Credentials {
            encryption_password: Some("secret".into()),
            backup_passphrase: Some("other-secret".into()),
            ..Credentials::default()
        };
        let distro = crate::distro::Distro::builtin().expect("distro");
        let config = InstallConfig::defaults(&distro);
        let dir = tempfile::tempdir().expect("dir");
        let mut runner = Runner::new(true, Some(dir.path()));
        let key = set_up(
            &mut runner,
            &config,
            &credentials,
            &layout,
            None,
            dir.path()
        )
        .expect("steps");
        assert_eq!(key, None);
        let log = std::fs::read_to_string(dir.path().join("install.log"))
            .expect("log");
        for uuid in ["1111", "2222"] {
            let step = format!("--password /dev/disk/by-uuid/{uuid}");
            assert!(log.contains(&step), "{log}");
        }
        assert!(!log.contains("secret"), "{log}");
        assert!(!log.contains("--recovery-key"), "{log}");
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
