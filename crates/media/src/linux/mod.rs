//! Linux: udisks2 lists, unmounts, opens, formats and ejects the drives. It
//! asks for the password itself, through polkit, so nothing here needs to be
//! root.

mod disks;
mod udisks;

pub use udisks::Udisks;
