//! Telling the systemd journal what was changed, so that `journalctl` shows it
//! between what the services did at that time.
//!
//! Entries go to journald's own socket, as `sd_journal_send` sends them.
//! Without a journal nothing happens, and one that does not take an entry is
//! no reason to stop: Zoi's own history has it all.

/// The kind of all entries, as `journalctl MESSAGE_ID=...` finds them.
pub const MESSAGE_ID: &str = "5b1e60a4d1f14f0f9c5d0c3a4e8b7721";

/// The name the entries are under (`journalctl -t zoi`).
pub const IDENTIFIER: &str = "zoi";

/// The fields as journald reads them: `NAME=value`, or for a value of several
/// lines the name, its length and the value.
#[cfg(target_os = "linux")]
fn datagram(fields: &[(&str, &str)]) -> Vec<u8> {
    let mut data = Vec::new();
    for (name, value) in fields {
        data.extend_from_slice(name.as_bytes());
        if value.contains('\n') {
            data.push(b'\n');
            data.extend_from_slice(&(value.len() as u64).to_le_bytes());
        } else {
            data.push(b'=');
        }
        data.extend_from_slice(value.as_bytes());
        data.push(b'\n');
    }
    data
}

/// Adds an entry that says `message`, with `fields`. Those that are empty are
/// left out. Not while another root is worked on, nor in a test.
#[cfg(target_os = "linux")]
pub fn send(message: &str, fields: &[(&str, &str)]) {
    use std::sync::atomic::{AtomicBool, Ordering};

    /// Set once an entry was not taken: the next would have to wait too.
    static GONE: AtomicBool = AtomicBool::new(false);

    if GONE.load(Ordering::SeqCst)
        || crate::sysroot::get_sysroot().is_some()
        || std::env::var_os("ZOI_TEST").is_some()
    {
        return;
    }
    let path = std::path::Path::new("/run/systemd/journal/socket");
    if send_to(path, message, fields).is_err() {
        GONE.store(true, Ordering::SeqCst);
    }
}

/// There is no journal here.
#[cfg(not(target_os = "linux"))]
pub fn send(_message: &str, _fields: &[(&str, &str)]) {}

/// Sends the entry to the journal that listens at `socket`.
///
/// # Errors
///
/// Returns an error if it is not taken within a second.
#[cfg(target_os = "linux")]
fn send_to(
    socket: &std::path::Path,
    message: &str,
    fields: &[(&str, &str)]
) -> std::io::Result<()> {
    let mut all = vec![
        ("MESSAGE", message),
        ("PRIORITY", "6"),
        ("SYSLOG_IDENTIFIER", IDENTIFIER),
        ("MESSAGE_ID", MESSAGE_ID),
    ];
    all.extend(fields.iter().filter(|(_, value)| !value.is_empty()));
    let sender = std::os::unix::net::UnixDatagram::unbound()?;
    sender.set_write_timeout(Some(std::time::Duration::from_secs(1)))?;
    sender.send_to(&datagram(&all), socket)?;
    Ok(())
}

/// What the journal gets.
#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn an_entry_has_its_fields() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("socket");
        let journal =
            std::os::unix::net::UnixDatagram::bind(&path).expect("a socket");
        let fields = [("ZOI_ACTION", "install"), ("ZOI_USER", "")];
        send_to(&path, "Installed foo 1.0-1", &fields).expect("sent");
        let mut buffer = [0; 1024];
        let length = journal.recv(&mut buffer).expect("an entry");
        let entry = String::from_utf8_lossy(
            buffer.get(..length).expect("what was sent")
        )
        .into_owned();
        let lines: Vec<&str> = entry.lines().collect();
        assert_eq!(lines.first(), Some(&"MESSAGE=Installed foo 1.0-1"));
        assert!(lines.contains(&"SYSLOG_IDENTIFIER=zoi"));
        assert!(lines.contains(&"ZOI_ACTION=install"));
        assert!(!entry.contains("ZOI_USER"), "{entry}");
    }

    #[test]
    fn a_value_of_two_lines_is_no_second_field() {
        let mut expected = b"MESSAGE\n".to_vec();
        expected.extend([3, 0, 0, 0, 0, 0, 0, 0]);
        expected.extend(b"a\nb\n");
        assert_eq!(datagram(&[("MESSAGE", "a\nb")]), expected);
    }

    #[test]
    fn no_journal_is_an_error_at_once() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert!(send_to(&dir.path().join("none"), "a", &[]).is_err());
    }
}
