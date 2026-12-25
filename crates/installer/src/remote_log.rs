//! Sending the installation's log to another machine as it is written
//! (Anaconda's `inst.syslog`), for a machine without a screen.
//!
//! Each line goes as a syslog message (RFC 5424) over TCP, one per line, as
//! rsyslog, syslog-ng and `nc -lk` take them. It is not encrypted; the log
//! never holds the passwords the installer knows, nor the configuration's own
//! commands. A server that does not answer never holds the installation up:
//! its lines are dropped.

use std::io::Write as _;
use std::net::{TcpStream, ToSocketAddrs as _};
use std::sync::mpsc::{SyncSender, sync_channel};
use std::thread::JoinHandle;
use std::time::Duration;

/// syslog's port.
const PORT: u16 = 514;

/// How many lines wait for a slow server before they are dropped.
const WAITING: usize = 4096;

/// How long the server has to connect and to take a line.
const PATIENCE: Duration = Duration::from_secs(5);

/// Whether `server` is `host`, `host:port` or `[ipv6]:port`.
#[must_use]
pub fn valid_server(server: &str) -> bool {
    let (host, port) = split(server);
    !host.is_empty()
        && !host.starts_with('-')
        && port.is_some()
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || ".-:_".contains(c))
}

/// The host and port of `server`; no port when it is not a number.
fn split(server: &str) -> (&str, Option<u16>) {
    let port_of = |text: &str| text.parse().ok().filter(|p| *p != 0);
    if let Some(rest) = server.strip_prefix('[') {
        let (host, after) = rest.split_once(']').unwrap_or((rest, ":"));
        return match after.strip_prefix(':') {
            Some(port) => (host, port_of(port)),
            None if after.is_empty() => (host, Some(PORT)),
            None => (host, None)
        };
    }
    match server.split_once(':') {
        // An IPv6 address without brackets has several.
        Some((_, rest)) if rest.contains(':') => (server, Some(PORT)),
        Some((host, port)) => (host, port_of(port)),
        None => (server, Some(PORT))
    }
}

/// A log on another machine.
pub struct RemoteLog {
    /// The lines on their way (none once it is closing).
    lines: Option<SyncSender<String>>,
    /// The thread sending them.
    sending: Option<JoinHandle<()>>
}

impl RemoteLog {
    /// Starts sending to `server` ([`valid_server`]); the connection is made
    /// in the background.
    #[must_use]
    pub fn start(server: &str) -> Self {
        let (sender, lines) = sync_channel::<String>(WAITING);
        let (host, port) = split(server);
        let address = (host.to_string(), port.unwrap_or(PORT));
        let sending = std::thread::spawn(move || {
            let Some(mut stream) =
                address.to_socket_addrs().ok().and_then(|mut found| {
                    found.find_map(|a| {
                        TcpStream::connect_timeout(&a, PATIENCE).ok()
                    })
                })
            else {
                return;
            };
            let _ = stream.set_write_timeout(Some(PATIENCE));
            for line in lines {
                if stream.write_all(message(&line).as_bytes()).is_err() {
                    return;
                }
            }
        });
        Self {
            lines: Some(sender),
            sending: Some(sending)
        }
    }

    /// Sends `text`, a message for each of its lines.
    pub fn send(&self, text: &str) {
        if let Some(sender) = &self.lines {
            for line in text.lines() {
                let _ = sender.try_send(line.to_string());
            }
        }
    }
}

impl Drop for RemoteLog {
    /// Waits for the lines on their way.
    fn drop(&mut self) {
        self.lines = None;
        if let Some(sending) = self.sending.take() {
            let _ = sending.join();
        }
    }
}

/// `line` as a syslog message: facility user, severity informational, no
/// time or host name (the server fills them in).
fn message(line: &str) -> String {
    format!("<14>1 - - zoios-installer - - - {line}\n")
}

#[cfg(test)]
mod tests {
    use std::io::Read as _;

    use super::*;

    #[test]
    fn servers_are_a_host_and_maybe_a_port() {
        assert_eq!(split("logs.lan"), ("logs.lan", Some(514)));
        assert_eq!(split("10.0.0.2:5514"), ("10.0.0.2", Some(5514)));
        assert_eq!(split("[fd00::1]:99"), ("fd00::1", Some(99)));
        assert_eq!(split("fd00::1"), ("fd00::1", Some(514)));
        for bad in ["", "a b", "host:", "host:x", "host:0", "-x"] {
            assert!(!valid_server(bad), "{bad}");
        }
    }

    #[test]
    fn lines_arrive_as_syslog_messages() {
        let server =
            std::net::TcpListener::bind("127.0.0.1:0").expect("a free port");
        let address = server.local_addr().expect("its address").to_string();
        let log = RemoteLog::start(&address);
        log.send(":: Installing\n   a note");
        let (mut stream, _) = server.accept().expect("the installer connects");
        drop(log);
        let mut text = String::new();
        stream.read_to_string(&mut text).expect("read");
        assert_eq!(
            text,
            "<14>1 - - zoios-installer - - - :: Installing\n<14>1 - - \
             zoios-installer - - -    a note\n"
        );
    }

    #[test]
    fn a_server_that_is_not_there_is_no_problem() {
        let port = {
            let server = std::net::TcpListener::bind("127.0.0.1:0")
                .expect("a free port");
            server.local_addr().expect("its address").port()
        };
        let log = RemoteLog::start(&format!("127.0.0.1:{port}"));
        for _ in 0..10 {
            log.send("line");
        }
    }
}
