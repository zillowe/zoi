//! The steps' counts for Limine, which cannot count.
//!
//! They are files on its boot partition, in [`DIR`]. In the initramfs of every
//! start, `/usr/lib/zoi/boot-watch` counts the start there and has Limine
//! start the first step with tries left next: with UEFI through the variable
//! `LoaderEntryDefault`, with BIOS by putting a prepared `limine.conf` in
//! place, whose menu waits for the user. Everything it needs for that is
//! written here, as it only has a shell:
//!
//! - `steps`: the ids in their order, the last one [`super::STOP_ID`];
//! - `tries`: how often each is tried;
//! - `<id>.n`: how often one was started since it last started well;
//! - `<id>.efi`: the content of `LoaderEntryDefault` that starts it;
//! - `<id>.conf`: the `limine.conf` that offers it;
//! - `config`: where that goes, a path on the partition in each line;
//! - `current`: the id that starts next, when it is not the first;
//! - `armed`: the id of a new kernel that was not seen starting yet. Limine
//!   starts it once, and the next step after that. When that one runs, the new
//!   kernel has lost a try and is started once more, until it has none left: so
//!   also one that never gets to its initramfs is given up;
//! - `asleep`: is there while the computer hibernates. Nothing is written then.
//!
//! The variables are only written when a kernel is new or a start failed.
//! `LoaderEntryDefault` with something else than one of the `.efi` files is the
//! user's (`bootctl set-default`): it stays, and nothing is counted. When it
//! names no entry of the menu, such as one of a system that was here before,
//! it is nobody's: Zoi removes it when it writes the menu, and at a good start.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use super::Count;
use crate::limine::LoaderVariables;

/// The directory on the boot partition.
pub const DIR: &str = "zoi-boot";

/// The variable naming what Limine starts.
const DEFAULT_VARIABLE: &str = "LoaderEntryDefault";

/// A step, as Limine finds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    /// Its id.
    pub id: String,
    /// The path of its entry in the menu.
    pub path: String,
    /// The `limine.conf` that offers it; without one, only with UEFI.
    pub config: Option<String>
}

/// The counts on the boot partition.
pub struct State {
    /// [`DIR`] there (a host path).
    dir: PathBuf,
    /// The variables of this machine, when it has them and runs this system.
    variables: Option<LoaderVariables>
}

impl State {
    /// Those on the partition mounted at `partition` (a host path).
    #[must_use]
    pub fn on(partition: &Path, variables: Option<LoaderVariables>) -> Self {
        Self {
            dir: partition.join(DIR),
            variables
        }
    }

    /// The content of the file `name`.
    fn read(&self, name: &str) -> Option<String> {
        fs::read_to_string(self.dir.join(name))
            .ok()
            .map(|text| text.trim().to_string())
            .filter(|text| !text.is_empty())
    }

    /// Writes the file `name`, if it is not the same already.
    fn write_file(&self, name: &str, content: &[u8]) -> Result<()> {
        let path = self.dir.join(name);
        if fs::read(&path).is_ok_and(|current| current == content) {
            return Ok(());
        }
        zoi_core::atomic::write(&path, content, 0o644)
    }

    /// Deletes the file `name`.
    fn remove(&self, name: &str) -> Result<()> {
        let path = self.dir.join(name);
        match fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                Err(e).with_context(|| format!("removing {}", path.display()))
            }
            _ => Ok(())
        }
    }

    /// The ids of the steps, without the last, at which it stops.
    fn steps(&self) -> Vec<String> {
        self.read("steps")
            .unwrap_or_default()
            .lines()
            .filter(|id| *id != super::STOP_ID)
            .map(str::to_string)
            .collect()
    }

    /// How often each step was started since it last started well.
    #[must_use]
    pub fn counts(&self) -> Vec<Count> {
        self.steps()
            .into_iter()
            .map(|id| Count {
                used: self
                    .read(&format!("{id}.n"))
                    .and_then(|n| n.parse().ok())
                    .unwrap_or(0),
                id
            })
            .collect()
    }

    /// The path of the entry of the step `id`, as Limine is told it.
    #[cfg(all(test, unix))]
    pub(crate) fn offers(&self, id: &str) -> Option<String> {
        let data = fs::read(self.dir.join(format!("{id}.efi"))).ok()?;
        LoaderVariables::text(&data)
    }

    /// Writes what the initramfs needs for `steps`, the last of which is the
    /// one at which it stops, with `tries` each. `configs` are the places of
    /// `limine.conf` on the partition. The counts of steps that stay are kept.
    /// Then puts the right one in place ([`Self::choose`]).
    ///
    /// # Errors
    ///
    /// Returns an error if a file or variable cannot be written.
    pub fn write(
        &self,
        steps: &[Step],
        tries: u32,
        configs: &[String]
    ) -> Result<()> {
        fs::create_dir_all(&self.dir)
            .with_context(|| format!("creating {}", self.dir.display()))?;
        // By the files as they were when it was set.
        let foreign = self.is_foreign();
        let mut names = vec![
            "steps".to_string(),
            "tries".to_string(),
            "config".to_string(),
            "current".to_string(),
            "armed".to_string(),
            "asleep".to_string(),
        ];
        for step in steps {
            let id = &step.id;
            names.push(format!("{id}.n"));
            names.push(format!("{id}.efi"));
            self.write_file(
                &format!("{id}.efi"),
                &LoaderVariables::content(&step.path)
            )?;
            if let Some(config) = &step.config {
                names.push(format!("{id}.conf"));
                self.write_file(&format!("{id}.conf"), config.as_bytes())?;
            }
        }
        self.write_file("tries", format!("{tries}\n").as_bytes())?;
        self.write_file("config", (configs.join("\n") + "\n").as_bytes())?;
        // Last: it names the others.
        let ids: Vec<&str> = steps.iter().map(|s| s.id.as_str()).collect();
        self.write_file("steps", (ids.join("\n") + "\n").as_bytes())?;
        for file in fs::read_dir(&self.dir)?.flatten() {
            let name = file.file_name().to_string_lossy().into_owned();
            if !names.contains(&name) {
                self.remove(&name)?;
            }
        }
        if self
            .read("armed")
            .is_some_and(|id| !ids.contains(&id.as_str()))
        {
            self.remove("armed")?;
        }
        self.choose_unless(foreign)
    }

    /// Whether the variable naming what starts is not Zoi's but the user's.
    #[must_use]
    pub fn is_foreign(&self) -> bool {
        let Some(variables) = &self.variables else {
            return false;
        };
        let Some(now) = variables.get(DEFAULT_VARIABLE) else {
            return false;
        };
        !fs::read_dir(&self.dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|file| file.path())
            .filter(|path| path.extension().is_some_and(|end| end == "efi"))
            .filter_map(|path| fs::read(path).ok())
            .any(|data| LoaderVariables::text(&data).as_ref() == Some(&now))
    }

    /// Forgets what was to start when that is not Zoi's, and names no entry of
    /// the menu in the `limine.conf` `menu`.
    ///
    /// # Errors
    ///
    /// Returns an error if the variable cannot be removed.
    pub fn forget_lost_default(&self, menu: &str) -> Result<()> {
        if let Some(variables) = &self.variables
            && let Some(now) = variables.get(DEFAULT_VARIABLE)
            && self.is_foreign()
            && !crate::limine::names_entry(menu, &now)
        {
            variables.clear(DEFAULT_VARIABLE)?;
        }
        Ok(())
    }

    /// Nothing is counted any more: the first entry starts.
    ///
    /// # Errors
    ///
    /// Returns an error if a file or variable cannot be removed.
    pub fn remove_all(&self) -> Result<()> {
        if !self.dir.is_dir() {
            return Ok(());
        }
        if let Some(variables) = &self.variables
            && variables.is_set(DEFAULT_VARIABLE)
            && !self.is_foreign()
        {
            variables.clear(DEFAULT_VARIABLE)?;
        }
        fs::remove_dir_all(&self.dir)
            .with_context(|| format!("removing {}", self.dir.display()))
    }

    /// The first step with tries left, else the one at which it stops. The
    /// same as `choose` in `boot-watch`.
    fn next(&self) -> String {
        let tries =
            self.read("tries").and_then(|n| n.parse().ok()).unwrap_or(0);
        self.counts()
            .into_iter()
            .find(|count| count.used < tries)
            .map_or_else(|| super::STOP_ID.to_string(), |count| count.id)
    }

    /// Has Limine start the first step with tries left next, unless a new
    /// kernel waits for its first start. With BIOS, the normal `limine.conf`
    /// is in place for the first step already.
    ///
    /// # Errors
    ///
    /// Returns an error if a file or variable cannot be written.
    pub fn choose(&self) -> Result<()> {
        self.choose_unless(self.is_foreign())
    }

    /// [`Self::choose`], unless what starts is the user's choice (`foreign`).
    fn choose_unless(&self, foreign: bool) -> Result<()> {
        if foreign || self.read("armed").is_some() {
            return Ok(());
        }
        let next = self.next();
        let first = self.steps().first() == Some(&next);
        if let Some(variables) = &self.variables {
            if !first {
                variables.set_content(
                    DEFAULT_VARIABLE,
                    &fs::read(self.dir.join(format!("{next}.efi")))?
                )?;
            } else if variables.is_set(DEFAULT_VARIABLE) {
                variables.clear(DEFAULT_VARIABLE)?;
            }
        } else if let Some(config) = self.read(&format!("{next}.conf"))
            && (!first || self.read("current").is_some())
        {
            let partition = self.dir.parent().unwrap_or(&self.dir);
            for file in self.read("config").unwrap_or_default().lines() {
                let path = partition.join(file.trim_start_matches('/'));
                zoi_core::atomic::write(&path, format!("{config}\n"), 0o644)?;
            }
        }
        if first {
            self.remove("current")
        } else {
            self.write_file("current", format!("{next}\n").as_bytes())
        }
    }

    /// The first step's kernel is new: Limine starts it once, and the next
    /// step after that, until its initramfs says that it got there. Only with
    /// UEFI, and only when there is another step.
    ///
    /// # Errors
    ///
    /// Returns an error if a file or variable cannot be written.
    pub fn arm(&self) -> Result<()> {
        let steps = self.steps();
        let (Some(variables), Some(first), Some(second)) =
            (&self.variables, steps.first(), steps.get(1))
        else {
            return Ok(());
        };
        if self.is_foreign() {
            return Ok(());
        }
        let content = |id: &str| fs::read(self.dir.join(format!("{id}.efi")));
        // The way back comes first: a failure in between is harmless.
        self.write_file("current", format!("{second}\n").as_bytes())?;
        self.write_file("armed", format!("{first}\n").as_bytes())?;
        variables.set_content(DEFAULT_VARIABLE, &content(second)?)?;
        variables.set_content("LoaderEntryOneShot", &content(first)?)
    }

    /// Whether the step `id` waits to be seen starting ([`Self::arm`]).
    #[must_use]
    pub fn waits_for(&self, id: &str) -> bool {
        self.read("armed").as_deref() == Some(id)
    }

    /// The computer hibernates, or does not any more. A new kernel still has
    /// its first start then.
    ///
    /// # Errors
    ///
    /// Returns an error if a file or variable cannot be changed.
    pub fn set_asleep(&self, asleep: bool) -> Result<()> {
        if !self.dir.is_dir() {
            return Ok(());
        }
        if asleep {
            return self.write_file("asleep", b"1\n");
        }
        if self.read("asleep").is_none() {
            return Ok(());
        }
        self.remove("asleep")?;
        if self.read("armed").is_some() {
            self.arm()?;
        }
        Ok(())
    }

    /// Forgets the counts of the steps `ids`, or all of them, and that one of
    /// them waited for its first start.
    ///
    /// # Errors
    ///
    /// Returns an error if a file or variable cannot be changed.
    pub fn forget(&self, ids: Option<&[String]>) -> Result<()> {
        if !self.dir.is_dir() {
            return Ok(());
        }
        let concerns = |id: &String| ids.is_none_or(|ids| ids.contains(id));
        for id in self.steps().iter().filter(|id| concerns(id)) {
            self.remove(&format!("{id}.n"))?;
        }
        if self.read("armed").is_some_and(|id| concerns(&id)) {
            self.remove("armed")?;
        }
        self.choose()
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// A step with a `limine.conf` that only says what it is.
    fn step(id: &str) -> Step {
        Step {
            id: id.to_string(),
            path: format!("Parlex/{id}"),
            config: Some(format!("# offers {id}"))
        }
    }

    /// The counts of a partition with three steps.
    fn partition(uefi: bool) -> (tempfile::TempDir, State) {
        let dir = tempfile::tempdir().expect("tempdir");
        let variables = uefi.then(|| {
            let efi = dir.path().join("sys/firmware/efi/efivars");
            fs::create_dir_all(&efi).expect("efivars");
            LoaderVariables::in_dir(efi)
        });
        let state = State::on(dir.path(), variables);
        fs::write(dir.path().join("limine.conf"), "# offers a\n")
            .expect("config");
        state
            .write(
                &[step("a"), step("b"), step(super::super::STOP_ID)],
                2,
                &["/limine.conf".to_string()]
            )
            .expect("write");
        (dir, state)
    }

    /// What `LoaderEntryDefault` names, if it is set.
    fn default(state: &State) -> Option<String> {
        let variables = state.variables.as_ref()?;
        variables.get(DEFAULT_VARIABLE)
    }

    #[test]
    fn the_first_step_with_tries_left_starts() {
        let (_dir, state) = partition(true);
        assert_eq!(default(&state), None, "nothing is written for nothing");
        let count = |id: &str, n: u32| {
            fs::write(state.dir.join(format!("{id}.n")), n.to_string())
                .expect("count");
            state.choose().expect("choose");
        };
        count("a", 1);
        assert_eq!(default(&state), None);
        count("a", 2);
        assert_eq!(default(&state).as_deref(), Some("Parlex/b"));
        count("b", 2);
        assert_eq!(default(&state).as_deref(), Some("Parlex/zoios-stop"));
        // The second one starts well, after the user chose it: the first is
        // still what does not start.
        state.forget(Some(&["b".to_string()])).expect("forget");
        assert_eq!(default(&state).as_deref(), Some("Parlex/b"));
        assert_eq!(state.counts().first().map(|c| c.used), Some(2));
        // The user tries the first one again.
        state.forget(None).expect("forget");
        assert_eq!(default(&state), None);
        assert!(!state.dir.join("current").exists());
    }

    #[test]
    fn with_bios_another_menu_is_put_in_place() {
        let (dir, state) = partition(false);
        let config = || {
            fs::read_to_string(dir.path().join("limine.conf")).expect("read")
        };
        assert_eq!(config(), "# offers a\n");
        fs::write(state.dir.join("a.n"), "2").expect("count");
        state.choose().expect("choose");
        assert_eq!(config(), "# offers b\n");
        state.forget(None).expect("forget");
        assert_eq!(config(), "# offers a\n");
        // No kernel can be tried only once.
        state.arm().expect("arm");
        assert!(!state.dir.join("armed").exists());
    }

    #[test]
    fn a_new_kernel_is_started_once_with_the_way_back_set() {
        let (_dir, state) = partition(true);
        state.arm().expect("arm");
        assert_eq!(default(&state).as_deref(), Some("Parlex/b"));
        let variables = state.variables.as_ref().expect("variables");
        assert_eq!(
            variables.get("LoaderEntryOneShot").as_deref(),
            Some("Parlex/a")
        );
        // Writing the menu again before the restart changes nothing.
        state.choose().expect("choose");
        assert_eq!(default(&state).as_deref(), Some("Parlex/b"));
        state.forget(Some(&["a".to_string()])).expect("forget");
        assert_eq!(default(&state), None);
    }

    #[test]
    fn counts_of_steps_that_go_are_forgotten() {
        let (_dir, state) = partition(true);
        for id in ["a", "b"] {
            fs::write(state.dir.join(format!("{id}.n")), "1").expect("count");
        }
        state
            .write(&[step("c"), step("b"), step("zoios-stop")], 2, &[])
            .expect("write");
        assert_eq!(
            state.counts(),
            [
                Count {
                    id: "c".to_string(),
                    used: 0
                },
                Count {
                    id: "b".to_string(),
                    used: 1
                }
            ]
        );
        assert!(!state.dir.join("a.n").exists());
        assert!(!state.dir.join("a.efi").exists());
        state.remove_all().expect("remove");
        assert!(!state.dir.exists());
    }

    /// `boot-watch` with the arguments `args`, in a system under `root`.
    fn boot_watch(root: &Path, args: &[&str]) -> std::process::Output {
        let script = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../daemon/boot/boot-watch");
        std::process::Command::new("sh")
            .arg(script)
            .args(args)
            .env("ZOI_BOOT_ROOT", root)
            .env("ZOI_BOOT_PAUSE", "1")
            .output()
            .expect("sh")
    }

    /// Counts a start of the step `id`. Whether it took a try, so that it is
    /// restarted.
    fn start(dir: &Path, id: &str) -> bool {
        begin(dir, id) == Some(0)
    }

    /// Counts a start of the step `id`: 0 when it took a try, 2 when the new
    /// kernel is to start instead, at once.
    fn begin(dir: &Path, id: &str) -> Option<i32> {
        let partition = dir.display().to_string();
        boot_watch(dir, &["count-in", &partition, id]).status.code()
    }

    /// Makes `dir` the root of an initramfs.
    fn in_initramfs(dir: &Path) {
        fs::create_dir_all(dir.join("etc")).expect("dir");
        fs::write(dir.join("etc/initrd-release"), "").expect("release");
    }

    /// What Limine starts now, by its variables: it erases the one for a
    /// single start.
    fn limine(state: &State) -> String {
        let variables = state.variables.as_ref().expect("variables");
        let once = variables.get("LoaderEntryOneShot");
        variables.clear("LoaderEntryOneShot").expect("clear");
        let id = |path: Option<String>| {
            path.and_then(|path| path.strip_prefix("Parlex/").map(String::from))
        };
        id(once)
            .or_else(|| id(variables.get(DEFAULT_VARIABLE)))
            .unwrap_or_else(|| "a".to_string())
    }

    /// The starts of each step.
    fn used(state: &State) -> Vec<u32> {
        state.counts().iter().map(|count| count.used).collect()
    }

    /// The initramfs' shell script and this file agree at every step.
    #[test]
    fn the_initramfs_counts_and_chooses_alike() {
        let (dir, state) = partition(true);
        let stop = Some("Parlex/zoios-stop");
        for (id, took, counts, next) in [
            ("a", true, [1, 0], None),
            ("a", true, [2, 0], Some("Parlex/b")),
            ("b", true, [2, 1], Some("Parlex/b")),
            ("b", true, [2, 2], stop),
            // Started by hand, it takes no try, whatever it does.
            ("a", false, [2, 2], stop)
        ] {
            assert_eq!(start(dir.path(), id), took, "{id} {counts:?}");
            assert_eq!(used(&state), counts, "{id}");
            assert_eq!(default(&state).as_deref(), next, "{id} {counts:?}");
            // Zoi has nothing to change about it.
            state.choose().expect("choose");
            assert_eq!(default(&state).as_deref(), next, "{id} {counts:?}");
        }
        state.forget(None).expect("forget");
        assert_eq!(default(&state), None);
    }

    /// Whatever is on the partition and in the firmware, a computer on which
    /// nothing starts restarts by itself only as often as there are tries.
    #[test]
    fn a_computer_on_which_nothing_starts_comes_to_rest() {
        let mut cases = Vec::new();
        for counts in [["", ""], ["2", ""], ["2", "2"], ["?", "9"]] {
            for current in ["", "b", "zoios-stop", "?"] {
                for variable in ["", "a", "b", "zoios-stop", "Windows"] {
                    for armed in ["", "a", "?"] {
                        cases.push((counts, current, variable, armed));
                    }
                }
            }
        }
        std::thread::scope(|scope| {
            for part in cases.chunks(cases.len().div_ceil(8)) {
                scope.spawn(move || {
                    for case in part {
                        comes_to_rest(*case);
                    }
                });
            }
        });
    }

    /// One state of [`a_computer_on_which_nothing_starts_comes_to_rest`].
    fn comes_to_rest(case: ([&str; 2], &str, &str, &str)) {
        let (counts, current, variable, armed) = case;
        let (dir, state) = partition(true);
        in_initramfs(dir.path());
        for (name, text) in [
            ("a.n", counts[0]),
            ("b.n", counts[1]),
            ("current", current),
            ("armed", armed)
        ] {
            if !text.is_empty() {
                fs::write(state.dir.join(name), text).expect("write");
            }
        }
        if !variable.is_empty() {
            let variables = state.variables.as_ref().expect("variables");
            let path = format!("Parlex/{variable}");
            variables
                .set_content(DEFAULT_VARIABLE, &LoaderVariables::content(&path))
                .expect("set");
        }
        let mut restarts = 0;
        loop {
            let id = limine(&state);
            if id == "zoios-stop"
                || id == "Windows"
                || begin(dir.path(), &id) == Some(1)
            {
                break;
            }
            restarts += 1;
            assert!(restarts <= 4, "{case:?}");
        }
    }

    #[test]
    fn what_cannot_be_counted_is_not_restarted() {
        let (dir, state) = partition(true);
        let has_all = |id: &str| start(dir.path(), id);
        // An entry of a menu whose steps were not written.
        assert!(!has_all("new"));
        fs::write(state.dir.join("tries"), "").expect("write");
        assert!(!has_all("a"));
        fs::write(state.dir.join("tries"), "2").expect("write");
        fs::write(state.dir.join("asleep"), "1").expect("write");
        assert!(!has_all("a"));
        assert_eq!(used(&state), [0, 0]);
        fs::remove_file(state.dir.join("asleep")).expect("remove");
        assert!(has_all("a"));
        fs::remove_file(state.dir.join("steps")).expect("remove");
        assert!(!has_all("a"));
        fs::remove_dir_all(&state.dir).expect("remove");
        assert!(!has_all("a"));
    }

    #[test]
    fn a_lost_variable_is_written_again() {
        let (dir, state) = partition(true);
        for _ in 0..2 {
            assert!(start(dir.path(), "a"));
        }
        assert_eq!(default(&state).as_deref(), Some("Parlex/b"));
        let variables = state.variables.as_ref().expect("variables");
        variables.clear(DEFAULT_VARIABLE).expect("lost");
        // The first one starts again, for once, and hangs.
        assert!(!start(dir.path(), &limine(&state)));
        assert_eq!(used(&state), [2, 0]);
        assert_eq!(limine(&state), "b");
    }

    #[test]
    fn the_users_default_stays_and_nothing_is_counted() {
        let (dir, state) = partition(true);
        let variables = state.variables.as_ref().expect("variables");
        variables
            .set_content(DEFAULT_VARIABLE, &LoaderVariables::content("Windows"))
            .expect("set");
        assert!(!start(dir.path(), "a"));
        state.choose().expect("choose");
        state.arm().expect("arm");
        state.forget(None).expect("forget");
        assert_eq!(default(&state).as_deref(), Some("Windows"));
        assert_eq!(variables.get("LoaderEntryOneShot"), None);
        assert_eq!(used(&state), [0, 0]);
        state.remove_all().expect("remove");
        assert_eq!(default(&state).as_deref(), Some("Windows"));
    }

    #[test]
    fn a_new_kernel_that_dies_at_once_is_given_up_after_its_tries() {
        let (dir, state) = partition(true);
        state.arm().expect("arm");
        assert_eq!(limine(&state), "a");
        // The next start gets to the initramfs of the second step, which
        // works. The new kernel is tried once more.
        assert_eq!(limine(&state), "b");
        assert!(start(dir.path(), "b"));
        assert_eq!(used(&state), [1, 1]);
        assert!(state.waits_for("a"));
        state.forget(Some(&["b".to_string()])).expect("good");
        assert_eq!(limine(&state), "a");
        assert_eq!(limine(&state), "b");
        assert!(start(dir.path(), "b"));
        state.forget(Some(&["b".to_string()])).expect("good");
        assert_eq!(used(&state), [2, 0]);
        assert!(!state.waits_for("a"));
        assert_eq!(limine(&state), "b");

        // One that gets there is tried like any other.
        state.forget(None).expect("forget");
        state.arm().expect("arm");
        assert!(start(dir.path(), &limine(&state)));
        assert_eq!(used(&state), [1, 0]);
        assert_eq!(limine(&state), "a");
    }

    /// Someone who starts Windows after each update still gets new kernels.
    #[test]
    fn a_new_kernel_starts_at_once_when_another_system_came_first() {
        let (dir, state) = partition(true);
        in_initramfs(dir.path());
        for _ in 0..3 {
            state.arm().expect("arm");
            // Limine forgets what was to start once, and Windows starts.
            assert_eq!(limine(&state), "a");
            // Then the older kernel, which does not go on.
            assert_eq!(limine(&state), "b");
            assert_eq!(begin(dir.path(), "b"), Some(2));
            assert_eq!(used(&state), [1, 0]);
            assert_eq!(limine(&state), "a");
            assert_eq!(begin(dir.path(), "a"), Some(0));
            assert!(!state.waits_for("a"));
            state.forget(Some(&["a".to_string()])).expect("good");
            assert_eq!(used(&state), [0, 0]);
            assert_eq!(limine(&state), "a");
        }
        // One that dies at once is given up after its tries.
        state.arm().expect("arm");
        for start in [Some(2), Some(0)] {
            assert_eq!(limine(&state), "a");
            assert_eq!(limine(&state), "b");
            assert_eq!(begin(dir.path(), "b"), start);
        }
        assert_eq!(used(&state), [2, 1]);
        assert!(!state.waits_for("a"));
        assert_eq!(limine(&state), "b");
    }

    #[test]
    fn what_an_earlier_system_was_to_start_is_forgotten() {
        let (dir, state) = partition(true);
        let menu = "timeout: 3\n/+Parlex\n//Linux 7.3.1\n/Windows\n";
        let variables = state.variables.as_ref().expect("variables");
        let set = |value: &str| {
            variables
                .set_content(DEFAULT_VARIABLE, &LoaderVariables::content(value))
                .expect("set");
            state.forget_lost_default(menu).expect("forget");
            default(&state)
        };
        // The user's choice, and Zoi's.
        assert_eq!(set("Windows").as_deref(), Some("Windows"));
        assert!(!start(dir.path(), "a"));
        assert_eq!(set("Parlex/b").as_deref(), Some("Parlex/b"));
        assert_eq!(set("Parlex/Linux 6.1.0"), None);
        assert!(start(dir.path(), "a"));
    }

    #[test]
    fn a_new_kernel_keeps_its_first_start_when_another_is_chosen() {
        let (dir, state) = partition(true);
        state
            .write(
                &[step("a"), step("b"), step("c"), step("zoios-stop")],
                2,
                &[]
            )
            .expect("write");
        state.arm().expect("arm");
        limine(&state);
        assert!(!start(dir.path(), "c"));
        assert_eq!(used(&state), [0, 0, 0]);
        assert_eq!(limine(&state), "a");
        // Nor does the computer lose it by hibernating.
        state.set_asleep(true).expect("asleep");
        assert!(!start(dir.path(), "a"));
        state.set_asleep(false).expect("awake");
        assert_eq!(used(&state), [0, 0, 0]);
        assert_eq!(limine(&state), "a");
    }

    #[test]
    fn with_bios_the_initramfs_offers_the_next_step() {
        let (dir, state) = partition(false);
        let config = || {
            fs::read_to_string(dir.path().join("limine.conf")).expect("read")
        };
        start(dir.path(), "a");
        assert_eq!(config(), "# offers a\n");
        start(dir.path(), "a");
        assert_eq!(config().trim(), "# offers b");
        state.forget(None).expect("forget");
        assert_eq!(config(), "# offers a\n");
    }

    /// A system whose start `boot-watch` watches, with `cmdline`. When
    /// `counted` is given, systemd-boot says that its entry is named so.
    fn starting(cmdline: &str, counted: Option<&str>) -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        for sub in [
            "proc/sys/kernel",
            "run/zoi",
            "run/systemd/ask-password",
            "run/systemd/units",
            "sys/class/watchdog/watchdog0",
            "sys/firmware/efi/efivars"
        ] {
            fs::create_dir_all(dir.path().join(sub)).expect("dir");
        }
        let write = |file: &str, text: &str| {
            fs::write(dir.path().join(file), text).expect("write");
        };
        write("proc/cmdline", cmdline);
        write("proc/diskstats", "");
        write("proc/sys/kernel/panic", "0\n");
        write("sys/class/watchdog/watchdog0/nowayout", "0\n");
        if let Some(name) = counted {
            LoaderVariables::in_dir(
                dir.path().join("sys/firmware/efi/efivars")
            )
            .set_content("LoaderBootCountPath", &LoaderVariables::content(name))
            .expect("variable");
        }
        dir
    }

    /// The status `boot-watch` ends with, 3 when it would restart.
    fn watched(dir: &tempfile::TempDir) -> Option<i32> {
        boot_watch(dir.path(), &["watch"]).status.code()
    }

    /// The initramfs only ends after `zoi-boot-count.service`, so the watching
    /// there takes no try itself.
    #[test]
    fn the_watching_counts_nothing_in_the_initramfs() {
        let system = starting(
            &format!("{PARAMS} zoi.boot.step=a zoi.boot.disk=x"),
            None
        );
        in_initramfs(system.path());
        assert_eq!(watched(&system), Some(0));
        let run = system.path().join("run/zoi");
        assert!(!run.join("boot-counting").exists());
        // It knows of a try that was taken.
        fs::write(run.join("boot-counted"), "").expect("counted");
        assert_eq!(watched(&system), Some(3));
    }

    /// What `boot-watch` needs of [`crate::steps::watch_params`].
    const PARAMS: &str = "zoi.boot.tries=2 zoi.boot.timeout=2 \
                          zoi.boot.watchdog=60 panic=0 zoi.boot.panic=30";

    #[test]
    fn a_start_without_progress_ends_when_it_took_a_try() {
        let restarts = Some(3);
        let entry = "\\loader\\entries\\zoios-7.3.1-1+1-1.conf";
        let armed = |dir: &tempfile::TempDir| {
            let read = |file: &str| {
                fs::read_to_string(dir.path().join(file)).unwrap_or_default()
            };
            (
                read("proc/sys/kernel/panic").trim() == "30",
                read("run/systemd/system.conf.d/00-zoi.conf")
                    == "[Manager]\nRuntimeWatchdogSec=60\n"
            )
        };
        for counted in [
            starting(PARAMS, Some(entry)),
            starting(PARAMS, Some("\\EFI\\Linux\\zoios-7.3.1-1+0-2.efi")),
            starting(&format!("{PARAMS} zoi.boot.counted"), None)
        ] {
            assert_eq!(watched(&counted), restarts);
            assert_eq!(armed(&counted), (true, true));
            // Then the start is good after all.
            let _ = boot_watch(counted.path(), &["good"]);
            assert_eq!(armed(&counted), (false, false));
        }
        // Nothing says that a try was taken, or none was left.
        for name in [
            None,
            Some("\\loader\\entries\\zoios-7.3.1-1.conf"),
            Some("\\loader\\entries\\zoios-7.3.1-1+2.conf"),
            Some("\\loader\\entries\\zoios-7.3.1-1+0-3.conf"),
            Some("\\loader\\entries\\zoios-7.3.1-1+0-x.conf"),
            Some("")
        ] {
            let start = starting(PARAMS, name);
            assert_eq!(watched(&start), Some(0), "{name:?}");
            assert_eq!(armed(&start), (false, false), "{name:?}");
        }
        // Turned off, asked for a shell, or a disk's password is awaited.
        assert_eq!(watched(&starting("quiet", Some(entry))), Some(0));
        for more in ["zoi.boot.tries=2 zoi.boot.timeout=0", "rescue"] {
            let cmdline = if more == "rescue" {
                format!("{more} {PARAMS}")
            } else {
                more.to_string()
            };
            assert_eq!(watched(&starting(&cmdline, Some(entry))), Some(0));
        }
        let asks = starting(PARAMS, Some(entry));
        fs::write(asks.path().join("run/systemd/ask-password/ask.x"), "")
            .expect("question");
        let good = asks.path().join("run/zoi/boot-good");
        let timer = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs(5));
            fs::write(good, "").expect("good");
        });
        assert_eq!(watched(&asks), Some(0));
        timer.join().expect("timer");
        // A count that was interrupted is not known.
        let half = starting(PARAMS, Some(entry));
        fs::write(half.path().join("run/zoi/boot-counting"), "").expect("x");
        assert_eq!(watched(&half), Some(0));
        // A watchdog that cannot be stopped again is left alone.
        let fixed = starting(PARAMS, Some(entry));
        fs::write(
            fixed.path().join("sys/class/watchdog/watchdog0/nowayout"),
            "1\n"
        )
        .expect("nowayout");
        assert_eq!(watched(&fixed), restarts);
        assert_eq!(armed(&fixed), (true, false));
    }

    /// Whether `boot-watch check` calls a system good in which `systemctl`
    /// finds the units `active` and the logins `logins`, and the graphical
    /// target is `graphical`. It gives up at once.
    fn is_good(active: &[&str], logins: &str, graphical: &str) -> bool {
        let dir = tempfile::tempdir().expect("tempdir");
        let tool = |name: &str, text: &str| {
            use std::os::unix::fs::PermissionsExt;
            let path = dir.path().join(name);
            fs::write(&path, format!("#!/bin/sh\n{text}\n")).expect("tool");
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755))
                .expect("chmod");
        };
        tool(
            "systemctl",
            &format!(
                "case \"$*\" in\n*is-active*) for last; do :; done; case \" \
                 {} \" in *\" $last \"*) exit 0 ;; esac; exit 3 ;;\n*show*) \
                 echo '{graphical}' ;;\n*' cat '*) exit 0 ;;\n*list-units*) \
                 printf '%s' '{logins}' ;;\nesac",
                active.join(" ")
            )
        );
        // Ends the waiting.
        tool("sleep", "[ \"$1\" = 0 ] || kill $PPID");
        let script = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../daemon/boot/boot-watch");
        let path = std::env::var("PATH").unwrap_or_default();
        std::process::Command::new("sh")
            .arg(script)
            .arg("check")
            .env("PATH", format!("{}:{path}", dir.path().display()))
            .env("ZOI_BOOT_ROOT", dir.path())
            .env("ZOI_BOOT_HOLD", "0")
            .output()
            .expect("sh")
            .status
            .success()
    }

    #[test]
    fn a_start_is_good_when_the_login_is_there() {
        const BASE: [&str; 3] = [
            "dbus.service",
            "systemd-logind.service",
            "systemd-user-sessions.service"
        ];
        let with = |more: &'static str| {
            let mut units = BASE.to_vec();
            units.push(more);
            units
        };
        let getty = "getty@tty1.service loaded active running x";
        let ssh = "sshd.service loaded active running x";
        // A server, while multi-user.target still waits for a slow service.
        let none = "ActiveState=inactive";
        assert!(is_good(&BASE, getty, none));
        assert!(is_good(&BASE, ssh, none));
        assert!(is_good(&BASE, "", none), "made without a login");
        assert!(!is_good(&BASE, "sshd.service loaded failed x", none));
        assert!(!is_good(&["dbus.service"], getty, none));
        // A desktop, whose target waits, too.
        let queued = "Job=214\nActiveState=inactive";
        assert!(!is_good(&BASE, getty, queued));
        assert!(is_good(&with("display-manager.service"), "", queued));
        assert!(!is_good(&BASE, getty, "ActiveState=active"));
        // A shell for emergencies is no login.
        assert!(!is_good(&with("emergency.target"), getty, none));
    }
}
