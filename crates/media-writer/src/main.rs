//! `zoios-media-writer`: writes Parlex Linux and other images to USB drives.

// Without a console window beside it on Windows.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use std::process::ExitCode;

use clap::Parser as _;
use zoios_media_writer::Args;

/// Whether this process was started by the window to write a drive, and then
/// how that went.
#[cfg(windows)]
fn write_for_the_window() -> Option<ExitCode> {
    use zoi_media::windows::helper;
    let mut arguments = std::env::args().skip(1);
    if arguments.next()? != helper::ARGUMENT {
        return None;
    }
    let end = arguments.next().unwrap_or_default();
    let window = arguments.next().and_then(|id| id.parse().ok()).unwrap_or(0);
    Some(match helper::run(&end, window) {
        Ok(true) => ExitCode::SUCCESS,
        // The window was told, if there is one.
        Ok(false) | Err(_) => ExitCode::FAILURE
    })
}

fn main() -> ExitCode {
    #[cfg(windows)]
    if let Some(code) = write_for_the_window() {
        return code;
    }
    match zoios_media_writer::run(&Args::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("Error: {e:#}");
            ExitCode::FAILURE
        }
    }
}
