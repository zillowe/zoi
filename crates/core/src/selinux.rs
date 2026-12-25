//! `SELinux` labels for the files Zoi puts on the system.
//!
//! A file made under a temporary name takes its directory's label, which for
//! many (`/etc/shadow`, a service's program) is not the one the policy has
//! for it, and the service could then not use it. [`label_as`] gives a file
//! its label before it is renamed into place, so it never has another.
//!
//! Labels are looked up with `libselinux`, which is loaded when it is there:
//! Zoi also runs where it is not. They are written whenever the system has a
//! policy that is not turned off, also while `SELinux` is not running, so
//! that a new system, or one that is about to turn it on, has them.

use std::path::{Path, PathBuf};

/// The configuration of `SELinux`, relative to the system root.
const CONFIG: &str = "etc/selinux/config";

/// The list of labels of the policy the system under `root` uses; `None`
/// without a policy, or when its configuration turns `SELinux` off.
#[must_use]
pub fn file_contexts(root: &Path) -> Option<PathBuf> {
    let config = std::fs::read_to_string(root.join(CONFIG)).ok()?;
    let policy = active_policy(&config)?;
    let path = root
        .join("etc/selinux")
        .join(policy)
        .join("contexts/files/file_contexts");
    path.is_file().then_some(path)
}

/// The policy an `/etc/selinux/config` names, unless it turns `SELinux` off.
fn active_policy(config: &str) -> Option<&str> {
    let value = |key: &str| {
        config.lines().rev().find_map(|line| {
            let (name, value) = line.split_once('=')?;
            (name.trim() == key).then(|| value.trim())
        })
    };
    if value("SELINUX").is_some_and(|mode| mode == "disabled") {
        return None;
    }
    value("SELINUXTYPE")
        .filter(|policy| !policy.is_empty() && !policy.contains('/'))
}

/// Whether the running kernel has `SELinux` on.
#[must_use]
pub fn running() -> bool {
    Path::new("/sys/fs/selinux/enforce").exists()
}

/// Gives `path` the label the policy has for it; see [`label_as`].
pub fn label(path: &Path) {
    label_as(path, path);
}

/// Gives `path`, and what is in it, the labels the policy has for them.
pub fn label_tree(path: &Path) {
    for entry in walkdir::WalkDir::new(path)
        .into_iter()
        .filter_map(Result::ok)
    {
        label(entry.path());
    }
}

/// Gives a package's tree at `tree`, about to become `dest` in Zoi's store,
/// the labels the policy has for it there.
///
/// A policy that does not know the store takes what is in it for some
/// service's data (`var_lib_t`), which no service may run. Its files then
/// get the labels they would have in `/usr`.
#[cfg_attr(not(target_os = "linux"), allow(unused_variables))]
pub fn label_store(tree: &Path, dest: &Path) {
    #[cfg(target_os = "linux")]
    {
        if !library::available() {
            return;
        }
        for entry in walkdir::WalkDir::new(tree)
            .into_iter()
            .filter_map(Result::ok)
        {
            let Ok(relative) = entry.path().strip_prefix(tree) else {
                continue;
            };
            library::label(
                entry.path(),
                &dest.join(relative),
                Some(&Path::new("/usr").join(relative))
            );
        }
    }
}

/// Gives the file at `path` the label the policy has for `dest`, where it is
/// about to be. Does nothing on a system without `SELinux`, or without the
/// right to change labels; a file the policy has no label for, or on a
/// filesystem without labels, keeps what it has.
#[cfg_attr(not(target_os = "linux"), allow(unused_variables))]
pub fn label_as(path: &Path, dest: &Path) {
    #[cfg(target_os = "linux")]
    library::label(path, dest, None);
}

/// Looking labels up with `libselinux.so.1`.
#[cfg(target_os = "linux")]
mod library {
    use std::ffi::{CStr, CString, c_char, c_int, c_uint, c_void};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;
    use std::path::{Path, PathBuf};
    use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};
    use std::time::SystemTime;

    use nix::libc;

    /// `SELABEL_CTX_FILE`: labels of files.
    const CTX_FILE: c_uint = 0;
    /// `SELABEL_OPT_PATH`: the list of labels to read.
    const OPT_PATH: c_int = 3;

    /// `struct selinux_opt`.
    #[repr(C)]
    struct Opt {
        /// Which option.
        kind: c_int,
        /// Its value.
        value: *const c_char
    }

    /// `selabel_open`.
    type Open = unsafe extern "C" fn(c_uint, *const Opt, c_uint) -> *mut c_void;
    /// `selabel_lookup_raw`.
    type Lookup = unsafe extern "C" fn(
        *mut c_void,
        *mut *mut c_char,
        *const c_char,
        c_int
    ) -> c_int;
    /// `selabel_close`.
    type Close = unsafe extern "C" fn(*mut c_void);
    /// `freecon`.
    type Free = unsafe extern "C" fn(*mut c_char);

    /// The functions of `libselinux` used here.
    struct Library {
        /// Opens a list of labels.
        open: Open,
        /// Looks a path up in it.
        lookup: Lookup,
        /// Closes it.
        close: Close,
        /// Frees a label.
        free: Free
    }

    /// `libselinux`, if the system has it. It stays loaded.
    fn library() -> Option<&'static Library> {
        static LIBRARY: OnceLock<Option<Library>> = OnceLock::new();
        LIBRARY
            .get_or_init(|| {
                // SAFETY: the name is a C string; loading libselinux runs
                // only its own constructor, which reads its configuration.
                let handle = unsafe {
                    libc::dlopen(
                        c"libselinux.so.1".as_ptr(),
                        libc::RTLD_NOW | libc::RTLD_LOCAL
                    )
                };
                if handle.is_null() {
                    return None;
                }
                let symbol = |name: &CStr| {
                    // SAFETY: `handle` is a loaded library, never closed.
                    let found = unsafe { libc::dlsym(handle, name.as_ptr()) };
                    (!found.is_null()).then_some(found)
                };
                let open = symbol(c"selabel_open")?;
                let lookup = symbol(c"selabel_lookup_raw")?;
                let close = symbol(c"selabel_close")?;
                let free = symbol(c"freecon")?;
                // SAFETY: the types are those selinux/label.h and
                // selinux/selinux.h declare for these functions, which have
                // not changed since libselinux.so.1 exists.
                unsafe {
                    Some(Library {
                        open: std::mem::transmute::<*mut c_void, Open>(open),
                        lookup: std::mem::transmute::<*mut c_void, Lookup>(
                            lookup
                        ),
                        close: std::mem::transmute::<*mut c_void, Close>(close),
                        free: std::mem::transmute::<*mut c_void, Free>(free)
                    })
                }
            })
            .as_ref()
    }

    /// When the configuration and the list of labels were last changed.
    type Stamp = (Option<SystemTime>, Option<SystemTime>);

    /// A list of labels, kept open between files.
    struct Labels {
        /// The system root it is of.
        root: PathBuf,
        /// The list's path; `None` when the system has none.
        path: Option<PathBuf>,
        /// What it was read at: a newer policy is read again.
        stamp: Stamp,
        /// The open list; null when there is none.
        handle: *mut c_void
    }

    // SAFETY: the handle is not tied to a thread, and only used under the
    // lock of `LABELS`.
    unsafe impl Send for Labels {}

    impl Drop for Labels {
        fn drop(&mut self) {
            if !self.handle.is_null()
                && let Some(library) = library()
            {
                // SAFETY: `handle` came from `selabel_open`, and is not used
                // again.
                unsafe { (library.close)(self.handle) }
            }
        }
    }

    /// The list of labels in use.
    static LABELS: Mutex<Option<Labels>> = Mutex::new(None);

    /// When `path` was last changed.
    fn modified(path: &Path) -> Option<SystemTime> {
        std::fs::metadata(path).and_then(|m| m.modified()).ok()
    }

    impl Labels {
        /// Opens the list of the system under `root`.
        fn open(root: PathBuf) -> Self {
            let path = super::file_contexts(&root);
            let mut labels = Self {
                stamp: (
                    modified(&root.join(super::CONFIG)),
                    path.as_deref().and_then(modified)
                ),
                root,
                path,
                handle: std::ptr::null_mut()
            };
            if let Some(path) = &labels.path
                && let Some(library) = library()
                && let Ok(path) = CString::new(path.as_os_str().as_bytes())
            {
                let options = [Opt {
                    kind: OPT_PATH,
                    value: path.as_ptr()
                }];
                // SAFETY: one option, whose value lives until the call is
                // done; libselinux copies what it keeps.
                labels.handle =
                    unsafe { (library.open)(CTX_FILE, options.as_ptr(), 1) };
            }
            labels
        }

        /// Whether it is still the list of the system under `root`.
        fn is_current(&self, root: &Path) -> bool {
            // Without a policy only the configuration's appearing counts, so
            // a system without SELinux costs one look at a missing file.
            self.root == root
                && self.stamp.0 == modified(&root.join(super::CONFIG))
                && match &self.path {
                    Some(path) => self.stamp.1 == modified(path),
                    None => self.stamp.0.is_none()
                }
        }
    }

    /// The path `dest` has for the system under `root`, which may be
    /// reached through a symbolic link.
    fn inside(root: &Path, dest: &Path) -> Option<PathBuf> {
        let below = match dest.strip_prefix(root) {
            Ok(below) => below,
            Err(_) => dest.strip_prefix(root.canonicalize().ok()?).ok()?
        };
        Some(Path::new("/").join(below))
    }

    /// The labels of the system in use, opened or read again when needed;
    /// `None` without any, or without the right to set them.
    fn labels() -> Option<MutexGuard<'static, Option<Labels>>> {
        if !nix::unistd::geteuid().is_root() {
            return None;
        }
        let root = crate::sysroot::apply_sysroot("/");
        let mut current = LABELS.lock().unwrap_or_else(PoisonError::into_inner);
        if !current.as_ref().is_some_and(|l| l.is_current(&root)) {
            // The old one is closed first.
            *current = None;
            *current = Some(Labels::open(root));
        }
        current
            .as_ref()
            .is_some_and(|l| !l.handle.is_null())
            .then_some(current)
    }

    /// Whether files can be given labels here.
    pub(super) fn available() -> bool {
        labels().is_some()
    }

    /// The label `labels` has for the file `inside` the system, of `mode`.
    fn lookup(labels: &Labels, inside: &Path, mode: c_int) -> Option<CString> {
        let library = library()?;
        let inside = CString::new(inside.as_os_str().as_bytes()).ok()?;
        let mut context: *mut c_char = std::ptr::null_mut();
        // SAFETY: the handle is open and used under the lock, the path is a
        // C string, and `context` is only read when the call succeeds; it is
        // then a C string to free with freecon.
        unsafe {
            let found = (library.lookup)(
                labels.handle,
                &raw mut context,
                inside.as_ptr(),
                mode
            );
            if found != 0 || context.is_null() {
                return None;
            }
            let label = CStr::from_ptr(context).to_owned();
            (library.free)(context);
            Some(label)
        }
    }

    /// Whether `label` is what any directory under `/var/lib` has.
    fn is_unknown_data(label: &CStr) -> bool {
        label.to_bytes().split(|b| *b == b':').nth(2) == Some(b"var_lib_t")
    }

    /// See [`super::label_as`]. `program` is the path, inside the system,
    /// whose label is taken when the policy knows `dest` only as data.
    pub(super) fn label(path: &Path, dest: &Path, program: Option<&Path>) {
        let Some(current) = labels() else {
            return;
        };
        let Some(labels) = current.as_ref() else {
            return;
        };
        let Some(mode) = std::fs::symlink_metadata(path)
            .ok()
            .and_then(|meta| c_int::try_from(meta.mode()).ok())
        else {
            return;
        };
        // A path outside the root would get the label of another file.
        let Some(inside) = inside(&labels.root, dest) else {
            return;
        };
        let mut label = lookup(labels, &inside, mode);
        if let Some(program) = program
            && label.as_deref().is_none_or(is_unknown_data)
        {
            label = lookup(labels, program, mode).or(label);
        }
        let (Some(label), Ok(path)) =
            (label, CString::new(path.as_os_str().as_bytes()))
        else {
            return;
        };
        let value = label.to_bytes_with_nul();
        // SAFETY: the path and the name are C strings, and the value is
        // `value.len()` bytes long. That this can fail is accepted: see
        // `label_as`.
        unsafe {
            libc::lsetxattr(
                path.as_ptr(),
                c"security.selinux".as_ptr(),
                value.as_ptr().cast::<c_void>(),
                value.len(),
                0
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_policy_is_read_unless_selinux_is_off() {
        assert_eq!(
            active_policy(
                "# SELINUX=disabled\nSELINUX=enforcing\nSELINUXTYPE = \
                 targeted\n"
            ),
            Some("targeted")
        );
        assert_eq!(
            active_policy("SELINUX=permissive\nSELINUXTYPE=mls"),
            Some("mls")
        );
        assert_eq!(
            active_policy("SELINUX=disabled\nSELINUXTYPE=targeted"),
            None
        );
        assert_eq!(active_policy("SELINUXTYPE=../x"), None);
        assert_eq!(active_policy(""), None);
    }

    #[test]
    fn a_system_without_a_policy_has_no_labels() {
        let root = tempfile::tempdir().expect("tempdir");
        assert_eq!(file_contexts(root.path()), None);
        let dir = root.path().join("etc/selinux/targeted/contexts/files");
        std::fs::create_dir_all(&dir).expect("mkdir");
        std::fs::write(
            root.path().join(CONFIG),
            "SELINUX=enforcing\nSELINUXTYPE=targeted\n"
        )
        .expect("config");
        // Configured, but the policy is not installed.
        assert_eq!(file_contexts(root.path()), None);
        std::fs::write(dir.join("file_contexts"), "").expect("contexts");
        assert_eq!(file_contexts(root.path()), Some(dir.join("file_contexts")));
    }

    /// Only does something as root (`unshare -r` is enough) on a system with
    /// `SELinux`.
    #[cfg(target_os = "linux")]
    #[test]
    fn files_get_the_label_of_where_they_will_be() {
        if !running() || !nix::unistd::geteuid().is_root() {
            return;
        }
        let root = tempfile::tempdir().expect("tempdir");
        let dir = root.path().join("etc/selinux/targeted/contexts/files");
        std::fs::create_dir_all(&dir).expect("mkdir");
        std::fs::write(
            root.path().join(CONFIG),
            "SELINUX=enforcing\nSELINUXTYPE=targeted\n"
        )
        .expect("config");
        let contexts = dir.join("file_contexts");
        let write = |label: &str| {
            std::fs::write(
                &contexts,
                format!("/usr/bin/tool\t--\tsystem_u:object_r:{label}:s0\n")
            )
            .expect("contexts");
        };
        let shown = |path: &Path| {
            let output = std::process::Command::new("stat")
                .args(["-c", "%C"])
                .arg(path)
                .output()
                .expect("stat");
            String::from_utf8_lossy(&output.stdout).trim().to_string()
        };
        write("shell_exec_t");
        crate::sysroot::set_sysroot(root.path().to_path_buf());
        let temp = root.path().join(".zoi-1.tmp");
        std::fs::write(&temp, "tool").expect("write");
        let before = shown(&temp);
        label_as(&temp, &root.path().join("usr/bin/other"));
        label_as(&temp, Path::new("/usr/bin/tool"));
        assert_eq!(shown(&temp), before, "no label for these");
        label_as(&temp, &root.path().join("usr/bin/tool"));
        assert_eq!(shown(&temp), "system_u:object_r:shell_exec_t:s0");
        // A new policy is read again.
        std::thread::sleep(std::time::Duration::from_millis(20));
        write("bin_t");
        label_as(&temp, &root.path().join("usr/bin/tool"));
        crate::sysroot::clear_sysroot();
        assert_eq!(shown(&temp), "system_u:object_r:bin_t:s0");
    }

    /// Only does something as root on a system with `SELinux`, as above.
    #[cfg(target_os = "linux")]
    #[test]
    fn programs_in_the_store_are_labelled_as_in_usr() {
        if !running() || !nix::unistd::geteuid().is_root() {
            return;
        }
        let root = tempfile::tempdir().expect("tempdir");
        let dir = root.path().join("etc/selinux/targeted/contexts/files");
        std::fs::create_dir_all(&dir).expect("mkdir");
        std::fs::write(
            root.path().join(CONFIG),
            "SELINUX=enforcing\nSELINUXTYPE=targeted\n"
        )
        .expect("config");
        std::fs::write(
            dir.join("file_contexts"),
            "/usr/.*\tsystem_u:object_r:usr_t:s0\n/usr/bin/.*\tsystem_u:\
             object_r:bin_t:s0\n/var/lib/.*\tsystem_u:object_r:var_lib_t:s0\n/\
             var/lib/store/known/.*\tsystem_u:object_r:lib_t:s0\n"
        )
        .expect("contexts");
        let tree = root.path().join("var/lib/store/.tmp");
        std::fs::create_dir_all(tree.join("bin")).expect("mkdir");
        std::fs::write(tree.join("bin/tool"), "tool").expect("write");
        std::fs::write(tree.join("data"), "data").expect("write");
        let shown = |path: &str| {
            let output = std::process::Command::new("stat")
                .args(["-c", "%C"])
                .arg(tree.join(path))
                .output()
                .expect("stat");
            String::from_utf8_lossy(&output.stdout).trim().to_string()
        };
        crate::sysroot::set_sysroot(root.path().to_path_buf());
        label_store(&tree, &root.path().join("var/lib/store/a/1"));
        let unknown = (shown("bin/tool"), shown("data"));
        label_store(&tree, &root.path().join("var/lib/store/known/1"));
        crate::sysroot::clear_sysroot();
        assert_eq!(unknown.0, "system_u:object_r:bin_t:s0");
        assert_eq!(unknown.1, "system_u:object_r:usr_t:s0");
        assert_eq!(shown("bin/tool"), "system_u:object_r:lib_t:s0");
    }
}
