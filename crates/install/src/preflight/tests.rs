//! Tests that looking conflicts up by name finds what comparing every
//! package with every other one does.

use std::time::Instant;

use super::*;

/// How many packages the transaction has, and how many are installed.
const PACKAGES: usize = 1500;

/// A package and the sub-package of it that is installed.
type New = (types::Package, Option<String>);

/// Numbers that look random and are the same every time.
struct Numbers(u64);

impl Numbers {
    /// One below `limit`.
    fn below(&mut self, limit: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        usize::try_from(self.0 >> 33).expect("31 bits") % limit
    }

    /// Whether something that is so `percent` of the time is.
    fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }

    /// The repository, name and sub-package of one of the packages.
    fn package(&mut self) -> (&'static str, String, Option<String>) {
        // Half as many again as there are, so some are not installed.
        let number = self.below(PACKAGES * 3 / 2);
        let repo = if number.is_multiple_of(3) {
            "extra"
        } else {
            "core"
        };
        // Some names are in both repositories.
        let name = format!("package-{}", number / 2 * 2);
        let sub = number.is_multiple_of(5).then(|| {
            (*["main", "libs", "dev"].get(self.below(3)).expect("3")).into()
        });
        (repo, name, sub)
    }

    /// A few entries that name packages, in every way there is.
    fn entries(&mut self) -> Option<Vec<String>> {
        self.chance(20).then(|| {
            (0..=self.below(3))
                .map(|_| {
                    let (repo, name, _) = self.package();
                    match self.below(5) {
                        0 => format!("@{repo}/{name}"),
                        1 => format!("{name}:libs"),
                        2 => format!("@{repo}/{name}:main"),
                        3 => format!("@{name}"),
                        _ => name
                    }
                })
                .collect()
        })
    }

    /// A few programs, of which some are in several packages.
    fn bins(&mut self) -> Option<Vec<String>> {
        self.chance(60).then(|| {
            (0..=self.below(4))
                .map(|_| format!("program-{}", self.below(PACKAGES * 4)))
                .collect()
        })
    }

    /// The packages of a transaction.
    fn new_packages(&mut self) -> Vec<New> {
        (0..PACKAGES)
            .map(|_| {
                let (repo, name, sub) = self.package();
                let package = types::Package {
                    name,
                    repo: repo.to_string(),
                    conflicts: self.entries(),
                    replaces: self.entries().filter(|_| self.chance(50)),
                    bins: self.bins(),
                    ..Default::default()
                };
                (package, sub)
            })
            .collect()
    }

    /// The packages that are installed.
    fn installed(&mut self) -> Vec<types::InstallManifest> {
        (0..PACKAGES)
            .map(|_| {
                let (repo, name, sub) = self.package();
                serde_json::from_value(serde_json::json!({
                    "name": name,
                    "version": "1.0",
                    "sub_package": sub,
                    "repo": repo,
                    "registry_handle": "zoidberg",
                    "package_type": types::PackageType::default(),
                    "reason": types::InstallReason::Direct,
                    "scope": types::Scope::default(),
                    "conflicts": self.entries(),
                    "bins": self.bins()
                }))
                .expect("a manifest")
            })
            .collect()
    }
}

/// [`declared_conflicts`], comparing everything with everything.
fn compared_declared_conflicts(
    packages: &[(&types::Package, Option<&str>)],
    installed: &[types::InstallManifest]
) -> BTreeSet<String> {
    let build_of = |pkg: &types::Package, sub: Option<&str>| {
        installed.iter().find(|p| is_earlier_build(pkg, sub, p))
    };
    let in_conflict = |a: &types::InstallManifest,
                       b: &types::InstallManifest| {
        names_installed(a.conflicts.as_deref(), b)
            || names_installed(b.conflicts.as_deref(), a)
    };
    let staying: Vec<&types::InstallManifest> = installed
        .iter()
        .filter(|other| {
            !packages
                .iter()
                .any(|(new, sub)| is_earlier_build(new, *sub, other))
        })
        .collect();
    let mut lines = BTreeSet::new();
    for (i, (pkg, sub)) in packages.iter().enumerate() {
        let this = display_name(&pkg.name, *sub);
        let own = installed.iter().filter(|p| p.scope == pkg.scope);
        let replaced = crate::pkg_install::replaced_among(pkg, *sub, &own);
        let old = build_of(pkg, *sub);
        for other in &staying {
            let other_sub = other.sub_package.as_deref();
            if (other.name == pkg.name && other_sub == *sub)
                || replaced.iter().any(|r| {
                    r.scope == other.scope
                        && r.repo == other.repo
                        && r.name == other.name
                        && r.sub_package == other.sub_package
                })
                || old.is_some_and(|old| in_conflict(old, other))
            {
                continue;
            }
            if names_installed(pkg.conflicts.as_deref(), other)
                || declares_conflict(other.conflicts.as_deref(), pkg, *sub)
            {
                let other = display_name(&other.name, other_sub);
                lines.insert(format!(
                    "'{this}' conflicts with the installed package '{other}' \
                     (remove it first: zoi uninstall {other})"
                ));
            }
        }
        for (other, other_sub) in packages.iter().skip(i + 1) {
            let declared =
                declares_conflict(pkg.conflicts.as_deref(), other, *other_sub)
                    || declares_conflict(other.conflicts.as_deref(), pkg, *sub);
            if (other.name == pkg.name && other.repo == pkg.repo)
                || !declared
                || old
                    .zip(build_of(other, *other_sub))
                    .is_some_and(|(old, other)| in_conflict(old, other))
            {
                continue;
            }
            lines.insert(format!(
                "'{this}' conflicts with '{}', which is being installed too",
                display_name(&other.name, *other_sub)
            ));
        }
    }
    lines
}

/// [`get_transaction_conflicts`], comparing everything with everything.
fn compared_transaction_conflicts(
    packages: &[(&types::Package, Option<&str>)]
) -> Vec<String> {
    let mut messages = Vec::new();
    for (i, (a, a_sub)) in packages.iter().enumerate() {
        for (b, b_sub) in packages.iter().skip(i + 1) {
            if a.name == b.name && a.repo == b.repo {
                continue;
            }
            let a_name = display_name(&a.name, *a_sub);
            let b_name = display_name(&b.name, *b_sub);
            if declares_conflict(a.conflicts.as_deref(), b, *b_sub)
                || declares_conflict(b.conflicts.as_deref(), a, *a_sub)
            {
                messages.push(format!(
                    "Packages '{a_name}' and '{b_name}' conflict and are both \
                     being installed."
                ));
            }
            for bin in a.bins.iter().flatten() {
                if b.bins.iter().flatten().any(|other| other == bin) {
                    messages.push(format!(
                        "Binary '{bin}' is provided by both '{a_name}' and \
                         '{b_name}', which are both being installed."
                    ));
                }
            }
        }
    }
    messages
}

/// What `find` finds, and how long that takes, for people to read.
fn timed<T>(what: &str, find: impl FnOnce() -> T) -> T {
    let began = Instant::now();
    let found = find();
    println!("{what}: {:?}", began.elapsed());
    found
}

#[test]
fn a_big_transaction_has_the_conflicts_it_had_when_all_were_compared() {
    let mut numbers = Numbers(1);
    let new = numbers.new_packages();
    let installed = numbers.installed();
    let packages: Vec<(&types::Package, Option<&str>)> =
        new.iter().map(|(pkg, sub)| (pkg, sub.as_deref())).collect();

    let declared = timed("declared, by name", || {
        declared_conflicts(&packages, &installed)
    });
    let expected = timed("declared, compared", || {
        compared_declared_conflicts(&packages, &installed)
    });
    assert!(declared.len() > 50, "{}", declared.len());
    assert_eq!(declared, expected);

    let together =
        timed("together, by name", || get_transaction_conflicts(&packages));
    let expected = timed("together, compared", || {
        compared_transaction_conflicts(&packages)
    });
    assert!(together.len() > 50, "{}", together.len());
    assert_eq!(together, expected, "in the same order");
}

#[test]
fn an_entry_is_looked_up_by_the_name_it_matches() {
    for (entry, name) in [
        ("rust", Some("rust")),
        ("rust:dev", Some("rust")),
        ("@core/rust", Some("rust")),
        ("@core/perl/yaml-tiny:docs", Some("yaml-tiny")),
        ("@rust", None)
    ] {
        assert_eq!(entry_name(entry), name, "{entry}");
    }
    assert!(!conflict_entry_matches("@rust", "", "rust", None));
}
