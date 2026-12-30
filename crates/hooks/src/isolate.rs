//! How the command of a hook is started: with a `/tmp` of its own and without
//! the network, unless the hook says that it needs them.
//!
//! A file with a known name in the shared `/tmp` can be put there by any user
//! before a hook of root writes to it. And what a package installs is what
//! was signed, not what its hook downloads.

use std::collections::HashMap;
use std::process::Command;

use anyhow::Result;
#[cfg(target_os = "linux")]
use colored::Colorize as _;

/// What a hook may use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Access {
    /// The network.
    pub(crate) network: bool,
    /// The `/tmp` of the system.
    pub(crate) shared_tmp: bool
}

/// Builds the command that runs `script`, inside the root that is installed
/// into if there is one, with `envs` added to its environment. With `pure` it
/// runs in the root as a build does. `None` if it cannot run: in a new root
/// without a shell yet, which is told.
///
/// # Errors
///
/// Returns an error if the sandbox for the root cannot be set up.
#[cfg_attr(
    not(target_os = "linux"),
    allow(
        clippy::unnecessary_wraps,
        clippy::needless_pass_by_value,
        unused_variables,
        reason = "only a sysroot can fail"
    )
)]
pub(crate) fn command(
    script: &str,
    envs: HashMap<String, String>,
    access: Access,
    pure: bool
) -> Result<Option<Command>> {
    #[cfg(target_os = "linux")]
    if let Some(root) = zoi_core::sysroot::get_sysroot() {
        let has_bash = ["bin/bash", "usr/bin/bash"]
            .iter()
            .any(|bash| root.join(bash).exists());
        if !has_bash {
            eprintln!(
                "{}: skipping hook in {}: the target has no /bin/bash yet.",
                "Warning".yellow().bold(),
                root.display()
            );
            return Ok(None);
        }
        let mut envs = envs;
        envs.insert(
            "PATH".to_string(),
            "/usr/bin:/bin:/usr/sbin:/sbin".to_string()
        );
        // The root always has a /tmp of its own.
        return zoi_sandbox::wrap_hook_in_root(
            &root,
            script,
            &envs,
            // Root there, as in a system: real root is it already.
            pure && !zoi_core::utils::is_effective_root(),
            if pure {
                zoi_sandbox::RootProfile::Build
            } else {
                zoi_sandbox::RootProfile::System
            },
            access.network || !linux::sandbox_can_cut_network()
        )
        .map(Some);
    }

    let mut command = if cfg!(target_os = "windows") {
        let mut command = Command::new("pwsh");
        command.arg("-Command").arg(script);
        command
    } else {
        let mut command = Command::new("bash");
        command.arg("-c").arg(script);
        command
    };
    command.envs(&envs);
    #[cfg(target_os = "linux")]
    linux::confine(&mut command, access);
    Ok(Some(command))
}

/// Whether hooks can be kept away from the network and the shared `/tmp` for
/// who runs this. Always so where it is not tried.
#[must_use]
pub fn works() -> bool {
    #[cfg(target_os = "linux")]
    {
        linux::works(Access {
            network: false,
            shared_tmp: false
        })
    }
    #[cfg(not(target_os = "linux"))]
    {
        true
    }
}

/// The namespaces of Linux.
#[cfg(target_os = "linux")]
mod linux {
    use std::collections::HashMap;
    use std::ffi::{CStr, CString};
    use std::io;
    use std::os::unix::process::CommandExt as _;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::sync::{Mutex, OnceLock, PoisonError};

    use nix::libc;

    use super::Access;

    /// The directory that is made private.
    const TMP: &str = "/tmp";

    /// What the child does before it becomes the hook. All of it is prepared
    /// before the fork: there, no memory may be allocated.
    struct Plan {
        /// The namespaces that are created.
        flags: libc::c_int,
        /// What is written to which file of `/proc/self`, for a user who may
        /// not create the others without a user namespace.
        user: Vec<(CString, String)>,
        /// The options of the private `/tmp`, tried one after the other.
        /// Empty without one.
        tmp: Vec<CString>
    }

    impl Plan {
        /// The one for `access`, `None` if there is nothing to keep away.
        fn of(access: Access) -> Option<Self> {
            let mut flags = 0;
            let mut tmp = Vec::new();
            if !access.network {
                flags |= libc::CLONE_NEWNET;
            }
            if !access.shared_tmp && !needs_tmp() {
                flags |= libc::CLONE_NEWNS;
                // With the label of the real one, or what the hook starts may
                // not write there.
                if let Some(label) = label_of_tmp() {
                    tmp.push(CString::new(format!(
                        "mode=1777,rootcontext=\"{label}\""
                    )));
                }
                tmp.push(CString::new("mode=1777"));
            }
            if flags == 0 {
                return None;
            }
            let mut user = Vec::new();
            if !zoi_core::utils::is_effective_root() {
                flags |= libc::CLONE_NEWUSER;
                let (uid, gid) = (nix::unistd::getuid(), nix::unistd::getgid());
                for (file, text) in [
                    (c"/proc/self/setgroups", "deny".to_string()),
                    (c"/proc/self/uid_map", format!("{uid} {uid} 1")),
                    (c"/proc/self/gid_map", format!("{gid} {gid} 1"))
                ] {
                    user.push((file.to_owned(), text));
                }
            }
            Some(Self {
                flags,
                user,
                tmp: tmp.into_iter().flatten().collect()
            })
        }

        /// Lets the program of `command` start in the new namespaces.
        fn apply(self, command: &mut Command) {
            // SAFETY: It runs between `fork` and `exec`, and only makes
            // system calls with what was prepared before.
            unsafe {
                command.pre_exec(move || self.enter());
            }
        }

        /// Enters the new namespaces.
        ///
        /// # Errors
        ///
        /// Returns an error if the kernel does not allow it.
        fn enter(&self) -> io::Result<()> {
            // SAFETY: no memory is involved.
            check(unsafe { libc::unshare(self.flags) })?;
            for (file, text) in &self.user {
                write(file, text.as_bytes())?;
            }
            if self.tmp.is_empty() {
                return Ok(());
            }
            // What is mounted in here stays in here. What the system mounts
            // still gets here.
            mount(c"none", c"/", c"", libc::MS_REC | libc::MS_SLAVE, c"")?;
            let mut result = Ok(());
            for options in &self.tmp {
                result = mount(
                    c"tmpfs",
                    c"/tmp",
                    c"tmpfs",
                    libc::MS_NOSUID | libc::MS_NODEV,
                    options
                );
                if result.is_ok() {
                    break;
                }
            }
            result
        }
    }

    /// The error of a system call that returned `result`.
    ///
    /// # Errors
    ///
    /// Returns it if there was one.
    fn check(result: libc::c_int) -> io::Result<()> {
        if result < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    /// Calls `mount`.
    ///
    /// # Errors
    ///
    /// Returns an error if it fails.
    fn mount(
        source: &CStr,
        target: &CStr,
        kind: &CStr,
        flags: libc::c_ulong,
        options: &CStr
    ) -> io::Result<()> {
        // SAFETY: all strings end in a zero byte.
        check(unsafe {
            libc::mount(
                source.as_ptr(),
                target.as_ptr(),
                kind.as_ptr(),
                flags,
                options.as_ptr().cast()
            )
        })
    }

    /// Writes `text` to the file `path` of `/proc`.
    ///
    /// # Errors
    ///
    /// Returns an error if it cannot be written in one go.
    fn write(path: &CStr, text: &[u8]) -> io::Result<()> {
        // SAFETY: `path` ends in a zero byte, `text` has its own length, and
        // the descriptor is closed once.
        unsafe {
            let file =
                libc::open(path.as_ptr(), libc::O_WRONLY | libc::O_CLOEXEC);
            check(file)?;
            let written = libc::write(file, text.as_ptr().cast(), text.len());
            let result = if written < 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(())
            };
            libc::close(file);
            result
        }
    }

    /// Whether the hook would not find its own files with another `/tmp`:
    /// the home directory is in there.
    fn needs_tmp() -> bool {
        zoi_core::utils::get_user_home()
            .is_some_and(|home| home.starts_with(TMP))
    }

    /// The `SELinux` label of `/tmp`, if it has one.
    fn label_of_tmp() -> Option<String> {
        let mut value = [0_u8; 256];
        // SAFETY: both strings end in a zero byte, and no more than the
        // length of `value` is written to it.
        let length = unsafe {
            libc::getxattr(
                c"/tmp".as_ptr(),
                c"security.selinux".as_ptr(),
                value.as_mut_ptr().cast(),
                value.len()
            )
        };
        let value = value.get(..usize::try_from(length).ok()?)?;
        let label = std::str::from_utf8(value).ok()?;
        let label = label.trim_end_matches('\0');
        (!label.is_empty() && !label.contains('"')).then(|| label.to_string())
    }

    /// Says with `--verbose` why hooks are not confined.
    fn tell(error: &str) {
        if zoi_core::screen::shows_details() {
            eprintln!(
                "Hooks run with the network and the /tmp of the system: \
                 {error}"
            );
        }
    }

    /// Keeps what `access` does not name away from the program of `command`.
    /// Where the kernel does not allow that (in most containers, or for users
    /// on some systems), it runs without, as hooks did before.
    pub(super) fn confine(command: &mut Command, access: Access) {
        let Some(plan) = Plan::of(access).filter(|_| works(access)) else {
            return;
        };
        if !plan.tmp.is_empty()
            && std::env::var_os("TMPDIR")
                .is_some_and(|dir| PathBuf::from(dir).starts_with(TMP))
        {
            command.env_remove("TMPDIR");
        }
        plan.apply(command);
    }

    /// Whether the kernel lets a hook run with no more than `access`.
    pub(super) fn works(access: Access) -> bool {
        /// What was found out so far.
        static WORKS: Mutex<Option<HashMap<Access, bool>>> = Mutex::new(None);
        let Some(plan) = Plan::of(access) else {
            return true;
        };
        *WORKS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get_or_insert_default()
            .entry(access)
            .or_insert_with(|| {
                let mut trial = Command::new("bash");
                trial.args(["-c", ":"]).stdin(Stdio::null());
                plan.apply(&mut trial);
                match trial.status() {
                    Ok(status) => status.success(),
                    Err(e) => {
                        tell(&e.to_string());
                        false
                    }
                }
            })
    }

    /// Whether the sandbox of another root can do without the network: it
    /// cannot in some containers.
    pub(super) fn sandbox_can_cut_network() -> bool {
        /// Whether it can.
        static CAN: OnceLock<bool> = OnceLock::new();
        *CAN.get_or_init(|| {
            let can = zoi_sandbox::can_cut_network(Path::new("/"));
            if !can {
                tell("bwrap cannot create a network namespace");
            }
            can
        })
    }
}
