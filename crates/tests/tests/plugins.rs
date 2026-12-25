//! Integration tests for Zoi plugin management and verification.

use std::fs;

use sha2::Digest;
use tempfile::tempdir;
use zoi::pkg::plugin;

mod common;

#[test]
fn test_plugin_on_project_install_hook() {
    let _ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("Failed to create temp dir");
    let root = tmp.path().to_path_buf();
    common::TestContextGuard::set_sysroot(root.clone());

    let pm =
        plugin::PluginManager::new().expect("Failed to create PluginManager");

    pm.lua
        .load(
            r"
        zoi.on_project_install(function()
            return true
        end)
    "
        )
        .exec()
        .expect("Failed to load lua");

    let handled = pm.trigger_project_install_hook().expect("Hook failed");
    assert!(handled, "Hook should have returned true");
}

/// Plugins only see a project the user approved: the `zoi.lua` of any other
/// is not run.
#[test]
fn test_plugins_do_not_run_unapproved_projects() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("Failed to create temp dir");
    let root = tmp.path().canonicalize().expect("canonical temp dir");
    ctx.set_env_var("HOME", root.join("home"));
    fs::write(root.join("zoi.lua"), "project({ name = 'mine' })")
        .expect("zoi.lua");
    ctx.set_current_dir(&root);
    let sees_project = || {
        let plugins = plugin::PluginManager::new().expect("PluginManager");
        plugins
            .lua
            .load("return zoi.project ~= nil and zoi.project.name == 'mine'")
            .eval::<bool>()
            .expect("lua")
    };

    assert!(!sees_project());
    zoi::project::trust::approve(&root).expect("approve");
    assert!(sees_project());
}

#[test]
fn test_plugin_fs_symlink_api() {
    let tmp = tempdir().expect("Failed to create temp dir");
    let root = tmp.path().to_path_buf();

    let target = root.join("target.txt");
    let link = root.join("link.txt");
    fs::write(&target, "hello").expect("unwrap failed");

    let pm = plugin::PluginManager::new().expect("unwrap failed");
    let script = format!(
        r#"return zoi.fs.symlink("{}", "{}", false)"#,
        target.to_str().expect("unwrap failed").replace('\\', "/"),
        link.to_str().expect("unwrap failed").replace('\\', "/")
    );

    let success: bool = pm.lua.load(&script).eval().expect("unwrap failed");
    assert!(success, "Symlink API should return true");
    assert!(link.exists(), "Link should exist");
    assert_eq!(fs::read_to_string(link).expect("unwrap failed"), "hello");
}

#[test]
fn test_plugin_archive_extract_api() {
    let tmp = tempdir().expect("Failed to create temp dir");
    let root = tmp.path().to_path_buf();

    let tar_path = root.join("test.tar.gz");
    let source_dir = root.join("src");
    fs::create_dir_all(source_dir.join("package")).expect("unwrap failed");
    fs::write(source_dir.join("package/hello.txt"), "world")
        .expect("unwrap failed");

    {
        let file = fs::File::create(&tar_path).expect("unwrap failed");
        let enc =
            flate2::write::GzEncoder::new(file, flate2::Compression::default());
        let mut tar = tar::Builder::new(enc);
        tar.append_dir_all("package", source_dir.join("package"))
            .expect("unwrap failed");
        tar.finish().expect("unwrap failed");
    }

    let pm = plugin::PluginManager::new().expect("unwrap failed");
    let dest = root.join("dest");

    let script = format!(
        r#"return zoi.archive.extract("{}", "{}", 1)"#,
        tar_path.to_str().expect("unwrap failed").replace('\\', "/"),
        dest.to_str().expect("unwrap failed").replace('\\', "/")
    );

    let success: bool = pm.lua.load(&script).eval().expect("unwrap failed");
    assert!(success, "Extract API should return true");
    assert!(
        dest.join("hello.txt").exists(),
        "hello.txt should be extracted to dest root due to strip=1"
    );
    assert_eq!(
        fs::read_to_string(dest.join("hello.txt")).expect("unwrap failed"),
        "world"
    );
}

#[test]
fn test_plugin_archive_extract_rejects_path_traversal_with_strip() {
    let tmp = tempdir().expect("Failed to create temp dir");
    let root = tmp.path().to_path_buf();

    let zip_path = root.join("evil.zip");
    {
        use std::io::Write;

        let file = fs::File::create(&zip_path).expect("unwrap failed");
        let mut zip = zip::ZipWriter::new(file);
        zip.start_file(
            "package/../../escape.txt",
            zip::write::SimpleFileOptions::default()
        )
        .expect("unwrap failed");
        zip.write_all(b"escape").expect("unwrap failed");
        zip.finish().expect("unwrap failed");
    }

    let pm = plugin::PluginManager::new().expect("unwrap failed");
    let dest = root.join("dest");
    let escaped = root.join("escape.txt");

    let script = format!(
        r#"return zoi.archive.extract("{}", "{}", 1)"#,
        zip_path.to_str().expect("unwrap failed").replace('\\', "/"),
        dest.to_str().expect("unwrap failed").replace('\\', "/")
    );

    let result: Result<bool, mlua::Error> = pm.lua.load(&script).eval();
    assert!(
        result.is_err(),
        "strip extraction should reject path traversal"
    );
    assert!(
        !escaped.exists(),
        "archive extraction should not create files outside the destination"
    );
}

#[test]
fn test_plugin_fs_copy_api() {
    let tmp = tempdir().expect("Failed to create temp dir");
    let root = tmp.path().to_path_buf();

    let src = root.join("src_dir");
    let dest = root.join("dest_dir");
    fs::create_dir_all(&src).expect("unwrap failed");
    fs::write(src.join("file.txt"), "copy-content").expect("unwrap failed");

    let pm = plugin::PluginManager::new().expect("unwrap failed");
    let script = format!(
        r#"return zoi.fs.copy("{}", "{}")"#,
        src.to_str().expect("unwrap failed").replace('\\', "/"),
        dest.to_str().expect("unwrap failed").replace('\\', "/")
    );

    let success: bool = pm.lua.load(&script).eval().expect("unwrap failed");
    assert!(success, "Copy API should return true");
    assert!(dest.join("file.txt").exists());
    assert_eq!(
        fs::read_to_string(dest.join("file.txt")).expect("unwrap failed"),
        "copy-content"
    );
}

#[test]
fn test_plugin_sh_api() {
    let tmp = tempdir().expect("Failed to create temp dir");
    let root = tmp.path().to_path_buf();
    let out_file = root.join("sh_out.txt");

    let pm = plugin::PluginManager::new().expect("unwrap failed");
    let script = format!(
        r#"return zoi.sh("echo 'sh-works' > {}")"#,
        out_file.to_str().expect("unwrap failed").replace('\\', "/")
    );

    let exit_code: i32 = pm.lua.load(&script).eval().expect("unwrap failed");
    assert_eq!(exit_code, 0, "zoi.sh should return 0 exit code");
    assert!(out_file.exists());
    assert_eq!(
        fs::read_to_string(out_file).expect("unwrap failed").trim(),
        "sh-works"
    );
}

#[test]
fn test_plugin_env_set_is_session_local() {
    let pm = plugin::PluginManager::new().expect("unwrap failed");
    let value: Option<String> = pm
        .lua
        .load(
            r#"
        zoi.env.set("ZOI_PLUGIN_TEST_ENV", "session-value")
        return zoi.env.get("ZOI_PLUGIN_TEST_ENV")
    "#
        )
        .eval()
        .expect("unwrap failed");
    assert_eq!(value.as_deref(), Some("session-value"));
}

#[test]
fn test_plugin_set_data_rejects_non_finite_number() {
    let pm = plugin::PluginManager::new().expect("unwrap failed");
    let result: Result<(), mlua::Error> =
        pm.lua.load(r#"zoi.set_data("bad", 0/0)"#).exec();
    assert!(
        result.is_err(),
        "set_data should reject non-finite numbers instead of panicking"
    );
}

#[test]
fn test_plugin_load_all_uses_deterministic_sorted_order() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("Failed to create temp dir");
    let root = tmp.path().to_path_buf();

    ctx.set_env_var("HOME", root.clone());
    ctx.set_env_var("XDG_DATA_HOME", root.join(".local/share"));

    let plugin_dir = root.join(".local/share/zoi/plugins");
    fs::create_dir_all(&plugin_dir).expect("unwrap failed");
    fs::write(
        plugin_dir.join("z-last.lua"),
        r#"
zoi.on_project_install(function()
    zoi.set_data("plugin_order_winner", "z-last")
    return true
end)
"#
    )
    .expect("unwrap failed");
    fs::write(
        plugin_dir.join("a-first.lua"),
        r#"
zoi.on_project_install(function()
    zoi.set_data("plugin_order_winner", "a-first")
    return true
end)
"#
    )
    .expect("unwrap failed");

    let mut trusted = std::collections::HashMap::new();
    for file in &["a-first.lua", "z-last.lua"] {
        let content =
            fs::read_to_string(plugin_dir.join(file)).expect("unwrap failed");
        let mut hasher = sha2::Sha256::new();
        sha2::Digest::update(&mut hasher, content.as_bytes());
        trusted.insert(file.to_string(), hex::encode(hasher.finalize()));
    }
    fs::write(
        plugin_dir.join("trusted_hashes.json"),
        serde_json::to_string(&trusted).expect("unwrap failed")
    )
    .expect("unwrap failed");

    let pm = plugin::PluginManager::new().expect("unwrap failed");
    pm.load_all(true).expect("unwrap failed");

    // Trust recorded as SHA-256 (by an earlier version) still holds, and is
    // rewritten as SHA-512.
    let upgraded: std::collections::HashMap<String, String> =
        serde_json::from_str(
            &fs::read_to_string(plugin_dir.join("trusted_hashes.json"))
                .expect("trust file")
        )
        .expect("trust json");
    for file in &["a-first.lua", "z-last.lua"] {
        let content =
            fs::read_to_string(plugin_dir.join(file)).expect("unwrap failed");
        assert_eq!(
            upgraded.get(*file).map(String::as_str),
            Some(
                zoi_core::hash::calculate_string_hash(
                    &content,
                    zoi_core::hash::HashAlgorithm::Sha512
                )
                .as_str()
            )
        );
    }

    let handled = pm.trigger_project_install_hook().expect("unwrap failed");
    assert!(
        handled,
        "the first registered plugin hook should handle the install"
    );

    let winner: Option<String> = pm
        .lua
        .load(r#"return zoi.get_data("plugin_order_winner")"#)
        .eval()
        .expect("unwrap failed");
    assert_eq!(winner.as_deref(), Some("a-first"));
}

#[test]
fn test_plugin_on_project_install_precedence() {
    let pm =
        plugin::PluginManager::new().expect("Failed to create PluginManager");

    pm.lua
        .load(
            r"
        local run_count = 0
        zoi.on_project_install(function()
            run_count = run_count + 1
            return true
        end)
        zoi.on_project_install(function()
            run_count = run_count + 1
            return true
        end)
        
        function get_count() return run_count end
    "
        )
        .exec()
        .expect("Failed to load lua");

    let handled = pm.trigger_project_install_hook().expect("Hook failed");
    assert!(handled);

    let count: i32 = pm
        .lua
        .load("return get_count()")
        .eval()
        .expect("unwrap failed");
    assert_eq!(
        count, 1,
        "Only the first hook that returns true should execute"
    );
}

#[test]
fn loading_plugins_does_not_create_the_plugin_directory() {
    // Every run looks for plugins; that used to leave an empty
    // ~/.local/share/zoi/plugins behind, including in the root of a system
    // image being built.
    let _ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("Failed to create temp dir");
    common::TestContextGuard::set_sysroot(tmp.path().to_path_buf());

    let pm = plugin::PluginManager::new().expect("PluginManager");
    pm.load_all(true).expect("load_all");

    let dir = plugin::get_plugin_dir().expect("plugin dir");
    assert!(
        dir.starts_with(tmp.path()),
        "inside the sysroot: {}",
        dir.display()
    );
    assert!(!dir.exists(), "{} should not be created", dir.display());
}

/// `zoi.json.parse` returns nil for invalid JSON and `zoi.http.download`
/// false when it cannot download, as documented, instead of raising.
#[test]
fn test_plugin_json_and_download_failures_return_documented_values() {
    let _ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("Failed to create temp dir");
    let pm =
        plugin::PluginManager::new().expect("Failed to create PluginManager");

    let parsed: mlua::Value = pm
        .lua
        .load("return zoi.json.parse('{not json')")
        .eval()
        .expect("invalid JSON must not raise");
    assert!(parsed.is_nil());

    let dest = tmp.path().join("out.bin");
    let script = format!(
        "return zoi.http.download('http://127.0.0.1:9/none', '{}')",
        dest.display()
    );
    let downloaded: bool = pm
        .lua
        .load(&script)
        .eval()
        .expect("a failed download must not raise");
    assert!(!downloaded);
    assert!(!dest.exists());
}

/// Extracts `archive` into `dest` with `zoi.archive.extract` and `strip` 1.
#[cfg(unix)]
fn extract_strip_one(
    archive: &std::path::Path,
    dest: &std::path::Path
) -> mlua::Result<bool> {
    let pm = plugin::PluginManager::new().expect("plugin manager");
    pm.lua
        .load(format!(
            "return zoi.archive.extract([[{}]], [[{}]], 1)",
            archive.display(),
            dest.display()
        ))
        .eval()
}

/// Adds a file to a tar archive.
#[cfg(unix)]
fn add_tar_file<W: std::io::Write>(
    tar: &mut tar::Builder<W>,
    path: &str,
    content: &str
) {
    let mut header = tar::Header::new_gnu();
    header.set_size(content.len() as u64);
    header.set_mode(0o644);
    header.set_cksum();
    tar.append_data(&mut header, path, content.as_bytes())
        .expect("tar entry");
}

/// With `strip`, links in an archive neither lead out of the destination
/// nor break the extraction.
#[cfg(unix)]
#[test]
fn test_plugin_archive_strip_handles_links() {
    let _ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("Failed to create temp dir");
    let outside = tmp.path().join("outside");
    fs::create_dir(&outside).expect("outside");

    let evil = tmp.path().join("evil.tar");
    let mut tar = tar::Builder::new(fs::File::create(&evil).expect("tar"));
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(tar::EntryType::Symlink);
    header.set_size(0);
    tar.append_link(&mut header, "top/l", &outside)
        .expect("link");
    add_tar_file(&mut tar, "top/l/planted", "x");
    tar.finish().expect("finish");
    let _ = extract_strip_one(&evil, &tmp.path().join("dest-evil"));
    assert!(!outside.join("planted").exists());

    let good = tmp.path().join("good.tar");
    let mut tar = tar::Builder::new(fs::File::create(&good).expect("tar"));
    add_tar_file(&mut tar, "top/deep/file", "content");
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(tar::EntryType::Link);
    header.set_size(0);
    tar.append_link(&mut header, "top/hard", "top/deep/file")
        .expect("hard link");
    tar.finish().expect("finish");
    let dest = tmp.path().join("dest-good");
    assert!(extract_strip_one(&good, &dest).expect("extract"));
    for name in ["deep/file", "hard"] {
        assert_eq!(
            fs::read_to_string(dest.join(name)).expect("read"),
            "content"
        );
    }
    assert_eq!(fs::read_dir(&dest).expect("dest").count(), 2);
}

/// Programs in a stripped `.zip` stay executable.
#[cfg(unix)]
#[test]
fn test_plugin_zip_strip_keeps_permissions() {
    use std::os::unix::fs::PermissionsExt;

    let _ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("Failed to create temp dir");
    let path = tmp.path().join("tool.zip");
    let mut zip = zip::ZipWriter::new(fs::File::create(&path).expect("zip"));
    zip.start_file(
        "top/tool",
        zip::write::SimpleFileOptions::default().unix_permissions(0o755)
    )
    .expect("entry");
    zip.finish().expect("finish");
    let dest = tmp.path().join("dest");
    extract_strip_one(&path, &dest).expect("extract");
    let mode = fs::metadata(dest.join("tool"))
        .expect("tool")
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o755);
}

/// An error page is not a result.
#[test]
fn test_plugin_http_error_status_is_nil() {
    use std::io::{Read, Write};

    let _ctx = common::TestContextGuard::acquire();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let address = listener.local_addr().expect("address");
    let server = std::thread::spawn(move || {
        for _ in 0..2 {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut request = [0u8; 2048];
            let _ = stream.read(&mut request);
            let _ = stream.write_all(
                b"HTTP/1.1 404 Not Found\r\nContent-Length: 4\r\n\
                  Connection: close\r\n\r\npage"
            );
        }
    });
    let pm = plugin::PluginManager::new().expect("plugin manager");
    let both_nil: bool = pm
        .lua
        .load(format!(
            "return zoi.http.get('http://{address}/') == nil and \
             zoi.http.post('http://{address}/', '') == nil"
        ))
        .eval()
        .expect("eval");
    server.join().expect("server");
    assert!(both_nil);
}

/// Damaged plugin data is reported, not replaced by an empty set.
#[test]
fn test_plugin_set_data_keeps_a_damaged_state_file() {
    let _ctx = common::TestContextGuard::acquire();
    let dir = plugin::get_plugin_dir().expect("plugin directory");
    fs::create_dir_all(&dir).expect("plugin directory");
    let state = dir.join("state.json");
    fs::write(&state, "{ \"a\": 1").expect("state");
    let pm = plugin::PluginManager::new().expect("plugin manager");
    pm.lua
        .load("zoi.set_data('b', 2)")
        .exec()
        .expect_err("damaged state");
    assert_eq!(fs::read_to_string(&state).expect("state"), "{ \"a\": 1");
}
