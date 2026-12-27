//! `zoi-software-center-flatpak`: does with Flatpak's library what the
//! Software Center asks for. It is no program for people: see
//! `src/flatpak/protocol.rs` for what it is told and says.
//!
//! The library is only here, so that the Software Center starts where there
//! is none, and stays open when something in it crashes.

#[cfg(target_os = "linux")]
#[path = "../flatpak/protocol.rs"]
pub mod protocol;

#[cfg(target_os = "linux")]
#[path = "../flatpak/helper/mod.rs"]
mod helper;

#[cfg(target_os = "linux")]
fn main() -> std::process::ExitCode {
    helper::main()
}

/// Only Linux has Flatpak.
#[cfg(not(target_os = "linux"))]
fn main() -> std::process::ExitCode {
    eprintln!("Flatpak is only there on Linux.");
    std::process::ExitCode::FAILURE
}
