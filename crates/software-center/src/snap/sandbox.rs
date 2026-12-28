//! What a snap's sandbox is worth on this computer.
//!
//! Most of it are rules for `AppArmor`. snapd calls everything less than what
//! Ubuntu's kernel does `partial`: that is nothing at all with `SELinux`, but
//! nearly everything with `AppArmor` on other kernels. So its parts are
//! looked at, and where they are not clear, it counts as nothing.

use std::collections::BTreeMap;

use super::answers::Confinement;

/// What snapd wants of the kernel's `AppArmor`, but for `network`: that is
/// an old entry which only Ubuntu's kernel has.
const WANTED: [&str; 8] = [
    "caps",
    "dbus",
    "domain",
    "file",
    "mount",
    "namespaces",
    "ptrace",
    "signal"
];

/// What took the place of `network`.
const NETWORK: [&str; 2] = ["network_v8", "network_v9"];

/// What the sandbox can do here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Sandbox {
    /// All of it works.
    Full,
    /// Nearly all of it works.
    Nearly,
    /// It keeps nothing away from the user's files, or nobody knows.
    #[default]
    Little
}

/// What there is to say of a sandbox.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Words {
    /// In short.
    pub title: &'static str,
    /// What it means.
    pub line: &'static str,
    /// Whether it is a warning.
    pub warns: bool
}

impl Sandbox {
    /// What it is worth, by what snapd says: `confinement`, and what its
    /// parts can do. `rules` tells whether the system has the newest set of
    /// rules (ABI 5.0): without it some are left out silently, which snapd
    /// does not say.
    #[must_use]
    pub fn of(
        confinement: &str,
        parts: &BTreeMap<String, Vec<String>>,
        rules: bool
    ) -> Self {
        if confinement == "strict" {
            return Self::Full;
        }
        let Some(tags) = parts.get("apparmor") else {
            return Self::Little;
        };
        let has = |tag: &str| tags.iter().any(|t| t == tag);
        let kernel = |name: &str| has(&format!("kernel:{name}"));
        // snapd's own copy of the tool has rules of its own, whose version
        // it does not tell.
        let nearly = rules
            && has("support-level:partial")
            && !has("parser:snapd-internal")
            && WANTED.into_iter().all(kernel)
            && NETWORK.into_iter().any(kernel);
        if nearly { Self::Nearly } else { Self::Little }
    }

    /// What a snap that is `confinement` can do here.
    #[must_use]
    pub fn words(self, confinement: Confinement) -> Words {
        match (confinement, self) {
            (Confinement::Classic, _) => Words {
                title: "It has no sandbox",
                line: "It can do everything you can, such as read and change \
                       all your files. Use it only if you trust its publisher.",
                warns: true
            },
            (Confinement::Devmode, _) => Words {
                title: "It has no working sandbox",
                line: "It is meant for testing, and can do everything you \
                       can. Use it only if you trust its publisher.",
                warns: true
            },
            (Confinement::Strict, Self::Full) => Words {
                title: "It runs in a sandbox",
                line: "It can only reach what it was allowed.",
                warns: false
            },
            (Confinement::Strict, Self::Nearly) => Words {
                title: "It runs in a sandbox",
                line: "It can only reach what it was allowed. A few rules \
                       that applications seldom need do not work on this \
                       computer.",
                warns: false
            },
            (Confinement::Strict, Self::Little) => Words {
                title: "It is not kept away from your files",
                line: "Most of its sandbox does not work on this computer. It \
                       can read your documents, your keys and your browser's \
                       data, as any program you start can. Use it only if you \
                       trust its publisher.",
                warns: true
            }
        }
    }

    /// What that is for snaps as a whole.
    #[must_use]
    pub fn summary(self) -> Words {
        match self {
            Self::Full => Words {
                title: "Snaps run in a sandbox here",
                line: "They can only reach what they were allowed. Classic \
                       snaps have no sandbox: they can do everything you can.",
                warns: false
            },
            Self::Nearly => Words {
                title: "Snaps run in a sandbox here",
                line: "They can only reach what they were allowed. A few \
                       rules that applications seldom need do not work on \
                       this computer. Classic snaps have no sandbox: they can \
                       do everything you can.",
                warns: false
            },
            Self::Little => Words {
                title: "Snaps are not kept away from your files here",
                line: "Most of their sandbox needs AppArmor, which does not \
                       work fully on this computer. A snap can read your \
                       documents, your keys and your browser's data, as any \
                       program you start can, even when the store calls it \
                       strict. Use only snaps whose publisher you trust.",
                warns: true
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The parts of the sandbox where `AppArmor` has `tags`.
    fn parts(tags: &[&str]) -> BTreeMap<String, Vec<String>> {
        let owned = |tags: &[&str]| -> Vec<String> {
            tags.iter().map(ToString::to_string).collect()
        };
        BTreeMap::from([
            ("apparmor".to_string(), owned(tags)),
            ("seccomp".to_string(), owned(&["bpf-argument-filtering"]))
        ])
    }

    /// What `AppArmor` has on a kernel that is not Ubuntu's.
    const MAINLINE: [&str; 12] = [
        "kernel:caps",
        "kernel:dbus",
        "kernel:domain",
        "kernel:file",
        "kernel:mount",
        "kernel:namespaces",
        "kernel:network_v8",
        "kernel:network_v9",
        "kernel:ptrace",
        "kernel:signal",
        "parser:unsafe",
        "support-level:partial"
    ];

    #[test]
    fn partial_is_told_apart_by_its_parts() {
        let mut selinux = parts(&[]);
        selinux.remove("apparmor");
        assert_eq!(Sandbox::of("partial", &selinux, true), Sandbox::Little);
        let apparmor = parts(&MAINLINE);
        assert_eq!(Sandbox::of("partial", &apparmor, true), Sandbox::Nearly);
        assert_eq!(Sandbox::of("strict", &apparmor, false), Sandbox::Full);
    }

    #[test]
    fn what_is_not_clear_counts_as_nothing() {
        // The old rules, of which some are left out silently.
        let apparmor = parts(&MAINLINE);
        assert_eq!(Sandbox::of("partial", &apparmor, false), Sandbox::Little);
        // Any of the parts is missing.
        for missing in MAINLINE {
            let left: Vec<&str> =
                MAINLINE.into_iter().filter(|t| *t != missing).collect();
            let expected = match missing {
                // One of the two is enough, and this is asked of no kernel.
                "kernel:network_v8" | "kernel:network_v9" | "parser:unsafe" => {
                    Sandbox::Nearly
                }
                _ => Sandbox::Little
            };
            let found = Sandbox::of("partial", &parts(&left), true);
            assert_eq!(found, expected, "without {missing}");
        }
        let mut internal = MAINLINE.to_vec();
        internal.push("parser:snapd-internal");
        for (confinement, tags) in [
            ("partial", internal.as_slice()),
            ("partial", &[]),
            ("", &[]),
            ("something new", &[])
        ] {
            let found = Sandbox::of(confinement, &parts(tags), true);
            assert_eq!(found, Sandbox::Little, "{confinement} {tags:?}");
        }
    }

    #[test]
    fn only_a_sandbox_that_works_is_no_warning() {
        for sandbox in [Sandbox::Full, Sandbox::Nearly, Sandbox::Little] {
            assert!(sandbox.words(Confinement::Classic).warns);
            assert!(sandbox.words(Confinement::Devmode).warns);
            let works = sandbox != Sandbox::Little;
            assert_eq!(sandbox.words(Confinement::Strict).warns, !works);
            assert_eq!(sandbox.summary().warns, !works);
        }
    }
}
