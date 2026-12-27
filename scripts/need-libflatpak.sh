#!/bin/sh
# Fails, naming the package to install, unless the development files of
# Flatpak's library are here: on Linux the Software Center's helper for Flatpak
# is built with them. ./configure and the Justfile ask.
[ "$(uname -s)" = Linux ] || exit 0
pkg-config --exists "flatpak >= 1.12" 2>/dev/null && exit 0
echo "Error: the development files of Flatpak's library (libflatpak 1.12 or newer) are missing. The Software Center is built with them." >&2
if ! command -v pkg-config >/dev/null 2>&1; then
  echo "  -> 'pkg-config', which finds them, is not installed." >&2
fi
if [ -f /etc/fedora-release ] || [ -f /etc/redhat-release ]; then
  echo "  -> On Fedora/RHEL, run: sudo dnf install flatpak-devel" >&2
elif [ -f /etc/debian_version ]; then
  echo "  -> On Debian/Ubuntu, run: sudo apt-get install libflatpak-dev" >&2
else
  echo "  -> Install flatpak-devel, libflatpak-dev or what your distribution calls it." >&2
fi
exit 1
