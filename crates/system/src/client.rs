use std::os::unix::net::UnixStream;

use anyhow::{Result, anyhow};

use crate::protocol::{self, Asked, Request, Response, SOCKET_PATH};

// Taken by value because the request is serialised straight onto the socket and
// there is no caller left to reuse it; borrowing would buy nothing, since
// encoding is the only use the value gets.
#[allow(clippy::needless_pass_by_value)]
/// Sends a request to the running daemon and waits for its reply.
///
/// # Errors
///
/// Returns an error if the daemon socket cannot be reached, or if the daemon
/// replies with something this version cannot decode.
pub fn send_request(request: Request) -> Result<Response> {
    let mut stream = UnixStream::connect(SOCKET_PATH).map_err(|e| {
        if e.kind() == std::io::ErrorKind::PermissionDenied {
            return anyhow!(
                "Only root can ask zoid, which this needs: run it with sudo"
            );
        }
        let advice = match e.kind() {
            std::io::ErrorKind::NotFound
            | std::io::ErrorKind::ConnectionRefused => {
                ". zoid, which carries this out, is not running: start it with \
                 'sudo zoi service enable zoid'"
            }
            _ => ""
        };
        anyhow!(
            "Failed to connect to zoid daemon at {SOCKET_PATH}: {e}{advice}"
        )
    })?;

    let asked = Asked {
        request,
        invocation: zoi_core::invocation::current()
    };
    protocol::send_message(&mut stream, &asked)?;
    let response: Response = protocol::receive_message(&mut stream)?;
    Ok(response)
}
