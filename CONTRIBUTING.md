# Contributing

First of all, thank you for considering contributing to Zoi!
We're excited to have you on board and appreciate your help in
making our project better. Every contribution, no matter how small, is valuable to us.

<details>
<summary>Table of Contents</summary>

- [How to Contribute](#how-to-contribute)
  - [Reporting Bugs or Requesting Features](#reporting-bugs-or-requesting-features)
  - [Contributing Code](#contributing-code)
- [Development](#development)
  - [Prerequisites](#prerequisites)
  - [Installation locally](#installation-locally)
  - [Faster builds](#faster-builds)
  - [Development Commands](#development-commands)
  - [Measuring speed](#measuring-speed)
  - [Resolutions that were reported](#resolutions-that-were-reported)
- [Crash Reports](#crash-reports)
- [Commit Messages](#commit-messages)
- [Code of Conduct](#code-of-conduct)

</details>

## How to Contribute

We welcome contributions in many forms, including bug reports, feature requests,
documentation improvements, and code contributions.

You can only use our main [GitLab mirror](/README.md#repositories-mirrors) for contributions.

- [GitLab](https://gitlab.com/zillowe/zillwen/zusty/zoi): Main
- [GitHub](https://github.com/zillowe/zoi) or
[Codeberg](https://codeberg.org/zillowe/zoi): Issues only are welcomed if
you don't want to use GitLab but GitLab is still the preferred method.

### Reporting Bugs or Requesting Features

If you find a bug or have an idea for a new feature, please check our
[**issue tracker**](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/work_items) to
see if it has already been reported. If not, feel free to open a new issue.

- [Report a Bug](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/work_items/new?issuable_template=Bug%20Report)
- [Request a Feature](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/work_items/new?issuable_template=Feature%20Request)
- [Request an Enhancement](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/work_items/new?issuable_template=Enhancement%20Request)

### Contributing Code

If you'd like to contribute code, please follow these steps:

1. **Fork the repository** on [GitLab](https://gitlab.com/zillowe/zillwen/zusty/zoi).
2. **Clone your fork** to your local machine.
3. **Create a new branch** for your changes.

   ```sh
   git checkout -b my-feature-branch
   ```

4. **Make your changes** and commit them with a clear and descriptive message.
5. **Push your changes** to your fork.
6. **Open a merge request** to the `main` branch of the original repository.

## Development

To get started with developing Zoi, you'll need to set up your local environment.

### Prerequisites

- **Rust:** Make sure you have the latest version of Rust and Cargo installed.
You can find instructions at [rust-lang.org](https://www.rust-lang.org/tools/install).
- **Just:** The `just` command is required for our Justfile-based build process.

See [`PACKAGING.md`](./PACKAGING.md) for more information.

### Installation locally

To test Zoi locally you must first build and install it manually using
`just` (Or you can install [pre-compiled binaries](./INSTALL.md) instead):

1. **Configure the build:**

   ```sh
   ./configure
   ```

2. **Build and install:**

   ```sh
   just build
   # Or for a debug build:
   # just dev
   sudo just install
   ```

### Faster builds

Two optional tools make local builds faster.

**kache** (compiler cache). Install it from [its installation guide](https://ninja.kunobi.com/docs/kache/getting-started/installation) and point Cargo at it:

```sh
export RUSTC_WRAPPER=kache
```

`kache stats --last-build` and `kache explain` show what was reused and why something was rebuilt. It does not speed up recompiling the crate you just edited; that is always a cache miss.

**mold** (linker, Linux only). Install `mold` from your distribution; the `just` recipes use it when it is there. To use it with plain `cargo` too, set it for your target, for example in `~/.cargo/config.toml`:

```toml
[target.x86_64-unknown-linux-gnu]
linker = "clang"
rustflags = ["-C", "link-arg=-fuse-ld=mold"]
```

The Justfile exports `RUSTFLAGS`, which overrides `rustflags` from Cargo config. Because the flags differ, switching between `just` and plain `cargo` builds everything twice.

**System libraries.** By default OpenSSL, libgit2 and SQLite are compiled from source (vendored/bundled), so release binaries don't depend on the libraries installed on a user's machine. OpenSSL alone takes a large share of a clean build. On Linux, the development recipes (`dev`, `check`, `lint`, `test`, `gui*`, `center*`) use the installed OpenSSL and SQLite when `pkg-config` finds them; set `OPENSSL_NO_VENDOR=0` or `LIBSQLITE3_SYS_USE_PKG_CONFIG=0` to compile one anyway. `just build` always follows your environment. For plain `cargo`, or to use the installed libgit2 as well, set:

```sh
# Debian/Ubuntu: apt install libssl-dev libgit2-dev libsqlite3-dev pkg-config
export OPENSSL_NO_VENDOR=1
export LIBGIT2_NO_VENDOR=1
export LIBSQLITE3_SYS_USE_PKG_CONFIG=1
```

libgit2 must be a 2.0.x release to match the `git2` crate. Debian 13 ships 1.9.0, so leave `LIBGIT2_NO_VENDOR` unset there. Don't set these for release builds.

CI links its test, lint and Linux release builds with mold too, and its lint and test jobs use the system OpenSSL and SQLite (libgit2 stays vendored, since Debian's is too old). Release builds still compile the libraries in. Windows and macOS builds keep their default linkers, since mold only produces Linux binaries.

### Development Commands

- **`build`**: Builds a release version of Zoi.

  ```sh
  just build
  ```

- **`dev`**: Builds a dev version of Zoi.

  ```sh
  just dev
  ```

- **`check`, `lint`, `test`**: `cargo check`, clippy and the tests over the
  workspace, as CI runs them, the graphical programs (below) included.

### Measuring speed

`scripts/bench.py` times the commands users wait for (`search`, `sync`,
`install`, `update`, ...) on a generated system: a registry of 5000 packages,
2000 of them installed, with 500,000 files. It works in a temporary directory,
offline, and changes nothing of your system. It needs Python and about 3 GB of
disk space, and CI does not run it: run it by hand before and after a change
that is about speed.

```sh
just build
scripts/bench.py                  # all commands
scripts/bench.py --files 50000    # the same with fewer files, made faster
scripts/bench.py --strace         # count file accesses and programs instead
```

### Resolutions that were reported

A report about packages that do not resolve can come with a file saved with
`ZOI_SAVE_RESOLUTION`. `zoi helper replay-resolution FILE` makes that
resolution again on your machine. Recipes in it are run, in the sandbox every
recipe runs in.

Once the result is right, `zoi helper replay-resolution --update FILE` puts it
into the file. Add the file to `crates/tests/tests/assets/resolutions/`, and the
test `resolution_case` checks from then on that it stays that way.

### The graphical installer

`crates/installer-gui` (`zoios-installer-gui`) is the graphical installer of
ZoiOS live systems, built on GPUI (gpui-kit) with Zillowe's
[Napled](https://crates.io/crates/napled) components. It is a workspace member but
not a default one, and Zoi's releases leave it out: distributions package
it (see [PACKAGING.md](./PACKAGING.md#the-graphical-installer), which also
lists the development files it needs). CI lints and tests it with the rest
of the workspace. Its own recipes:

```sh
just gui          # build it (debug) into dist/bin
just gui-run      # run it as a dry run, which changes nothing
just gui-lint     # clippy on it alone
just gui-test     # its tests (headless windows)
```

To look at every screen, `tests/screens.rs` renders them offscreen to PNG
files (it needs a Vulkan driver, such as Mesa's lavapipe):

```sh
ZOIOS_SCREENS_DIR=/tmp/screens cargo test -p zoios-installer-gui --test screens
```

### The Software Center

`crates/software-center` (`zoi-software-center`) is the graphical software
center, built on GPUI with Zillowe's [Napled](https://crates.io/crates/napled)
components, for Linux, macOS and Windows. Like the graphical installer it is
a workspace member but not a default one. Releases ship it, built by the
`software-center:*` CI jobs, which also run on every push that changes it (see
[PACKAGING.md](./PACKAGING.md#the-software-center)). Its own recipes:

```sh
just center       # build it (debug) into dist/bin
just center-run   # run it: it changes this computer when told to
just center-lint  # clippy on it alone
just center-test  # its tests (headless windows)
```

It changes nothing itself: it runs `zoi`, the one the `ZOI` environment
variable names or else the one on `PATH` (or where Zoi usually is), so use a build of the same
checkout (`ZOI=$PWD/target/debug/zoi`). `tests/screens.rs` draws every
screen to PNG files:

```sh
ZOI_SCREENS_DIR=/tmp/screens cargo test -p zoi-software-center --test screens
```

On Linux it is two programs: `zoi-software-center-flatpak` does what needs
Flatpak's library, so building, linting or testing the Software Center or the
whole workspace needs its development files, 1.12 or newer:

```sh
sudo dnf install flatpak-devel       # Fedora
sudo apt-get install libflatpak-dev  # Debian, Ubuntu
```

`./configure --with-bin=zoi-software-center`, `just check`, `just lint`,
`just test`, `just bump` and the `center` recipes say so when they are missing.
The two talk in lines of JSON (`src/flatpak/protocol.rs`). They are always of
the same release, so raise the version there once for each release that changes
it, not with every commit. The tests use a made-up helper; with
`ZOI_REAL_FLATPAK=1`, as in CI, `--test flatpak` uses the real one on a remote
of its own, in a directory of its own.

For snaps it needs nothing of the sort: it talks to snapd over its socket
(`src/snap/client.rs`). The tests use a made-up snapd that listens on a socket in
a temporary directory (`src/testing/snapd.rs`), says what a test tells it to, and
notes what it was asked and told to do. No test talks to a real snapd or to the
Snap Store.

Building GPUI takes a lot of memory: avoid running another large cargo build
at the same time.

### The Media Writer

`crates/media-writer` (`zoios-media-writer`) is the window of the ZoiOS Media
Writer, and `crates/media` (`zoi-media`) its engine: releases and their
signatures, downloads, drives, and writing. Releases ship it for Linux, macOS
and Windows, built by the `media-writer:*` CI jobs. Its own recipes:

```sh
just writer       # build it (debug) into dist/bin
just writer-run   # run it: it erases the drive that is chosen and confirmed
just writer-lint  # clippy on it alone
just writer-test  # its tests (headless windows)
```

The tests use made-up drives and a server on this computer (`zoi_media::testing`)
and never touch a real drive. `tests/screens.rs` draws every screen to PNG files:

```sh
ZOI_SCREENS_DIR=/tmp/screens cargo test -p zoios-media-writer --test screens
```

After a change to the drives of macOS or Windows (`crates/media/src/macos`,
`crates/media/src/windows`), start the `media-writer:trial-*` jobs by hand. They
attach a virtual disk, write it, read it back, make it a normal drive again, and
keep what the system said about its drives in `answers/`. These tests are ignored
elsewhere, and refuse to run outside CI.

To offer another distribution, add a file to `crates/media/distributions/`.

## Crash Reports

Zoi has a built-in crash reporter that saves crash reports to disk.
The crash reports are saved to the `$XDG_STATE_HOME/zoi/crash` directory.
If `$XDG_STATE_HOME` is not set, the default is `~/.local/state/zoi/crash`.
Crash reports are not automatically sent anywhere off your machine.

Crash reports are written immediately when a panic occurs.
If Zoi crashes and you start Zoi again with telemetry enabled,
you will be asked whether to upload each pending report.
When telemetry is disabled, reports are only saved locally and you are never prompted.

Note: use the `zoi telemetry crash list` command to get a list of available crash reports.

Crash reports end in the `.zoicrash` extension.
The crash reports are in Sentry envelope format.
You can upload these to your own Sentry account to view their contents with
`zoi telemetry crash send <file>`, but the format is also publicly documented
so any other available tools can also be used.
The `zoi telemetry crash show <file>` command prints a report to stdout.

To send the crash report to the Zoi project, you can use the following CLI command using the Sentry CLI:

```sh
SENTRY_DSN="https://c8d665d2f696aa636baa4b68ff4a44c0@o4511544490459136.ingest.de.sentry.io/4511544501600336" sentry-cli send-envelope --raw <path to crash report>
```

Warning: the crash report can contain sensitive information.
The report doesn't purposely contain sensitive information,
but it does contain a backtrace and runtime context captured at the time of the crash.
This information is used to rebuild the stack trace but can also contain
sensitive data depending on when the crash occurred.

## Commit Messages

Please write clear and descriptive commit messages. A good commit message
should explain the "what" and "why" of your changes.

We mostly use [ZFGM Commits](https://zillowe.qzz.io/docs/methods/zfgm/commits)
when creating our commit messages, to use it with
[GCT](https://gitlab.com/zillowe/zillwen/zusty/gct) follow
[GCT Docs](https://zillowe.qzz.io/docs/zds/gct).

## Code of Conduct

By contributing to Zoi, you agree to abide by our
[Code of Conduct](./CODE_OF_CONDUCT.md).
Please read it to understand our community standards.

Thank you again for your interest in contributing to Zoi! We look forward to your contributions.
