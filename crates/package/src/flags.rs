//! Default compiler and linker flags for package builds.
//!
//! Like a distribution's build tool (Arch Linux's `makepkg.conf`), Zoi builds
//! every recipe with optimised and hardened `CFLAGS`, `CXXFLAGS`, `LDFLAGS`
//! and `RUSTFLAGS`, exported to the shell `cmd` runs in during `prepare()`,
//! `build()`, `package()` and `test()`. Build systems told not to pick flags
//! of their own (meson's `--buildtype=plain`, cmake's `CMAKE_BUILD_TYPE=None`,
//! plain autotools) then use them.
//!
//! The flags are resolved in layers, each changing the one before:
//!
//! 1. The defaults for the target platform ([`defaults`]).
//! 2. The registry's `build_flags` in its `repo.yaml` ([`registry_flags`]): for
//!    every platform, then for the target's operating system, then for the
//!    target platform.
//! 3. The recipe's `build_flags` metadata, in the same order.
//! 4. Debug information, when the recipe builds a `:debug` sub-package.
//!
//! A layer that is `false` drops everything before it. A variable already set
//! in Zoi's own environment (`CFLAGS=-O0 zoi package build ...`) is left
//! alone: what the user sets explicitly wins over all of the above.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow};
use mlua::Lua;
use zoi_core::types::{
    BuildFlagSet, BuildFlagsOption, FlagValue, Package, StripMode
};

/// The file in a `.zsa` bundle that carries its registry's `build_flags`
/// (as YAML), since a build from the bundle has no registry around it.
pub const BUNDLE_FLAGS_FILE: &str = ".zoi-build-flags.yaml";

/// Where split-off debug information says the sources were, in place of
/// the temporary build directory (as Arch's `DBGSRCDIR`).
const DEBUG_SOURCE_DIR: &str = "/usr/src/debug";

/// The variables Zoi sets: the environment name of each, with the key that
/// changes it in a `build_flags` table.
pub const VARIABLES: [&str; 5] =
    ["CFLAGS", "CXXFLAGS", "LDFLAGS", "RUSTFLAGS", "MAKEFLAGS"];

/// x86-64 `CFLAGS`, as Arch Linux's `makepkg.conf`.
const X86_64_CFLAGS: &str = "-march=x86-64 -mtune=generic -O2 -pipe -fno-plt \
                             -fexceptions -Wp,-D_FORTIFY_SOURCE=3 -Wformat \
                             -Werror=format-security -fstack-clash-protection \
                             -fcf-protection -fno-omit-frame-pointer \
                             -mno-omit-leaf-frame-pointer";

/// `AArch64` `CFLAGS`, as Arch Linux ARM's `makepkg.conf`, with branch
/// protection (PAC/BTI, the counterpart of x86's `-fcf-protection`).
const AARCH64_CFLAGS: &str =
    "-march=armv8-a -O2 -pipe -fstack-protector-strong -fno-plt -fexceptions \
     -Wp,-D_FORTIFY_SOURCE=3 -Wformat -Werror=format-security \
     -fstack-clash-protection -mbranch-protection=standard \
     -fno-omit-frame-pointer -mno-omit-leaf-frame-pointer";

/// `CFLAGS` for other Linux architectures: only what every GCC and Clang
/// target accepts.
const GENERIC_LINUX_CFLAGS: &str =
    "-O2 -pipe -fno-plt -fexceptions -Wp,-D_FORTIFY_SOURCE=3 -Wformat \
     -Werror=format-security -fno-omit-frame-pointer";

/// What C++ adds to `CFLAGS` on Linux: libstdc++'s cheap precondition
/// checks.
const LINUX_CXX_EXTRA: &str = "-Wp,-D_GLIBCXX_ASSERTIONS";

/// Linux `LDFLAGS`, as Arch Linux's `makepkg.conf` (GNU ld, gold, lld and
/// mold all take them).
const LINUX_LDFLAGS: &str = "-Wl,-O1 -Wl,--sort-common -Wl,--as-needed \
                             -Wl,-z,relro -Wl,-z,now \
                             -Wl,-z,pack-relative-relocs";

/// Linux `RUSTFLAGS`, as Arch Linux's `makepkg.conf`.
const LINUX_RUSTFLAGS: &str = "-Cforce-frame-pointers=yes";

/// macOS `CFLAGS`: Apple Clang and ld64 reject most of the GNU hardening
/// flags, and harden by default.
const MACOS_CFLAGS: &str = "-O2 -pipe";

/// Build flags: each variable's flags, one word each.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Flags {
    /// `CFLAGS`.
    cflags: Vec<String>,
    /// What C++ adds to the final `CFLAGS` to make `CXXFLAGS`.
    cxx_extra: Vec<String>,
    /// `LDFLAGS`.
    ldflags: Vec<String>,
    /// `RUSTFLAGS`.
    rustflags: Vec<String>,
    /// `MAKEFLAGS`.
    makeflags: Vec<String>
}

/// The words of `flags`.
fn words(flags: &str) -> Vec<String> {
    flags.split_whitespace().map(ToString::to_string).collect()
}

/// The name Zoi uses for the operating system `os` (`macos` for
/// `darwin`).
fn normalize_os(os: &str) -> &str {
    if os == "darwin" { "macos" } else { os }
}

/// The operating system and architecture of a platform such as
/// `linux-amd64` (`darwin` read as `macos`).
fn split_platform(platform: &str) -> (&str, &str) {
    let (os, arch) = platform.split_once('-').unwrap_or((platform, ""));
    (normalize_os(os), arch)
}

/// The default flags for builds targeting `platform`.
fn default_flags(platform: &str) -> Flags {
    match split_platform(platform) {
        ("linux", arch) => {
            let cflags = match arch {
                "amd64" | "x86_64" => X86_64_CFLAGS,
                "arm64" | "aarch64" => AARCH64_CFLAGS,
                _ => GENERIC_LINUX_CFLAGS
            };
            Flags {
                cflags: words(cflags),
                cxx_extra: words(LINUX_CXX_EXTRA),
                ldflags: words(LINUX_LDFLAGS),
                rustflags: words(LINUX_RUSTFLAGS),
                makeflags: Vec::new()
            }
        }
        ("macos", _) => Flags {
            cflags: words(MACOS_CFLAGS),
            ..Flags::default()
        },
        _ => Flags::default()
    }
}

/// The default flags for builds targeting `platform`, by variable, as
/// they are exported (variables with no flags are left out).
#[must_use]
pub fn defaults(platform: &str) -> BTreeMap<&'static str, String> {
    let flags = default_flags(platform);
    let cxxflags =
        [flags.cflags.as_slice(), flags.cxx_extra.as_slice()].concat();
    finish(&flags.cflags, &cxxflags, &flags)
}

/// The variables of `flags`, with `cflags` and `cxxflags` final, joined
/// and without the empty ones.
fn finish(
    cflags: &[String],
    cxxflags: &[String],
    flags: &Flags
) -> BTreeMap<&'static str, String> {
    [
        ("CFLAGS", cflags),
        ("CXXFLAGS", cxxflags),
        ("LDFLAGS", flags.ldflags.as_slice()),
        ("RUSTFLAGS", flags.rustflags.as_slice()),
        ("MAKEFLAGS", flags.makeflags.as_slice())
    ]
    .into_iter()
    .filter(|(_, value)| !value.is_empty())
    .map(|(name, value)| (name, value.join(" ")))
    .collect()
}

/// Applies `change` to the flags `current`.
fn apply_value(current: &mut Vec<String>, change: Option<&FlagValue>) {
    match change {
        None => {}
        Some(FlagValue::Replace(value)) => *current = words(value),
        Some(FlagValue::Edit(edit)) => {
            if let Some(value) = &edit.set {
                *current = words(value);
            }
            let removed: Vec<String> =
                edit.remove.iter().flat_map(|flag| words(flag)).collect();
            current.retain(|flag| !removed.contains(flag));
            if let Some(value) = &edit.append {
                current.extend(words(value));
            }
        }
    }
}

/// The layers of `option` that apply to `platform`, in order: every
/// platform's, the operating system's, then the platform's own. `None`
/// for `false`, which drops all flags before it.
fn layers(
    option: &BuildFlagsOption,
    platform: &str
) -> Option<Vec<BuildFlagSet>> {
    match option {
        BuildFlagsOption::Enabled(false) => None,
        BuildFlagsOption::Enabled(true) => Some(Vec::new()),
        BuildFlagsOption::Config(config) => {
            let (os, _) = split_platform(platform);
            let mut layers = vec![config.common()];
            layers.extend(
                config
                    .platforms
                    .iter()
                    .filter(|(key, _)| {
                        normalize_os(key) == os && *key != platform
                    })
                    .map(|(_, set)| set.clone())
            );
            layers.extend(
                config
                    .platforms
                    .iter()
                    .filter(|(key, _)| *key == platform)
                    .map(|(_, set)| set.clone())
            );
            Some(layers)
        }
    }
}

/// Where split-off debug information should point instead of the build
/// directory, for a build that keeps debug information.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DebugInfo<'a> {
    /// The temporary build directory, as the compilers see it.
    pub build_dir: &'a str,
    /// The package's name, which names its directory under
    /// `/usr/src/debug`.
    pub name: &'a str
}

/// What the flags of one build are resolved from.
#[derive(Debug, Clone, Copy, Default)]
pub struct FlagSources<'a> {
    /// The platform the build targets (`linux-amd64`).
    pub platform: &'a str,
    /// The registry's `build_flags`.
    pub registry: Option<&'a BuildFlagsOption>,
    /// The recipe's `build_flags`.
    pub recipe: Option<&'a BuildFlagsOption>,
    /// Set when the build keeps debug information (for a `:debug`
    /// sub-package).
    pub debug: Option<DebugInfo<'a>>
}

/// The build flags for `sources`, by variable, before the environment is
/// considered (see [`exports`]). Variables with no flags are left out.
#[must_use]
pub fn resolve(sources: &FlagSources<'_>) -> BTreeMap<&'static str, String> {
    let mut flags = default_flags(sources.platform);
    let mut all_layers = Vec::new();
    let mut disabled = false;
    for option in [sources.registry, sources.recipe].into_iter().flatten() {
        if let Some(layers) = layers(option, sources.platform) {
            all_layers.extend(layers);
        } else {
            // `false` drops the defaults and every change made so far.
            flags = Flags::default();
            all_layers.clear();
            disabled = true;
        }
    }

    let mut cflags = flags.cflags.clone();
    for layer in &all_layers {
        apply_value(&mut cflags, layer.cflags.as_ref());
        apply_value(&mut flags.ldflags, layer.ldflags.as_ref());
        apply_value(&mut flags.rustflags, layer.rustflags.as_ref());
        apply_value(&mut flags.makeflags, layer.makeflags.as_ref());
    }
    // C++ starts from the final C flags, so changes to them apply to both.
    let mut cxxflags = [cflags.as_slice(), flags.cxx_extra.as_slice()].concat();
    for layer in &all_layers {
        apply_value(&mut cxxflags, layer.cxxflags.as_ref());
    }

    // Debug information on top, unless the flags were turned off (as
    // makepkg's `debug` option adds `DEBUG_CFLAGS` last). The build
    // directory is a random temporary one: it is mapped to a fixed path so
    // the debug information (and the build) does not depend on it.
    if let Some(debug) = sources.debug.filter(|_| !disabled) {
        let mut c_debug = words("-g");
        let mut rust_debug = words("-C debuginfo=2");
        if !debug.build_dir.is_empty()
            && !debug.build_dir.contains(char::is_whitespace)
            && !debug.name.contains(char::is_whitespace)
        {
            let map = format!(
                "{}={DEBUG_SOURCE_DIR}/{}",
                debug.build_dir, debug.name
            );
            c_debug.push(format!("-ffile-prefix-map={map}"));
            rust_debug.push(format!("--remap-path-prefix={map}"));
        }
        cflags.extend(c_debug.iter().cloned());
        cxxflags.extend(c_debug);
        flags.rustflags.extend(rust_debug);
    }

    finish(&cflags, &cxxflags, &flags)
}

/// The flags of `resolved` to export into the build's shell: those whose
/// variable `is_set` does not report as set already in Zoi's environment,
/// which the user's own value then keeps.
#[must_use]
pub fn exports(
    resolved: &BTreeMap<&'static str, String>,
    is_set: impl Fn(&str) -> bool
) -> Vec<(String, String)> {
    resolved
        .iter()
        .filter(|(name, _)| !is_set(name))
        .map(|(name, value)| ((*name).to_string(), value.clone()))
        .collect()
}

/// The `build_flags` of a `repo.yaml` document, ignoring everything else in
/// it.
///
/// # Errors
///
/// Returns an error if the document is not YAML or its `build_flags` is
/// not valid.
pub fn parse_repo_yaml_flags(text: &str) -> Result<Option<BuildFlagsOption>> {
    /// The one key of `repo.yaml` read here.
    #[derive(serde::Deserialize)]
    struct RepoFlags {
        /// The registry's `build_flags`.
        #[serde(default)]
        build_flags: Option<BuildFlagsOption>
    }
    Ok(serde_yaml::from_str::<RepoFlags>(text)?.build_flags)
}

/// The `repo.yaml` of the registry `package_file` belongs to: the nearest
/// directory above the recipe's that has one.
#[must_use]
pub fn registry_manifest(package_file: &Path) -> Option<PathBuf> {
    let package_dir = super::bundle::package_dir(package_file);
    package_dir
        .ancestors()
        .skip(1)
        .map(|dir| dir.join("repo.yaml"))
        .find(|manifest| manifest.is_file())
}

/// The `build_flags` of the registry `package_file` belongs to.
///
/// A recipe extracted from a `.zsa` bundle has no registry around it: its
/// bundle carries the registry's `build_flags` in [`BUNDLE_FLAGS_FILE`]
/// instead.
///
/// # Errors
///
/// Returns an error if the registry's `repo.yaml` (or the bundle's flags
/// file) cannot be read or has invalid `build_flags`.
pub fn registry_flags(package_file: &Path) -> Result<Option<BuildFlagsOption>> {
    let package_dir = super::bundle::package_dir(package_file);
    if package_dir.join(super::bundle::BUNDLE_MARKER).is_file() {
        let carried = package_dir.join(BUNDLE_FLAGS_FILE);
        if !carried.is_file() {
            return Ok(None);
        }
        let text = fs::read_to_string(&carried)?;
        return serde_yaml::from_str(&text).map(Some).map_err(|e| {
            anyhow!("Invalid build flags in the source bundle: {e}")
        });
    }
    let Some(manifest) = registry_manifest(package_file) else {
        return Ok(None);
    };
    let text = fs::read_to_string(&manifest)?;
    parse_repo_yaml_flags(&text).map_err(|e| {
        anyhow!("Invalid build_flags in '{}': {e}", manifest.display())
    })
}

/// Sets the build flags of a build of `pkg` (the recipe `package_file`) for
/// `platform` up in `lua`, before the recipe is loaded: the shell `cmd`
/// runs in exports them, and the `BUILD_FLAGS` global shows them (with the
/// values a variable set in the environment keeps).
///
/// `build_dir` is the build's directory; debug information is kept (with
/// it mapped to `/usr/src/debug/<name>`) when `keep_debug` is set.
///
/// # Errors
///
/// Returns an error if the registry's `build_flags` cannot be read, or the
/// Lua environment cannot be changed.
pub fn apply(
    lua: &Lua,
    package_file: &Path,
    pkg: &Package,
    platform: &str,
    build_dir: &Path,
    keep_debug: bool
) -> Result<()> {
    let registry = registry_flags(package_file)?;
    let build_dir = build_dir.to_string_lossy();
    let resolved = resolve(&FlagSources {
        platform,
        registry: registry.as_ref(),
        recipe: pkg.build_flags.as_ref(),
        debug: keep_debug.then_some(DebugInfo {
            build_dir: &build_dir,
            name: &pkg.name
        })
    });
    let exported = exports(&resolved, |name| std::env::var_os(name).is_some());

    let visible = lua.create_table().map_err(|e| anyhow!(e.to_string()))?;
    for name in VARIABLES {
        let value = std::env::var(name)
            .ok()
            .or_else(|| resolved.get(name).cloned());
        if let Some(value) = value {
            visible
                .set(name, value)
                .map_err(|e| anyhow!(e.to_string()))?;
        }
    }
    lua.globals()
        .set("BUILD_FLAGS", visible)
        .map_err(|e| anyhow!(e.to_string()))?;
    lua.set_app_data(zoi_lua::api::BuildEnv { vars: exported });
    Ok(())
}

/// Whether a build of `pkg` for `platform` keeps debug information: when
/// it builds a `:debug` sub-package, which only happens for Linux targets
/// built on Linux (see the build's stripping).
#[must_use]
pub fn keeps_debug(pkg: &Package, platform: &str) -> bool {
    let debug = pkg.debug.clone().unwrap_or_default();
    cfg!(target_os = "linux")
        && platform.starts_with("linux")
        && debug.strip != StripMode::None
        && debug.sub_package
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use zoi_core::types::{
        BuildFlagSet, BuildFlagsConfig, BuildFlagsOption, FlagEdit, FlagValue
    };

    use super::{
        DebugInfo, FlagSources, defaults, exports, parse_repo_yaml_flags,
        resolve
    };

    /// The value of `name` in `flags`, or `""`.
    fn get<'a>(
        flags: &'a BTreeMap<&'static str, String>,
        name: &str
    ) -> &'a str {
        flags.get(name).map_or("", String::as_str)
    }

    #[test]
    fn linux_amd64_defaults_match_makepkg() {
        let flags = defaults("linux-amd64");
        assert_eq!(
            get(&flags, "CFLAGS"),
            "-march=x86-64 -mtune=generic -O2 -pipe -fno-plt -fexceptions \
             -Wp,-D_FORTIFY_SOURCE=3 -Wformat -Werror=format-security \
             -fstack-clash-protection -fcf-protection -fno-omit-frame-pointer \
             -mno-omit-leaf-frame-pointer"
        );
        assert_eq!(
            get(&flags, "CXXFLAGS"),
            format!("{} -Wp,-D_GLIBCXX_ASSERTIONS", get(&flags, "CFLAGS"))
        );
        assert_eq!(
            get(&flags, "LDFLAGS"),
            "-Wl,-O1 -Wl,--sort-common -Wl,--as-needed -Wl,-z,relro \
             -Wl,-z,now -Wl,-z,pack-relative-relocs"
        );
        assert_eq!(get(&flags, "RUSTFLAGS"), "-Cforce-frame-pointers=yes");
        assert!(!flags.contains_key("MAKEFLAGS"));
    }

    #[test]
    fn other_platforms_get_their_own_defaults() {
        let arm = defaults("linux-arm64");
        let arm_c = get(&arm, "CFLAGS");
        assert!(arm_c.starts_with("-march=armv8-a -O2"));
        assert!(arm_c.contains("-mbranch-protection=standard"));
        assert!(!arm_c.contains("-fcf-protection"));
        assert!(!arm_c.contains("-mtune"));

        let riscv = defaults("linux-riscv64");
        assert!(!get(&riscv, "CFLAGS").contains("-march"));
        assert!(get(&riscv, "LDFLAGS").contains("-z,relro"));

        for mac in ["macos-arm64", "darwin-amd64"] {
            let flags = defaults(mac);
            assert_eq!(get(&flags, "CFLAGS"), "-O2 -pipe");
            assert_eq!(get(&flags, "CXXFLAGS"), "-O2 -pipe");
            assert!(!flags.contains_key("LDFLAGS"));
            assert!(!flags.contains_key("RUSTFLAGS"));
        }

        assert!(defaults("windows-amd64").is_empty());
    }

    #[test]
    fn registry_and_recipe_layers_change_the_defaults_in_order() {
        let registry: BuildFlagsOption = serde_yaml::from_str(
            r"
cflags:
  remove: [-fcf-protection]
  append: -fno-semantic-interposition
makeflags: -j4
platforms:
  linux:
    rustflags:
      append: -Ctarget-cpu=x86-64-v2
  linux-amd64:
    ldflags: -Wl,-O1
  linux-arm64:
    ldflags: ''
"
        )
        .expect("registry flags");
        let recipe = BuildFlagsOption::Config(Box::new(BuildFlagsConfig {
            cflags: Some(FlagValue::Edit(FlagEdit {
                remove: vec!["-Werror=format-security".to_string()],
                ..FlagEdit::default()
            })),
            cxxflags: Some(FlagValue::Edit(FlagEdit {
                append: Some("-std=c++17".to_string()),
                ..FlagEdit::default()
            })),
            ..BuildFlagsConfig::default()
        }));
        let flags = resolve(&FlagSources {
            platform: "linux-amd64",
            registry: Some(&registry),
            recipe: Some(&recipe),
            debug: None
        });

        let cflags = get(&flags, "CFLAGS");
        assert!(!cflags.contains("-fcf-protection"));
        assert!(!cflags.contains("-Werror=format-security"));
        assert!(cflags.ends_with("-fno-semantic-interposition"));
        // The C changes reach C++, which keeps its own on top.
        assert_eq!(
            get(&flags, "CXXFLAGS"),
            format!("{cflags} -Wp,-D_GLIBCXX_ASSERTIONS -std=c++17")
        );
        assert_eq!(get(&flags, "LDFLAGS"), "-Wl,-O1");
        assert_eq!(
            get(&flags, "RUSTFLAGS"),
            "-Cforce-frame-pointers=yes -Ctarget-cpu=x86-64-v2"
        );
        assert_eq!(get(&flags, "MAKEFLAGS"), "-j4");

        // Another platform: only its own entries apply.
        let arm = resolve(&FlagSources {
            platform: "linux-arm64",
            registry: Some(&registry),
            recipe: None,
            debug: None
        });
        assert!(!arm.contains_key("LDFLAGS"));
        assert!(get(&arm, "RUSTFLAGS").ends_with("-Ctarget-cpu=x86-64-v2"));
    }

    #[test]
    fn false_drops_the_flags_before_it() {
        let off = BuildFlagsOption::Enabled(false);
        let debug = Some(DebugInfo {
            build_dir: "/tmp/b",
            name: "demo"
        });
        assert!(
            resolve(&FlagSources {
                platform: "linux-amd64",
                registry: None,
                recipe: Some(&off),
                debug
            })
            .is_empty()
        );

        // A registry without flags still lets a recipe set some.
        let recipe = BuildFlagsOption::Config(Box::new(BuildFlagsConfig {
            cflags: Some(FlagValue::Replace("-O3".to_string())),
            ..BuildFlagsConfig::default()
        }));
        let flags = resolve(&FlagSources {
            platform: "linux-amd64",
            registry: Some(&off),
            recipe: Some(&recipe),
            debug
        });
        assert_eq!(
            flags,
            BTreeMap::from([
                ("CFLAGS", "-O3".into()),
                ("CXXFLAGS", "-O3".into())
            ])
        );

        // `true` is the defaults.
        let on = BuildFlagsOption::Enabled(true);
        assert_eq!(
            resolve(&FlagSources {
                platform: "linux-amd64",
                registry: Some(&on),
                recipe: Some(&on),
                debug: None
            }),
            defaults("linux-amd64")
        );
    }

    #[test]
    fn debug_builds_keep_debug_information() {
        let flags = resolve(&FlagSources {
            platform: "linux-amd64",
            registry: None,
            recipe: None,
            debug: Some(DebugInfo {
                build_dir: "/tmp/zoi-build-x",
                name: "demo"
            })
        });
        let map = "/tmp/zoi-build-x=/usr/src/debug/demo";
        for name in ["CFLAGS", "CXXFLAGS"] {
            assert!(
                get(&flags, name)
                    .ends_with(&format!(" -g -ffile-prefix-map={map}")),
                "{name}: {}",
                get(&flags, name)
            );
        }
        assert_eq!(
            get(&flags, "RUSTFLAGS"),
            format!(
                "-Cforce-frame-pointers=yes -C debuginfo=2 \
                 --remap-path-prefix={map}"
            )
        );
    }

    #[test]
    fn the_environment_wins() {
        let flags = defaults("linux-amd64");
        let exported = exports(&flags, |name| name == "CFLAGS");
        let names: Vec<&str> =
            exported.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(names, ["CXXFLAGS", "LDFLAGS", "RUSTFLAGS"]);
    }

    #[test]
    fn repo_yaml_build_flags_parse() {
        assert_eq!(
            parse_repo_yaml_flags("name: demo\ndescription: d\n")
                .expect("no flags"),
            None
        );
        assert_eq!(
            parse_repo_yaml_flags("name: demo\nbuild_flags: false\n")
                .expect("off"),
            Some(BuildFlagsOption::Enabled(false))
        );
        let parsed = parse_repo_yaml_flags(
            "build_flags:\n  cflags: \"-O3 -pipe\"\n  platforms:\n    \
             macos:\n      ldflags:\n        append: -Wl,-dead_strip\n"
        )
        .expect("flags");
        assert_eq!(
            parsed,
            Some(BuildFlagsOption::Config(Box::new(BuildFlagsConfig {
                cflags: Some(FlagValue::Replace("-O3 -pipe".to_string())),
                platforms: BTreeMap::from([(
                    "macos".to_string(),
                    BuildFlagSet {
                        ldflags: Some(FlagValue::Edit(FlagEdit {
                            append: Some("-Wl,-dead_strip".to_string()),
                            ..FlagEdit::default()
                        })),
                        ..BuildFlagSet::default()
                    }
                )]),
                ..BuildFlagsConfig::default()
            })))
        );

        // Typos are reported, not ignored.
        let err = parse_repo_yaml_flags("build_flags:\n  cflag: -O3\n")
            .expect_err("unknown key");
        assert!(err.to_string().contains("cflag"), "{err}");
        let err =
            parse_repo_yaml_flags("build_flags:\n  cflags:\n    apend: -O3\n")
                .expect_err("unknown edit key");
        assert!(err.to_string().contains("apend"), "{err}");
    }

    #[test]
    fn recipe_build_flags_deserialize_from_lua() {
        use mlua::{Lua, LuaSerdeExt};

        let lua = Lua::new();
        let value: mlua::Value = lua
            .load(
                r#"{ cflags = { remove = { "-fcf-protection" }, append = "-O3" },
                     platforms = { ["linux-arm64"] = { rustflags = "" } } }"#
            )
            .eval()
            .expect("table");
        let option: BuildFlagsOption =
            lua.from_value(value).expect("build flags");
        let BuildFlagsOption::Config(config) = option else {
            panic!("expected a table");
        };
        assert_eq!(
            config.cflags,
            Some(FlagValue::Edit(FlagEdit {
                set: None,
                remove: vec!["-fcf-protection".to_string()],
                append: Some("-O3".to_string())
            }))
        );
        assert_eq!(
            config
                .platforms
                .get("linux-arm64")
                .and_then(|set| set.rustflags.clone()),
            Some(FlagValue::Replace(String::new()))
        );

        let off: BuildFlagsOption =
            lua.from_value(mlua::Value::Boolean(false)).expect("false");
        assert_eq!(off, BuildFlagsOption::Enabled(false));
    }
}
