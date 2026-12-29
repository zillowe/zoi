//! Says what a package archive is and who it is from, before it is installed.

use std::path::PathBuf;

use anyhow::Result;
use clap::Parser;
use colored::Colorize;

use crate::pkg::install::local_archive::{About, Doubt, LocalArchive, Trust};

/// Command to look at a `.zpa` archive without installing anything.
#[derive(Parser, Debug)]
pub struct InfoCommand {
    /// Path to the `.zpa` archive
    #[arg(required = true)]
    pub archive: PathBuf,

    /// Output it as JSON
    #[arg(long)]
    pub json: bool
}

/// Looks at an archive. Nothing of it is run or installed.
///
/// # Errors
///
/// Returns an error, saying why, if the archive cannot be read or must not be
/// installed on this computer.
pub fn run(args: &InfoCommand) -> Result<()> {
    let archive = LocalArchive::copy(&args.archive, None)?;
    let about = archive.about()?;
    archive.check_contents()?;
    if args.json {
        println!("{}", serde_json::to_string_pretty(&about)?);
    } else {
        print!("{}", told(&about));
    }
    Ok(())
}

/// `about`, for people.
fn told(about: &About) -> String {
    let mut name = plain(&about.name);
    if let Some(sub) = &about.sub_package {
        name = format!("{name}:{}", plain(sub));
    }
    let signed = match &about.signature {
        Trust::Signed {
            registry: Some(registry),
            key
        } => format!("by a key of the registry {registry} ({key})"),
        Trust::Signed {
            registry: None,
            key
        } => format!("by a key this computer trusts ({key})"),
        Trust::Unproven { reason } => format!(
            "{}: {}",
            "nothing proves who made it".yellow(),
            match reason {
                Doubt::Unsigned => "it is not signed",
                Doubt::UnknownKey => "the key that signed it is not known",
                Doubt::OtherKey => {
                    "the key that signed it is of no registry in use"
                }
                Doubt::PartlySigned => {
                    "the signature does not cover all of it, as an older \
                     version of Zoi built it"
                }
            }
        )
    };
    let mut lines = vec![
        format!("{} {}", name.bold(), about.version),
        plain(&about.description),
        format!("Signed: {signed}"),
        format!("SHA-256: {}", about.sha256),
    ];
    for copy in &about.installed {
        lines.push(format!(
            "Installed: {} ({}, from {})",
            copy.version, copy.scope, copy.registry
        ));
    }
    lines.push(String::new());
    lines.join("\n")
}

/// `text` of a file from anywhere, without what a terminal would act on.
fn plain(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}
