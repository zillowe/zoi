//! Implementation of the `package delta` command.
//!
//! Generates a `.zdelta` file that transforms an older `.zpa` archive into a
//! newer one using content-addressed pool matching and bsdiff patches.

use std::path::PathBuf;

use anyhow::Result;
use colored::Colorize;

/// Arguments for the `zoi package delta` command.
#[derive(clap::Parser, Debug)]
pub struct DeltaCommand {
    /// The older `.zpa` archive (the delta's base).
    pub old: PathBuf,

    /// The newer `.zpa` archive (the delta's target).
    pub new: PathBuf,

    /// Where to write the `.zdelta`. Defaults to the new archive's name
    /// with `.zpa` replaced by `.zdelta`
    /// (`<name>-<full_version>-<platform>[.<sub>].zdelta`), next to it: the
    /// name registries' delta URL templates use.
    #[arg(long, short = 'o')]
    pub output: Option<PathBuf>,

    /// Sign the delta patch. Secret key file(s) to sign with, comma-separated
    /// (or env:VAR); encrypted keys are unlocked with `ZOI_SIGNING_PASSWORD`
    /// (`key#VAR` unlocks that key with the passphrase in `VAR`)
    #[arg(long)]
    pub sign: Option<String>
}

/// Runs the `package delta` command.
///
/// # Errors
///
/// Returns an error if either archive cannot be read or the delta cannot be
/// generated.
pub fn run(cmd: &DeltaCommand) -> Result<()> {
    let output = cmd
        .output
        .clone()
        .unwrap_or_else(|| default_output(&cmd.new));
    crate::pkg::delta::create_zpa_delta(
        &cmd.old,
        &cmd.new,
        &output,
        cmd.sign.as_deref()
    )?;
    println!(
        "{} Publish it next to the new archive, where the registry's delta \
         URL template points: 'zoi install' and 'zoi update' fetch and apply \
         it automatically when the previous build is in the archive cache.",
        "::".bold().blue()
    );
    Ok(())
}

/// Derives the default output path of a delta from the new archive's
/// name: `<name>-<full_version>-<platform>[.<sub>].zpa` becomes
/// `<name>-<full_version>-<platform>[.<sub>].zdelta`, matching the registry
/// template `{name}-{full_version}-{platform}.zdelta`. A name without `.zpa`
/// gets `.zdelta` appended.
fn default_output(new_archive: &std::path::Path) -> PathBuf {
    let name = new_archive.file_name().map_or_else(
        || "package.zpa".to_string(),
        |f| f.to_string_lossy().to_string()
    );
    let base = name.strip_suffix(".zpa").unwrap_or(&name);
    new_archive.with_file_name(format!("{base}.zdelta"))
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::default_output;

    /// The default name follows the registry's delta template.
    #[test]
    fn default_name_matches_the_registry_template() {
        assert_eq!(
            default_output(Path::new("out/foo-1.2.0-1-linux-amd64.zpa")),
            PathBuf::from("out/foo-1.2.0-1-linux-amd64.zdelta")
        );
        assert_eq!(
            default_output(Path::new("foo-1.2.0-1-linux-amd64.main.zpa")),
            PathBuf::from("foo-1.2.0-1-linux-amd64.main.zdelta")
        );
        assert_eq!(
            default_output(Path::new("archive.bin")),
            PathBuf::from("archive.bin.zdelta")
        );
    }
}
