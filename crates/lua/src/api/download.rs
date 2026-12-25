//! File download utilities with progress reporting for the Lua environment.
//!
//! This module provides functions to download files from URLs, including
//! support for progress bars and hash verification of downloaded files.

use std::fs;
use std::path::Path;

use colored::Colorize;
use indicatif::ProgressBar;
use zoi_core::utils;

/// Downloads a file from the given URL to the destination path with a progress
/// bar, as Zoi downloads everything else: a lost connection is resumed and a
/// server that is busy is asked again, within the retry setting. What is at
/// `dest_path` is only replaced by a complete download.
///
/// # Errors
///
/// Returns an `mlua::Error` if the download fails after several attempts or if
/// there is an error creating the destination file.
pub fn download_with_progress(
    url: &str,
    dest_path: &Path,
    quiet: bool
) -> Result<(), mlua::Error> {
    let hidden = quiet.then(ProgressBar::hidden);
    let download = || -> anyhow::Result<()> {
        // Next to the destination, in a directory of its own: resuming needs
        // a second file, and must not go on from an unrelated one.
        let dir = dest_path
            .parent()
            .filter(|dir| !dir.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let work = tempfile::Builder::new()
            .prefix(".download-")
            .tempdir_in(dir)?;
        let partial = work.path().join("file");
        zoi_core::download::download_file_with_progress(
            url,
            &partial,
            hidden.as_ref(),
            None
        )?;
        fs::rename(&partial, dest_path)?;
        Ok(())
    };
    download().map_err(|e| {
        let mut err_msg = format!("{e:#}");
        if !err_msg.contains(url) {
            err_msg = format!("Failed to download {url}: {err_msg}");
        }
        eprintln!("{}: {err_msg}", "Error:".bold().red());
        mlua::Error::RuntimeError(err_msg)
    })
}

/// Registers the `UTILS.DOWNLOAD` function in the Lua environment.
///
/// # Errors
///
/// Returns an `mlua::Error` if the `UTILS` table cannot be found or if there is
/// an error setting the `DOWNLOAD` function.
pub fn add_download_util(
    lua: &mlua::Lua,
    quiet: bool
) -> Result<(), mlua::Error> {
    let download_fn = lua.create_function(
        move |lua,
              (url, out_name, hash): (
            String,
            Option<String>,
            Option<String>
        )| {
            let build_dir_str = super::build_dir(lua)?;
            let build_dir = Path::new(&build_dir_str);

            let filename = out_name.unwrap_or_else(|| {
                url.split(['?', '#'])
                    .next()
                    .unwrap_or_default()
                    .split('/')
                    .next_back()
                    .filter(|name| utils::validate_path_component(name).is_ok())
                    .unwrap_or("download.tmp")
                    .to_string()
            });

            // The destination must stay inside the build directory.
            let dest_path = utils::safe_join(build_dir, Path::new(&filename))
                .map_err(|e| {
                mlua::Error::RuntimeError(format!(
                    "Invalid download file name '{filename}': {e}"
                ))
            })?;

            download_with_progress(&url, &dest_path, quiet)?;

            if let Some(hash_spec) = hash {
                let parts: Vec<&str> = hash_spec.splitn(2, '-').collect();
                let (algo, expected_hash) = if parts.len() == 2 {
                    (
                        parts.first().copied().unwrap_or_default(),
                        parts.get(1).copied().unwrap_or_default()
                    )
                } else {
                    ("sha512", hash_spec.as_str())
                };

                let Some(hash_algo) =
                    zoi_core::hash::HashAlgorithm::from_name(algo)
                else {
                    return Err(mlua::Error::RuntimeError(format!(
                        "Unsupported hash algorithm: {algo}"
                    )));
                };

                let actual_hash =
                    zoi_core::hash::calculate_file_hash(&dest_path, hash_algo)
                        .map_err(|e| {
                            let err_msg =
                                format!("Failed to calculate hash: {e}");
                            eprintln!("{}: {err_msg}", "Error:".bold().red());
                            mlua::Error::RuntimeError(err_msg)
                        })?;

                if !actual_hash.eq_ignore_ascii_case(expected_hash) {
                    let err_msg = format!(
                        "Hash mismatch for {filename}. Expected: \
                         {algo}-{expected_hash}, Got: {algo}-{actual_hash}"
                    );
                    eprintln!("{}: {err_msg}", "Error:".bold().red());
                    return Err(mlua::Error::RuntimeError(err_msg));
                }
            }

            Ok(filename)
        }
    )?;

    let utils_table: mlua::Table = lua.globals().get("UTILS")?;
    utils_table.set("DOWNLOAD", download_fn)?;

    Ok(())
}
