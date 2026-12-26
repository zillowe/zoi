//! Windows: the drives as Windows itself tells them. Only administrators may
//! write them, so [`helper`] starts this program a second time, for which
//! Windows asks, and that process writes.

#[cfg(windows)]
mod disks;
mod facts;
#[cfg(windows)]
pub mod helper;
#[cfg(windows)]
mod system;

#[cfg(windows)]
pub use disks::Disks;
