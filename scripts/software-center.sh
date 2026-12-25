#!/usr/bin/env bash

# Builds the Software Center for a release, for Linux and macOS, into
# scripts/release/software-center:
#
# - Linux: a .tar.zst with the program and its files under share/ and lib/, a
#   .deb and an .rpm (cargo-deb and cargo-generate-rpm), and an .AppImage.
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

STAGE=$(mktemp -d)
trap 'rm -rf "$STAGE"' EXIT

# Downloads URL to FILE and checks its SHA-256.
fetch() {
  local url=$1 file=$2 sha256=$3
  curl -fsSL --retry 3 -o "$file" "$url"
  echo "$sha256  $file" | sha256sum -c --quiet -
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
  install -m755 "$STAGE/$NAME" "$dir/usr/bin/$NAME"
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
  install -Dm644 "$DATA/$ID.desktop" "$STAGE/share/applications/$ID.desktop"
  install -Dm644 "$DATA/$ID.metainfo.xml" "$STAGE/share/metainfo/$ID.metainfo.xml"
  install -Dm644 "$DATA/$ID.svg" "$STAGE/share/icons/hicolor/scalable/apps/$ID.svg"
  # Its update notifications. Not in the AppImage, which is not installed.
  UNITS="$STAGE/lib/systemd/user"
  install -Dm644 -t "$UNITS" "$DATA"/systemd/zoi-software-center-notify.{service,timer}
  # Turns them on for every user where a distribution puts it in
  # systemd/user/timers.target.d.
  install -Dm644 -t "$STAGE/share/doc/zoi-software-center" "$DATA/systemd/50-zoi-software-center.conf"
  ARCHIVE="$OUTPUT_DIR/${NAME}-${PLATFORM}.tar.zst"
  tar -C "$STAGE" -cf - "$NAME" share lib | zstd -T0 -19 -q -f -o "$ARCHIVE"
  cargo deb -p "$NAME" --target "$TARGET" --no-build --no-strip --output "$OUTPUT_DIR/"
  cargo generate-rpm -p crates/software-center --target "$TARGET" --output "$OUTPUT_DIR/"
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
