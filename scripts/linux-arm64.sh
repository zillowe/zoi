#!/usr/bin/env bash

set -euo pipefail

RED='\033[0;31m'
GREEN='\033[0;32m'
CYAN='\033[0;36m'
NC='\033[0m'

OUTPUT_DIR="./scripts/release"
COMMIT=$(git rev-parse --short=10 HEAD 2>/dev/null || echo "dev")
TARGET="aarch64-unknown-linux-gnu"
NAME="zoi-linux-arm64"
MINI_NAME="zoi-mini-linux-arm64"
DAEMON_NAME="zoid-linux-arm64"

echo -e "${CYAN}🏗 Building Zoi for ${TARGET}...${NC}"
mkdir -p "$OUTPUT_DIR"

if ! command -v clang &>/dev/null; then
  echo -e "${RED}❌ 'clang' is not installed. It is required for bindgen during build.${NC}"
  exit 1
fi

rustup target add "$TARGET"

if command -v mold &>/dev/null; then
  export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS="${CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS:-} -C link-arg=-fuse-ld=mold"
  echo -e "${CYAN}🔗 Linking with $(mold --version | head -n 1)${NC}"
fi

export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc
export PKG_CONFIG_ALLOW_CROSS=1
export PKG_CONFIG_PATH=/usr/lib/aarch64-linux-gnu/pkgconfig

if ! ZOI_COMMIT_HASH="$COMMIT" cargo build -p zoi-rs -p zoi-mini -p zoi-daemon -p zoios-installer --target "$TARGET" --release; then
  echo -e "${RED}❌ Build failed for ${TARGET}${NC}"
  exit 1
fi

install -m 755 "target/${TARGET}/release/zoi" "$OUTPUT_DIR/$NAME"
install -m 755 "target/${TARGET}/release/zoi-mini" "$OUTPUT_DIR/$MINI_NAME"
install -m 755 "target/${TARGET}/release/zoid" "$OUTPUT_DIR/$DAEMON_NAME"
install -m 755 "target/${TARGET}/release/zoios-installer" "$OUTPUT_DIR/zoios-installer-linux-arm64"

echo -e "${GREEN}✅ Successfully built ${NAME}, ${MINI_NAME}, and ${DAEMON_NAME}${NC}"
