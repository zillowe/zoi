//! Implementation of the `package delta` command.
//!
//! Writes the delta (`.zbundle`) that makes a newer `.zpa` archive from an
//! older one.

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

    /// Where to write the delta. Defaults to the new archive's name with
    /// `.zpa` replaced by `.zbundle`, next to it: Zoi looks for it there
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
    if let Some(keys) = &cmd.sign {
        zoi_core::pgp::check_signing_keys(keys)?;
    }
    warn_unusual_pair(&cmd.old, &cmd.new);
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
    if let (Ok(delta), Ok(full)) =
        (std::fs::metadata(&output), std::fs::metadata(&cmd.new))
    {
        let size = delta.len();
        if !crate::pkg::delta::is_worth_it(size, full.len()) {
            println!(
                "{} The delta ({}) is not much smaller than the new archive \
                 ({}): Zoi downloads the archive instead.",
                "Note:".yellow(),
                zoi_core::utils::format_bytes(size),
                zoi_core::utils::format_bytes(full.len())
            );
        }
    }
    println!(
        "{} Publish it next to the new archive, before the registry's index \
         is made: 'zoi install' and 'zoi update' apply it when the older \
         build is in the archive cache.",
        "::".bold().blue()
    );
    Ok(())
}

/// Warns when `old` and `new` are not two builds of one package with `new`
/// the later one: a delta between different packages, or to an older
/// build, is never fetched by `zoi update`.
fn warn_unusual_pair(old: &std::path::Path, new: &std::path::Path) {
    let parse = |path: &std::path::Path| {
        crate::pkg::lua::parser::parse_lua_package_from_archive(
            path, None, None, true
        )
        .ok()
    };
    let (Some(old_pkg), Some(new_pkg)) = (parse(old), parse(new)) else {
        return;
    };
    if old_pkg.name != new_pkg.name {
        println!(
            "{} The archives are of different packages ('{}' and '{}').",
            "Warning:".yellow().bold(),
            old_pkg.name,
            new_pkg.name
        );
        return;
    }
    let old_version = old_pkg.version.as_deref().unwrap_or_default();
    let new_version = new_pkg.version.as_deref().unwrap_or_default();
    let order = zoi_core::version::FullVersion::new(
        new_pkg.epoch,
        new_version,
        &new_pkg.revision
    )
    .cmp(&zoi_core::version::FullVersion::new(
        old_pkg.epoch,
        old_version,
        &old_pkg.revision
    ));
    if order != std::cmp::Ordering::Greater {
        println!(
            "{} The new archive ({new_version}) is not newer than the old one \
             ({old_version}); updates only apply deltas to a newer build.",
            "Warning:".yellow().bold()
        );
    }
}

/// The default path of the delta: that of the new archive with `.zbundle`
/// instead of `.zpa`, which is added to a name that does not end so.
fn default_output(new_archive: &std::path::Path) -> PathBuf {
    let name = new_archive.file_name().map_or_else(
        || "package.zpa".to_string(),
        |f| f.to_string_lossy().to_string()
    );
    let base = name.strip_suffix(".zpa").unwrap_or(&name);
    new_archive.with_file_name(format!("{base}.zbundle"))
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::default_output;

    /// The default name is the one Zoi looks for.
    #[test]
    fn default_name_matches_the_registry_template() {
        assert_eq!(
            default_output(Path::new("out/foo-1.2.0-1-linux-amd64.zpa")),
            PathBuf::from("out/foo-1.2.0-1-linux-amd64.zbundle")
        );
        assert_eq!(
            default_output(Path::new("foo-1.2.0-1-linux-amd64.main.zpa")),
            PathBuf::from("foo-1.2.0-1-linux-amd64.main.zbundle")
        );
        assert_eq!(
            default_output(Path::new("archive.bin")),
            PathBuf::from("archive.bin.zbundle")
        );
    }
}
