//! `zoi-software-center`: find, install, update and undo software with Zoi,
//! graphically.

// Without a console window beside it on Windows.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

#[macro_use]
extern crate zoi_core;

use std::process::ExitCode;

use clap::Parser as _;
use zoi_software_center::Args;

fn main() -> ExitCode {
    match zoi_software_center::run(&Args::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("Error: {e:#}");
            ExitCode::FAILURE
        }
    }
}
