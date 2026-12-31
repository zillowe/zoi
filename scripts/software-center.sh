#!/usr/bin/env bash

# Builds the Software Center for a release, for Linux and macOS, into
# scripts/release/software-center:
#
# - Linux: a .tar.zst with the program and its files under libexec/, share/
#   and lib/, a .deb and an .rpm (cargo-deb and cargo-generate-rpm), and an .AppImage.
# - macOS: a .zip with "Software Center.app".
#
# Usage: scripts/software-center.sh linux-amd64|linux-arm64|macos-amd64|macos-arm64

set -euo pipefail

RED='\033[0;31m'
GREEN='\033[0;32m'
CYAN='\033[0;36m'
NC='\033[0m'

PLATFORM=${1:-}
case "$PLATFORM" in
linux-amd64) TARGET="x86_64-unknown-linux-gnu" ;;
linux-arm64) TARGET="aarch64-unknown-linux-gnu" ;;
macos-amd64) TARGET="x86_64-apple-darwin" ;;
macos-arm64) TARGET="aarch64-apple-darwin" ;;
*)
  echo -e "${RED}Usage: $0 linux-amd64|linux-arm64|macos-amd64|macos-arm64${NC}"
  exit 1
  ;;
esac

NAME="zoi-software-center"
OUTPUT_DIR="$PWD/scripts/release/software-center"
DATA="crates/software-center/data"
COMMIT=$(git rev-parse --short=10 HEAD 2>/dev/null || echo "dev")
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)

echo -e "${CYAN}🏗 Building the Software Center for ${TARGET}...${NC}"
mkdir -p "$OUTPUT_DIR"
rustup target add "$TARGET"

if [ "$PLATFORM" = "linux-arm64" ] && [ "$(uname -m)" != "aarch64" ]; then
  export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc
  export PKG_CONFIG_ALLOW_CROSS=1
  export PKG_CONFIG_PATH=/usr/lib/aarch64-linux-gnu/pkgconfig
fi

ZOI_COMMIT_HASH="$COMMIT" cargo build -p zoi-software-center --target "$TARGET" --release
BINARY="target/${TARGET}/release/${NAME}"
# What the Software Center does with Flatpak's library, on Linux.
HELPER="${NAME}-flatpak"

STAGE=$(mktemp -d)
trap 'rm -rf "$STAGE"' EXIT

# Downloads URL to FILE and checks its SHA-256.
fetch() {
  local url=$1 file=$2 sha256=$3
  curl -fsSL --retry 3 -o "$file" "$url"
  echo "$sha256  $file" | sha256sum -c --quiet -
}

# Runs a tool that makes a package, which asks PATH's dpkg-shlibdeps or ldd for
# the libraries of each program in it and has the package require them. Those
# of the helper are only for who uses Flatpak: the package recommends them.
without_helper_libraries() {
  local shims="$STAGE/shims"
  mkdir -p "$shims"
  cat >"$shims/dpkg-shlibdeps" <<EOF
#!/bin/sh
case "\$*" in
*/$HELPER) echo "shlibs:Depends=libc6" ;;
*) exec $(command -v dpkg-shlibdeps) "\$@" ;;
esac
EOF
  cat >"$shims/ldd" <<EOF
#!/bin/sh
case "\$*" in
*/$HELPER) ;;
*) exec $(command -v ldd) "\$@" ;;
esac
EOF
  chmod +x "$shims"/*
  PATH="$shims:$PATH" "$@"
}

# Fails unless the packages have the helper, recommend its library and do not
# require it.
check_packages() {
  local deb rpm
  # The newest, where there are older ones.
  deb=$(find "$OUTPUT_DIR" -name '*.deb' -printf '%T@ %p\n' | sort -n | tail -n1 | cut -d' ' -f2-)
  rpm=$(find "$OUTPUT_DIR" -name '*.rpm' -printf '%T@ %p\n' | sort -n | tail -n1 | cut -d' ' -f2-)
  # Not grep -q, which would end the first command of a pipe too early.
  dpkg-deb -c "$deb" | grep " \./usr/libexec/$HELPER\$" >/dev/null
  dpkg-deb -f "$deb" Recommends | grep -w libflatpak0 >/dev/null
  rpm -qpl "$rpm" | grep -x "/usr/libexec/$HELPER" >/dev/null
  rpm -qp --recommends "$rpm" | grep '^libflatpak\.so\.0' >/dev/null
  if { dpkg-deb -f "$deb" Depends && rpm -qp --requires "$rpm"; } |
    grep -E 'libflatpak|libostree|libglib'; then
    echo -e "${RED}The packages must not require these for Flatpak.${NC}"
    exit 1
  fi
}

# Copies the libraries BINARY needs into DIR, and theirs, except those every
# desktop has and that belong to its glibc, display server and drivers (the
# AppImage project's excludelist).
bundle_libraries() {
  local binary=$1 dir=$2 triplet=$3 library
  for library in $(patchelf --print-needed "$binary"); do
    case "$library" in
    ld-linux* | libc.so.* | libm.so.* | libdl.so.* | libpthread.so.* | \
      librt.so.* | libresolv.so.* | libutil.so.* | libstdc++.so.* | \
      libgcc_s.so.* | libz.so.* | libexpat.so.* | libxcb.so.* | \
      libX11.so.* | libX11-xcb.so.* | libwayland-client.so.* | \
      libfontconfig.so.* | libfreetype.so.* | libEGL.so.* | libGL.so.* | \
      libdrm.so.* | libgbm.so.*)
      continue
      ;;
    esac
    [ -e "$dir/$library" ] && continue
    install -Dm644 "/usr/lib/$triplet/$library" "$dir/$library"
    bundle_libraries "$dir/$library" "$dir" "$triplet"
    patchelf --set-rpath '$ORIGIN' "$dir/$library"
  done
}

# Makes the .AppImage from the files staged for the .tar.zst.
appimage() {
  local arch=$1 id=$2 runtime_sha256=$3
  local dir="$STAGE/AppDir" tools="$STAGE/tools"
  local github="https://github.com/AppImage"
  # Where AppImageUpdate and the like find the newest release's .zsync.
  local latest="https://gitlab.com/zillowe/zillwen/zusty/zoi/-/releases/permalink/latest/downloads"
  local file="${NAME}-${PLATFORM}.AppImage"

  mkdir -p "$dir/usr/bin" "$tools"
  cp -r "$STAGE/share" "$dir/usr/share"
  # Nothing finds these there: it is not installed.
  rm -r "$dir"/usr/share/{gnome-shell,dbus-1,doc}
  install -m755 "$STAGE/$NAME" "$dir/usr/bin/$NAME"
  # Beside the program, which looks there first. It uses the system's
  # libflatpak, which fits the system's Flatpak, or says that there is none.
  install -m755 "$STAGE/libexec/$HELPER" "$dir/usr/bin/$HELPER"
  bundle_libraries "$dir/usr/bin/$NAME" "$dir/usr/lib" "${arch}-linux-gnu"
  patchelf --set-rpath '$ORIGIN/../lib' "$dir/usr/bin/$NAME"
  ln -s "usr/bin/$NAME" "$dir/AppRun"
  cp "$DATA/$id.desktop" "$DATA/$id.svg" "$dir/"
  cp "$DATA/icon.png" "$dir/.DirIcon"

  fetch "$github/appimagetool/releases/download/1.9.1/appimagetool-x86_64.AppImage" \
    "$tools/appimagetool" ed4ce84f0d9caff66f50bcca6ff6f35aae54ce8135408b3fa33abfc3cb384eb0
  fetch "$github/type2-runtime/releases/download/20251108/runtime-${arch}" \
    "$tools/runtime" "$runtime_sha256"
  chmod +x "$tools/appimagetool"
  ARCH="$arch" VERSION="$VERSION" "$tools/appimagetool" --appimage-extract-and-run \
    --no-appstream --runtime-file "$tools/runtime" \
    --updateinformation "zsync|$latest/$file.zsync" "$dir" "$OUTPUT_DIR/$file"
  # Its own .zsync, left here, names no release: the software-center:zsync
  # job makes the one that is published.
  rm -f "$file.zsync"
}

case "$PLATFORM" in
linux-*)
  ID="org.zillowe.SoftwareCenter"
  install -Dm755 "$BINARY" "$STAGE/$NAME"
  install -Dm755 "target/${TARGET}/release/$HELPER" "$STAGE/libexec/$HELPER"
  if [ "$PLATFORM" = "linux-$(dpkg --print-architecture)" ]; then
    # It starts, and greets. It is not asked for anything.
    greeting=$("$STAGE/libexec/$HELPER" </dev/null 2>/dev/null || true)
    [[ "$greeting" == '{"hello":'* ]]
  fi
  install -Dm644 "$DATA/$ID.desktop" "$STAGE/share/applications/$ID.desktop"
  install -Dm644 "$DATA/$ID.metainfo.xml" "$STAGE/share/metainfo/$ID.metainfo.xml"
  install -Dm644 "$DATA/$ID.mime.xml" "$STAGE/share/mime/packages/$ID.xml"
  install -Dm644 "$DATA/$ID.svg" "$STAGE/share/icons/hicolor/scalable/apps/$ID.svg"
  # The search in GNOME's overview.
  install -Dm644 -t "$STAGE/share/gnome-shell/search-providers" "$DATA/gnome/$ID.search-provider.ini"
  install -Dm644 -t "$STAGE/share/dbus-1/services" "$DATA/gnome/$ID.SearchProvider.service"
  # "App Details" in GNOME's menus, which a distribution without GNOME Software
  # puts in place.
  install -Dm644 -t "$STAGE/share/doc/$NAME/app-details" "$DATA"/gnome/app-details/org.gnome.Software.{desktop,service}
  # Its update notifications. Not in the AppImage, which is not installed.
  UNITS="$STAGE/lib/systemd/user"
  install -Dm644 -t "$UNITS" "$DATA"/systemd/zoi-software-center-notify.{service,timer}
  # Turns them on for every user where a distribution puts it in
  # systemd/user/timers.target.d.
  install -Dm644 -t "$STAGE/share/doc/zoi-software-center" "$DATA/systemd/50-zoi-software-center.conf"
  ARCHIVE="$OUTPUT_DIR/${NAME}-${PLATFORM}.tar.zst"
  tar -C "$STAGE" -cf - "$NAME" libexec share lib | zstd -T0 -19 -q -f -o "$ARCHIVE"
  without_helper_libraries cargo deb -p "$NAME" --target "$TARGET" --no-build --no-strip --output "$OUTPUT_DIR/"
  # Its own way of asking: that of the package rpm, for the check, differs.
  without_helper_libraries cargo generate-rpm -p crates/software-center --auto-req builtin \
    --target "$TARGET" --output "$OUTPUT_DIR/"
  check_packages
  case "$PLATFORM" in
  linux-amd64) appimage x86_64 "$ID" 2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d ;;
  linux-arm64) appimage aarch64 "$ID" 00cbdfcf917cc6c0ff6d3347d59e0ca1f7f45a6df1a428a0d6d8a78664d87444 ;;
  esac
  ;;
macos-*)
  APP="$STAGE/Software Center.app"
  mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
  install -m 755 "$BINARY" "$APP/Contents/MacOS/$NAME"
  sed "s/@VERSION@/${VERSION}/g" "$DATA/Info.plist.in" >"$APP/Contents/Info.plist"
  ICONS="$STAGE/icon.iconset"
  mkdir "$ICONS"
  for size in 16 32 128 256 512; do
    sips -z $size $size "$DATA/icon.png" --out "$ICONS/icon_${size}x${size}.png" >/dev/null
    double=$((size * 2))
    sips -z $double $double "$DATA/icon.png" --out "$ICONS/icon_${size}x${size}@2x.png" >/dev/null
  done
  iconutil -c icns "$ICONS" -o "$APP/Contents/Resources/icon.icns"
  # Signed for this computer only (there is no Apple developer account):
  # Apple silicon runs nothing unsigned.
  codesign --force --deep --sign - "$APP"
  codesign --verify --strict "$APP"
  ARCHIVE="$OUTPUT_DIR/${NAME}-${PLATFORM}.zip"
  ditto -c -k --keepParent "$APP" "$ARCHIVE"
  ;;
esac

echo -e "${GREEN}✅ Built $(basename "$ARCHIVE") ($(du -h "$ARCHIVE" | cut -f1))${NC}"
