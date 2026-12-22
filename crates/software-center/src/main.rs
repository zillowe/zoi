//! `zoi-software-center`: find, install, update and undo software with Zoi,
//! graphically.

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
