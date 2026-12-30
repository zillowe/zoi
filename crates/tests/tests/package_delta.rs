//! Integration tests for `.zbundle` generation and application on packages.

use std::fs;

use tempfile::tempdir;
use zoi::pkg::install::verify;
use zoi::pkg::{local, types};

mod common;

/// Builds a package with the given file content and returns the archive.
fn build_package(
    root: &std::path::Path,
    name: &str,
    version: &str,
    content: &str
) -> std::path::PathBuf {
    let platform = zoi::utils::get_platform().expect("unwrap failed");
    let write = common::shell_write(&format!("'{content}'"), "data.txt");
    let pkg_lua_content = format!(
        r#"
metadata({{
    name = "{name}",
    repo = "core",
    version = "{version}",
    description = "test",
    maintainer = {{ name = "test", email = "test" }},
    types = {{ "source" }}
}})

function prepare()
    cmd([[{write}]])
end

function package()
    zmkdir("${{pkgstore}}/share")
    zcp("data.txt", "${{pkgstore}}/share/data.txt")
end
"#
    );
    let pkg_lua_path = root.join(format!("{name}-{version}.pkg.lua"));
    fs::write(&pkg_lua_path, pkg_lua_content).expect("unwrap failed");

    let output_dir = root.join(format!("out-{version}"));
    fs::create_dir_all(&output_dir).expect("unwrap failed");

    zoi::pkg::package::build::run(
        &pkg_lua_path,
        Some("source"),
        std::slice::from_ref(&platform),
        None,
        zoi_core::types::SignMode::Embed,
        Some(&output_dir),
        Some(version),
        None,
        true,
        "native",
        None,
        false,
        false,
        false
    )
    .expect("Build should succeed");

    output_dir.join(format!("{name}-{version}-1-{platform}.zpa"))
}

#[test]
fn test_zpa_delta_roundtrip() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("failed to create temp dir");
    let root = tmp.path().to_path_buf();

    ctx.set_env_var("HOME", root.clone());
    common::TestContextGuard::set_sysroot(root.clone());

    // v1 and v2 share most content but differ in one file.
    let v1 =
        build_package(&root, "delta-test", "1.0.0", "shared-common-content-v1");
    let v2 =
        build_package(&root, "delta-test", "1.1.0", "shared-common-content-v2");

    let delta_path = root.join("delta-test.zbundle");
    zoi::pkg::delta::create_zpa_delta(&v1, &v2, &delta_path, None)
        .expect("delta creation should succeed");
    assert!(delta_path.exists());

    // Rebuild v2 from the cached v1 base plus the delta.
    let rebuilt = root.join("rebuilt.zpa");
    zoi::pkg::delta::apply_zpa_delta(&v1, &delta_path, &rebuilt)
        .expect("delta application should succeed");

    // The rebuilt archive must be structurally sound...
    let report = verify::verify_archive(&rebuilt).expect("unwrap failed");
    assert!(report.ok, "issues: {:?}", report.issues);

    // ...and installing it must produce exactly the v2 file content.
    let (installed_files, _digests) = zoi::pkg::install::pkg_install::run(
        &rebuilt,
        Some(types::Scope::User),
        "local",
        Some("1.1.0"),
        true,
        None,
        true,
        None
    )
    .expect("Install of rebuilt archive should succeed");

    let version_dir = local::get_package_version_dir(
        types::Scope::User,
        "local",
        "core",
        "delta-test",
        "1.1.0-1"
    )
    .expect("unwrap failed");
    let installed_file = installed_files
        .iter()
        .find(|f| f.contains("data.txt"))
        .expect("installed files should reference data.txt");
    let expanded = zoi_core::utils::expand_placeholders(
        installed_file,
        &version_dir,
        types::Scope::User
    )
    .expect("unwrap failed");
    let content = fs::read_to_string(expanded).expect("unwrap failed");
    assert_eq!(content, "shared-common-content-v2");
}

#[test]
fn test_zpa_delta_chain_roundtrip() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("failed to create temp dir");
    let root = tmp.path().to_path_buf();

    ctx.set_env_var("HOME", root.clone());
    common::TestContextGuard::set_sysroot(root.clone());

    // Three consecutive versions with small content changes each.
    let v1 =
        build_package(&root, "delta-chain", "1.0.0", "shared-content-step-1");
    let v2 =
        build_package(&root, "delta-chain", "1.1.0", "shared-content-step-2");
    let v3 =
        build_package(&root, "delta-chain", "1.2.0", "shared-content-step-3");

    // One delta per hop: 1.0.0 -> 1.1.0, then 1.1.0 -> 1.2.0.
    let delta_12 = root.join("delta-chain-12.zbundle");
    zoi::pkg::delta::create_zpa_delta(&v1, &v2, &delta_12, None)
        .expect("delta creation should succeed");
    let delta_23 = root.join("delta-chain-23.zbundle");
    zoi::pkg::delta::create_zpa_delta(&v2, &v3, &delta_23, None)
        .expect("delta creation should succeed");

    // Apply the deltas sequentially starting from only the oldest archive,
    // mimicking a client that is two versions behind the latest release.
    let rebuilt_v2 = root.join("rebuilt-v2.zpa");
    zoi::pkg::delta::apply_zpa_delta(&v1, &delta_12, &rebuilt_v2)
        .expect("first delta application should succeed");
    let rebuilt_v3 = root.join("rebuilt-v3.zpa");
    zoi::pkg::delta::apply_zpa_delta(&rebuilt_v2, &delta_23, &rebuilt_v3)
        .expect("second delta application should succeed");

    // The chained rebuild must be structurally sound...
    let report = verify::verify_archive(&rebuilt_v3).expect("unwrap failed");
    assert!(report.ok, "issues: {:?}", report.issues);

    // ...and installing it must produce exactly the v3 file content.
    let (installed_files, _digests) = zoi::pkg::install::pkg_install::run(
        &rebuilt_v3,
        Some(types::Scope::User),
        "local",
        Some("1.2.0"),
        true,
        None,
        true,
        None
    )
    .expect("Install of chained rebuilt archive should succeed");

    let version_dir = local::get_package_version_dir(
        types::Scope::User,
        "local",
        "core",
        "delta-chain",
        "1.2.0-1"
    )
    .expect("unwrap failed");
    let installed_file = installed_files
        .iter()
        .find(|f| f.contains("data.txt"))
        .expect("installed files should reference data.txt");
    let expanded = zoi_core::utils::expand_placeholders(
        installed_file,
        &version_dir,
        types::Scope::User
    )
    .expect("unwrap failed");
    let content = fs::read_to_string(expanded).expect("unwrap failed");
    assert_eq!(content, "shared-content-step-3");
}

/// The rebuilt archive holds the objects of the new version only: those of
/// the old one would pile up in the cache with every delta.
#[test]
fn a_rebuilt_archive_drops_the_old_objects() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("temp dir");
    let root = tmp.path().to_path_buf();
    ctx.set_env_var("HOME", root.clone());
    common::TestContextGuard::set_sysroot(root.clone());

    let old = build_package(&root, "delta-pool", "1.0.0", "content-one");
    let new = build_package(&root, "delta-pool", "1.1.0", "content-two");
    let delta = root.join("delta-pool.zbundle");
    zoi::pkg::delta::create_zpa_delta(&old, &new, &delta, None)
        .expect("create the delta");
    let rebuilt = root.join("rebuilt.zpa");
    zoi::pkg::delta::apply_zpa_delta(&old, &delta, &rebuilt)
        .expect("apply the delta");

    let (manifest, pool) = zoi::pkg::delta::read_manifest_and_pool(&rebuilt)
        .expect("read the rebuilt archive");
    let listed: Vec<&String> = manifest.pool.keys().collect();
    let held: Vec<&String> = pool.keys().collect();
    assert_eq!(listed, held);
}

/// Bytes that look like those of a program: the same for the same `seed`.
fn program(size: u32, seed: u32) -> Vec<u8> {
    let mut state = seed;
    (0..size)
        .map(|n| {
            state = state.wrapping_mul(1_103_515_245).wrapping_add(12345);
            // Few of all bytes, so that there is something to compress.
            if n % 3 == 0 {
                0
            } else {
                (state >> 16) as u8 & 0x3f
            }
        })
        .collect()
}

/// `data` as a zstd file of `level`, as the zstd command makes it.
fn packed(data: &[u8], level: i32) -> Vec<u8> {
    zstd::encode_all(data, level).expect("compress")
}

/// A delta is small for kernel modules too: it compresses them again.
#[test]
fn a_delta_compares_the_contents_of_zstd_files() {
    let tmp = tempdir().expect("temp dir");
    let archive = |version: &str, change: u8| {
        let mut module = program(200_000, 1);
        for byte in module.iter_mut().step_by(5000) {
            *byte = change;
        }
        let mut image = program(5000, 2);
        image.extend(packed(&module, 22));
        image.extend_from_slice(b"end");
        let path = tmp.path().join(format!("{version}.zpa"));
        let dest = |file: &str| format!("/usr/lib/modules/{version}/{file}");
        common::write_zpa_bytes(
            &path,
            "kernel",
            Some(version),
            &format!("version = '{version}'"),
            &[
                (&dest("a.ko.zst"), &packed(&module, 19)),
                (&dest("b.ko.zst"), &packed(&[&module[..], b"b"].concat(), 3)),
                (&dest("vmlinuz"), &image),
                (&dest("same"), &program(50_000, 3)),
                (
                    &dest("changed"),
                    &[&program(9000, 4)[..], &[change]].concat()
                )
            ]
        );
        path
    };
    let (old, new) = (archive("7.1", 100), archive("7.2", 101));
    let delta = tmp.path().join("new.zbundle");
    zoi::pkg::delta::create_zpa_delta(&old, &new, &delta, None)
        .expect("create the delta");
    // The contents hardly change, but each of the compressed files is quite
    // unlike the one before.
    let size =
        |path: &std::path::Path| fs::metadata(path).expect("a file").len();
    let (small, large) = (size(&delta), size(&new));
    assert!(small * 20 < large, "{small} {large}");

    // Next to it is what an index needs to know.
    let told = fs::read_to_string(tmp.path().join("new.zbundle.size"))
        .expect("its size");
    assert!(
        told.starts_with(&format!("{small}\nfrom: 7.1-1\n")),
        "{told}"
    );
    assert!(told.contains("\nmemory: "), "{told}");
    assert!(told.contains("\nzstd: "), "{told}");
    assert!(tmp.path().join("new.zbundle.hash").is_file());

    let read = |path: &std::path::Path| {
        let (manifest, pool) =
            zoi::pkg::delta::read_manifest_and_pool(path).expect("read");
        (serde_json::to_value(manifest).expect("manifest"), pool)
    };
    let shown = std::sync::Mutex::new((0, 0));
    let rebuilt = tmp.path().join("rebuilt.zpa");
    zoi::pkg::delta::apply_delta_to(
        zoi_package::installed_base::Base::Archive(&old),
        &delta,
        &rebuilt,
        &|done, total| {
            let mut shown = shown.lock().expect("lock");
            *shown = (done.max(shown.0), total);
        }
    )
    .expect("apply the delta");
    assert_eq!(read(&rebuilt), read(&new));
    let (done, total) = *shown.lock().expect("lock");
    assert!(done > 0 && done == total, "{done} {total}");
}

/// The manifest of an old archive may not say which build it is.
#[test]
fn the_build_a_delta_is_from_may_come_from_the_recipe() {
    let tmp = tempdir().expect("temp dir");
    let archive = |name: &str, recipe: &str| {
        let path = tmp.path().join(name);
        common::write_zpa(&path, "app", recipe, &[("/usr/share/a", name)]);
        path
    };
    let recipe = "metadata({ name = 'app', repo = 'main', version = '1.2', \
                  revision = '3', epoch = 1, description = 'x', maintainer = \
                  { name = 'T', email = 't@example.com' }, types = { \
                  'pre-compiled' } })\n";
    let old = archive("old.zpa", recipe);
    let new = archive("new.zpa", recipe);
    let delta = tmp.path().join("new.zbundle");
    zoi::pkg::delta::create_zpa_delta(&old, &new, &delta, None)
        .expect("create the delta");
    let told = fs::read_to_string(tmp.path().join("new.zbundle.size"))
        .expect("its size");
    assert!(told.contains("\nfrom: 1_1.2-3\n"), "{told}");

    let nameless = archive("nameless.zpa", "");
    zoi::pkg::delta::create_zpa_delta(&nameless, &new, &delta, None)
        .expect_err("no build");
}
