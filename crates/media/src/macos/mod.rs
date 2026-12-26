//! macOS: `ioreg` tells what drives there are, `diskutil` unmounts, formats
//! and ejects them, and `authopen` asks for the password and opens one. All
//! three come with the system, so nothing here needs to be root.

#[cfg(target_os = "macos")]
mod diskutil;
mod registry;

#[cfg(target_os = "macos")]
pub use diskutil::DiskUtil;
