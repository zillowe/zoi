# zoios-installer-gui

The graphical installer for ZoiOS distributions, such as Parlex Linux. It asks what `zoios-installer` (the TUI) asks, laid
out as Calamares and Anaconda lay it out: a sidebar of stages, a summary of
every choice as tiles (the ones still needed marked **Required**), a detail
page per choice with Cancel and Done, a review where the disk's name is
typed to confirm, a five-second countdown, the installation's progress and
log, and what to do afterwards (reboot, power off, a shell in the new
system, or stay in the live system).

Everything it decides with is the installer library (`zoios-installer`):
the configuration and its checks, the review, partitioning by hand, the
installation itself (run in-process on a thread of its own). It is built
with [GPUI Kit](https://gpui-kit.com) and runs on Wayland and X11.

## Running it

The installer partitions disks, so it runs as root, as Anaconda and
Calamares do. From the live system's desktop session, start it with the
launcher, which the desktop entry runs too:

```sh
zoios-installer-gui-launch
```

It uses `sudo` when that needs no password, else `pkexec`, and passes the
session's display variables (`WAYLAND_DISPLAY`, `DISPLAY`, `XAUTHORITY`,
`XDG_RUNTIME_DIR`) and `ZOI` on; neither keeps them by itself. It does not
pass `ZOIOS_CREDS_DECRYPTION_KEY`, which other users could see in the list
of processes: the installer asks for that password.

Started as another user it shows a screen saying so, and quits. To look
around without changing anything, it runs as any user with `--dry-run`: the
"installation" then shows every step it would take.

The options are the TUI's:

| Option | |
| --- | --- |
| `--config FILE\|URL` | A configuration to start from (`zoios-install.json`) |
| `--creds FILE\|URL` | Credentials to start from (`zoios-credentials.json`); an encrypted one asks for its password |
| `--creds-decryption-key PASSWORD` | Its password (default `$ZOIOS_CREDS_DECRYPTION_KEY`) |
| `--dry-run` | Show every step without changing anything |
| `--advanced` | Also offer LVM, the removable-media path, extra registries and custom commands |
| `--distro FILE` | The distribution definition (default `/etc/zoios-installer/distro.yaml`, else `/usr/share/zoios-installer/distro.yaml`; without one it does not start) |
| `--target DIR` | Where the new system is mounted while installing (`/mnt`) |
| `--zoi PATH` | The zoi binary to run (default `$ZOI`, else `zoi`) |
| `--save-dir DIR` | Where **Save configuration** writes by default |

**Save configuration** writes the same `zoios-install.json` and
`zoios-credentials.json` as the TUI, which `zoios-installer --config ...
--creds ... --silent` installs again.

The distribution's logo is the `logo` of its definition (an SVG or PNG
path); without one its name is shown. A profile's `screenshots` (WebP, PNG
or JPEG paths with captions, best 16:9) are shown under the profiles when it
is picked, and large on a click; files the live system lacks are left out.

Partitioning by hand opens `cfdisk` in a terminal window (Konsole, GNOME
Console, GNOME Terminal, foot or xterm, the first found), then reads the
partition table again; "Open the log" and "Open a shell in the new system"
use the same terminal.

## Files

`data/` holds what distributions install beside the binary: the launcher,
the desktop entry template (`@DISTRO_NAME@`) and the icon, named after the
window's application ID `org.zillowe.ZoiosInstaller`, and the AppStream
metainfo. The man page is `man/zoios-installer-gui.adoc`. See
[PACKAGING.md](../../PACKAGING.md#the-graphical-installer).

The interface is drawn in Zeno (Zeno Sans UI, Zeno Mono Code), Parlex's
typeface, else the desktop's sans-serif and monospace fonts.

## Developing

It is a workspace member but not a default member, so `cargo build` at the
root leaves it out:

```sh
cargo run -p zoios-installer-gui -- --dry-run \
  --distro crates/installer/tests/data/distro.yaml
cargo test -p zoios-installer-gui
```

Building it on Linux needs the development files of Wayland, xkbcommon
(with X11), X11/XCB, fontconfig and freetype, and a Vulkan loader to run.

The tests open the installer in GPUI's headless test windows on a made-up
machine (`src/testing.rs`: three disks, one with Windows, UEFI in setup
mode), click through its screens and check what they keep. `tests/screens.rs`
renders every screen offscreen to PNG files (it needs a Vulkan driver, such
as Mesa's lavapipe):

```sh
ZOIOS_SCREENS_DIR=/tmp/screens cargo test -p zoios-installer-gui --test screens
```

They show a made-up distribution (`crates/installer/tests/data/distro.yaml`).
`ZOIOS_DISTRO` names another definition, `ZOIOS_LOGO` a logo for it, and
`ZOIOS_PROFILE_SCREENSHOTS` a folder of profile screenshots to draw, with the
file names the definition gives them.
