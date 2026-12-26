//! `zoios-media-writer`: writes Parlex Linux and other images to USB drives.

// Without a console window beside it on Windows.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use std::process::ExitCode;

use clap::Parser as _;
use zoios_media_writer::Args;

fn main() -> ExitCode {
    match zoios_media_writer::run(&Args::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("Error: {e:#}");
            ExitCode::FAILURE
        }
    }
}
