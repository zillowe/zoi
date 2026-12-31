# Packaging

This document provides guidance for packagers on how to build and package Zoi
for various distributions and package managers.

## Dependencies

Zoi has several dependencies that need to be installed for building from source
and for full functionality at runtime.

### Build-time Dependencies

These are required to compile Zoi from source.

- **Rust**: Current minimum version is `1.93.0` 2024 edition from the stable
channel (see [`rust-toolchain.toml`](./rust-toolchain.toml) for the channel and
[`Cargo.toml`](./Cargo.toml) for the Rust version and edition).
- **C/C++ Compiler**: A C and C++ compiler like `gcc`/`g++` is required (Luau,
the embedded Lua VM, is C++). Packages like `build-essential` (Debian/Ubuntu)
or `base-devel` (Arch Linux) usually provide this.
- **Clang/LLVM**: `clang` and `libclang-dev` (Debian/Ubuntu) or `clang-devel`
(Fedora) are required for `bindgen`.
- **Perl and Make**: Needed to compile the bundled OpenSSL (see
[Bundled libraries](#bundled-libraries)). Not needed when linking the system
OpenSSL.
- **pkg-config**: The `pkg-config` utility is needed to locate libraries.
- **liblzma**: The development libraries for lzma (`liblzma-dev`), **5.8 or
newer**. With an older version or none, Zoi compiles its own copy and links it
statically. `LZMA_API_STATIC=1` always does that.
- **Git**: Required to embed the commit hash in the binary version information.

#### Bundled libraries

By default OpenSSL, libgit2 and SQLite are compiled from source and linked
statically, so the binary does not depend on those libraries being installed.
This is what Zoi's own releases do. Compiling OpenSSL makes up a large share of
a clean build.

Distributions that prefer to link their own copies can do so with these
environment variables at build time. The resulting binary then needs those
libraries installed at runtime.

| Variable | Effect | Needs |
| --- | --- | --- |
| `OPENSSL_NO_VENDOR=1` | Link the system OpenSSL | `libssl-dev` / `openssl-devel` |
| `LIBGIT2_NO_VENDOR=1` | Link the system libgit2 | libgit2 **1.9.7 or newer 1.9.x** (`libgit2-dev`); older versions are rejected |
| `LIBSQLITE3_SYS_USE_PKG_CONFIG=1` | Link the system SQLite | `libsqlite3-dev` / `sqlite-devel` |

Add `OPENSSL_STATIC=1` or `SQLITE3_STATIC=1` to link the system library
statically instead (it must ship a static `.a`, as Debian's `-dev` packages
do).

Leave zstd as it is, compiled in. Applying the small delta of a kernel
compresses its modules again, which gives the same files only with the zstd
version that the registry's Zoi has. A Zoi linked to another one (with
`ZSTD_SYS_USE_PKG_CONFIG=1`) still works, but takes the full archives.

#### Runtime Dependencies

- **Required:** the shared libraries the release binaries link: the C library
(glibc), `libstdc++` and `libgcc_s` (the embedded Luau VM is C++), zlib
(`libz.so.1`) and, when it was 5.8 or newer at build time, liblzma
(`liblzma.so.5`). OpenSSL, libgit2 and SQLite are
compiled in (see [Bundled libraries](#bundled-libraries)).
- **Optional:**
  - `git`: Used by `zoi clone`, git-based project imports and dependencies,
  external git repositories, and `zoi sync -v`. Registry sync itself uses the
  bundled libgit2 and only falls back to `git` if that fails.
  - `strip` and `objcopy` (binutils): Used by `zoi package build` to strip
  binaries and split off debug information.
  - `bubblewrap`: The `bwrap` binary is required for building pure packages,
  running isolated apps, and running package hooks inside a target root
  (`zoi system distro build`, `--root`).

## Build Process

Zoi can be built from source using several methods.

### Using Cargo

This is the standard way to build Rust projects. The build process can be
influenced by environment variables (see [Environment Variables](#environment-variables)).

```sh
# Build zoi in release mode
cargo build --bin zoi --release

# Build zoid (ZoiOS daemon) in release mode
cargo build --bin zoid --release

# Build Zoi Mini and the ZoiOS installer
cargo build -p zoi-mini -p zoios-installer --release
```

This will produce the `zoi`, `zoid`, `zoi-mini` and `zoios-installer`
binaries in `target/release/`.

### Using the Justfile

The project provides a `Justfile` for convenience, which simplifies building
and installing.

```sh
# Configure build paths (creates config.just)
# You can also specify which binaries to build, comma-separated:
# --with-bin=zoi,zoi-mini,zoid,zoios-installer or all (default: zoi)
./configure --prefix=/usr/local --with-bin=zoi

# Build release binaries
just build

# Install the binaries to the configured location
sudo just install
```

### The graphical installer

`crates/installer-gui` builds `zoios-installer-gui`, the graphical installer
of ZoiOS live systems (GPUI, through gpui-kit). **Zoi's releases do not ship
it**: the release build scripts and `--with-bin=all` leave it out, and
`cargo publish` skips it (`publish = false`). Distributions that want it on
their live images package it themselves from Zoi's source tarball (Parlex
Linux's comes from Zoidberg).

Building it needs the development files of Wayland, xkbcommon (with its X11
part), xcb, fontconfig and freetype, which `./configure
--with-bin=zoios-installer-gui` checks for:

```sh
cargo build -p zoios-installer-gui --release
```

The installation itself is linked in (it is `zoios-installer`'s library),
so it runs the same programs as `zoios-installer` (`zoi` on `PATH`,
partitioning and filesystem tools). Install:

| File | Installed as |
| --- | --- |
| `target/release/zoios-installer-gui` | `/usr/bin/zoios-installer-gui` |
| `crates/installer-gui/data/zoios-installer-gui-launch` | `/usr/bin/zoios-installer-gui-launch` (mode 755) |
| `crates/installer-gui/data/org.zillowe.ZoiosInstaller.desktop.in` | `/usr/share/applications/org.zillowe.ZoiosInstaller.desktop`, with `@DISTRO_NAME@` replaced |
| `crates/installer-gui/data/org.zillowe.ZoiosInstaller.svg` | `/usr/share/icons/hicolor/scalable/apps/org.zillowe.ZoiosInstaller.svg` |
| `crates/installer-gui/data/org.zillowe.ZoiosInstaller.metainfo.xml` | `/usr/share/metainfo/org.zillowe.ZoiosInstaller.metainfo.xml` |
| `man/zoios-installer-gui.adoc`, rendered by `scripts/man.sh` | `/usr/share/man/man8/zoios-installer-gui.8` |

The desktop entry is a template, so it is never named after a distribution
it is not: fill it from the distribution's definition, for example

```sh
sed -e 's/@DISTRO_NAME@/Parlex Linux/' \
    crates/installer-gui/data/org.zillowe.ZoiosInstaller.desktop.in \
    > org.zillowe.ZoiosInstaller.desktop
```

Its `Exec` is `zoios-installer-gui-launch`, which starts the installer as
root (with `sudo` when that needs no password, else `pkexec`, through the
desktop's polkit agent) and passes the session's display variables on. The
window's application ID is `org.zillowe.ZoiosInstaller`, so the desktop
entry must keep that name.

At run time it needs:

- a Vulkan driver and loader (Mesa's drivers, with lavapipe as the
  software fallback in virtual machines),
- fontconfig and freetype, and a Wayland or X11 session,
- `sudo` or `pkexec` (polkit, with the desktop's agent) for the launcher,
- `cfdisk` (util-linux) and a terminal (Konsole, GNOME Console, GNOME
  Terminal, foot or xterm) for partitioning by hand,
- recommended: the Zeno fonts (`@main/fonts/zeno`): the interface is drawn
  in Zeno Sans UI (headings in Zeno Sans Display) and logs in Zeno Mono
  Code, in one weight, and falls back to the desktop's fonts without them.

The live system's `/etc/os-release` `VERSION` (such as `1.0 Beta`), or else
its `IMAGE_VERSION` (such as `2026.12.19`), is shown under the logo; the
distribution's name and logo come from its definition (`name`, `logo`),
never from the binary. So do the screenshots shown for each profile
(`screenshots`), files the live image provides; pictures it does not have are
left out.

Neither installer has a definition built in, and neither starts
without one. Package yours as `/usr/share/zoios-installer/distro.yaml`, with
the pictures it names, and have the packages of the installers require it, as
Zoidberg's `@core/zoi:installer` requires `@core/parlex/installer`. `man
zoios-installer` describes the file.

From a checkout:

```sh
just gui                 # build it (debug) into dist/bin
just gui-run             # run it as a dry run, which changes nothing
just gui-lint            # clippy on it alone
just gui-test            # its tests (headless windows)
```

### The Software Center

`crates/software-center` builds `zoi-software-center`, the graphical software
center (GPUI, through gpui-kit), for Linux and macOS. Zoi's releases ship it,
listed in the signed `SHA512SUMS` like every other file:

| File | What it is |
| --- | --- |
| `zoi-software-center-linux-{amd64,arm64}.tar.zst` | the program, its helper for Flatpak under `libexec/`, its desktop entry, metadata, file type, icon and files for GNOME's Shell under `share/`, and its systemd units under `lib/` |
| `zoi-software-center-linux-{amd64,arm64}.AppImage` | the program in one file, with a `.zsync` beside it for updates |
| `zoi-software-center_VERSION_{amd64,arm64}.deb`, `zoi-software-center-VERSION.{x86_64,aarch64}.rpm` | packages that depend on `zoi`, and recommend `flatpak` and its library |
| `zoi-software-center-macos-{amd64,arm64}.zip` | `Software Center.app`, not notarized by Apple |

`scripts/software-center.sh` builds them. ZoiOS distributions package it from
Zoi's source tarball instead. It needs the same development files as the
graphical installer on Linux, and those of Flatpak's library, 1.12 or newer
(`libflatpak-dev`, `flatpak-devel`), which `./configure
--with-bin=zoi-software-center` checks for:

```sh
cargo build -p zoi-software-center --release
```

`zoi-software-center-flatpak`, which only the Software Center starts, is the one
program that links that library, so everything else works without it. It is
looked for beside the Software Center and then in `/usr/libexec`, never on
`PATH`. For another directory, set `ZOI_LIBEXEC_DIR` to its absolute path when
building. Both programs have to be from the same build. Do not make the helper
setuid: Flatpak asks polkit itself.

| File | Installed as |
| --- | --- |
| `target/release/zoi-software-center` | `/usr/bin/zoi-software-center` |
| `target/release/zoi-software-center-flatpak` | `/usr/libexec/zoi-software-center-flatpak` |
| `crates/software-center/data/org.zillowe.SoftwareCenter.desktop` | `/usr/share/applications/org.zillowe.SoftwareCenter.desktop` |
| `crates/software-center/data/org.zillowe.SoftwareCenter.metainfo.xml` | `/usr/share/metainfo/org.zillowe.SoftwareCenter.metainfo.xml` |
| `crates/software-center/data/org.zillowe.SoftwareCenter.mime.xml` | `/usr/share/mime/packages/org.zillowe.SoftwareCenter.xml` |
| `crates/software-center/data/org.zillowe.SoftwareCenter.svg` | `/usr/share/icons/hicolor/scalable/apps/org.zillowe.SoftwareCenter.svg` |
| `crates/software-center/data/gnome/org.zillowe.SoftwareCenter.search-provider.ini` | `/usr/share/gnome-shell/search-providers/org.zillowe.SoftwareCenter.search-provider.ini` |
| `crates/software-center/data/gnome/org.zillowe.SoftwareCenter.SearchProvider.service` | `/usr/share/dbus-1/services/org.zillowe.SoftwareCenter.SearchProvider.service` |
| `crates/software-center/data/gnome/app-details/org.gnome.Software.{desktop,service}` | `/usr/share/doc/zoi-software-center/app-details/` |
| `crates/software-center/data/systemd/zoi-software-center-notify.service` | `/usr/lib/systemd/user/zoi-software-center-notify.service` |
| `crates/software-center/data/systemd/zoi-software-center-notify.timer` | `/usr/lib/systemd/user/zoi-software-center-notify.timer` |
| `crates/software-center/data/systemd/50-zoi-software-center.conf` | `/usr/share/doc/zoi-software-center/50-zoi-software-center.conf` |
| `man/zoi-software-center.adoc`, rendered by `scripts/man.sh` | `/usr/share/man/man1/zoi-software-center.1` |

The timer tells a user of updates once a day, and needs `busctl` and
`systemctl`, which come with systemd. It is off until a user turns it on in the
Software Center's settings. A distribution that wants it on for every user
installs the last of the three systemd files as
`/usr/lib/systemd/user/timers.target.d/50-zoi-software-center.conf` instead; a
user can still turn it off. Do not where something else tells of updates, as
Discover and GNOME Software do.

The two files in `data/gnome` have the search in GNOME's overview find
software that is not installed. Without GNOME they do nothing. The D-Bus file
starts `/usr/bin/zoi-software-center`; change its `Exec` where the program is
elsewhere.

The two in `data/gnome/app-details` have *App Details* in the menus of GNOME's
Shell open the Software Center. The Shell shows that entry only where there is
an `org.gnome.Software.desktop`, and calls `org.gnome.Software` on D-Bus. Both
are GNOME Software's names, so do not put them in place in the same package as
the program: a distribution installs them, as
`/usr/share/applications/org.gnome.Software.desktop` and
`/usr/share/dbus-1/services/org.gnome.Software.service`, with a package of their
own that conflicts with GNOME Software. The desktop entry is hidden from menus.

Newer firmware is listed where `fwupd` is installed, which it asks over D-Bus.
It is optional.

The window's application ID is `org.zillowe.SoftwareCenter`, so the desktop
entry must keep that name. The entry also opens `.flatpakref` and `.flatpakrepo`
files, and `flatpak+https:` and `appstream:` links, and `.snap` files and
`snap:` links. Looking into a `.snap` file takes `unsquashfs` (squashfs-tools),
which snapd needs too. It opens Zoi's own `.zpa` files as well. The file under
`mime/packages` gives those their type, `application/x-zpa`, once
`update-mime-database /usr/share/mime` has run; without it they are plain zstd
files, and an archiver opens them. Where another program opens any of these too,
such as Discover or GNOME Software (which take `application/x-zpa` where `zoid`
runs, since it tells PackageKit's frontends of that type), a distribution
chooses the default in `mimeapps.list`:

```ini
[Default Applications]
application/x-zpa=org.zillowe.SoftwareCenter.desktop
```

The window's name, its
logo, the featured applications and the front page's rows are the
distribution's: ship them as `/usr/share/zoi-software-center/config.yaml`
(`crates/software-center/data/config.example.yaml` explains every setting).

At run time it needs:

- `zoi` of the same version or newer, on `PATH` or where it is usually
  installed: every change is made by it,
- a Vulkan driver and loader, fontconfig, freetype, and a Wayland or X11
  session, as the graphical installer does,
- `pkexec` (polkit, with the desktop's agent) for changes for everyone,
- recommended: the Zeno fonts (`@main/fonts/zeno`),
- optional: `flatpak` 1.12 or newer, for the applications of Flatpak. Without it
  nothing of them is shown. Its library (`libflatpak.so.0`) too, which some
  distributions package apart from the command: `libflatpak0` in Debian,
  `flatpak-libs` in Fedora. Recommend both rather than requiring them.

### The Media Writer

`crates/media-writer` builds `zoios-media-writer`, a graphical program (GPUI,
through gpui-kit) that writes Parlex Linux or an ISO file to a USB drive, on
Linux, macOS and Windows. Zoi's releases ship it:

| File | What it is |
| --- | --- |
| `zoios-media-writer-linux-{amd64,arm64}.tar.zst` | the program, and its desktop entry, metadata and icon under `share/` |
| `zoios-media-writer-linux-{amd64,arm64}.AppImage` | the program in one file, with a `.zsync` beside it for updates |
| `zoios-media-writer_VERSION_{amd64,arm64}.deb`, `zoios-media-writer-VERSION.{x86_64,aarch64}.rpm` | packages, which do not need `zoi` |
| `zoios-media-writer-macos-{amd64,arm64}.zip` | `ZoiOS Media Writer.app`, not notarized by Apple |
| `zoios-media-writer-windows-{amd64,arm64}.exe` | the program in one file, not signed |

`scripts/media-writer.sh` builds them, and `scripts/media-writer.ps1` those for
Windows, on Windows only. On Linux it needs the same development files as
the graphical installer, which `./configure --with-bin=zoios-media-writer`
checks for:

```sh
cargo build -p zoios-media-writer --release
```

| File | Installed as |
| --- | --- |
| `target/release/zoios-media-writer` | `/usr/bin/zoios-media-writer` |
| `crates/media-writer/data/org.zillowe.MediaWriter.desktop` | `/usr/share/applications/org.zillowe.MediaWriter.desktop` |
| `crates/media-writer/data/org.zillowe.MediaWriter.metainfo.xml` | `/usr/share/metainfo/org.zillowe.MediaWriter.metainfo.xml` |
| `crates/media-writer/data/org.zillowe.MediaWriter.svg` | `/usr/share/icons/hicolor/scalable/apps/org.zillowe.MediaWriter.svg` |
| `man/zoios-media-writer.adoc`, rendered by `scripts/man.sh` | `/usr/share/man/man1/zoios-media-writer.1` |

The window's application ID is `org.zillowe.MediaWriter`, so the desktop entry
must keep that name.

At run time it needs:

- `udisks2`, which lists, opens, ejects and formats the drives, and polkit with
  the desktop's agent, which asks for a password where one is needed. The
  program itself never runs as root,
- a Vulkan driver and loader, fontconfig, freetype, and a Wayland or X11
  session,
- a desktop portal for choosing a file,
- recommended: the Zeno fonts (`@main/fonts/zeno`).

The distributions it offers, with the servers and the fingerprints of the keys
that must have signed a release, are in `crates/media/distributions/`, one file
for each, and are built in.

### distro-check (Linux)

A script that checks a distribution; nothing is compiled when packaging it.
It compiles `syscheck.c` itself when it runs and a C compiler is there, so
the two files stay in one directory, and `/usr/bin/distro-check` is a small
script that runs `/usr/lib/distro-check/distro-check.sh "$@"`.

| File | Installed as |
| --- | --- |
| `scripts/distro-check/distro-check.sh` | `/usr/lib/distro-check/distro-check.sh` (mode 755) |
| `scripts/distro-check/syscheck.c` | `/usr/lib/distro-check/syscheck.c` |
| `man/distro-check.adoc`, rendered by `scripts/man.sh` | `/usr/share/man/man1/distro-check.1` |

It needs a POSIX shell, coreutils, findutils, awk, grep and sed. Optional: a
C compiler, binutils (`--deep`) and curl (`--network`).

### Building .deb and .rpm Packages

Zoi supports generating `.deb` and `.rpm` packages for Linux distributions
using `cargo-deb` and `cargo-generate-rpm`.

#### Debian/Ubuntu (.deb)

To build a `.deb` package, ensure `cargo-deb` is installed:

```sh
cargo install cargo-deb
cargo deb -p zoi-rs
```

The resulting package will be located in `target/debian/`.

#### Fedora/RHEL (.rpm)

To build an `.rpm` package, ensure `cargo-generate-rpm` is installed:

```sh
cargo install cargo-generate-rpm
cargo generate-rpm -p zoi-rs
```

The resulting package will be located in `target/generate-rpm/`.

## Environment Variables

Zoi uses a few environment variables at build time.

- **`ZOI_COMMIT_HASH`**: Embeds the git commit hash into the binary.
This is used by the `zoi version` command. The build scripts in `scripts/`
set this automatically.
- **`POSTHOG_API_KEY`** & **`POSTHOG_API_HOST`**: These are used to configure
the optional, opt-in telemetry feature. They can be set in a `.env` file at
the root of the project.
The `.env.example` file shows the format. Runtime environment variables with
the same names take precedence over the baked-in build-time values.
- **`SENTRY_DSN`** & **`SENTRY_ENVIRONMENT`**: These configure the optional,
opt-in Sentry error reporting and local crash envelopes. `SENTRY_DSN` is the
Sentry project DSN. `SENTRY_ENVIRONMENT` is a free-form tag (`production`,
`development`, `ci`) attached to events for filtering in the Sentry UI; it
does not change SDK behavior. Set `development` locally, `ci` in CI, and
`production` for releases. Like the PostHog keys, they can come from `.env`
or CI/CD variables, with runtime env winning.
- **`ZOI_DEFAULT_REGISTRY`**: Sets the default package registry URL.
This is used when no registry is configured by the user.
It can be set in a `.env` file.
- **`ZOI_AUTHORITIES_KEY_1`** to **`ZOI_AUTHORITIES_KEY_9`**: Sets the trusted
PGP fingerprints or key names for the default registry.
These define the "Root of Trust" for verifying Git commit signatures during `zoi sync`.
- **`ZOI_ABOUT_PACKAGER_AUTHOR`**, **`ZOI_ABOUT_PACKAGER_EMAIL`**,
**`ZOI_ABOUT_PACKAGER_HOMEPAGE`**: Allows a packager to embed their own contact
details into the binary. This information is displayed in the `zoi about`
command output, which is useful for users of a specific package to identify
the package maintainer.

## Built-in PGP Keyring

Zoi supports baking trusted PGP public keys directly into the binary.
Any `.asc` file placed in the `crates/core/src/builtin/pgp/` directory will
be embedded at build time.

On startup, Zoi automatically imports these embedded keys into the user's
local keyring (`<data-dir>/pgps/`, e.g. `~/.local/share/zoi/pgps/` on Linux;
see [Storage Locations](https://zillowe.qzz.io/docs/zds/zoi/storage)).
This is the recommended way to distribute "Root of Trust" keys for custom or internal registries.

## Built-in Registries

Zoi ships the official and supported package registries as YAML definitions
embedded into the binary, so registry resolution does not depend on a remote
central database at runtime. Applications can reference these by handle via
`zoi sync set <handle>` / `zoi sync add <handle>`.

1. Place a registry definition in `crates/core/src/builtin/registries/<handle>.yaml`.
   The file must declare a `handle`, `name`, `description`, `git` URL,
   `branch`, a `type` (`official` or `third-party`), and whether it is the
   single `set` registry.
2. Build Zoi as usual. The build system embeds every YAML file in that
   directory and resolves handles against them at runtime.

Exactly one built-in registry should be marked `set: true`; this becomes the
default registry that is used when none is configured by the user.

## Embedding Global Hooks

Similar to PGP keys, Zoi can embed global transaction hooks directly into
the binary. These hooks are YAML files that define system-wide maintenance
tasks triggered by file modifications.

Zoi brings none at present: they come with the packages of the tools they run
(see [Hooks for System Caches](#hooks-for-system-caches)).

1. Place your hook definition files (`.hook.yaml`) in the
`crates/core/src/builtin/hooks/` directory.
2. Build Zoi as usual.

The build system will automatically embed these hooks.
They are loaded on every transaction and never ask for trust. A package's hook
of the same name does not replace them. One in `/etc/zoi/hooks/` does, and so
does one of a user in `<data-dir>/hooks/` (e.g. `~/.local/share/zoi/hooks/` on
Linux; see [Storage Locations](https://zillowe.qzz.io/docs/zds/zoi/storage)).

## Hooks for System Caches

The hooks for these caches come with the packages of the tools they run
(`${pkgstore}/hooks/`, see
[Global Transaction Hooks](https://zillowe.qzz.io/docs/zds/zoi/guides/transaction-hooks)).
A registry that a whole system is installed from has to ship these, or the
caches get old without a message:

| With the package that has | Runs when these change                             | In pure builds |
| ------------------------- | -------------------------------------------------- | -------------- |
| `ldconfig`                | `/usr/lib`, `/etc/ld.so.conf`, `/etc/ld.so.conf.d` | `pure: true`   |
| `fc-cache`                | `/usr/share/fonts`, `/usr/local/share/fonts`       | no             |
| `gtk-update-icon-cache`   | `/usr/share/icons`, `/usr/local/share/icons`       | no             |
| `update-desktop-database` | `/usr/share/applications/*.desktop`                | no             |

Zoidberg has them in `@core/glibc`, `@core/fontconfig`,
`@main/gnome/gtk4:update-icon-cache` and `@main/desktop-file-utils`.

## Command-Not-Found Hooks

`crates/cli/shell/` holds the shells' command-not-found hooks, which run
`zoi command-not-found` for a missing command: it names the package that
provides it and offers to install it (as Fedora's
PackageKit-command-not-found does). Ship them with `zoi` at these paths:

| File                                        | Install as                                                         |
| ------------------------------------------- | ------------------------------------------------------------------ |
| `crates/cli/shell/command-not-found.bash`   | `/usr/share/zoi/command-not-found.bash`                            |
| `crates/cli/shell/command-not-found.zsh`    | `/usr/share/zoi/command-not-found.zsh`                             |
| `crates/cli/shell/command-not-found.ps1`    | `/usr/share/zoi/command-not-found.ps1`                             |
| `crates/cli/shell/command-not-found.fish`   | `/usr/share/fish/vendor_functions.d/fish_command_not_found.fish`   |
| `crates/cli/shell/command-not-found.elv`    | `/usr/share/elvish/lib/zoi-command-not-found.elv`                  |

Fish loads its hook by itself. The others are sourced from the shell's
startup file: a distribution where Zoi is the system package manager (as
on ZoiOS) sources the bash and zsh ones from `/etc/bash.bashrc` and
`/etc/zsh/zshrc`; elsewhere users add them (see the `zoi(1)` man page).

## Completions and Man Pages

Zoi provides commands to generate shell completions and man pages.
These should be included in the package.

- **Shell Completions:**
  Completions can be generated for various shells using the `shell` command:

  ```sh
  ./target/release/zoi shell <shell> # generates completions and set them up for the user
  ```

  ```sh
  ./target/release/zoi generate-completions <shell> # generates completions and prints them
  ```

  Where `<shell>` can be `bash`, `fish`, `zsh`, etc.

- **Man Pages:**
  The man page sources are AsciiDoc files in the `man/` directory
  (`zoi.adoc`, `zoi-mini.adoc`, `zoi-rs.adoc`, `zoi-lua.adoc`, `zoid.adoc`
  and `zoios-installer.adoc`). The rendered section is taken from the page
  title, so `zoi.adoc` renders `zoi.1`, `zoi-mini.adoc` renders
  `zoi-mini.1`, `zoi-rs.adoc` renders `zoi-rs.3`, `zoi-lua.adoc` renders
  `zoi-lua.5`, `zoid.adoc` renders `zoid.8`, and `zoios-installer.adoc`
  renders `zoios-installer.8`. Ship each page with the binary it documents.

  Every release publishes the pre-rendered pages as signed release assets,
  so fetch them from the release like any other asset.

  The rendered pages and the `LICENSE` are attached to each release under
  its `downloads` directory, and their digests appear in the release's
  `SHA512SUMS` and `SHA256SUMS`, which are signed (`.asc` with gpg,
  `.sig.pq` post-quantum):

  ```text
  <release>/downloads/zoi.1
  <release>/downloads/zoi-mini.1
  <release>/downloads/zoi-rs.3
  <release>/downloads/zoi-lua.5
  <release>/downloads/zoid.8
  <release>/downloads/zoios-installer.8
  <release>/downloads/LICENSE
  ```

  Looking a digest up by unanchored substring is a trap: the manifest also
  contains `zoi-linux-amd64.tar.zst` and its `.bsdiff` patch, and a search
  for `zoi.1` or `LICENSE` will happily match an unrelated entry. Match the
  asset name exactly.

  Rendering them yourself would mean requiring `asciidoctor`
  (or `rubygem-asciidoctor` on Fedora/RHEL), and with it a Ruby toolchain,
  solely to reproduce files the release has already signed.

  If you are working from a checkout rather than a release, render locally
  with `./scripts/man.sh` (equivalent to `just man`), which writes
  `scripts/release/man/`.

## Existing Packaging Files

We maintain packaging files for several package managers in the `packages/`
directory. These can be used as a reference.

### Arch Linux (AUR)

- [`zoi`](./packages/aur/zoi/PKGBUILD): For building from source.
- [`zoi-bin`](./packages/aur/zoi-bin/PKGBUILD): For packaging pre-compiled binaries.

### Homebrew

- [`zoi.rb`](./packages/brew/zoi.rb): Homebrew formula.

### Scoop

- [`zoi.json`](./packages/scoop/zoi.json): Scoop manifest for Windows.

### RHEL

- [`zoi.spec`](./packages/rpm/zoi.spec): RPM spec file for RHEL distros.

### Debian / Ubuntu (OpenSUSE Build Service)

- [`packages/obs/`](./packages/obs/): Debian source package files (`control`, `rules`, `changelog`, `zoi.dsc`) used to publish native APT repositories on the OpenSUSE Build Service (OBS) for Debian (Unstable, Testing, 13) and Ubuntu on `x86_64` and `aarch64`.

## Packaging Status

[![Packaging status](https://repology.org/badge/vertical-allrepos/zoi.svg)](https://repology.org/project/zoi/versions)
