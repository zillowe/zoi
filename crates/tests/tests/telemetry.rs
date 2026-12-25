//! Integration tests for Zoi telemetry and usage reporting.

use tempfile::tempdir;
use zoi::pkg::{config, telemetry, types};

mod common;

#[test]
fn test_telemetry_respects_opt_in() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("Failed to create temp dir");
    let root = tmp.path().to_path_buf();

    ctx.set_env_var("HOME", root.clone());
    // Keep the test hermetic: ignore any real keys from the ambient env.
    ctx.set_env_var("POSTHOG_API_KEY", "");
    ctx.set_env_var("SENTRY_DSN", "");
    common::TestContextGuard::set_sysroot(root.clone());

    let pkg = types::Package {
        name: "test-pkg".to_string(),
        ..Default::default()
    };

    let res =
        telemetry::posthog_capture_event("test", &pkg, "1.0.0", "local", None)
            .expect("unwrap failed");
    assert!(!res, "Telemetry should return false when disabled");

    let cfg = types::Config {
        telemetry_enabled: true,
        ..Default::default()
    };
    config::write_user_config(&cfg).expect("unwrap failed");

    // A build without an API key has nowhere to send it. That is no error:
    // it would be repeated for every package installed.
    let res_enabled =
        telemetry::posthog_capture_event("test", &pkg, "1.0.0", "local", None)
            .expect("a build without a key should not error");
    assert!(!res_enabled);
    assert_eq!(
        telemetry::queue::list_queued(),
        [] as [std::path::PathBuf; 0]
    );
    assert!(!telemetry::is_configured());
}

#[test]
fn test_mini_mode_is_never_tracked() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("Failed to create temp dir");
    let root = tmp.path().to_path_buf();

    ctx.set_env_var("HOME", root.clone());
    ctx.set_env_var("POSTHOG_API_KEY", "");
    ctx.set_env_var("SENTRY_DSN", "");
    common::TestContextGuard::set_sysroot(root.clone());

    let cfg = types::Config {
        telemetry_enabled: true,
        ..Default::default()
    };
    config::write_user_config(&cfg).expect("unwrap failed");

    let pkg = types::Package {
        name: "test-pkg".to_string(),
        ..Default::default()
    };

    // `zoi-mini` is never tracked, even when the user opted-in.
    ctx.set_env_var("ZOI_MINI_MODE", "1");
    let res =
        telemetry::posthog_capture_event("test", &pkg, "1.0.0", "local", None)
            .expect("mini mode should not error");
    assert!(!res, "zoi-mini must never send telemetry");
    assert!(
        telemetry::init_sentry().is_none(),
        "zoi-mini must never initialize Sentry"
    );

    // Without the mini marker (main CLI and `zoid` alike) the normal opt-in
    // path applies.
    ctx.set_env_var("ZOI_MINI_MODE", "");
    ctx.set_env_var("POSTHOG_API_KEY", "fake-key");
    ctx.set_env_var("ZOI_TELEMETRY_NO_SPAWN", "1");
    let res =
        telemetry::posthog_capture_event("test", &pkg, "1.0.0", "local", None)
            .expect("queueing should not error");
    assert!(res, "opted-in non-mini context should queue the event");
}

#[test]
fn test_dau_ping_respects_opt_in_and_mini_mode() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("Failed to create temp dir");
    let root = tmp.path().to_path_buf();

    ctx.set_env_var("HOME", root.clone());
    ctx.set_env_var("POSTHOG_API_KEY", "");
    common::TestContextGuard::set_sysroot(root.clone());

    // Opted-out: silent false, no network.
    let res = telemetry::posthog_capture_dau_ping()
        .expect("opted-out DAU ping should not error");
    assert!(!res, "DAU ping must be silent when opted-out");

    let cfg = types::Config {
        telemetry_enabled: true,
        ..Default::default()
    };
    config::write_user_config(&cfg).expect("unwrap failed");

    // Opted-in without a key: there is nowhere to send it.
    let res = telemetry::posthog_capture_dau_ping()
        .expect("a build without a key should not error");
    assert!(!res);

    // Mini mode never tracks, even when opted-in.
    ctx.set_env_var("ZOI_MINI_MODE", "1");
    let res = telemetry::posthog_capture_dau_ping()
        .expect("mini mode should not error");
    assert!(!res, "zoi-mini must never send DAU pings");
}

/// Opts in to telemetry with `dsn` as the Sentry DSN, inside a fresh home.
fn opt_in_with_sentry_dsn(
    ctx: &mut common::TestContextGuard,
    root: &std::path::Path,
    dsn: &str
) {
    ctx.set_env_var("HOME", root);
    ctx.set_env_var("SENTRY_DSN", dsn);
    common::TestContextGuard::set_sysroot(root.to_path_buf());
    let cfg = types::Config {
        telemetry_enabled: true,
        ..Default::default()
    };
    config::write_user_config(&cfg).expect("unwrap failed");
}

/// Starts a stub Sentry server that answers `expected` envelope requests
/// with 200 and records their bodies.
fn start_stub_sentry(
    expected: usize
) -> (
    String,
    std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    std::thread::JoinHandle<()>
) {
    use std::io::{BufRead as _, Read as _, Write as _};
    use std::sync::{Arc, Mutex};

    let listener =
        std::net::TcpListener::bind("127.0.0.1:0").expect("stub bind");
    let addr = listener.local_addr().expect("stub addr");
    let bodies = Arc::new(Mutex::new(Vec::new()));
    let bodies_child = Arc::clone(&bodies);
    let handle = std::thread::spawn(move || {
        for _ in 0..expected {
            let Ok((stream, _)) = listener.accept() else {
                return;
            };
            let mut reader = std::io::BufReader::new(stream);
            let mut content_length = 0usize;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    break;
                }
                let trimmed = line.trim_end();
                if trimmed.is_empty() {
                    break;
                }
                if let Some((name, value)) = trimmed.split_once(':')
                    && name.eq_ignore_ascii_case("content-length")
                {
                    content_length = value.trim().parse().unwrap_or(0);
                }
            }
            let mut body = vec![0u8; content_length];
            reader.read_exact(&mut body).ok();
            bodies_child
                .lock()
                .expect("bodies lock")
                .push(String::from_utf8_lossy(&body).into_owned());
            let mut stream = reader.into_inner();
            let reply = "{}";
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: \
                 application/json\r\ncontent-length: {}\r\nconnection: \
                 close\r\n\r\n{reply}",
                reply.len()
            );
            stream.write_all(response.as_bytes()).ok();
        }
    });
    (format!("http://{addr}"), bodies, handle)
}

#[test]
fn test_shutdown_sentry_without_init_is_noop() {
    let _ctx = common::TestContextGuard::acquire();
    // Clear a client another test may have left running.
    telemetry::shutdown_sentry();
    // Must return false (nothing to send) without hanging or panicking.
    assert!(!telemetry::shutdown_sentry());
}

#[test]
fn test_sentry_capture_error_is_safe_without_init() {
    let _ctx = common::TestContextGuard::acquire();
    telemetry::shutdown_sentry();
    let err = anyhow::anyhow!("boom");
    telemetry::sentry_capture_error("update", err.as_ref());
    assert!(
        !telemetry::shutdown_sentry(),
        "nothing may have been started"
    );
}

#[test]
fn test_init_sentry_rejects_an_invalid_dsn() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("Failed to create temp dir");
    opt_in_with_sentry_dsn(&mut ctx, tmp.path(), "not-a-dsn");
    assert!(telemetry::init_sentry().is_none());
}

#[test]
fn test_sentry_sends_the_error_with_the_session() {
    // A failed command: the error event and the ended session reach Sentry
    // in one envelope when the session is closed.
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("Failed to create temp dir");
    let (url, bodies, server) = start_stub_sentry(1);
    let dsn = url.replacen("http://", "http://abc123@", 1) + "/42";
    opt_in_with_sentry_dsn(&mut ctx, tmp.path(), &dsn);

    let guard = telemetry::init_sentry().expect("Sentry should start");
    let err = anyhow::anyhow!("clone of https://me:SECRET@h.example/x?t=TOKEN")
        .context("boom");
    telemetry::sentry_capture_error("update", err.as_ref());
    assert!(
        telemetry::shutdown_sentry(),
        "the envelope must be delivered"
    );
    drop(guard);
    server.join().expect("stub server should finish");

    let bodies = bodies.lock().expect("bodies lock");
    let envelope = bodies.first().expect("one envelope");
    assert!(
        !envelope.contains("SECRET") && !envelope.contains("TOKEN"),
        "credentials must not be sent: {envelope}"
    );
    let lines: Vec<serde_json::Value> = envelope
        .lines()
        .map(|l| serde_json::from_str(l).expect("JSON line"))
        .collect();
    let event = lines.get(2).expect("event payload");
    let message = event
        .pointer("/message/formatted")
        .and_then(|v| v.as_str())
        .expect("a message");
    assert!(message.starts_with("boom"), "{message}");
    assert!(message.contains("https://h.example/x"), "{message}");
    assert_eq!(event.pointer("/tags/command"), Some(&"update".into()));
    assert!(event.get("user").is_none(), "no user data may be sent");
    let session = lines.get(4).expect("session payload");
    assert_eq!(session.get("status"), Some(&"exited".into()));
    assert_eq!(session.get("errors"), Some(&1.into()));
}

#[test]
fn test_init_sentry_with_dsn_does_not_panic() {
    // Regression test: starting Sentry with a DSN once panicked, which broke
    // every CLI invocation for opted-in users. The DSN points at a closed
    // local port, so ending the session fails fast without the network.
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("Failed to create temp dir");
    opt_in_with_sentry_dsn(
        &mut ctx,
        tmp.path(),
        "http://abc123@127.0.0.1:9/42"
    );
    let guard = telemetry::init_sentry();
    assert!(guard.is_some());
}

#[test]
fn test_crash_report_saved_locally_without_opt_in() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("Failed to create temp dir");
    let root = tmp.path().to_path_buf();

    ctx.set_env_var("HOME", root.clone());
    ctx.set_env_var("XDG_STATE_HOME", root.join(".local/state"));
    common::TestContextGuard::set_sysroot(root.clone());

    // Crash files are always allowed locally, even when opted-out.
    let path =
        telemetry::crash::write_crash_report("test panic at https://a:PW@h/x")
            .expect("crash report should be written");
    assert_eq!(path.extension().and_then(|e| e.to_str()), Some("zoicrash"));
    assert!(path.exists(), "crash file should exist on disk");

    let listed = telemetry::crash::list_crashes();
    assert!(
        listed.contains(&path),
        "written crash report should be listed"
    );

    // The envelope payload must contain the panic message.
    let contents =
        std::fs::read_to_string(&path).expect("crash file should be readable");
    assert!(
        contents.contains("test panic"),
        "envelope should embed message"
    );
    assert_eq!(contents.lines().count(), 3, "envelope should have 3 lines");
    assert!(!contents.contains("PW"), "credentials are not kept");
}

#[test]
fn test_a_crash_report_is_asked_about_once() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("Failed to create temp dir");
    ctx.set_env_var("HOME", tmp.path());
    common::TestContextGuard::set_sysroot(tmp.path().to_path_buf());

    assert_eq!(
        telemetry::crash::take_unasked(),
        [] as [std::path::PathBuf; 0]
    );
    let first = telemetry::crash::write_crash_report("first")
        .expect("crash report should be written");
    assert_eq!(
        telemetry::crash::take_unasked(),
        std::slice::from_ref(&first)
    );
    assert_eq!(
        telemetry::crash::take_unasked(),
        [] as [std::path::PathBuf; 0]
    );

    // A later one is asked about, alone; the first stays listed.
    let later = first.with_file_name("zoi-99990101T000000Z-0.zoicrash");
    std::fs::copy(&first, &later).expect("a later report");
    assert_eq!(telemetry::crash::take_unasked(), [later]);
    assert_eq!(telemetry::crash::list_crashes().len(), 2);
}

#[test]
fn test_commands_nobody_typed_start_no_session() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("Failed to create temp dir");
    telemetry::shutdown_sentry();
    opt_in_with_sentry_dsn(
        &mut ctx,
        tmp.path(),
        "http://abc123@127.0.0.1:9/42"
    );
    let guards = telemetry::init_crash_reports();
    assert!(guards.sentry_guard.is_none());
    assert!(!telemetry::sentry::is_initialized());
}

#[test]
fn test_a_broken_client_id_is_replaced() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("Failed to create temp dir");
    ctx.set_env_var("HOME", tmp.path());
    common::TestContextGuard::set_sysroot(tmp.path().to_path_buf());

    let id = telemetry::get_anonymous_id();
    assert_eq!(telemetry::get_anonymous_id(), id, "it stays the same");
    let file = zoi_core::utils::get_user_state_dir()
        .expect("state dir should resolve")
        .join("telemetry")
        .join("client_id");
    std::fs::write(&file, "").expect("the file is there");
    let new = telemetry::get_anonymous_id();
    assert_eq!(new.len(), 36, "a UUID: {new:?}");
    assert_eq!(telemetry::get_anonymous_id(), new);
}

#[test]
#[cfg(unix)]
fn test_crash_files_are_owner_only() {
    use std::os::unix::fs::PermissionsExt;
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("Failed to create temp dir");
    let root = tmp.path().to_path_buf();

    ctx.set_env_var("HOME", root.clone());
    ctx.set_env_var("XDG_STATE_HOME", root.join(".local/state"));
    common::TestContextGuard::set_sysroot(root.clone());

    let path = telemetry::crash::write_crash_report("permission check")
        .expect("crash report should be written");
    let dir = path.parent().expect("crash file should have a parent dir");
    assert_eq!(
        std::fs::metadata(dir)
            .expect("crash dir should exist")
            .permissions()
            .mode()
            & 0o777,
        0o700,
        "crash directory must be owner-only"
    );
    assert_eq!(
        std::fs::metadata(&path)
            .expect("crash file should exist")
            .permissions()
            .mode()
            & 0o777,
        0o600,
        "crash report must be owner-only"
    );
}

#[test]
fn test_crash_send_refuses_when_opted_out() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("Failed to create temp dir");
    let root = tmp.path().to_path_buf();

    ctx.set_env_var("HOME", root.clone());
    ctx.set_env_var("XDG_STATE_HOME", root.join(".local/state"));
    ctx.set_env_var("SENTRY_DSN", "");
    common::TestContextGuard::set_sysroot(root.clone());

    let path = telemetry::crash::write_crash_report("test panic for send")
        .expect("crash report should be written");

    // Default config has telemetry disabled: send must return false without
    // touching the network.
    let sent = telemetry::crash::send_crash_report(&path)
        .expect("send should not error when opted-out");
    assert!(!sent, "Crash upload must refuse while opted-out");
    assert!(path.exists(), "refused upload must keep the local file");
}

#[test]
fn test_dau_ping_throttled_to_once_per_day() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("Failed to create temp dir");
    let root = tmp.path().to_path_buf();

    ctx.set_env_var("HOME", root.clone());
    // Fake key: the throttled path must return before any delivery is
    // attempted, so no network is needed even with a key configured.
    ctx.set_env_var("POSTHOG_API_KEY", "fake-key-for-throttle-test");
    common::TestContextGuard::set_sysroot(root.clone());

    let cfg = types::Config {
        telemetry_enabled: true,
        ..Default::default()
    };
    config::write_user_config(&cfg).expect("unwrap failed");

    // Pretend a DAU ping was just sent: the next call must be a silent
    // skip, not a second upload.
    let ts_path = zoi_core::utils::get_user_state_dir()
        .expect("state dir should resolve")
        .join("telemetry")
        .join("last_dau_ts");
    std::fs::create_dir_all(ts_path.parent().expect("ts file has a parent"))
        .expect("telemetry state dir should be creatable");
    let now_ms =
        u128::from(jiff::Timestamp::now().as_millisecond().unsigned_abs());
    std::fs::write(&ts_path, now_ms.to_string())
        .expect("ts should be writable");

    let res = telemetry::posthog_capture_dau_ping()
        .expect("throttled DAU ping should not error");
    assert!(!res, "DAU ping within 24h of the last one must be skipped");
    assert!(
        telemetry::queue::list_queued().is_empty(),
        "throttled ping must not enqueue anything"
    );
}

#[test]
fn test_posthog_events_are_queued_without_network() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("Failed to create temp dir");
    let root = tmp.path().to_path_buf();

    ctx.set_env_var("HOME", root.clone());
    ctx.set_env_var("POSTHOG_API_KEY", "fake-key-for-queue-test");
    // - Never spawn the real flusher: `current_exe` here is the test binary.
    ctx.set_env_var("ZOI_TELEMETRY_NO_SPAWN", "1");
    common::TestContextGuard::set_sysroot(root.clone());

    let cfg = types::Config {
        telemetry_enabled: true,
        ..Default::default()
    };
    config::write_user_config(&cfg).expect("unwrap failed");

    let pkg = types::Package {
        name: "test-pkg".to_string(),
        ..Default::default()
    };

    // - Hot path does local I/O only: accepted even though the key is fake and
    //   no delivery is attempted.
    let queued =
        telemetry::posthog_capture_event("test", &pkg, "1.0.0", "local", None)
            .expect("queueing should not error");
    assert!(queued, "opted-in event should be accepted for delivery");

    let dau = telemetry::posthog_capture_dau_ping().expect("dau queueing");
    assert!(dau, "first DAU ping should be accepted for delivery");

    let files = telemetry::queue::list_queued();
    assert_eq!(
        files.len(),
        2,
        "both events should sit in the queue, got {files:?}"
    );

    // - Payloads survive the round trip with the fields the flusher needs.
    let mut names: Vec<String> = files
        .iter()
        .map(|p| {
            let body = std::fs::read_to_string(p).expect("queue file readable");
            let value: serde_json::Value =
                serde_json::from_str(&body).expect("valid json");
            assert!(
                value
                    .get("distinct_id")
                    .and_then(|d| d.as_str())
                    .is_some_and(|d| !d.is_empty()),
                "queued event must carry a distinct_id"
            );
            assert!(
                value.get("props").and_then(|p| p.as_object()).is_some(),
                "queued event must carry props"
            );
            assert!(
                ["uuid", "timestamp"].iter().all(|key| value
                    .get(*key)
                    .and_then(|v| v.as_str())
                    .is_some_and(|v| !v.is_empty())),
                "queued event must carry its own UUID and time"
            );
            value
                .get("event")
                .and_then(|e| e.as_str())
                .unwrap_or("")
                .to_string()
        })
        .collect();
    names.sort();
    assert_eq!(names, ["dau", "test"]);
}

/// Events queued by Zoi 1.39 have no UUID and time of their own. They get
/// both, and keep them.
#[test]
fn test_events_of_an_older_version_are_kept() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("Failed to create temp dir");
    ctx.set_env_var("HOME", tmp.path());
    let dir = zoi_core::utils::get_user_state_dir()
        .expect("state")
        .join("telemetry/queue");
    std::fs::create_dir_all(&dir).expect("queue");
    let path = dir.join("1-1-0.json");
    std::fs::write(
        &path,
        r#"{"version":1,"event":"dau","distinct_id":"c","props":{}}"#
    )
    .expect("event");
    let written = std::fs::metadata(&path)
        .and_then(|meta| meta.modified())
        .expect("time");

    let ids: Vec<String> = [(), ()]
        .into_iter()
        .map(|()| {
            let events = telemetry::queue::queued_events();
            let event = events.first().expect("the event is kept");
            assert_ne!(event.timestamp, "");
            event.uuid.clone()
        })
        .collect();
    assert!(ids.iter().all(|id| !id.is_empty()));
    assert_eq!(ids.first(), ids.get(1), "each attempt sends the same");
    let kept = std::fs::metadata(&path)
        .and_then(|meta| meta.modified())
        .expect("time");
    assert_eq!(kept, written, "it stays as old as it is");
}

/// Minimal stub `PostHog` server: accepts `expected` connections and counts
/// them. Each is answered the way the v1 capture endpoint does, marking every
/// event in the batch `ok` by its `uuid` (the client only counts an event as
/// delivered when it is listed). Panics (failing the test on join) if the
/// requests never arrive.
fn start_stub_posthog(
    expected: usize
) -> (
    String,
    std::sync::Arc<std::sync::atomic::AtomicUsize>,
    std::thread::JoinHandle<()>
) {
    use std::io::{BufRead as _, Read as _, Write as _};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let listener =
        std::net::TcpListener::bind("127.0.0.1:0").expect("stub bind");
    listener.set_nonblocking(true).expect("nonblocking");
    let addr = listener.local_addr().expect("stub addr");
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_child = Arc::clone(&hits);
    let handle = std::thread::spawn(move || {
        let deadline =
            std::time::Instant::now() + std::time::Duration::from_secs(30);
        while hits_child.load(Ordering::SeqCst) < expected {
            assert!(
                std::time::Instant::now() <= deadline,
                "stub PostHog timed out waiting for requests"
            );
            match listener.accept() {
                Ok((stream, _)) => {
                    // On macOS it does as the listener.
                    stream.set_nonblocking(false).expect("blocking");
                    let mut reader = std::io::BufReader::new(stream);
                    let mut content_length = 0usize;
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line).unwrap_or(0) == 0 {
                            break;
                        }
                        let trimmed = line.trim_end();
                        if trimmed.is_empty() {
                            break;
                        }
                        if let Some(value) = trimmed
                            .strip_prefix("Content-Length:")
                            .or_else(|| trimmed.strip_prefix("content-length:"))
                        {
                            content_length = value.trim().parse().unwrap_or(0);
                        }
                    }
                    let mut body = vec![0u8; content_length];
                    reader.read_exact(&mut body).ok();
                    let results: serde_json::Map<String, serde_json::Value> =
                        serde_json::from_slice::<serde_json::Value>(&body)
                            .ok()
                            .and_then(|request| {
                                request.get("batch")?.as_array().cloned()
                            })
                            .unwrap_or_default()
                            .iter()
                            .filter_map(|event| {
                                let uuid = event.get("uuid")?.as_str()?;
                                Some((
                                    uuid.to_string(),
                                    serde_json::json!({ "result": "ok" })
                                ))
                            })
                            .collect();
                    let reply =
                        serde_json::json!({ "results": results }).to_string();
                    let mut stream = reader.into_inner();
                    let response = format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: \
                         application/json\r\ncontent-length: \
                         {}\r\nconnection: close\r\n\r\n{reply}",
                        reply.len()
                    );
                    let ok = stream.write_all(response.as_bytes()).is_ok()
                        && stream.flush().is_ok();
                    if ok {
                        hits_child.fetch_add(1, Ordering::SeqCst);
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(_) => break
            }
        }
    });
    (format!("http://{addr}"), hits, handle)
}

#[test]
fn test_flush_delivers_queued_events() {
    use std::sync::atomic::Ordering;

    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("Failed to create temp dir");
    let root = tmp.path().to_path_buf();

    // Both events in one request.
    let (host, hits, server) = start_stub_posthog(1);

    ctx.set_env_var("HOME", root.clone());
    ctx.set_env_var("POSTHOG_API_KEY", "fake-key-for-flush-test");
    ctx.set_env_var("POSTHOG_API_HOST", host);
    ctx.set_env_var("ZOI_TELEMETRY_NO_SPAWN", "1");
    common::TestContextGuard::set_sysroot(root.clone());

    let cfg = types::Config {
        telemetry_enabled: true,
        ..Default::default()
    };
    config::write_user_config(&cfg).expect("unwrap failed");

    let pkg = types::Package {
        name: "test-pkg".to_string(),
        ..Default::default()
    };
    telemetry::posthog_capture_event("test", &pkg, "1.0.0", "local", None)
        .expect("queueing should not error");
    telemetry::posthog_capture_dau_ping().expect("dau queueing");
    assert_eq!(telemetry::queue::list_queued().len(), 2);

    // What is shown is what is sent.
    let shown: Vec<serde_json::Value> = telemetry::queue::queued_events()
        .iter()
        .map(telemetry::posthog::event_body)
        .collect();
    assert_eq!(shown.len(), 2);
    assert!(shown.iter().all(|event| {
        event.pointer("/properties/$geoip_disable") == Some(&true.into())
    }));

    let summary = telemetry::queue::flush_queue();
    assert_eq!(summary.sent, 2, "both files should deliver");
    assert_eq!(summary.failed, 0);
    assert!(
        telemetry::queue::list_queued().is_empty(),
        "delivered files must be deleted"
    );
    // The server counts a request after its answer: wait for it first.
    server.join().expect("stub server should finish");
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}

#[test]
fn test_flush_failure_keeps_files_for_retry() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("Failed to create temp dir");
    let root = tmp.path().to_path_buf();

    ctx.set_env_var("HOME", root.clone());
    ctx.set_env_var("POSTHOG_API_KEY", "fake-key-for-flush-test");
    // - Discard port: connections refuse fast, delivery fails.
    ctx.set_env_var("POSTHOG_API_HOST", "http://127.0.0.1:9");
    ctx.set_env_var("ZOI_TELEMETRY_NO_SPAWN", "1");
    common::TestContextGuard::set_sysroot(root.clone());

    let cfg = types::Config {
        telemetry_enabled: true,
        ..Default::default()
    };
    config::write_user_config(&cfg).expect("unwrap failed");

    let pkg = types::Package {
        name: "test-pkg".to_string(),
        ..Default::default()
    };
    telemetry::posthog_capture_event("test", &pkg, "1.0.0", "local", None)
        .expect("queueing should not error");

    let summary = telemetry::queue::flush_queue();
    assert_eq!(summary.sent, 0);
    assert_eq!(summary.failed, 1);
    assert_eq!(
        telemetry::queue::list_queued().len(),
        1,
        "failed file must stay queued for the next flush"
    );
}

#[test]
fn test_flush_skips_while_opted_out() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("Failed to create temp dir");
    let root = tmp.path().to_path_buf();

    ctx.set_env_var("HOME", root.clone());
    ctx.set_env_var("POSTHOG_API_KEY", "fake-key-for-flush-test");
    ctx.set_env_var("ZOI_TELEMETRY_NO_SPAWN", "1");
    common::TestContextGuard::set_sysroot(root.clone());

    let cfg = types::Config {
        telemetry_enabled: true,
        ..Default::default()
    };
    config::write_user_config(&cfg).expect("unwrap failed");

    telemetry::posthog_capture_dau_ping().expect("dau queueing");
    assert_eq!(telemetry::queue::list_queued().len(), 1);

    // - Opt out after queueing: flush must leave the file alone.
    let cfg = types::Config {
        telemetry_enabled: false,
        ..Default::default()
    };
    config::write_user_config(&cfg).expect("unwrap failed");

    let summary = telemetry::queue::flush_queue();
    assert_eq!(summary.sent, 0);
    assert_eq!(
        telemetry::queue::list_queued().len(),
        1,
        "opted-out flush must keep queued files"
    );

    telemetry::queue::clear().expect("the queue should be emptied");
    assert_eq!(
        telemetry::queue::list_queued(),
        [] as [std::path::PathBuf; 0]
    );
}

/// The administrator turned it off for everyone: each user's events go when
/// they run Zoi, but not for a project that wants none.
#[test]
fn test_events_are_forgotten_once_it_is_off() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("Failed to create temp dir");
    let root = tmp.path().to_path_buf();
    ctx.set_env_var("HOME", root.clone());
    ctx.set_env_var("SENTRY_DSN", "");
    ctx.set_env_var("POSTHOG_API_KEY", "fake-key-for-queue-test");
    ctx.set_env_var("ZOI_TELEMETRY_NO_SPAWN", "1");
    common::TestContextGuard::set_sysroot(root.join("sysroot"));

    let setting = zoi_core::config_settings::Setting::find("telemetry_enabled")
        .expect("the setting");
    let set = |system: bool, on: Option<bool>| {
        let path = zoi_core::config_settings::path(system).expect("a path");
        zoi_core::config_settings::change(
            &path,
            &[(setting, on.map(Into::into))]
        )
        .expect("written");
    };
    let queue = zoi_core::utils::get_user_state_dir()
        .expect("state")
        .join("telemetry/queue");
    std::fs::create_dir_all(&queue).expect("queue");
    let queued = || {
        std::fs::write(queue.join("1.json"), "{}").expect("an event");
        telemetry::init_telemetry(false);
        telemetry::queue::list_queued().len()
    };

    set(true, Some(true));
    assert_eq!(queued(), 1, "it is on for everyone");

    let project = root.join("project");
    std::fs::create_dir_all(project.join(".zoi")).expect("a project");
    std::fs::write(
        project.join(".zoi/config.yaml"),
        "telemetry_enabled: false\n"
    )
    .expect("a project");
    ctx.set_current_dir(&project);
    zoi_core::utils::invalidate_run_caches();
    assert_eq!(queued(), 1, "it is only off in here");

    set(true, Some(false));
    assert_eq!(queued(), 0, "it is off for everyone");
    set(false, Some(true));
    assert_eq!(queued(), 1, "but this user has it on");
    set(false, Some(false));
    assert_eq!(queued(), 0, "and now off");
}

#[test]
fn test_corrupt_queue_file_is_dropped_on_flush() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("Failed to create temp dir");
    let root = tmp.path().to_path_buf();

    let (host, _hits, server) = start_stub_posthog(1);

    ctx.set_env_var("HOME", root.clone());
    ctx.set_env_var("POSTHOG_API_KEY", "fake-key-for-flush-test");
    ctx.set_env_var("POSTHOG_API_HOST", host);
    ctx.set_env_var("ZOI_TELEMETRY_NO_SPAWN", "1");
    common::TestContextGuard::set_sysroot(root.clone());

    let cfg = types::Config {
        telemetry_enabled: true,
        ..Default::default()
    };
    config::write_user_config(&cfg).expect("unwrap failed");

    telemetry::posthog_capture_dau_ping().expect("dau queueing");
    let dir = zoi_core::utils::get_user_state_dir()
        .expect("state dir should resolve")
        .join("telemetry")
        .join("queue");
    std::fs::write(dir.join("corrupt.json"), "definitely not json{{{")
        .expect("corrupt file should be writable");

    let summary = telemetry::queue::flush_queue();
    assert_eq!(summary.sent, 1, "good file should deliver");
    assert_eq!(summary.skipped, 1, "corrupt file should be dropped");
    assert!(
        telemetry::queue::list_queued().is_empty(),
        "nothing should remain queued"
    );
    server.join().expect("stub server should finish");
}

#[test]
fn test_queue_caps_oldest_files() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("Failed to create temp dir");
    let root = tmp.path().to_path_buf();

    ctx.set_env_var("HOME", root.clone());
    ctx.set_env_var("POSTHOG_API_KEY", "fake-key-for-queue-test");
    ctx.set_env_var("ZOI_TELEMETRY_NO_SPAWN", "1");
    common::TestContextGuard::set_sysroot(root.clone());

    let cfg = types::Config {
        telemetry_enabled: true,
        ..Default::default()
    };
    config::write_user_config(&cfg).expect("unwrap failed");

    let pkg = types::Package {
        name: "test-pkg".to_string(),
        ..Default::default()
    };
    let dir = zoi_core::utils::get_user_state_dir()
        .expect("state dir should resolve")
        .join("telemetry")
        .join("queue");
    std::fs::create_dir_all(&dir).expect("queue dir should be creatable");
    for n in 0..telemetry::queue::MAX_QUEUE_FILES + 5 {
        std::fs::write(dir.join(format!("{n}.json")), "{}")
            .expect("queue file should be writable");
    }
    telemetry::posthog_capture_event("test", &pkg, "1.0.0", "local", None)
        .expect("queueing should not error");
    assert_eq!(
        telemetry::queue::list_queued().len(),
        telemetry::queue::MAX_QUEUE_FILES,
        "queue must be capped at MAX_QUEUE_FILES"
    );
}
