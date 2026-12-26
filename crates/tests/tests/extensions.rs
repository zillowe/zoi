//! Integration tests for Zoi extensions and plugin integration.

use std::fs;

use tempfile::tempdir;
use zoi::pkg::{config, extension, local, plugin, types};

mod common;

#[test]
fn test_extension_add_reverts_cleanly() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("Failed to create temp dir");
    let root = tmp.path().to_path_buf();

    ctx.set_env_var("HOME", root.clone());
    common::TestContextGuard::set_sysroot(root.clone());

    let pm = plugin::PluginManager::new().expect("unwrap failed");

    let pkg_lua_content = r#"
metadata({
    name = "test-ext",
    repo = "community",
    type = "extension",
    version = "1.0",
    description = "Test extension",
    maintainer = { name = "test", email = "test@test.com" },
    extension = {
        type = "zoi",
        changes = {
            { type = "plugin", name = "my-plugin", script = "print('hello')" },
            { type = "hook", name = "my-hook", content = "name: my-hook\ntrigger:\n  paths: ['*']\naction:\n  when: PostTransaction\n  exec: echo" }
        }
    }
})
"#;
    let pkg_lua_path = root.join("test-ext.pkg.lua");
    fs::write(&pkg_lua_path, pkg_lua_content).expect("unwrap failed");

    extension::add(
        pkg_lua_path.to_str().expect("unwrap failed"),
        true,
        Some(&pm)
    )
    .expect("unwrap failed");

    let plugin_path = zoi_core::utils::get_user_data_dir()
        .expect("unwrap failed")
        .join("plugins/my-plugin.lua");
    let hook_path = zoi_hooks::global::get_user_hooks_dir()
        .expect("unwrap failed")
        .join("my-hook.hook.yaml");

    assert!(plugin_path.exists(), "Plugin file should be created");
    assert!(hook_path.exists(), "Hook file should be created");

    extension::remove(
        pkg_lua_path.to_str().expect("unwrap failed"),
        true,
        Some(&pm)
    )
    .expect("unwrap failed");

    assert!(!plugin_path.exists(), "Plugin file should be removed");
    assert!(!hook_path.exists(), "Hook file should be removed");
}

#[test]
fn test_extension_remove_restores_previous_default_registry() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("Failed to create temp dir");
    let root = tmp.path().to_path_buf();

    ctx.set_env_var("HOME", root.clone());
    common::TestContextGuard::set_sysroot(root.clone());

    config::write_user_config(&types::Config {
        default_registry: Some(types::Registry {
            handle: String::new(),
            url: "https://example.com/original.git".to_string(),
            name: None,
            description: None,
            advisory_prefix: None,
            authorities: None,
            signing_keys: None
        }),
        ..Default::default()
    })
    .expect("unwrap failed");

    let pm = plugin::PluginManager::new().expect("unwrap failed");
    let pkg_lua_content = r#"
metadata({
    name = "registry-ext",
    repo = "community",
    type = "extension",
    version = "1.0",
    description = "Registry extension",
    maintainer = { name = "test", email = "test@test.com" },
    extension = {
        type = "zoi",
        changes = {
            { type = "registry-repo", add = "https://example.com/override.git" }
        }
    }
})
"#;
    let pkg_lua_path = root.join("registry-ext.pkg.lua");
    fs::write(&pkg_lua_path, pkg_lua_content).expect("unwrap failed");

    extension::add(
        pkg_lua_path.to_str().expect("unwrap failed"),
        true,
        Some(&pm)
    )
    .expect("unwrap failed");
    let active_registry = config::read_user_config()
        .expect("unwrap failed")
        .default_registry
        .expect("unwrap failed")
        .url;
    assert_eq!(active_registry, "https://example.com/override.git");

    extension::remove(
        pkg_lua_path.to_str().expect("unwrap failed"),
        true,
        Some(&pm)
    )
    .expect("unwrap failed");
    let restored_registry = config::read_user_config()
        .expect("unwrap failed")
        .default_registry
        .expect("unwrap failed")
        .url;
    assert_eq!(restored_registry, "https://example.com/original.git");
}

#[test]
fn test_extension_add_failure_restores_previous_default_registry() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("Failed to create temp dir");
    let root = tmp.path().to_path_buf();

    ctx.set_env_var("HOME", root.clone());
    common::TestContextGuard::set_sysroot(root.clone());
    ctx.set_current_dir(&root);

    config::write_user_config(&types::Config {
        default_registry: Some(types::Registry {
            handle: String::new(),
            url: "https://example.com/original.git".to_string(),
            name: None,
            description: None,
            advisory_prefix: None,
            authorities: None,
            signing_keys: None
        }),
        ..Default::default()
    })
    .expect("unwrap failed");

    fs::write(
        root.join("zoi.lua"),
        "project({ name = \"existing-project\" })\n"
    )
    .expect("unwrap failed");

    let pm = plugin::PluginManager::new().expect("unwrap failed");
    let pkg_lua_content = r#"
metadata({
    name = "broken-registry-ext",
    repo = "community",
    type = "extension",
    version = "1.0",
    description = "Registry extension with later failure",
    maintainer = { name = "test", email = "test@test.com" },
    extension = {
        type = "zoi",
        changes = {
            { type = "registry-repo", add = "https://example.com/override.git" },
            { type = "project", add = "project({ name = \"should-not-overwrite\" })\n" }
        }
    }
})
"#;
    let pkg_lua_path = root.join("broken-registry-ext.pkg.lua");
    fs::write(&pkg_lua_path, pkg_lua_content).expect("unwrap failed");

    let result = extension::add(
        pkg_lua_path.to_str().expect("unwrap failed"),
        true,
        Some(&pm)
    );
    assert!(
        result.is_err(),
        "extension add should fail after the registry change"
    );

    let restored_registry = config::read_user_config()
        .expect("unwrap failed")
        .default_registry
        .expect("unwrap failed")
        .url;
    assert_eq!(restored_registry, "https://example.com/original.git");
    assert!(
        local::is_package_installed(
            "broken-registry-ext",
            None,
            None,
            types::Scope::User
        )
        .expect("unwrap failed")
        .is_none(),
        "failed extension add should not leave an installed manifest behind"
    );
}

#[test]
fn test_extension_add_failure_rolls_back_created_plugin() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("Failed to create temp dir");
    let root = tmp.path().to_path_buf();

    ctx.set_env_var("HOME", root.clone());
    common::TestContextGuard::set_sysroot(root.clone());
    ctx.set_current_dir(&root);

    fs::write(
        root.join("zoi.lua"),
        "project({ name = \"existing-project\" })\n"
    )
    .expect("unwrap failed");

    let pm = plugin::PluginManager::new().expect("unwrap failed");
    let pkg_lua_content = r#"
metadata({
    name = "broken-plugin-ext",
    repo = "community",
    type = "extension",
    version = "1.0",
    description = "Extension with rollback test",
    maintainer = { name = "test", email = "test@test.com" },
    extension = {
        type = "zoi",
        changes = {
            { type = "plugin", name = "rolled-back-plugin", script = "print('hello')" },
            { type = "project", add = "project({ name = \"should-not-overwrite\" })\n" }
        }
    }
})
"#;
    let pkg_lua_path = root.join("broken-plugin-ext.pkg.lua");
    fs::write(&pkg_lua_path, pkg_lua_content).expect("unwrap failed");

    let result = extension::add(
        pkg_lua_path.to_str().expect("unwrap failed"),
        true,
        Some(&pm)
    );
    assert!(
        result.is_err(),
        "extension add should fail after creating the plugin"
    );
    assert!(
        !root.join(".zoi/plugins/rolled-back-plugin.lua").exists(),
        "failed extension add should roll back created plugin files"
    );
}

#[test]
fn test_extension_remove_project_uses_original_install_directory() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("Failed to create temp dir");
    let root = tmp.path().to_path_buf();
    let install_dir = root.join("install-dir");
    let other_dir = root.join("other-dir");

    fs::create_dir_all(&install_dir).expect("unwrap failed");
    fs::create_dir_all(&other_dir).expect("unwrap failed");

    ctx.set_env_var("HOME", root.clone());
    common::TestContextGuard::set_sysroot(root.clone());

    let pm = plugin::PluginManager::new().expect("unwrap failed");
    let pkg_lua_content = r#"
metadata({
    name = "project-ext",
    repo = "community",
    type = "extension",
    version = "1.0",
    description = "Project extension",
    maintainer = { name = "test", email = "test@test.com" },
    extension = {
        type = "zoi",
        changes = {
            { type = "project", add = "project({ name = \"generated-project\" })\n" }
        }
    }
})
"#;
    let pkg_lua_path = root.join("project-ext.pkg.lua");
    fs::write(&pkg_lua_path, pkg_lua_content).expect("unwrap failed");

    ctx.set_current_dir(&install_dir);
    extension::add(
        pkg_lua_path.to_str().expect("unwrap failed"),
        true,
        Some(&pm)
    )
    .expect("unwrap failed");
    assert!(install_dir.join("zoi.lua").exists());

    fs::write(
        other_dir.join("zoi.lua"),
        "project({ name = \"keep-me\" })\n"
    )
    .expect("unwrap failed");
    ctx.set_current_dir(&other_dir);

    extension::remove(
        pkg_lua_path.to_str().expect("unwrap failed"),
        true,
        Some(&pm)
    )
    .expect("unwrap failed");

    assert!(
        !install_dir.join("zoi.lua").exists(),
        "remove should delete the project file from the original install \
         directory"
    );
    assert!(
        other_dir.join("zoi.lua").exists(),
        "remove should not touch an unrelated zoi.lua in the current directory"
    );
}

#[test]
fn test_extension_remove_uses_installed_extension_metadata() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("Failed to create temp dir");
    let root = tmp.path().to_path_buf();

    ctx.set_env_var("HOME", root.clone());
    common::TestContextGuard::set_sysroot(root.clone());

    let pm = plugin::PluginManager::new().expect("unwrap failed");
    let pkg_lua_path = root.join("drifting-ext.pkg.lua");
    fs::write(
        &pkg_lua_path,
        r#"
metadata({
    name = "drifting-ext",
    repo = "community",
    type = "extension",
    version = "1.0",
    description = "Extension drift test",
    maintainer = { name = "test", email = "test@test.com" },
    extension = {
        type = "zoi",
        changes = {
            { type = "plugin", name = "original-plugin", script = "print('original')" }
        }
    }
})
"#,
    )
    .expect("unwrap failed");

    extension::add(
        pkg_lua_path.to_str().expect("unwrap failed"),
        true,
        Some(&pm)
    )
    .expect("unwrap failed");
    let plugin_path = zoi_core::utils::get_user_data_dir()
        .expect("unwrap failed")
        .join("plugins/original-plugin.lua");
    assert!(plugin_path.exists(), "Plugin file should be created");

    fs::write(
        &pkg_lua_path,
        r#"
metadata({
    name = "drifting-ext",
    repo = "community",
    type = "extension",
    version = "1.0",
    description = "Extension drift test",
    maintainer = { name = "test", email = "test@test.com" },
    extension = {
        type = "zoi",
        changes = {
            { type = "plugin", name = "different-plugin", script = "print('different')" }
        }
    }
})
"#,
    )
    .expect("unwrap failed");

    extension::remove(
        pkg_lua_path.to_str().expect("unwrap failed"),
        true,
        Some(&pm)
    )
    .expect("unwrap failed");
    let plugin_path = zoi_core::utils::get_user_data_dir()
        .expect("unwrap failed")
        .join("plugins/original-plugin.lua");
    assert!(
        !plugin_path.exists(),
        "remove should revert the installed extension metadata, not the \
         current source metadata"
    );
}

#[test]
fn test_extension_post_hooks_are_nonfatal() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("Failed to create temp dir");
    let root = tmp.path().to_path_buf();

    ctx.set_env_var("HOME", root.clone());
    common::TestContextGuard::set_sysroot(root.clone());

    let pm = plugin::PluginManager::new().expect("unwrap failed");
    pm.lua
        .load(
            r#"
        zoi.on_post_extension_add(function()
            error("post add failure")
        end)
        zoi.on_post_extension_remove(function()
            error("post remove failure")
        end)
    "#
        )
        .exec()
        .expect("unwrap failed");

    let pkg_lua_path = root.join("hook-ext.pkg.lua");
    fs::write(
        &pkg_lua_path,
        r#"
metadata({
    name = "hook-ext",
    repo = "community",
    type = "extension",
    version = "1.0",
    description = "Post hook test",
    maintainer = { name = "test", email = "test@test.com" },
    extension = {
        type = "zoi",
        changes = {
            { type = "plugin", name = "hook-plugin", script = "print('hook')" }
        }
    }
})
"#
    )
    .expect("unwrap failed");

    extension::add(
        pkg_lua_path.to_str().expect("unwrap failed"),
        true,
        Some(&pm)
    )
    .expect("unwrap failed");
    let plugin_path = zoi_core::utils::get_user_data_dir()
        .expect("unwrap failed")
        .join("plugins/hook-plugin.lua");
    assert!(plugin_path.exists());

    extension::remove(
        pkg_lua_path.to_str().expect("unwrap failed"),
        true,
        Some(&pm)
    )
    .expect("unwrap failed");
    let plugin_path = zoi_core::utils::get_user_data_dir()
        .expect("unwrap failed")
        .join("plugins/hook-plugin.lua");
    assert!(!plugin_path.exists());
}

/// Writes an extension recipe named `name` with the given `changes` table
/// and returns its path.
fn write_extension(
    root: &std::path::Path,
    name: &str,
    changes: &str
) -> std::path::PathBuf {
    let path = root.join(format!("{name}.pkg.lua"));
    fs::write(
        &path,
        format!(
            r#"
metadata({{
    name = "{name}",
    repo = "community",
    type = "extension",
    version = "1.0",
    description = "Test extension",
    maintainer = {{ name = "test", email = "test@test.com" }},
    extension = {{ type = "zoi", changes = {changes} }}
}})
"#
        )
    )
    .expect("extension recipe should be written");
    path
}

/// Adding an extension that is already added is refused, so the state
/// recorded by the first add (the registry it replaced) is not lost.
#[test]
fn test_extension_readd_is_refused_and_keeps_original_registry() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("Failed to create temp dir");
    let root = tmp.path().to_path_buf();
    ctx.set_env_var("HOME", root.clone());
    common::TestContextGuard::set_sysroot(root.clone());

    config::write_user_config(&types::Config {
        default_registry: Some(types::Registry {
            url: "https://example.com/original.git".to_string(),
            ..Default::default()
        }),
        ..Default::default()
    })
    .expect("user config");

    let pm = plugin::PluginManager::new().expect("unwrap failed");
    let path = write_extension(
        &root,
        "twice-ext",
        r#"{ { type = "registry-repo", add = "https://example.com/override.git" } }"#
    );
    let source = path.to_str().expect("utf-8 path");
    extension::add(source, true, Some(&pm)).expect("first add");
    let err = extension::add(source, true, Some(&pm))
        .expect_err("adding it again must be refused");
    assert!(err.to_string().contains("already added"), "{err}");

    extension::remove(source, true, Some(&pm)).expect("remove");
    let restored = config::read_user_config()
        .expect("config")
        .default_registry
        .expect("registry")
        .url;
    assert_eq!(restored, "https://example.com/original.git");
}

/// Plugin and hook names become file names: a name with a path in it is
/// refused before anything is written.
#[test]
fn test_extension_rejects_path_like_plugin_and_hook_names() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("Failed to create temp dir");
    let root = tmp.path().to_path_buf();
    ctx.set_env_var("HOME", root.clone());
    common::TestContextGuard::set_sysroot(root.clone());

    let pm = plugin::PluginManager::new().expect("unwrap failed");
    for (name, changes) in [
        (
            "escape-plugin",
            r#"{ { type = "plugin", name = "ok", script = "" }, { type = "plugin", name = "../../escaped", script = "" } }"#
        ),
        (
            "escape-hook",
            r#"{ { type = "hook", name = "a/b", content = "x" } }"#
        )
    ] {
        let path = write_extension(&root, name, changes);
        let err =
            extension::add(path.to_str().expect("utf-8 path"), true, Some(&pm))
                .expect_err("a path-like name must be refused");
        assert!(err.to_string().contains("single file name"), "{err}");
    }
    let plugins = zoi_core::utils::get_user_data_dir()
        .expect("data dir")
        .join("plugins");
    assert!(
        !plugins.join("ok.lua").exists(),
        "nothing is applied when a name is refused"
    );
}

/// Removing a `project` extension keeps a zoi.lua the user edited after
/// the extension created it.
#[test]
fn test_extension_remove_keeps_edited_project_file() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("Failed to create temp dir");
    let root = tmp.path().to_path_buf();
    let project = root.join("project");
    fs::create_dir_all(&project).expect("project dir");
    ctx.set_env_var("HOME", root.clone());
    common::TestContextGuard::set_sysroot(root.clone());
    ctx.set_current_dir(&project);

    let pm = plugin::PluginManager::new().expect("unwrap failed");
    let path = write_extension(
        &root,
        "starter-ext",
        r#"{ { type = "project", add = "project({ name = \"starter\" })\n" } }"#
    );
    let source = path.to_str().expect("utf-8 path");

    extension::add(source, true, Some(&pm)).expect("add");
    fs::write(
        project.join("zoi.lua"),
        "project({ name = \"starter\" })\npackages({ \"@core/eza\" })\n"
    )
    .expect("edit");
    extension::remove(source, true, Some(&pm)).expect("remove");
    assert!(
        project.join("zoi.lua").exists(),
        "an edited zoi.lua must be kept"
    );

    // Unedited, it is removed with the extension.
    fs::remove_file(project.join("zoi.lua")).expect("reset");
    extension::add(source, true, Some(&pm)).expect("add again");
    extension::remove(source, true, Some(&pm)).expect("remove again");
    assert!(!project.join("zoi.lua").exists());
}

/// `on_post_extension_add` receives the manifest recorded for the
/// extension, as documented, not the package definition.
#[test]
fn test_extension_post_add_hook_receives_manifest() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("Failed to create temp dir");
    let root = tmp.path().to_path_buf();
    ctx.set_env_var("HOME", root.clone());
    common::TestContextGuard::set_sysroot(root.clone());

    let pm = plugin::PluginManager::new().expect("unwrap failed");
    pm.lua
        .load(
            r"
        zoi.on_post_extension_add(function(m)
            _G.received_handle = type(m.registry_handle)
            _G.received_platform = type(m.platform)
        end)
    "
        )
        .exec()
        .expect("hook");
    let path = write_extension(
        &root,
        "manifest-ext",
        r#"{ { type = "plugin", name = "manifest-plugin", script = "" } }"#
    );
    extension::add(path.to_str().expect("utf-8 path"), true, Some(&pm))
        .expect("add");
    let handle: String =
        pm.lua.globals().get("received_handle").expect("global");
    let platform: String =
        pm.lua.globals().get("received_platform").expect("global");
    assert_eq!(handle, "string");
    assert_eq!(platform, "string");
}

/// An extension does not replace a plugin the user already has.
#[test]
fn test_extension_does_not_replace_an_existing_plugin() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("Failed to create temp dir");
    let root = tmp.path().to_path_buf();
    ctx.set_env_var("HOME", root.clone());
    common::TestContextGuard::set_sysroot(root.clone());

    let plugins = plugin::get_plugin_dir().expect("plugin directory");
    fs::create_dir_all(&plugins).expect("plugin directory");
    fs::write(plugins.join("git.lua"), "-- mine").expect("plugin");
    let path = write_extension(
        &root,
        "git-ext",
        r#"{ { type = "plugin", name = "git", script = "-- theirs" } }"#
    );
    let err = extension::add(path.to_str().expect("utf-8 path"), true, None)
        .expect_err("the plugin is there already");
    assert!(err.to_string().contains("already is a plugin"), "{err}");
    assert_eq!(
        fs::read_to_string(plugins.join("git.lua")).expect("plugin"),
        "-- mine"
    );
}

/// Removing an extension keeps the default registry the user chose after
/// adding it.
#[test]
fn test_extension_remove_keeps_a_registry_chosen_since() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("Failed to create temp dir");
    let root = tmp.path().to_path_buf();
    ctx.set_env_var("HOME", root.clone());
    common::TestContextGuard::set_sysroot(root.clone());

    let path = write_extension(
        &root,
        "registry-since-ext",
        r#"{ { type = "registry-repo", add = "https://example.com/theirs.git" } }"#
    );
    let source = path.to_str().expect("utf-8 path");
    extension::add(source, true, None).expect("add");
    config::set_default_registry("https://example.com/mine.git")
        .expect("registry");
    extension::remove(source, true, None).expect("remove");
    let registry = config::read_user_config()
        .expect("config")
        .default_registry
        .expect("registry");
    assert_eq!(registry.url, "https://example.com/mine.git");
}

/// An extension does not replace a hook the user already has.
#[test]
fn test_extension_does_not_replace_an_existing_hook() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("Failed to create temp dir");
    let root = tmp.path().to_path_buf();
    ctx.set_env_var("HOME", root.clone());
    common::TestContextGuard::set_sysroot(root.clone());

    let hook = zoi_hooks::global::get_user_hooks_dir()
        .expect("hooks directory")
        .join("fonts.hook.yaml");
    fs::write(&hook, "# mine").expect("hook");
    let path = write_extension(
        &root,
        "hook-ext",
        r##"{ { type = "hook", name = "fonts", content = "# theirs" } }"##
    );
    let err = extension::add(path.to_str().expect("utf-8 path"), true, None)
        .expect_err("the hook is there already");
    assert!(err.to_string().contains("already is a hook"), "{err}");
    assert_eq!(fs::read_to_string(&hook).expect("hook"), "# mine");
}

/// Removing an extension deletes the PGP key it added, but not the one the
/// user had before.
#[test]
fn test_extension_remove_keeps_a_key_from_before() {
    use std::io::{Read, Write};

    use zoi_core::pgp;
    use zoi_core::pgp::sequoia_openpgp::cert::CertBuilder;
    use zoi_core::pgp::sequoia_openpgp::serialize::SerializeInto;

    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("Failed to create temp dir");
    let root = tmp.path().to_path_buf();
    ctx.set_env_var("HOME", root.clone());
    common::TestContextGuard::set_sysroot(root.clone());

    let (cert, _) = CertBuilder::general_purpose(["key@example.com"])
        .generate()
        .expect("certificate");
    let key = cert.armored().to_vec().expect("armored key");
    pgp::add_key_from_bytes(&key, "mine", true).expect("the user's key");

    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let address = listener.local_addr().expect("address");
    let server = std::thread::spawn(move || {
        for _ in 0..2 {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut request = [0u8; 2048];
            let _ = stream.read(&mut request);
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: \
                 close\r\n\r\n",
                key.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(&key);
        }
    });
    let path = write_extension(
        &root,
        "key-ext",
        &format!(
            r#"{{
            {{ type = "pgp", name = "mine", key = "http://{address}/k.asc" }},
            {{ type = "pgp", name = "new", key = "http://{address}/k.asc" }}
        }}"#
        )
    );
    let source = path.to_str().expect("utf-8 path");
    let keys = pgp::get_pgp_dir().expect("keyring");
    extension::add(source, true, None).expect("add");
    server.join().expect("server");
    assert!(keys.join("new.asc").is_file());

    extension::remove(source, true, None).expect("remove");
    assert!(!keys.join("new.asc").exists());
    assert!(keys.join("mine.asc").is_file());
}

/// Without `--yes` nothing changes before the user agreed.
#[test]
fn test_extension_add_asks_first() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("Failed to create temp dir");
    let root = tmp.path().to_path_buf();
    ctx.set_env_var("HOME", root.clone());
    common::TestContextGuard::set_sysroot(root.clone());

    let path = write_extension(
        &root,
        "asking-ext",
        r#"{ { type = "plugin", name = "asked", script = "-- code" } }"#
    );
    let source = path.to_str().expect("utf-8 path");
    let plugin = zoi_core::utils::get_user_data_dir()
        .expect("data directory")
        .join("plugins/asked.lua");
    // The answer is "no" in tests, here to installing from a local file.
    extension::add(source, false, None).expect_err("the answer was no");
    assert!(!plugin.exists());
    extension::remove(source, true, None).expect_err("it was not added");

    extension::add(source, true, None).expect("add");
    assert!(plugin.exists());
}

/// An extension with a plugin is looked at, added, listed and removed, and
/// its plugin runs only once it is trusted.
#[test]
fn an_extension_is_looked_at_before_and_listed_after() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("temp dir");
    let root = tmp.path().to_path_buf();
    ctx.set_env_var("HOME", root.clone());
    common::TestContextGuard::set_sysroot(root.clone());

    let recipe = root.join("looked-ext.pkg.lua");
    fs::write(
        &recipe,
        r#"
metadata({
    name = "looked-ext", repo = "community", type = "extension",
    version = "1.0", description = "Says hello",
    maintainer = { name = "test", email = "test@test.com" },
    extension = { type = "zoi", changes = {
        { type = "plugin", name = "hello", script = "HELLO = 1" }
    } }
})
"#
    )
    .expect("recipe");
    let recipe = recipe.to_str().expect("a path");

    let looked = extension::look_at(recipe, true).expect("it can be added");
    assert_eq!(looked.name, "looked-ext");
    let change = looked.changes.first().expect("a change");
    assert_eq!(change.kind, "plugin");
    assert!(change.about.contains("hello"), "{}", change.about);
    assert!(
        extension::added().expect("read").is_empty(),
        "only looked at"
    );
    assert_eq!(plugin::plugin_files().expect("read"), []);

    extension::add(recipe, true, None).expect("added");
    let added = extension::added().expect("read");
    let [one] = added.as_slice() else {
        panic!("one: {added:?}");
    };
    assert_eq!(one.changes, looked.changes);
    assert!(extension::look_at(recipe, true).is_err(), "it is there");

    let trust = || {
        let files = plugin::plugin_files().expect("read");
        files.first().map(|file| (file.name.clone(), file.trust))
    };
    let runs = || {
        let pm = plugin::PluginManager::new().expect("a manager");
        pm.load_all(true).expect("loaded");
        pm.lua
            .globals()
            .get::<Option<i32>>("HELLO")
            .expect("a global")
            .is_some()
    };
    let named = |trust| Some(("hello".to_string(), trust));
    assert_eq!(trust(), named(plugin::Trust::New));
    assert!(!runs());
    plugin::trust_plugin("hello", true).expect("trusted");
    assert_eq!(trust(), named(plugin::Trust::Trusted));
    assert!(runs());
    let file = plugin::get_plugin_dir().expect("dir").join("hello.lua");
    fs::write(file, "HELLO = 2").expect("changed");
    assert_eq!(trust(), named(plugin::Trust::Changed));
    assert!(!runs());
    assert!(plugin::trust_plugin("nobody", true).is_err());

    // What the list says names it to be removed.
    extension::remove(&one.source, true, None).expect("removed");
    assert_eq!(extension::added().expect("read"), []);
}
