# Install

You can install Zoi using a package manager, an installer script, or by building it from source.

## Scripts

You can use our installer scripts for a quick setup.

**Linux / macOS :**

```sh
curl -fsSL https://zillowe.pages.dev/scripts/zoi/install.sh | bash
```

Or if you want a truly safe way to run this script use [ZSM](https://zillowe.qzz.io/docs/zds/zsm).

```sh
curl -fsSL https://zillowe.pages.dev/scripts/zoi/install.zsm | zsm
```

**Windows:**

```powershell
powershell -c "irm zillowe.pages.dev/scripts/zoi/install.ps1|iex"
```

## Package Managers

### Linux

Install Zoi on Linux distros.

#### Arch Linux (AUR)

Install [`zoi-bin`](https://aur.archlinux.org/packages/zoi-bin)
(Pre-compiled binary) or [`zoi`](https://aur.archlinux.org/packages/zoi)
(built from source) from the AUR using your favorite helper (e.g. `yay`, `paru`):

```sh
paru -S zoi-bin
```

Or manually without any helpers:

```sh
git clone https://aur.archlinux.org/zoi-bin.git
cd zoi-bin
makepkg -si
```

#### Debian / Ubuntu (.deb)

Download the `.deb` package for your architecture from the
[latest release](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases)
and install it using `apt` or `dpkg`:

```sh
# Using apt (recommended, handles dependencies)
sudo apt install ./zoi-*.deb

# Using dpkg
sudo dpkg -i zoi-*.deb
```

Or you can add our official repository on the [OpenSUSE Build Service (OBS)](https://build.opensuse.org/package/show/home:zillowez/zoi)
(Supports Debian Unstable, Debian Testing, Debian 13, and Ubuntu on `x86_64` and `aarch64`):

**Debian Unstable (Sid):**

```sh
sudo install -d -m 0755 /etc/apt/keyrings
curl -fsSL https://download.opensuse.org/repositories/home:/zillowez/Debian_Unstable/Release.key | gpg --dearmor | sudo tee /etc/apt/keyrings/home_zillowez.gpg > /dev/null
echo "deb [signed-by=/etc/apt/keyrings/home_zillowez.gpg] https://download.opensuse.org/repositories/home:/zillowez/Debian_Unstable/ ./" | sudo tee /etc/apt/sources.list.d/home_zillowez.list
sudo apt update
sudo apt install zoi
```

**Debian Testing:**

```sh
sudo install -d -m 0755 /etc/apt/keyrings
curl -fsSL https://download.opensuse.org/repositories/home:/zillowez/Debian_Testing/Release.key | gpg --dearmor | sudo tee /etc/apt/keyrings/home_zillowez.gpg > /dev/null
echo "deb [signed-by=/etc/apt/keyrings/home_zillowez.gpg] https://download.opensuse.org/repositories/home:/zillowez/Debian_Testing/ ./" | sudo tee /etc/apt/sources.list.d/home_zillowez.list
sudo apt update
sudo apt install zoi
```

**Debian 13 (Trixie):**

```sh
sudo install -d -m 0755 /etc/apt/keyrings
curl -fsSL https://download.opensuse.org/repositories/home:/zillowez/Debian_13/Release.key | gpg --dearmor | sudo tee /etc/apt/keyrings/home_zillowez.gpg > /dev/null
echo "deb [signed-by=/etc/apt/keyrings/home_zillowez.gpg] https://download.opensuse.org/repositories/home:/zillowez/Debian_13/ ./" | sudo tee /etc/apt/sources.list.d/home_zillowez.list
sudo apt update
sudo apt install zoi
```

**Ubuntu (26.04 LTS & 26.10):**

```sh
# For Ubuntu 26.04:
sudo install -d -m 0755 /etc/apt/keyrings
curl -fsSL https://download.opensuse.org/repositories/home:/zillowez/xUbuntu_26.04/Release.key | gpg --dearmor | sudo tee /etc/apt/keyrings/home_zillowez.gpg > /dev/null
echo "deb [signed-by=/etc/apt/keyrings/home_zillowez.gpg] https://download.opensuse.org/repositories/home:/zillowez/xUbuntu_26.04/ ./" | sudo tee /etc/apt/sources.list.d/home_zillowez.list
sudo apt update
sudo apt install zoi

# For Ubuntu 26.10:
sudo install -d -m 0755 /etc/apt/keyrings
curl -fsSL https://download.opensuse.org/repositories/home:/zillowez/xUbuntu_26.10/Release.key | gpg --dearmor | sudo tee /etc/apt/keyrings/home_zillowez.gpg > /dev/null
echo "deb [signed-by=/etc/apt/keyrings/home_zillowez.gpg] https://download.opensuse.org/repositories/home:/zillowez/xUbuntu_26.10/ ./" | sudo tee /etc/apt/sources.list.d/home_zillowez.list
sudo apt update
sudo apt install zoi
```

#### Fedora / RHEL (.rpm)

Download the `.rpm` package for your architecture from the
[latest release](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases)
and install it using `dnf` or `rpm`:

```sh
# Using dnf (recommended)
sudo dnf install ./zoi-*.rpm

# Using rpm
sudo rpm -i zoi-*.rpm
```

Or you can install Zoi from Fedora
[COPR](https://copr.fedorainfracloud.org/coprs/zillowe/zoi/)
(Supports Fedora 43, 44, 45, Rawhide, and EPEL 10 currently):

```sh
sudo dnf copr enable zillowe/zoi
sudo dnf install zoi
```

Or you can install `zoi-rs` on Fedora from [Terra](https://terra.fyralabs.com) repo:

```sh
# add terra repo
sudo dnf install --nogpgcheck --repofrompath 'terra,https://repos.fyralabs.com/terra$releasever' terra-release
# install Zoi
sudo dnf install zoi-rs
```

More information and instructions for using Terra are available
[here](https://developer.fyralabs.com/terra/installing).

### macOS

Install Zoi on macOS.

#### Homebrew

Install Zoi using Homebrew (Also supports linux):

```sh
brew install zillowe/tap/zoi
```

### Windows

Install Zoi on Windows.

#### Scoop

Install Zoi using Scoop:

```powershell
scoop bucket add zillowe https://github.com/zillowe/scoop.git
scoop install zoi
```

### Crates.io

You can install `zoi` directly from [crates.io](https://crates.io/crates/zoi-rs) using `cargo`:

```sh
cargo install zoi-rs
```

## Software Center

Since Zoi 1.39.0 every release also has the Software Center
(`zoi-software-center`), a graphical program to find, install, update and
undo software with Zoi. It runs the `zoi` command, so install Zoi first. All
files are on the [latest release](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases).

**Debian / Ubuntu and Fedora / RHEL:**

```sh
sudo apt install ./zoi-software-center_*.deb
sudo dnf install ./zoi-software-center-*.rpm
```

**Any Linux distribution, as an AppImage** (`amd64` or `arm64`), one file
that runs from anywhere:

```sh
chmod +x zoi-software-center-linux-amd64.AppImage
./zoi-software-center-linux-amd64.AppImage
```

Each AppImage has a `.zsync` file and knows where the next release's is, so
[zync](https://zillowe.qzz.io/zds/zoidberg/packages/zillowe/zync), any zsync
client or AppImageUpdate updates it by downloading only what changed.

**Any Linux distribution, installed for your user:**

```sh
mkdir software-center
tar -xf zoi-software-center-linux-amd64.tar.zst -C software-center
install -Dm755 software-center/zoi-software-center ~/.local/bin/zoi-software-center
# For Flatpak (since Zoi 1.42.0): it is looked for beside the program.
install -Dm755 software-center/libexec/zoi-software-center-flatpak ~/.local/bin/zoi-software-center-flatpak
mkdir -p ~/.local/share
cp -r software-center/share/. ~/.local/share/
```

On Linux it needs a Vulkan driver, a Wayland or X11 session, and `pkexec` for changes
for everyone. For the applications of Flatpak it needs `flatpak` and its library,
which is a package of its own in Debian and Ubuntu (`libflatpak0`).

**macOS:** unzip `zoi-software-center-macos-arm64.zip` (Apple silicon) or
`zoi-software-center-macos-amd64.zip` (Intel) and move `Software Center.app`
to Applications. It is not notarized by Apple, so the first time, open
**System Settings > Privacy & Security** and choose **Open Anyway**.

[How to use it](https://zillowe.qzz.io/wiki/handbooks/zoi/software-center) is
in the wiki.

## ZoiOS Media Writer

Since Zoi 1.40.0 every release also has the ZoiOS Media Writer
(`zoios-media-writer`), which writes Parlex Linux or an ISO file to a USB
drive, on Linux, macOS and Windows. It does not need Zoi. All files are on the
[latest release](https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases).

**Debian / Ubuntu and Fedora / RHEL:**

```sh
sudo apt install ./zoios-media-writer_*.deb
sudo dnf install ./zoios-media-writer-*.rpm
```

**Any Linux distribution, as an AppImage** (`amd64` or `arm64`):

```sh
chmod +x zoios-media-writer-linux-amd64.AppImage
./zoios-media-writer-linux-amd64.AppImage
```

`zoios-media-writer-linux-amd64.tar.zst` has the same files to install by hand,
as the Software Center's does. On Linux it needs `udisks2`, a Vulkan driver,
and a Wayland or X11 session.

**macOS:** unzip `zoios-media-writer-macos-arm64.zip` (Apple silicon) or
`zoios-media-writer-macos-amd64.zip` (Intel) and move `ZoiOS Media Writer.app`
to Applications. It is not notarized by Apple, so the first time, open
**System Settings > Privacy & Security** and choose **Open Anyway**.

**Windows 10 and 11:** `zoios-media-writer-windows-amd64.exe` (or `arm64`) is
the whole program: save it anywhere and open it. It is not signed, so Windows
may say that it protected your PC: choose **More info**, then **Run anyway**.
Compare the file with the release's signed `SHA512SUMS` first.

## Build from Source

If you prefer, you can build Zoi from source.
You'll need [Rust](https://www.rust-lang.org), [just](https://just.systems), a
C/C++ compiler and `clang` (for `bindgen`) installed; see
[`PACKAGING.md`](./PACKAGING.md) for the full list of build dependencies.

**Build the release binary:**

```sh
./configure
just build
```

`./configure --with-bin=zoi,zoi-mini,zoid,zoios-installer` (or `all`) also
builds Zoi Mini, the ZoiOS daemon and the ZoiOS installer; the default is
`zoi` alone. `sudo just install-man` renders and installs the man pages (it
needs `asciidoctor`).

**Install it locally:**

```sh
sudo just install
```
