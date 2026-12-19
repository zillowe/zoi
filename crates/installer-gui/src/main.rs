//! `zoios-installer-gui`: install a `ZoiOS` distribution (Parlex Linux
//! unless another is configured) from its live system, graphically.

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
