//! Implementation of the `package abi-diff` command.
//!
//! Compares the shared libraries of two builds of a package and reports
//! what would stop programs linked against the older one from starting.

use std::path::PathBuf;

use anyhow::Result;
use colored::Colorize;

/// The exit status when the new build breaks the old one's libraries.
const EXIT_BREAKS: i32 = 2;

/// Arguments for the `zoi package abi-diff` command.
#[derive(clap::Parser, Debug)]
pub struct AbiDiffCommand {
    /// The previous build's `.zpa` archive.
    pub old: PathBuf,

    /// The new build's `.zpa` archive.
    pub new: PathBuf
}

/// Runs the `package abi-diff` command: prints each library the new build
/// no longer provides, or that lost symbol versions or symbols, and exits with
/// status 2 when there is any (0 when there is none). Lost copies of C++
/// inline functions are only mentioned.
///
/// # Errors
///
/// Returns an error if either archive cannot be read.
pub fn run(cmd: &AbiDiffCommand) -> Result<()> {
    use crate::pkg::abi;

    let old = abi::libraries(&cmd.old)?;
    let new = abi::libraries(&cmd.new)?;
    for (soname, count) in abi::inline_copies_removed(&old, &new) {
        println!(
            "{} {soname} exports {count} fewer C++ inline functions and \
             templates, of which programs have their own copies.",
            "::".bold().blue()
        );
    }
    let breaks = abi::compare(&old, &new);
    if breaks.is_empty() {
        println!(
            "{} No library of the previous build is missing or lost symbol \
             versions.",
            "::".bold().green()
        );
        return Ok(());
    }
    println!(
        "{} Programs built against the previous build will not start with \
         this one until they are rebuilt:",
        "::".bold().yellow()
    );
    for abi_break in &breaks {
        println!("  {abi_break}");
    }
    std::process::exit(EXIT_BREAKS);
}
