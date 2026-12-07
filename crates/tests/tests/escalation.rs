//! When a system-scope install or removal escalates through sudo or doas.

use zoi_core::types::Scope;
use zoi_core::utils::{is_admin, system_scope_needs_escalation};

mod common;

/// A `--pure` build's sysroot is a directory the user owns: installing into
/// it needs no root. Escalating there installed into the real system, as the
/// root helper did not know the sysroot.
#[test]
fn a_writable_sysroot_needs_no_escalation() {
    if is_admin() {
        println!("Skipping: running as root, nothing escalates");
        return;
    }
    let _ctx = common::TestContextGuard::acquire();
    let root = tempfile::tempdir().expect("tempdir");

    assert!(system_scope_needs_escalation(Scope::System));
    assert!(!system_scope_needs_escalation(Scope::User));

    common::TestContextGuard::set_sysroot(root.path().to_path_buf());
    assert!(!system_scope_needs_escalation(Scope::System));

    // A sysroot the user cannot write still needs root.
    common::TestContextGuard::set_sysroot(std::path::PathBuf::from("/"));
    assert!(system_scope_needs_escalation(Scope::System));
}
