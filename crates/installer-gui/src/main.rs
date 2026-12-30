//! `zoios-installer-gui`: install a `ZoiOS` distribution from its live
//! system, graphically.

#[macro_use]
extern crate zoi_core;

use std::process::ExitCode;

use clap::Parser;
use zoios_installer_gui::Args;

fn main() -> ExitCode {
    match zoios_installer_gui::run(&Args::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("Error: {e:#}");
            ExitCode::FAILURE
        }
    }
}
