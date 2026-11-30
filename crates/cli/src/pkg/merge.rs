use std::fs;
use std::path::Path;

use anyhow::Result;
use colored::Colorize;
use diffy::merge;

/// Removes a file when dropped, on every path out of a loop iteration.
struct RemoveOnDrop(std::path::PathBuf);

impl Drop for RemoveOnDrop {
    fn drop(&mut self) {
        if self.0.is_file() {
            let _ = fs::remove_file(&self.0);
        }
    }
}

/// Merges the package's new version of a configuration file outside the
/// store into the one the install kept because it was changed.
///
/// The install leaves the changed file as it is and writes the package's
/// version to `<file>.zoinew`. With the previous version's pristine copy as
/// the base, a clean three-way merge is written to the file and `.zoinew`
/// removed; so is `.zoinew` when the package's version did not change. A
/// conflict, a symlink, or a missing base leave both files for the
/// administrator: conflict markers are never written into a live system
/// file such as `/etc/passwd`.
fn merge_kept_config(path: &Path, base_path: &Path, name: &str) {
    let zoinew = zoi_core::utils::zoinew_path(path);
    if !zoinew.is_file() {
        return;
    }
    let review = || {
        println!(
            "{} {} was kept as it was changed. Review the package's version \
             in {} and merge it by hand.",
            "::".bold().yellow(),
            path.display(),
            zoinew.display()
        );
    };
    let is_file = fs::symlink_metadata(path).is_ok_and(|m| m.is_file());
    let (Ok(base), Ok(yours), Ok(theirs)) = (
        fs::read_to_string(base_path),
        fs::read_to_string(path),
        fs::read_to_string(&zoinew)
    ) else {
        review();
        return;
    };
    if !is_file {
        review();
        return;
    }
    if theirs == base || theirs == yours {
        // Nothing new from the package.
        let _ = fs::remove_file(&zoinew);
        return;
    }
    match merge(&base, &yours, &theirs) {
        Ok(merged) => {
            if let Err(e) = fs::write(path, merged) {
                eprintln!("Warning: failed to write merged {name}: {e}");
                review();
                return;
            }
            let _ = fs::remove_file(&zoinew);
            println!(
                "{} Merged the package's changes into {}.",
                "::".bold().green(),
                path.display()
            );
        }
        Err(_) => review()
    }
}

/// Performs a 3-way merge on configuration files defined in the `backup`
/// manifest field.
///
/// It compares:
/// - Base: The original package default from the previous version (`.zoiorig`).
/// - Yours: The user's modified config in the previous version's directory.
/// - Theirs: The new package default in the incoming version's directory.
///
/// Merging logic:
/// - If Yours == Base: User didn't change it. Use Theirs (do nothing, already
///   in place).
/// - If Theirs == Base: Upstream didn't change it. Use Yours (copy Yours over
///   Theirs).
/// - If both changed: Perform 3-way merge.
///   - Clean merge: Write result to Theirs.
///   - Conflict: Write result with markers to Theirs, save Theirs as `.zoinew`.
///
/// # Errors
///
/// Returns an error if:
/// - Placeholders in the backup file path cannot be expanded.
/// - The configuration file directory cannot be created.
pub fn handle_backup_files(
    old_version_dir: &Path,
    new_version_dir: &Path,
    backup_files: &[String],
    scope: crate::pkg::types::Scope
) -> Result<()> {
    for backup_file_rel in backup_files {
        let old_expanded = crate::pkg::utils::expand_placeholders(
            backup_file_rel,
            old_version_dir,
            scope
        )?;
        let new_expanded = crate::pkg::utils::expand_placeholders(
            backup_file_rel,
            new_version_dir,
            scope
        )?;

        // Backup paths in package metadata are relative to the package store
        // (version dir), so resolve them against the corresponding version dir.
        let old_path = {
            let p = std::path::PathBuf::from(old_expanded);
            if p.is_absolute() {
                p
            } else {
                old_version_dir.join(p)
            }
        };
        let new_path = {
            let p = std::path::PathBuf::from(new_expanded);
            if p.is_absolute() {
                p
            } else {
                new_version_dir.join(p)
            }
        };

        // The pristine copy the installer kept in the old version directory,
        // or next to the file where older versions of Zoi kept it. That old
        // copy is removed once read, so it does not stay in /etc.
        let legacy_orig_path =
            zoi_core::utils::legacy_backup_original_path(&old_path);
        let kept_orig_path =
            zoi_core::utils::backup_original_path(old_version_dir, &old_path);
        let old_orig_path = if kept_orig_path.is_file() {
            kept_orig_path
        } else {
            legacy_orig_path.clone()
        };
        let _remove_legacy = RemoveOnDrop(legacy_orig_path);

        // A file outside the store (`${usrroot}/etc/passwd`) is the same file
        // in both versions; the install already kept it if it was changed.
        if old_path == new_path {
            merge_kept_config(&new_path, &old_orig_path, backup_file_rel);
            continue;
        }

        if old_path.exists() {
            // Try 3-way merge if we have the original base
            if old_orig_path.exists()
                && new_path.exists()
                && let (Ok(base), Ok(yours), Ok(theirs)) = (
                    fs::read_to_string(&old_orig_path),
                    fs::read_to_string(&old_path),
                    fs::read_to_string(&new_path)
                )
            {
                if yours == base {
                    // Case A: Unmodified by user. Use new upstream default.
                    continue;
                }

                if theirs == base {
                    // Case B: Upstream unchanged. Keep user's changes.
                    if let Err(e) = fs::copy(&old_path, &new_path) {
                        eprintln!(
                            "Warning: failed to restore user config: {e}"
                        );
                    }
                    continue;
                }

                // Case C: 3-Way Merge
                println!(
                    "{} Merging changes for '{}'...",
                    "::".bold().blue(),
                    backup_file_rel.cyan()
                );
                match merge(&base, &yours, &theirs) {
                    Ok(merged) => {
                        println!(
                            "   {} Automatically merged.",
                            "Success:".green()
                        );
                        if let Err(e) = fs::write(&new_path, merged) {
                            eprintln!(
                                "Warning: failed to write merged config: {e}"
                            );
                        }
                    }
                    Err(conflicted) => {
                        eprintln!(
                            "   {} Conflict in {}. Standard markers inserted.",
                            "Warning:".yellow().bold(),
                            backup_file_rel.bold()
                        );
                        // Save new default as .zoinew
                        let zoinew_path =
                            zoi_core::utils::zoinew_path(&new_path);
                        let _ = fs::copy(&new_path, &zoinew_path);

                        if let Err(e) = fs::write(&new_path, conflicted) {
                            eprintln!(
                                "Warning: failed to write conflicted config: \
                                 {e}"
                            );
                        }
                    }
                }
                continue;
            }

            // Legacy Fallback / Binary File handling
            if new_path.exists() {
                let zoinew_path = zoi_core::utils::zoinew_path(&new_path);
                println!(
                    "Configuration file '{}' exists in new version. Saving as \
                     .zoinew",
                    new_path.display()
                );
                if let Err(e) = fs::rename(&new_path, &zoinew_path) {
                    eprintln!("Warning: failed to rename to .zoinew: {e}");
                    continue;
                }
            }
            if let Some(p) = new_path.parent() {
                fs::create_dir_all(p)?;
            }
            if let Err(e) = fs::rename(&old_path, &new_path) {
                eprintln!("Warning: failed to restore backup file: {e}");
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use tempfile::tempdir;

    use super::*;

    #[test]
    fn kept_config_merges_the_packages_changes_cleanly() {
        let dir = tempdir().expect("tempdir");
        let passwd = dir.path().join("passwd");
        let base = dir.path().join("base");
        fs::write(&base, "root:x:0:0\nbin:x:1:1\n").expect("write");
        // The administrator added an account at the end...
        fs::write(&passwd, "root:x:0:0\nbin:x:1:1\nzaid:x:1000:1000\n")
            .expect("write");
        // ...and the package added a system account at the top.
        fs::write(
            zoi_core::utils::zoinew_path(&passwd),
            "root:x:0:0\ndaemon:x:2:2\nbin:x:1:1\n"
        )
        .expect("write");

        merge_kept_config(&passwd, &base, "passwd");

        assert_eq!(
            fs::read_to_string(&passwd).expect("read"),
            "root:x:0:0\ndaemon:x:2:2\nbin:x:1:1\nzaid:x:1000:1000\n"
        );
        assert!(!zoi_core::utils::zoinew_path(&passwd).exists());
    }

    #[test]
    fn kept_config_conflicts_never_touch_the_live_file() {
        let dir = tempdir().expect("tempdir");
        let passwd = dir.path().join("passwd");
        let base = dir.path().join("base");
        fs::write(&base, "root:x:0:0:/bin/sh\n").expect("write");
        let yours = "root:x:0:0:/bin/bash\n";
        fs::write(&passwd, yours).expect("write");
        fs::write(
            zoi_core::utils::zoinew_path(&passwd),
            "root:x:0:0:/bin/zsh\n"
        )
        .expect("write");

        merge_kept_config(&passwd, &base, "passwd");

        assert_eq!(fs::read_to_string(&passwd).expect("read"), yours);
        assert!(
            zoi_core::utils::zoinew_path(&passwd).exists(),
            "the package's version is left for the administrator"
        );
    }

    #[test]
    #[cfg(unix)]
    fn a_kept_symlink_is_left_alone() {
        let dir = tempdir().expect("tempdir");
        let resolv = dir.path().join("resolv.conf");
        let target = dir.path().join("stub-resolv.conf");
        fs::write(&target, "nameserver 127.0.0.53\n").expect("write");
        std::os::unix::fs::symlink(&target, &resolv).expect("symlink");
        let base = dir.path().join("base");
        fs::write(&base, "").expect("write");
        fs::write(zoi_core::utils::zoinew_path(&resolv), "# new\n")
            .expect("write");

        merge_kept_config(&resolv, &base, "resolv.conf");

        assert!(resolv.is_symlink(), "the link is not replaced by a file");
        assert_eq!(
            fs::read_to_string(&target).expect("read"),
            "nameserver 127.0.0.53\n",
            "nothing is written through the link"
        );
    }

    #[test]
    fn test_merge_case_a_unmodified() {
        let dir = tempdir().expect("Failed to create temp dir");
        let old_dir = dir.path().join("1.0.0");
        let new_dir = dir.path().join("1.1.0");
        fs::create_dir_all(&old_dir).expect("Failed to create old dir");
        fs::create_dir_all(&new_dir).expect("Failed to create new dir");

        let base = "line1\nline2\n";

        fs::write(old_dir.join("config.txt.zoiorig"), base)
            .expect("Failed to write base");
        fs::write(old_dir.join("config.txt"), base)
            .expect("Failed to write yours");
        fs::write(new_dir.join("config.txt"), "line1\nline2\nline3\n")
            .expect("Failed to write theirs");

        handle_backup_files(
            &old_dir,
            &new_dir,
            &["${pkgstore}/config.txt".to_string()],
            crate::pkg::types::Scope::User
        )
        .expect("Failed to handle backup files");

        // Should keep new version
        assert_eq!(
            fs::read_to_string(new_dir.join("config.txt"))
                .expect("Failed to read result"),
            "line1\nline2\nline3\n"
        );
    }

    #[test]
    fn test_merge_case_b_upstream_unchanged() {
        let dir = tempdir().expect("Failed to create temp dir");
        let old_dir = dir.path().join("1.0.0");
        let new_dir = dir.path().join("1.1.0");
        fs::create_dir_all(&old_dir).expect("Failed to create old dir");
        fs::create_dir_all(&new_dir).expect("Failed to create new dir");

        let base = "line1\nline2\n";
        fs::write(old_dir.join("config.txt.zoiorig"), base)
            .expect("Failed to write base");
        fs::write(old_dir.join("config.txt"), "line1\nline2\nuser_mod\n")
            .expect("Failed to write yours");
        fs::write(new_dir.join("config.txt"), base)
            .expect("Failed to write theirs");

        handle_backup_files(
            &old_dir,
            &new_dir,
            &["${pkgstore}/config.txt".to_string()],
            crate::pkg::types::Scope::User
        )
        .expect("Failed to handle backup files");

        // Should keep user version
        assert_eq!(
            fs::read_to_string(new_dir.join("config.txt"))
                .expect("Failed to read result"),
            "line1\nline2\nuser_mod\n"
        );
    }

    #[test]
    fn test_merge_case_c_clean_merge() {
        let dir = tempdir().expect("Failed to create temp dir");
        let old_dir = dir.path().join("1.0.0");
        let new_dir = dir.path().join("1.1.0");
        fs::create_dir_all(&old_dir).expect("Failed to create old dir");
        fs::create_dir_all(&new_dir).expect("Failed to create new dir");

        let base = "common\n";
        fs::write(old_dir.join("config.txt.zoiorig"), base)
            .expect("Failed to write base");
        fs::write(old_dir.join("config.txt"), "user_pref\ncommon\n")
            .expect("Failed to write yours");
        fs::write(new_dir.join("config.txt"), "common\nupstream_add\n")
            .expect("Failed to write theirs");

        handle_backup_files(
            &old_dir,
            &new_dir,
            &["${pkgstore}/config.txt".to_string()],
            crate::pkg::types::Scope::User
        )
        .expect("Failed to handle backup files");

        let result = fs::read_to_string(new_dir.join("config.txt"))
            .expect("Failed to read result");
        assert!(result.contains("user_pref"));
        assert!(result.contains("upstream_add"));
        assert!(result.contains("common"));
    }

    #[test]
    fn test_merge_case_c_conflict() {
        let dir = tempdir().expect("Failed to create temp dir");
        let old_dir = dir.path().join("1.0.0");
        let new_dir = dir.path().join("1.1.0");
        fs::create_dir_all(&old_dir).expect("Failed to create old dir");
        fs::create_dir_all(&new_dir).expect("Failed to create new dir");

        let base = "line\n";
        fs::write(old_dir.join("config.txt.zoiorig"), base)
            .expect("Failed to write base");
        fs::write(old_dir.join("config.txt"), "user\n")
            .expect("Failed to write yours");
        fs::write(new_dir.join("config.txt"), "upstream\n")
            .expect("Failed to write theirs");

        handle_backup_files(
            &old_dir,
            &new_dir,
            &["${pkgstore}/config.txt".to_string()],
            crate::pkg::types::Scope::User
        )
        .expect("Failed to handle backup files");

        let result = fs::read_to_string(new_dir.join("config.txt"))
            .expect("Failed to read result");
        assert!(result.contains("<<<<<<<"));
        assert!(result.contains("user"));
        assert!(result.contains("upstream"));

        assert!(new_dir.join("config.txt.zoinew").exists());
    }
}
