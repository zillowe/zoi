//! `zoios-installer-gui`: install a `ZoiOS` distribution from its live
//! system, graphically.

#[macro_use]
extern crate zoi_core;

use std::process::ExitCode;

use clap::Parser;
use zoios_installer_gui::Args;

fn main() -> ExitCode {
    // The new system is for all its users, whatever the live system's umask.
    let _umask = zoi_core::umask::SystemUmask::hold();
    match zoios_installer_gui::run(&Args::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("Error: {e:#}");
            ExitCode::FAILURE
        }
    }
}
