//! What a shim, the daemon and the root helper make of the project in their
//! working directory. In a file of its own: a process that ignores projects
//! does so until it ends.

use std::fs;

use tempfile::tempdir;
use zoi_core::project_trust;
use zoi_resolver::resolve;

mod common;

/// Not even the database of an approved project is used.
#[test]
fn a_program_not_started_for_a_project_ignores_its_database() {
    let mut ctx = common::TestContextGuard::acquire();
    let tmp = tempdir().expect("tempdir");
    ctx.set_current_dir(tmp.path());
    let cwd = std::env::current_dir().expect("cwd");
    fs::write(cwd.join("zoi.lua"), "project({ name = 'demo' })\n")
        .expect("zoi.lua");
    let db = project_trust::project_db_path(&cwd);
    fs::create_dir_all(db.join("corp")).expect("db");
    zoi::project::trust::approve(&cwd).expect("approve");
    assert_eq!(resolve::get_db_root().expect("db root"), db);

    project_trust::ignore_projects();
    let global = resolve::global_db_root().expect("global");
    assert_eq!(resolve::get_db_root().expect("db root"), global);
}
