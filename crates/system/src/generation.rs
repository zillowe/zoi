use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use zoi_core::utils;

#[derive(Debug, Serialize, Deserialize, Clone)]
/// A recorded state of the system, linked to the transaction that produced it.
pub struct Generation {
    /// Monotonic id, which is also the directory name.
    pub id: u32,
    /// When the record was created.
    pub created_at: Timestamp,
    /// Packages this record refers to.
    pub packages: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    /// Id of the last transaction that produced this record. Kept for
    /// records written before `transaction_ids`, and for older clients.
    pub transaction_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    /// Every package transaction that produced this record, oldest first:
    /// the install, any updates, and the removals.
    pub transaction_ids: Vec<String>,
    #[serde(default)]
    /// Whether this record is exempt from pruning.
    pub pinned: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    /// Set once `zoi system rollback` has undone this generation's
    /// transactions, so a later rollback does not undo them again.
    pub rolled_back: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    /// The btrfs snapshot of `/` taken just before this generation was
    /// applied (see [`crate::snapshot`]): the system as the previous
    /// generation left it.
    pub snapshot: Option<u32>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    /// Set when the boot files (initramfs, unified kernel images, boot
    /// entries) could not be regenerated for this generation: its packages
    /// are in place, but it may not boot. Not a successful generation; a
    /// rollback from it regenerates the boot files of the restored kernels.
    pub boot_failed: bool
}

impl Generation {
    /// The transactions that produced this record, oldest first.
    #[must_use]
    pub fn transactions(&self) -> Vec<String> {
        if self.transaction_ids.is_empty() {
            self.transaction_id.iter().cloned().collect()
        } else {
            self.transaction_ids.clone()
        }
    }
}

/// Reads the record at `path`.
fn read_record(path: &Path) -> Result<Generation> {
    Ok(serde_json::from_str(&fs::read_to_string(path)?)?)
}

/// The configuration a generation applied, saved in its directory.
const GENERATION_CONFIG: &str = "system.json";

/// The `system.lua` source a generation applied, saved for reference.
const GENERATION_SOURCE: &str = "system.lua";

/// Reads and writes the on-disk generation records.
pub struct GenerationManager {
    /// Filesystem root these operations apply to.
    pub root: PathBuf
}

impl GenerationManager {
    /// Opens the generation store under the active sysroot.
    ///
    /// # Errors
    ///
    /// Returns an error if the generation store cannot be located.
    pub fn new() -> Result<Self> {
        Self::with_root(PathBuf::from("/var/lib/zoi/generations"))
    }

    /// Opens the generation store under an explicit root, creating it if
    /// absent. As root, the saved configurations that every user can read, as
    /// Zoi before 1.40.0 left them, are made private: they have password
    /// hashes.
    ///
    /// # Errors
    ///
    /// Returns an error if the generation store cannot be created under
    /// `root`.
    pub fn with_root(root: PathBuf) -> Result<Self> {
        if !root.exists() {
            fs::create_dir_all(&root)?;
        }
        let manager = Self { root };
        // For anybody else there is nothing to do about it.
        let _ = manager.make_private();
        Ok(manager)
    }

    /// Takes the saved configurations of all generations away from everybody
    /// but root.
    ///
    /// # Errors
    ///
    /// Returns an error if the permissions of one cannot be changed; the
    /// others are done all the same.
    fn make_private(&self) -> Result<()> {
        let mut result = Ok(());
        for entry in fs::read_dir(&self.root)? {
            let dir = entry?.path();
            for file in [GENERATION_CONFIG, GENERATION_SOURCE] {
                let path = dir.join(file);
                if let Err(e) = crate::apply::make_private(&path) {
                    result = Err(anyhow!(
                        "every user can read the password hashes in {}: {e}",
                        path.display()
                    ));
                }
            }
        }
        result
    }

    /// Reads every recorded generation, oldest first. One whose record is
    /// damaged is skipped with a warning.
    ///
    /// # Errors
    ///
    /// Returns an error if the generation store cannot be read.
    pub fn list_generations(&self) -> Result<Vec<Generation>> {
        let mut generations = Vec::new();
        for entry in fs::read_dir(&self.root)? {
            let path = entry?.path();
            if path.is_dir() {
                let meta_path = path.join("generation.json");
                if meta_path.exists() {
                    // One damaged record must not hide the others: going
                    // back to one of them may be what is wanted.
                    match read_record(&meta_path) {
                        Ok(generation) => generations.push(generation),
                        Err(e) => eprintln!(
                            "Warning: skipping the generation in {}, which \
                             cannot be read: {e:#}",
                            path.display()
                        )
                    }
                }
            }
        }
        generations.sort_by_key(|g| g.id);
        Ok(generations)
    }

    /// Returns the id the next created generation will take: one more than
    /// any there is, readable or not.
    ///
    /// # Errors
    ///
    /// Returns an error if the id counter cannot be read or advanced.
    pub fn next_id(&self) -> Result<u32> {
        let mut highest = 0;
        for entry in fs::read_dir(&self.root)? {
            if let Some(id) = entry?
                .file_name()
                .to_str()
                .and_then(|name| name.parse::<u32>().ok())
            {
                highest = highest.max(id);
            }
        }
        Ok(highest + 1)
    }

    /// Records a generation with no associated transaction.
    ///
    /// # Errors
    ///
    /// Returns an error if the new record cannot be written.
    pub fn create_generation(&self, packages: Vec<String>) -> Result<u32> {
        self.create_generation_with_transaction(packages, None)
    }

    /// Records a generation, linking it to the transaction that produced it.
    ///
    /// # Errors
    ///
    /// Returns an error if the new record cannot be written.
    pub fn create_generation_with_transaction(
        &self,
        packages: Vec<String>,
        transaction_id: Option<String>
    ) -> Result<u32> {
        self.record_generation(
            packages,
            transaction_id.into_iter().collect(),
            None
        )
    }

    /// Records a generation produced by `transaction_ids` (oldest first),
    /// saving the configuration it applied so a rollback can apply it
    /// again.
    ///
    /// # Errors
    ///
    /// Returns an error if the new record cannot be written.
    pub fn record_generation(
        &self,
        packages: Vec<String>,
        transaction_ids: Vec<String>,
        config: Option<&crate::config::SystemConfig>
    ) -> Result<u32> {
        if let Err(e) = self.make_private() {
            eprintln!("Warning: {e:#}");
        }
        let id = self.next_id()?;
        let gen_path = self.root.join(id.to_string());
        fs::create_dir_all(&gen_path)?;

        // Both may hold password hashes.
        if let Some(config) = config {
            // The options are for one apply, not for a rollback to it.
            let config = &crate::config::SystemConfig {
                allow_lockout: false,
                run: None,
                ..config.clone()
            };
            zoi_core::atomic::write(
                &gen_path.join(GENERATION_CONFIG),
                serde_json::to_string_pretty(config)?,
                0o600
            )?;
            if let Some(source) = &config.source {
                zoi_core::atomic::write(
                    &gen_path.join(GENERATION_SOURCE),
                    source,
                    0o600
                )?;
            }
        }

        let generation = Generation {
            id,
            created_at: Timestamp::now(),
            packages,
            transaction_id: transaction_ids.last().cloned(),
            transaction_ids,
            pinned: false,
            rolled_back: false,
            snapshot: None,
            boot_failed: false
        };

        self.write_record(&generation)?;
        Ok(id)
    }

    /// Writes a generation's `generation.json`.
    fn write_record(&self, generation: &Generation) -> Result<()> {
        let meta_path = self
            .root
            .join(generation.id.to_string())
            .join("generation.json");
        zoi_core::atomic::write(
            &meta_path,
            serde_json::to_string_pretty(generation)?,
            0o644
        )
    }

    /// Reads one generation's record.
    ///
    /// # Errors
    ///
    /// Returns an error if the generation does not exist or its record
    /// cannot be read.
    pub fn read_generation(&self, id: u32) -> Result<Generation> {
        let meta_path = self.root.join(id.to_string()).join("generation.json");
        if !meta_path.exists() {
            return Err(anyhow!("Generation {id} does not exist"));
        }
        read_record(&meta_path)
    }

    /// The generations from `first` to `last`, oldest first, for a rollback,
    /// which has to know every one of them. ([`Self::list_generations`] is for
    /// showing them.)
    ///
    /// # Errors
    ///
    /// Returns an error if one is not there any more or its record cannot be
    /// read: what it changed is not known then.
    pub fn read_range(&self, first: u32, last: u32) -> Result<Vec<Generation>> {
        (first..=last)
            .map(|id| {
                self.read_generation(id).with_context(|| {
                    format!(
                        "What generation {id} changed is not known, as its \
                         record cannot be read"
                    )
                })
            })
            .collect()
    }

    /// The configuration generation `id` applied, when it was saved (it is
    /// for every generation `zoi system apply` and
    /// `zoi system distro build` record).
    #[must_use]
    pub fn generation_config(
        &self,
        id: u32
    ) -> Option<crate::config::SystemConfig> {
        self.read_config(id).ok()
    }

    /// [`Self::generation_config`], saying why there is none.
    ///
    /// # Errors
    ///
    /// Returns an error if the generation does not exist, was recorded
    /// without its configuration, or its configuration cannot be read (only
    /// root can).
    pub fn read_config(&self, id: u32) -> Result<crate::config::SystemConfig> {
        let dir = self.root.join(id.to_string());
        let path = dir.join(GENERATION_CONFIG);
        match fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text)
                .map_err(|e| anyhow!("{} is damaged: {e}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                Err(if dir.is_dir() {
                    anyhow!("Generation {id} has no saved configuration")
                } else {
                    anyhow!("Generation {id} does not exist")
                })
            }
            Err(e) => Err(anyhow!("{} cannot be read: {e}", path.display()))
        }
    }

    /// Records that snapshot `number` was taken just before generation `id`
    /// was applied.
    ///
    /// # Errors
    ///
    /// Returns an error if the record cannot be read or rewritten.
    pub fn set_snapshot(&self, id: u32, number: u32) -> Result<()> {
        let mut generation = self.read_generation(id)?;
        generation.snapshot = Some(number);
        self.write_record(&generation)
    }

    /// The snapshot holding the system as generation `id` left it: the one
    /// taken just before the next generation was applied.
    ///
    /// # Errors
    ///
    /// Returns an error if the generations cannot be read, or the next
    /// generation has no snapshot (or there is none).
    pub fn snapshot_of(&self, id: u32) -> Result<u32> {
        self.snapshot_after(id).map(|(number, _)| number)
    }

    /// [`Self::snapshot_of`], and the generation the snapshot was taken
    /// before, which its record must name too: that is how a snapshot is
    /// known to be the one that was meant.
    ///
    /// # Errors
    ///
    /// Returns an error if the record of the generation, or of the one after
    /// it, cannot be read, or the next generation has no snapshot (or there is
    /// none). The snapshot of a later one holds something else.
    pub fn snapshot_after(&self, id: u32) -> Result<(u32, u32)> {
        self.read_generation(id)?;
        let none = || {
            anyhow!(
                "No snapshot holds generation {id}: none was taken before the \
                 generation after it. See 'zoi system snapshot list'."
            )
        };
        let next = id + 1;
        if next == self.next_id()? {
            return Err(none());
        }
        let generation = self.read_generation(next).with_context(|| {
            format!(
                "Which snapshot holds generation {id} is not known, as the \
                 record of generation {next} cannot be read. See 'zoi system \
                 snapshot list'"
            )
        })?;
        Ok((generation.snapshot.ok_or_else(none)?, next))
    }

    /// Marks generation `id` as rolled back: its transactions are undone.
    ///
    /// # Errors
    ///
    /// Returns an error if the record cannot be read or rewritten.
    pub fn mark_rolled_back(&self, id: u32) -> Result<()> {
        let mut generation = self.read_generation(id)?;
        generation.rolled_back = true;
        self.write_record(&generation)
    }

    /// Marks generation `id` as one whose boot files could not be
    /// regenerated (see [`Generation::boot_failed`]).
    ///
    /// # Errors
    ///
    /// Returns an error if the record cannot be read or rewritten.
    pub fn mark_boot_failed(&self, id: u32) -> Result<()> {
        let mut generation = self.read_generation(id)?;
        generation.boot_failed = true;
        self.write_record(&generation)
    }

    /// The root of the system these generations belong to: `<root>` for a
    /// store at `<root>/var/lib/zoi/generations`, else `/`.
    #[must_use]
    pub fn system_root(&self) -> PathBuf {
        let suffix = Path::new("var/lib/zoi/generations");
        if !self.root.ends_with(suffix) {
            return PathBuf::from("/");
        }
        self.root
            .ancestors()
            .nth(suffix.components().count())
            .filter(|p| !p.as_os_str().is_empty())
            .map_or_else(|| PathBuf::from("/"), Path::to_path_buf)
    }

    /// The active-generation marker, `pkgs/view/current` next to the
    /// generations directory: `/var/lib/zoi/pkgs/view/current` on a running
    /// system, and inside the target (not on the build host) while
    /// `zoi system distro build` creates the first generation.
    #[must_use]
    pub fn current_link(&self) -> PathBuf {
        self.root
            .parent()
            .unwrap_or_else(|| Path::new("/var/lib/zoi"))
            .join("pkgs")
            .join("view")
            .join("current")
    }

    /// Points the active-generation marker at `id`.
    ///
    /// # Errors
    ///
    /// Returns an error if the generation does not exist, or if the active
    /// pointer cannot be updated.
    pub fn activate_generation(&self, id: u32) -> Result<()> {
        // In the traditional model, activation happens during 'zoi system
        // apply' which installs packages directly to usrroot.
        // We can still maintain a 'current' symlink for status purposes.
        let gen_path = self.root.join(id.to_string());
        if !gen_path.exists() {
            return Err(anyhow!("Generation {id} does not exist"));
        }

        let current_view = self.current_link();
        if let Some(view_root) = current_view.parent() {
            fs::create_dir_all(view_root)?;
        }

        if current_view.exists() || current_view.is_symlink() {
            if current_view.is_dir() && !current_view.is_symlink() {
                fs::remove_dir_all(&current_view)?;
            } else {
                fs::remove_file(&current_view)?;
            }
        }

        // Relative (`../../generations/<id>`), so the link resolves both on
        // the running system and while the root is still a build target
        // mounted somewhere else on the host.
        let generations_dir = self
            .root
            .file_name()
            .map_or_else(|| PathBuf::from("generations"), PathBuf::from);
        let link_target = Path::new("..")
            .join("..")
            .join(generations_dir)
            .join(id.to_string());
        utils::symlink_dir(&link_target, &current_view)?;

        println!("Generation {id} recorded as active.");

        Ok(())
    }

    /// Removes Zoi's boot entries for every kernel present in `generation`.
    ///
    /// Called when a generation is pruned, so a bootloader menu does not keep
    /// offering kernels whose files were just deleted. A generation with no
    /// kernel in it (a package-only config, say) is left alone.
    ///
    /// This has to run *before* the generation directory is removed: once it is
    /// gone there is no way to tell which kernels belonged to it. That ordering
    /// is why [`Self::prune_generations`] calls it first.
    ///
    /// # Errors
    ///
    /// Returns an error if the bootloader configuration cannot be rewritten.
    pub fn remove_generation_boot_entries(
        &self,
        generation: &Generation
    ) -> Result<()> {
        let system_root = self.system_root();
        let Ok(kernels) = crate::kernel::discover_kernels(&system_root) else {
            return Ok(());
        };
        let boot = crate::kernel::configured_boot(&system_root);

        let gen_path = self.root.join(generation.id.to_string());
        let gen_boot = gen_path.join("usr/boot");

        for kernel in kernels {
            // Only touch entries whose kernel actually came from this
            // generation. A kernel shared between generations must keep its
            // entry, otherwise pruning an old generation would unboot a newer
            // one.
            let belongs = gen_boot
                .join(
                    kernel
                        .image
                        .file_name()
                        .unwrap_or_else(|| std::ffi::OsStr::new(""))
                )
                .exists();
            if !belongs {
                continue;
            }

            if let Ok(bootloader) = crate::boot::detect_bootloader_in(
                &system_root,
                boot.bootloader.as_ref()
            ) && let Err(e) = bootloader.remove_entry(&kernel.version)
            {
                eprintln!(
                    "Warning: failed to remove boot entry for {}: {}",
                    kernel.version, e
                );
            }
        }

        Ok(())
    }

    /// Reads the active-generation marker.
    ///
    /// # Errors
    ///
    /// Returns an error if the active pointer cannot be read.
    pub fn get_current_generation_id(&self) -> Result<Option<u32>> {
        let current_view = self.current_link();
        if !current_view.exists() || !current_view.is_symlink() {
            return Ok(None);
        }

        let target = fs::read_link(current_view)?;
        let id_str = target
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(|| anyhow!("Invalid generation symlink target"))?;

        Ok(id_str.parse::<u32>().ok())
    }

    /// Locates the kernel and initramfs belonging to a generation.
    ///
    /// # Errors
    ///
    /// Returns an error if the generation record cannot be read.
    pub fn find_boot_assets(
        &self,
        generation: &Generation
    ) -> Result<(PathBuf, PathBuf)> {
        let gen_path = self.root.join(generation.id.to_string());
        let boot_dir = gen_path.join("usr/boot");

        let mut kernel = None;
        let mut initrd = None;

        if boot_dir.exists() {
            for entry in fs::read_dir(boot_dir)? {
                let path = entry?.path();
                if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                    if name.starts_with("vmlinuz")
                        || name.starts_with("bzImage")
                    {
                        kernel = Some(path);
                    } else if name.starts_with("initramfs")
                        || name.starts_with("initrd")
                    {
                        initrd = Some(path);
                    }
                }
            }
        }

        match (kernel, initrd) {
            (Some(k), Some(i)) => Ok((k, i)),
            _ => Err(anyhow!(
                "Could not find kernel and initrd in generation {}",
                generation.id
            ))
        }
    }

    /// Deletes all but the `limit` most recent unpinned generations. Pinned
    /// ones do not count.
    ///
    /// # Errors
    ///
    /// Returns an error if a pruned generation's bootloader entries or its
    /// directory cannot be removed.
    pub fn prune_generations(&self, limit: u32) -> Result<()> {
        if limit == 0 {
            return Ok(());
        }

        let mut gens = self.list_generations()?;
        gens.retain(|g| !g.pinned);
        if gens.len() <= limit as usize {
            return Ok(());
        }

        let current_id = self.get_current_generation_id()?.unwrap_or(0);

        // Ensure sorted by ID, oldest first
        gens.sort_by_key(|g| g.id);

        let to_remove_count = gens.len() - limit as usize;
        let mut removed = 0;

        for generation in gens {
            if removed >= to_remove_count {
                break;
            }

            // Never prune the active generation
            if generation.id == current_id {
                continue;
            }

            println!("Pruning old generation {}...", generation.id);

            // Boot entries go first. Once the generation directory is gone
            // there is no way to tell which kernels belonged to it, so a stale
            // entry would survive pointing at files that no longer exist.
            if let Err(e) = self.remove_generation_boot_entries(&generation) {
                eprintln!(
                    "Warning: failed to remove boot entries for generation \
                     {}: {}",
                    generation.id, e
                );
            }

            let gen_path = self.root.join(generation.id.to_string());
            if let Err(e) = fs::remove_dir_all(&gen_path) {
                eprintln!(
                    "Warning: failed to delete generation directory {}: {}",
                    gen_path.display(),
                    e
                );
            }

            removed += 1;
        }

        Ok(())
    }

    /// Marks a generation as exempt from pruning, or unmarks it.
    ///
    /// # Errors
    ///
    /// Returns an error if the generation does not exist, or if its record
    /// cannot be rewritten.
    pub fn pin_generation(&self, id: u32, pinned: bool) -> Result<()> {
        let mut generation = self.read_generation(id)?;
        generation.pinned = pinned;
        self.write_record(&generation)?;

        if pinned {
            println!("Generation {id} pinned successfully.");
        } else {
            println!("Generation {id} unpinned successfully.");
        }

        Ok(())
    }
}
