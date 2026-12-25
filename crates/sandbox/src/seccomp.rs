//! The system call filter of the sandbox installed programs run in.
//!
//! Everything is allowed except calls that a program has no use for and that
//! are known ways out of a sandbox: they reach kernel code that namespaces
//! do not separate, or other processes. A blocked call fails with `EPERM`.
//!
//! User namespaces stay allowed, and so do the calls Bubblewrap itself makes
//! in one (`mount`, `umount2`, `pivot_root`, `mount_setattr`): browsers and
//! `WebKitGTK` build a stricter sandbox of their own for web pages with
//! them, which protects more than this filter would.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Read, Seek, Write};
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result};
use nix::fcntl::{FcntlArg, FdFlag, fcntl};
use nix::sys::memfd::{MFdFlags, memfd_create};
use seccompiler::{
    BackendError, BpfProgram, SeccompAction, SeccompCmpArgLen, SeccompCmpOp,
    SeccompCondition, SeccompFilter, SeccompRule, TargetArch
};
use zoi_core::types::SandboxConfig;

/// The error of a blocked call: `EPERM`, the same on every architecture.
const EPERM: u32 = 1;

/// Blocked calls: the name, the number on x86-64, and the number on the
/// architectures that share the generic table (arm64, riscv64).
const BLOCKED: &[(&str, i64, i64)] = &[
    // The kernel keyring is not separated by namespaces.
    ("add_key", 248, 217),
    ("request_key", 249, 218),
    ("keyctl", 250, 219),
    // Large, often attacked parts of the kernel.
    ("bpf", 321, 280),
    ("userfaultfd", 323, 282),
    // The newer mount calls, which Bubblewrap does not need.
    ("open_tree", 428, 428),
    ("move_mount", 429, 429),
    ("fsopen", 430, 430),
    ("fsconfig", 431, 431),
    ("fsmount", 432, 432),
    ("fspick", 433, 433),
    ("open_tree_attr", 467, 467),
    // Opens files by number, past what is mounted.
    ("open_by_handle_at", 304, 265),
    // Administration of the machine.
    ("kexec_load", 246, 104),
    ("kexec_file_load", 320, 294),
    ("init_module", 175, 105),
    ("finit_module", 313, 273),
    ("delete_module", 176, 106),
    ("acct", 163, 89),
    ("quotactl", 179, 60),
    ("quotactl_fd", 443, 443),
    ("swapon", 167, 224),
    ("swapoff", 168, 225),
    ("reboot", 169, 142),
    ("syslog", 103, 116)
];

/// Calls that debuggers and profilers need, laid out as [`BLOCKED`]. They
/// are allowed with `sandbox.devel`.
const BLOCKED_UNLESS_DEVEL: &[(&str, i64, i64)] = &[
    ("ptrace", 101, 117),
    ("process_vm_readv", 310, 270),
    ("process_vm_writev", 311, 271),
    ("perf_event_open", 298, 241)
];

/// `ioctl`, laid out as in [`BLOCKED`]: only [`BLOCKED_IOCTLS`] are.
const IOCTL: (&str, i64, i64) = ("ioctl", 16, 29);

/// Requests that type into the terminal the program was started from:
/// `TIOCSTI` and `TIOCLINUX`.
const BLOCKED_IOCTLS: &[u64] = &[0x5412, 0x541C];

/// Set in the call numbers of x32 programs (64-bit, with 32-bit pointers).
/// The kernel reports them as x86-64, so without rules of their own these
/// numbers would be a way around the filter.
const X32_BIT: i64 = 0x4000_0000;

/// Blocked calls that have another number in x32 than in x86-64.
const X32_BLOCKED: &[i64] = &[
    528 // kexec_load
];

/// As [`X32_BLOCKED`], for [`BLOCKED_UNLESS_DEVEL`].
const X32_BLOCKED_UNLESS_DEVEL: &[i64] = &[
    521, // ptrace
    539, // process_vm_readv
    540  // process_vm_writev
];

/// The number of `ioctl` in x32.
const X32_IOCTL: i64 = 514;

/// The rules for `arch`, by call number. Calls without a rule are allowed.
fn rules(
    arch: TargetArch,
    devel: bool
) -> Result<BTreeMap<i64, Vec<SeccompRule>>, BackendError> {
    let x86 = arch == TargetArch::x86_64;
    let number = |call: &(&str, i64, i64)| if x86 { call.1 } else { call.2 };

    let mut calls: Vec<i64> = BLOCKED.iter().map(number).collect();
    if !devel {
        calls.extend(BLOCKED_UNLESS_DEVEL.iter().map(number));
    }
    let mut ioctls = vec![number(&IOCTL)];
    if x86 {
        calls.extend_from_slice(X32_BLOCKED);
        if !devel {
            calls.extend_from_slice(X32_BLOCKED_UNLESS_DEVEL);
        }
        ioctls.push(X32_IOCTL);
        for numbers in [&mut calls, &mut ioctls] {
            let x32: Vec<i64> = numbers.iter().map(|n| n | X32_BIT).collect();
            numbers.extend(x32);
        }
    }

    // Without a condition, a call is blocked whatever its arguments are.
    let mut rules: BTreeMap<i64, Vec<SeccompRule>> =
        calls.into_iter().map(|call| (call, Vec::new())).collect();
    for ioctl in ioctls {
        let mut requests = Vec::new();
        for request in BLOCKED_IOCTLS {
            // The kernel ignores the upper half of the request, so it must
            // not make a difference here either.
            requests.push(SeccompRule::new(vec![SeccompCondition::new(
                1,
                SeccompCmpArgLen::Dword,
                SeccompCmpOp::Eq,
                *request
            )?])?);
        }
        rules.insert(ioctl, requests);
    }
    Ok(rules)
}

/// The filter for `arch` in the form the kernel (and `bwrap --seccomp`)
/// takes: an array of `struct sock_filter`.
fn compile(arch: TargetArch, devel: bool) -> Result<Vec<u8>, BackendError> {
    let program: BpfProgram = SeccompFilter::new(
        rules(arch, devel)?,
        SeccompAction::Allow,
        SeccompAction::Errno(EPERM),
        arch
    )?
    .try_into()?;
    let mut bytes = Vec::with_capacity(program.len() * 8);
    for instruction in &program {
        bytes.extend_from_slice(&instruction.code.to_ne_bytes());
        bytes.push(instruction.jt);
        bytes.push(instruction.jf);
        bytes.extend_from_slice(&instruction.k.to_ne_bytes());
    }
    Ok(bytes)
}

/// Whether `exe` is a 32-bit ELF program. The filter kills those: it knows
/// the call numbers of one architecture only.
fn is_32_bit(exe: &Path) -> bool {
    let mut start = [0_u8; 5];
    File::open(exe)
        .and_then(|mut file| file.read_exact(&mut start))
        .is_ok()
        && start == *b"\x7fELF\x01"
}

/// Makes `bwrap` start `exe` under the filter `config` asks for.
///
/// There is none for programs of another architecture (`sandbox.multiarch`,
/// or a 32-bit `exe`) and on machines the filter compiler does not know.
///
/// # Errors
///
/// Returns an error if the filter cannot be made or handed over: the program
/// must not start without it unnoticed.
pub(crate) fn add_filter(
    bwrap: &mut Command,
    exe: &Path,
    config: &SandboxConfig
) -> Result<()> {
    if config.multiarch || is_32_bit(exe) {
        return Ok(());
    }
    let Ok(arch) = TargetArch::try_from(std::env::consts::ARCH) else {
        return Ok(());
    };
    let filter = compile(arch, config.devel)
        .context("Could not make the system call filter of the sandbox")?;
    let mut file = File::from(
        memfd_create("zoi-seccomp", MFdFlags::MFD_CLOEXEC)
            .context("Could not make a file for the system call filter")?
    );
    file.write_all(&filter)?;
    bwrap.arg("--seccomp").arg(file.as_raw_fd().to_string());
    // SAFETY: Runs after `fork` in the child before `exec`, and only makes
    // the system calls `lseek` and `fcntl`, which are async-signal-safe.
    // The closure owns the file, so it is open for as long as the command
    // can be started.
    unsafe {
        bwrap.pre_exec(move || {
            file.rewind()?;
            // Only this child may inherit it; `bwrap` closes it before it
            // starts the program.
            fcntl(&file, FcntlArg::F_SETFD(FdFlag::empty()))?;
            Ok(())
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use nix::libc;

    use super::*;

    /// The name of [`probe_in_the_sandbox`] for the test runner.
    const PROBE: &str = "seccomp::tests::probe_in_the_sandbox";

    /// The architectures there is a filter for.
    const ARCHES: [TargetArch; 3] =
        [TargetArch::x86_64, TargetArch::aarch64, TargetArch::riscv64];

    /// The error number `call` fails with. It must be one that fails.
    fn errno_of(call: libc::c_long, args: [libc::c_long; 3]) -> i32 {
        let [a, b, c] = args;
        // SAFETY: The callers pass no pointers, and arguments (a process or
        // file that does not exist) with which the calls do nothing.
        let result = unsafe { libc::syscall(call, a, b, c, 0) };
        let error = std::io::Error::last_os_error();
        assert_eq!(result, -1, "call {call} did not fail");
        error.raw_os_error().unwrap_or_default()
    }

    /// `ptrace` of a process that does not exist.
    fn ptrace_errno() -> i32 {
        errno_of(libc::SYS_ptrace, [2, -1, 0])
    }

    /// Runs [`probe_in_the_sandbox`] in the sandbox `config` describes, with
    /// `extra` arguments, and returns whether it passed and what it said.
    fn run_probe(config: &SandboxConfig, extra: &[&str]) -> (bool, String) {
        let exe = std::env::current_exe().expect("test binary");
        let dir = exe.parent().expect("its directory").to_path_buf();
        let args: Vec<String> = [PROBE, "--exact"]
            .iter()
            .chain(extra)
            .map(|arg| String::from(*arg))
            .collect();
        let output = crate::wrap_command(&exe, &args, config, &dir)
            .expect("command should be built")
            .output()
            .expect("bwrap should start");
        let text = [output.stdout, output.stderr].concat();
        (
            output.status.success(),
            String::from_utf8_lossy(&text).into_owned()
        )
    }

    #[test]
    fn blocked_calls_are_in_the_rules() {
        for arch in ARCHES {
            let strict = rules(arch, false).expect("rules");
            let devel = rules(arch, true).expect("rules");
            let number = |call: &(&str, i64, i64)| {
                if arch == TargetArch::x86_64 {
                    call.1
                } else {
                    call.2
                }
            };
            for call in BLOCKED {
                assert!(strict.contains_key(&number(call)), "{}", call.0);
                assert!(devel.contains_key(&number(call)), "{}", call.0);
            }
            for call in BLOCKED_UNLESS_DEVEL {
                assert!(strict.contains_key(&number(call)), "{}", call.0);
                assert!(!devel.contains_key(&number(call)), "{}", call.0);
            }
            // Only some requests of `ioctl` are blocked, not all of it.
            let requests = strict.get(&number(&IOCTL)).expect("ioctl");
            assert_eq!(requests.len(), BLOCKED_IOCTLS.len());
        }
    }

    /// clone, unshare, chroot, mount, umount2, `pivot_root`, `mount_setattr`
    /// and clone3: programs make sandboxes of their own with them.
    #[test]
    fn programs_can_still_make_their_own_sandbox() {
        let x86 = rules(TargetArch::x86_64, false).expect("rules");
        for call in [56, 272, 161, 165, 166, 155, 442, 435] {
            assert!(!x86.contains_key(&call), "{call}");
            assert!(!x86.contains_key(&(call | X32_BIT)), "{call}");
        }
        let arm = rules(TargetArch::aarch64, false).expect("rules");
        for call in [220, 97, 51, 40, 39, 41, 442, 435] {
            assert!(!arm.contains_key(&call), "{call}");
        }
    }

    #[test]
    fn x32_numbers_are_no_way_around() {
        let rules = rules(TargetArch::x86_64, false).expect("rules");
        for call in rules.keys().filter(|call| **call & X32_BIT == 0) {
            assert!(rules.contains_key(&(call | X32_BIT)), "{call}");
        }
    }

    #[test]
    fn the_filter_compiles_for_every_architecture() {
        for arch in ARCHES {
            for devel in [false, true] {
                let filter = compile(arch, devel).expect("filter");
                assert_ne!(filter, [] as [u8; 0]);
                assert_eq!(filter.len() % 8, 0);
            }
        }
    }

    /// The tables, against the numbers of the machine the test runs on.
    #[cfg(target_env = "gnu")]
    #[test]
    fn the_numbers_are_those_of_the_system() {
        let expected = [
            ("add_key", libc::SYS_add_key),
            ("request_key", libc::SYS_request_key),
            ("keyctl", libc::SYS_keyctl),
            ("bpf", libc::SYS_bpf),
            ("userfaultfd", libc::SYS_userfaultfd),
            ("open_tree", libc::SYS_open_tree),
            ("move_mount", libc::SYS_move_mount),
            ("fsopen", libc::SYS_fsopen),
            ("fsconfig", libc::SYS_fsconfig),
            ("fsmount", libc::SYS_fsmount),
            ("fspick", libc::SYS_fspick),
            ("open_by_handle_at", libc::SYS_open_by_handle_at),
            ("kexec_load", libc::SYS_kexec_load),
            ("kexec_file_load", libc::SYS_kexec_file_load),
            ("init_module", libc::SYS_init_module),
            ("finit_module", libc::SYS_finit_module),
            ("delete_module", libc::SYS_delete_module),
            ("acct", libc::SYS_acct),
            ("quotactl", libc::SYS_quotactl),
            ("quotactl_fd", libc::SYS_quotactl_fd),
            ("swapon", libc::SYS_swapon),
            ("swapoff", libc::SYS_swapoff),
            ("reboot", libc::SYS_reboot),
            ("syslog", libc::SYS_syslog),
            ("ptrace", libc::SYS_ptrace),
            ("process_vm_readv", libc::SYS_process_vm_readv),
            ("process_vm_writev", libc::SYS_process_vm_writev),
            ("perf_event_open", libc::SYS_perf_event_open),
            ("ioctl", libc::SYS_ioctl)
        ];
        for (name, expected) in expected {
            let call = BLOCKED
                .iter()
                .chain(BLOCKED_UNLESS_DEVEL)
                .chain(std::iter::once(&IOCTL))
                .find(|call| call.0 == name)
                .expect("in a table");
            let number = if cfg!(target_arch = "x86_64") {
                call.1
            } else {
                call.2
            };
            assert_eq!(number, expected, "{name}");
        }
    }

    /// Not a test by itself: [`the_filter_works_in_a_real_sandbox`] runs it
    /// in the sandbox, with an argument that says what to expect there.
    #[test]
    fn probe_in_the_sandbox() {
        let Some(expect) = std::env::args()
            .find_map(|arg| arg.strip_prefix("expect=").map(str::to_string))
        else {
            return;
        };
        let keyctl = || errno_of(libc::SYS_keyctl, [0, -2, 0]);
        let ioctl = |request| errno_of(libc::SYS_ioctl, [-1, request, 0]);
        let tiocsti = 0x5412;
        match expect.as_str() {
            "blocked" => {
                assert_eq!(ptrace_errno(), libc::EPERM);
                assert_eq!(keyctl(), libc::EPERM);
                assert_eq!(ioctl(tiocsti), libc::EPERM);
                assert_eq!(ioctl(tiocsti | (1 << 32)), libc::EPERM);
                // Another request gets as far as the missing file.
                assert_eq!(ioctl(0x5401), libc::EBADF);
            }
            "devel" => {
                assert_eq!(ptrace_errno(), libc::ESRCH);
                assert_eq!(keyctl(), libc::EPERM);
            }
            "unfiltered" => assert_eq!(ioctl(tiocsti), libc::EBADF),
            other => panic!("unknown expectation {other}")
        }
    }

    #[test]
    fn the_filter_works_in_a_real_sandbox() {
        if !zoi_core::utils::command_exists("bwrap") {
            println!("Skipping: bwrap not installed");
            return;
        }
        let strict = SandboxConfig {
            enabled: true,
            system: true,
            ..Default::default()
        };
        let multiarch = SandboxConfig {
            multiarch: true,
            ..strict.clone()
        };
        let devel = SandboxConfig {
            devel: true,
            ..strict.clone()
        };
        // Fails where unprivileged namespaces are not allowed.
        let (works, said) = run_probe(&multiarch, &[]);
        if !works {
            println!("Skipping: bwrap does not work here: {said}");
            return;
        }
        let mut cases = vec![
            (&strict, "expect=blocked"),
            (&multiarch, "expect=unfiltered"),
        ];
        // Some containers block it for everything in them.
        if ptrace_errno() == libc::ESRCH {
            cases.push((&devel, "expect=devel"));
        }
        for (config, expect) in cases {
            let (passed, said) = run_probe(config, &[expect]);
            assert!(passed, "{expect}: {said}");
            assert!(said.contains("1 passed"), "{expect}: {said}");
        }
    }
}
