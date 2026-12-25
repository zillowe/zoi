//! Security regression tests for registry synchronization.
//!
//! Registry handles come from remote `repo.yaml` files and project
//! configuration and are used as path components, so they must be validated.

use std::io::{Read, Write};
use std::net::TcpListener;

use zoi_core::utils::validate_registry_handle;

mod common;

#[test]
fn registry_handles_are_validated() {
    for ok in ["zoidberg", "my-registry", "reg_1.0", "A.b-C_d", "a.zoi"] {
        assert!(validate_registry_handle(ok).is_ok(), "{ok} should pass");
    }
    let long = "a".repeat(200);
    for bad in [
        "",
        ".",
        "..",
        "../evil",
        "a/b",
        "a\\b",
        "/abs",
        "with space",
        "semi;colon",
        "nul\0",
        // What a sync takes for leftovers of an earlier one.
        ".zoi-zrepo1",
        "tools.zoi-git",
        "tools.zoi-old",
        "tools.ZOI-old",
        long.as_str()
    ] {
        assert!(
            validate_registry_handle(bad).is_err(),
            "{bad:?} should be rejected"
        );
    }
}

/// What Zoi makes of a registry whose `repo.yaml`, served once, is `body`.
fn resolve_served(
    body: &'static str
) -> anyhow::Result<zoi_core::types::Registry> {
    let mut ctx = common::TestContextGuard::acquire();
    ctx.set_env_var("NO_PROXY", "127.0.0.1,localhost");
    ctx.set_env_var("no_proxy", "127.0.0.1,localhost");
    common::TestContextGuard::set_offline(false);

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let server = std::thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let mut buf = [0u8; 2048];
            let _ = stream.read(&mut buf);
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: \
                 text/yaml\r\nContent-Length: {}\r\nConnection: \
                 close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
        }
    });

    let result = zoi_sync::resolve_registry_from_url(&format!(
        "http://127.0.0.1:{port}/repo.yaml"
    ));
    let _ = server.join();
    result
}

#[test]
fn registry_with_traversal_name_is_rejected_on_add() {
    for body in [
        "name: ../../evil\ndescription: x\n",
        "name: fine\nhandle: ../../evil\ndescription: x\n"
    ] {
        let err = resolve_served(body)
            .expect_err("a traversal handle must be rejected");
        assert!(
            err.to_string().contains("Invalid registry handle"),
            "unexpected error: {err}"
        );
    }
}

#[test]
fn a_registry_is_called_by_its_handle() {
    let registry =
        resolve_served("name: Zoidberg\nhandle: zoidberg\ndescription: x\n")
            .expect("a registry");
    assert_eq!(registry.handle, "zoidberg");
    assert_eq!(registry.name.as_deref(), Some("Zoidberg"));

    let registry =
        resolve_served("name: my-team\ndescription: x\n").expect("a registry");
    assert_eq!(registry.handle, "my-team");
}
