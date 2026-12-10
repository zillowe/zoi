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
        && delta.len() >= full.len()
    {
        println!(
            "{} The delta ({}) is not smaller than the new archive ({}): \
             clients gain nothing from it over downloading the archive.",
            "Note:".yellow(),
            zoi_core::utils::format_bytes(delta.len()),
            zoi_core::utils::format_bytes(full.len())
        );
    }
    println!(
        "{} Publish it next to the new archive, where the registry's delta \
         URL template points: 'zoi install' and 'zoi update' fetch and apply \
         it automatically when the previous build is in the archive cache.",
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
