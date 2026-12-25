//! Downloads from a server that fails for a while.

use std::fs;
use std::io::{BufRead as _, BufReader, Write as _};
use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use zoi_core::download::download_file_with_progress;

mod common;

/// Serves `responses` (status line, headers and body), one per request, the
/// last one again and again. Returns the URL of a file and the number of
/// requests so far.
fn serve(responses: Vec<&'static str>) -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let address = listener.local_addr().expect("address");
    let requests = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&requests);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let reader = BufReader::new(stream.try_clone().expect("clone"));
            // Up to the empty line that ends the request.
            let _ = reader
                .lines()
                .take_while(|line| {
                    line.as_ref().is_ok_and(|line| !line.is_empty())
                })
                .count();
            let number = counter.fetch_add(1, Ordering::SeqCst);
            let response = responses.get(number).or(responses.last());
            let _ = stream
                .write_all(response.copied().unwrap_or_default().as_bytes());
        }
    });
    (format!("http://{address}/tool-1.0.0.zpa"), requests)
}

/// An answer with the whole file.
const FOUND: &str =
    "HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\ndata";

#[test]
fn a_server_that_is_busy_is_asked_again() {
    let _ctx = common::TestContextGuard::acquire();
    common::TestContextGuard::set_offline(false);
    let tmp = tempfile::tempdir().expect("tempdir");
    let dest = tmp.path().join("tool.zpa");
    let (url, requests) = serve(vec![
        "HTTP/1.1 503 Service Unavailable\r\nRetry-After: \
         0\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        FOUND,
    ]);
    download_file_with_progress(&url, &dest, None, None).expect("download");
    assert_eq!(fs::read_to_string(&dest).expect("read"), "data");
    assert_eq!(requests.load(Ordering::SeqCst), 2);
}

#[test]
fn an_answer_that_will_not_change_is_final() {
    let _ctx = common::TestContextGuard::acquire();
    common::TestContextGuard::set_offline(false);
    let tmp = tempfile::tempdir().expect("tempdir");
    let dest = tmp.path().join("tool.zpa");
    for response in [
        "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: \
         close\r\n\r\n",
        // Nobody waits an hour: a mirror may have the file.
        "HTTP/1.1 503 Service Unavailable\r\nRetry-After: \
         3600\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    ] {
        let (url, requests) = serve(vec![response, FOUND]);
        assert!(download_file_with_progress(&url, &dest, None, None).is_err());
        assert_eq!(requests.load(Ordering::SeqCst), 1);
    }
}
