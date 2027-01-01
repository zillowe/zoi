#!/usr/bin/env -S just --working-directory . --justfile

set shell := ["bash", "-c"]

set dotenv-load
set dotenv-filename := "config.just"

PREFIX := env("PREFIX", "/usr/local")
PROFILE := env("PROFILE", "release")
OS_NAME := env("OS_NAME", shell("uname -s | tr '[:upper:]' '[:lower:]'"))
ARCH_NAME := env("ARCH_NAME", shell("uname -m"))
WITH_BIN := env("WITH_BIN", "zoi")

# Cargo packages for WITH_BIN, a comma-separated list of binaries (or all,
# every one but zoios-installer-gui, zoi-software-center and zoios-media-writer,
# which are built only when named). Packages are named with -p because the
# workspace's default-members is only zoi-rs, so `--bin zoi-mini` or
# `--bin zoid` would not be found.
CARGO_PKGS := shell('for b in $(printf "%s" "$1" | tr , " "); do case $b in zoi) printf " -p zoi-rs" ;; zoi-mini) printf " -p zoi-mini" ;; zoid) printf " -p zoi-daemon" ;; zoios-installer) printf " -p zoios-installer" ;; zoios-installer-gui) printf " -p zoios-installer-gui" ;; zoi-software-center) printf " -p zoi-software-center" ;; zoios-media-writer) printf " -p zoios-media-writer" ;; all) printf " -p zoi-rs -p zoi-mini -p zoi-daemon -p zoios-installer" ;; esac; done', WITH_BIN)

BINDIR := env("BINDIR", PREFIX + "/bin")
LIBEXECDIR := env("LIBEXECDIR", PREFIX + "/libexec")
export ZOI_LIBEXEC_DIR := LIBEXECDIR
MANDIR := env("MANDIR", PREFIX + "/share/man")
DEBUGDIR := env("DEBUGDIR", "dist")
DEV_BINDIR := DEBUGDIR + "/bin"
DEV_MANDIR := DEBUGDIR + "/man"
NAME := "zoi"

MINI_NAME := "zoi-mini"
DAEMON_NAME := "zoid"
INSTALLER_NAME := "zoios-installer"
GUI_NAME := "zoios-installer-gui"
CENTER_NAME := "zoi-software-center"
# What the Software Center does with Flatpak's library, a program only it
# starts: from beside itself, or from the LIBEXECDIR it was built with.
CENTER_HELPER_NAME := "zoi-software-center-flatpak"
WRITER_NAME := "zoios-media-writer"
# The graphical installer, the Software Center and the Media Writer are checked,
# linted and tested with the workspace, but need graphical libraries: `all`
# leaves them out, and the gui-*, center-* and writer-* recipes build, run, lint
# and test them alone.
# The checkout's commit from git; outside a git checkout (a source tarball),
# `ZOI_COMMIT_HASH`, else the `COMMIT` file the release tarball ships. Git
# comes first so a stale exported variable cannot mislabel a build.
COMMIT_HASH := shell("git rev-parse --short=10 HEAD 2>/dev/null || printf '%s' \"${ZOI_COMMIT_HASH:-}\" | grep . || cat COMMIT 2>/dev/null || echo unknown")
IS_WINDOWS := if OS_NAME == "windows" { "1" } else { "0" }
EXE_EXT := if IS_WINDOWS == "1" { ".exe" } else { "" }
SRC_BIN := "target/" + PROFILE + "/" + NAME + EXE_EXT
MINI_SRC_BIN := "target/" + PROFILE + "/" + MINI_NAME + EXE_EXT
DAEMON_SRC_BIN := "target/" + PROFILE + "/" + DAEMON_NAME + EXE_EXT
INSTALLER_SRC_BIN := "target/" + PROFILE + "/" + INSTALLER_NAME + EXE_EXT
GUI_SRC_BIN := "target/" + PROFILE + "/" + GUI_NAME + EXE_EXT
CENTER_SRC_BIN := "target/" + PROFILE + "/" + CENTER_NAME + EXE_EXT
WRITER_SRC_BIN := "target/" + PROFILE + "/" + WRITER_NAME + EXE_EXT
DEBUG_SRC_BIN := "target/debug/" + NAME + EXE_EXT
MINI_DEBUG_SRC_BIN := "target/debug/" + MINI_NAME + EXE_EXT
DAEMON_DEBUG_SRC_BIN := "target/debug/" + DAEMON_NAME + EXE_EXT
INSTALLER_DEBUG_SRC_BIN := "target/debug/" + INSTALLER_NAME + EXE_EXT
GUI_DEBUG_SRC_BIN := "target/debug/" + GUI_NAME + EXE_EXT
CENTER_DEBUG_SRC_BIN := "target/debug/" + CENTER_NAME + EXE_EXT
WRITER_DEBUG_SRC_BIN := "target/debug/" + WRITER_NAME + EXE_EXT

# Linux links with mold when it is installed, as CI does.
MOLD_FLAGS := if OS_NAME == "linux" { shell("command -v mold >/dev/null 2>&1 && printf ' -C link-arg=-fuse-ld=mold' || true") } else { "" }

# Put before cargo in the development recipes: on Linux, use the installed
# OpenSSL and SQLite instead of compiling them. Set OPENSSL_NO_VENDOR=0 or
# LIBSQLITE3_SYS_USE_PKG_CONFIG=0 to compile one anyway. `build` never uses
# this, so release binaries keep their own copies.
SYSTEM_LIBS := if OS_NAME == "linux" { shell('pkg-config --exists openssl 2>/dev/null && printf "OPENSSL_NO_VENDOR=%s " "${OPENSSL_NO_VENDOR:-1}"; pkg-config --exists sqlite3 2>/dev/null && printf "LIBSQLITE3_SYS_USE_PKG_CONFIG=%s " "${LIBSQLITE3_SYS_USE_PKG_CONFIG:-1}"; true') } else { "" }

export RUSTFLAGS := "-Dwarnings" + MOLD_FLAGS
export RUST_BACKTRACE := "1"

[private]
_is_configured := if path_exists("config.just") == "true" { "true" } else { "false" }

# Alias to `just help`
default: help

# Build Zoi in release mode
build:
    @if [ "{{ _is_configured }}" != "true" ]; then echo "Error: Project not configured. Run 'just configure' first."; exit 1; fi
    @if ! command -v clang >/dev/null 2>&1; then echo "Error: 'clang' is not installed. It is required for bindgen."; exit 1; fi
    @echo "Building Zoi targets: {{ WITH_BIN }} in {{ PROFILE }} mode (commit: {{ COMMIT_HASH }})..."; \
    set -a; source .env 2>/dev/null; export ZOI_COMMIT_HASH={{ COMMIT_HASH }}; \
    cargo build {{ CARGO_PKGS }} --profile {{ PROFILE }}
    @echo "Build complete for {{ OS_NAME }} ({{ ARCH_NAME }})."

# Build Zoi in debug mode
dev:
    @if [ "{{ _is_configured }}" != "true" ]; then echo "Error: Project not configured. Run 'just configure' first."; exit 1; fi
    @if ! command -v clang >/dev/null 2>&1; then echo "Error: 'clang' is not installed. It is required for bindgen."; exit 1; fi
    @echo "Building Zoi targets: {{ WITH_BIN }} in debug mode (commit: {{ COMMIT_HASH }})..."; \
    set -a; source .env 2>/dev/null; export ZOI_COMMIT_HASH={{ COMMIT_HASH }}; \
    {{ SYSTEM_LIBS }}cargo build {{ CARGO_PKGS }}
    @mkdir -p "{{ DEV_BINDIR }}"
    @if [[ ",{{ WITH_BIN }}," == *",zoi,"* || ",{{ WITH_BIN }}," == *",all,"* ]]; then \
        cp -f "{{ DEBUG_SRC_BIN }}" "{{ DEV_BINDIR }}/{{ NAME }}{{ EXE_EXT }}"; \
        echo "Zoi (debug) copied to {{ DEV_BINDIR }}/{{ NAME }}{{ EXE_EXT }}"; \
    fi
    @if [[ ",{{ WITH_BIN }}," == *",zoi-mini,"* || ",{{ WITH_BIN }}," == *",all,"* ]]; then \
        cp -f "{{ MINI_DEBUG_SRC_BIN }}" "{{ DEV_BINDIR }}/{{ MINI_NAME }}{{ EXE_EXT }}"; \
        echo "Zoi Mini (debug) copied to {{ DEV_BINDIR }}/{{ MINI_NAME }}{{ EXE_EXT }}"; \
    fi
    @if [[ ",{{ WITH_BIN }}," == *",zoid,"* || ",{{ WITH_BIN }}," == *",all,"* ]]; then \
        cp -f "{{ DAEMON_DEBUG_SRC_BIN }}" "{{ DEV_BINDIR }}/{{ DAEMON_NAME }}{{ EXE_EXT }}"; \
        echo "Zoid (debug) copied to {{ DEV_BINDIR }}/{{ DAEMON_NAME }}{{ EXE_EXT }}"; \
    fi
    @if [[ ",{{ WITH_BIN }}," == *",zoios-installer,"* || ",{{ WITH_BIN }}," == *",all,"* ]]; then \
        cp -f "{{ INSTALLER_DEBUG_SRC_BIN }}" "{{ DEV_BINDIR }}/{{ INSTALLER_NAME }}"; \
        echo "ZoiOS installer (debug) copied to {{ DEV_BINDIR }}/{{ INSTALLER_NAME }}"; \
    fi
    @if [[ ",{{ WITH_BIN }}," == *",zoios-installer-gui,"* ]]; then \
        cp -f "{{ GUI_DEBUG_SRC_BIN }}" "{{ DEV_BINDIR }}/{{ GUI_NAME }}"; \
        echo "ZoiOS graphical installer (debug) copied to {{ DEV_BINDIR }}/{{ GUI_NAME }}"; \
    fi
    @if [[ ",{{ WITH_BIN }}," == *",zoi-software-center,"* ]]; then \
        cp -f "{{ CENTER_DEBUG_SRC_BIN }}" "{{ DEV_BINDIR }}/{{ CENTER_NAME }}{{ EXE_EXT }}"; \
        if [ "{{ OS_NAME }}" = "linux" ]; then cp -f "target/debug/{{ CENTER_HELPER_NAME }}" "{{ DEV_BINDIR }}/"; fi; \
        echo "Software Center (debug) copied to {{ DEV_BINDIR }}/{{ CENTER_NAME }}{{ EXE_EXT }}"; \
    fi
    @if [[ ",{{ WITH_BIN }}," == *",zoios-media-writer,"* ]]; then \
        cp -f "{{ WRITER_DEBUG_SRC_BIN }}" "{{ DEV_BINDIR }}/{{ WRITER_NAME }}{{ EXE_EXT }}"; \
        echo "Media Writer (debug) copied to {{ DEV_BINDIR }}/{{ WRITER_NAME }}{{ EXE_EXT }}"; \
    fi
    @echo "Build complete for {{ OS_NAME }} ({{ ARCH_NAME }})."

# Install Zoi binary to `PREFIX` or default user's bin location
install:
    @if [ "{{ _is_configured }}" != "true" ]; then echo "Error: Project not configured. Run 'just configure' first."; exit 1; fi
    @echo "Installing requested binaries to {{ BINDIR }}..."
    @mkdir -p "{{ BINDIR }}"
    @if [[ ",{{ WITH_BIN }}," == *",zoi,"* || ",{{ WITH_BIN }}," == *",all,"* ]]; then \
        if [ "{{ IS_WINDOWS }}" = "1" ]; then \
            cp -f "{{ SRC_BIN }}" "{{ BINDIR }}/{{ NAME }}.exe"; \
        else \
            install -m 755 "{{ SRC_BIN }}" "{{ BINDIR }}/{{ NAME }}"; \
        fi; \
        echo "Zoi installed successfully to {{ BINDIR }}/{{ NAME }}{{ EXE_EXT }}"; \
    fi
    @if [[ ",{{ WITH_BIN }}," == *",zoi-mini,"* || ",{{ WITH_BIN }}," == *",all,"* ]]; then \
        if [ "{{ IS_WINDOWS }}" = "1" ]; then \
            cp -f "{{ MINI_SRC_BIN }}" "{{ BINDIR }}/{{ MINI_NAME }}.exe"; \
        else \
            install -m 755 "{{ MINI_SRC_BIN }}" "{{ BINDIR }}/{{ MINI_NAME }}"; \
        fi; \
        echo "Zoi Mini installed successfully to {{ BINDIR }}/{{ MINI_NAME }}{{ EXE_EXT }}"; \
    fi
    @if [[ ",{{ WITH_BIN }}," == *",zoid,"* || ",{{ WITH_BIN }}," == *",all,"* ]]; then \
        if [ "{{ IS_WINDOWS }}" = "1" ]; then \
            echo "Error: zoid is not supported on Windows."; \
        else \
            install -m 755 "{{ DAEMON_SRC_BIN }}" "{{ BINDIR }}/{{ DAEMON_NAME }}"; \
            echo "Zoid installed successfully to {{ BINDIR }}/{{ DAEMON_NAME }}{{ EXE_EXT }}"; \
            if [ -d "/usr/lib/systemd/system" ]; then \
                sudo install -m 644 "crates/daemon/zoid.service" "/usr/lib/systemd/system/zoid.service"; \
                sudo install -Dm 644 "crates/daemon/org.freedesktop.PackageKit.conf" "/usr/share/dbus-1/system.d/org.freedesktop.PackageKit.conf"; \
                sudo install -m 644 "crates/daemon/zoi-offline-update.service" "/usr/lib/systemd/system/zoi-offline-update.service"; \
                sudo install -m 644 "crates/daemon/zoi-tailscale.service" "/usr/lib/systemd/system/zoi-tailscale.service"; \
                sudo install -d "/usr/lib/systemd/system/system-update.target.wants"; \
                sudo ln -sf "../zoi-offline-update.service" "/usr/lib/systemd/system/system-update.target.wants/zoi-offline-update.service"; \
                sudo install -Dm 644 "crates/daemon/zoi-snapshot-notice.service" "/usr/lib/systemd/system/zoi-snapshot-notice.service"; \
                sudo install -Dm 644 "crates/daemon/user/zoi-snapshot-notice.service" "/usr/lib/systemd/user/zoi-snapshot-notice.service"; \
                sudo install -d "/usr/lib/systemd/system/multi-user.target.wants" "/usr/lib/systemd/user/graphical-session.target.wants"; \
                sudo ln -sf "../zoi-snapshot-notice.service" "/usr/lib/systemd/system/multi-user.target.wants/zoi-snapshot-notice.service"; \
                sudo ln -sf "../zoi-snapshot-notice.service" "/usr/lib/systemd/user/graphical-session.target.wants/zoi-snapshot-notice.service"; \
                sudo install -Dm 755 "crates/daemon/boot/boot-watch" "/usr/lib/zoi/boot-watch"; \
                sudo install -Dm 755 "crates/daemon/boot/90zoi-boot/module-setup.sh" "/usr/lib/dracut/modules.d/90zoi-boot/module-setup.sh"; \
                sudo install -Dm 755 "crates/daemon/boot/zoi-sleep" "/usr/lib/systemd/system-sleep/zoi"; \
                sudo install -Dm 755 "crates/daemon/machine/watchdog" "/usr/lib/zoi/watchdog"; \
                sudo install -Dm 755 "crates/daemon/machine/machine-notes" "/usr/lib/zoi/machine-notes"; \
                for unit in watchdog machine-notes crash-log; do \
                    sudo install -m 644 "crates/daemon/machine/zoi-$unit.service" "/usr/lib/systemd/system/zoi-$unit.service"; \
                done; \
                for unit in count watch check good uncounted; do \
                    sudo install -Dm 644 "crates/daemon/boot/zoi-boot-$unit.service" "/usr/lib/systemd/system/zoi-boot-$unit.service"; \
                done; \
                for link in sysinit.target.wants/zoi-boot-watch boot-complete.target.requires/zoi-boot-check multi-user.target.wants/zoi-boot-good \
                    system-update.target.wants/zoi-boot-uncounted selinux-autorelabel.target.wants/zoi-boot-uncounted rescue.target.wants/zoi-boot-uncounted; do \
                    sudo install -d "/usr/lib/systemd/system/${link%/*}"; \
                    sudo ln -sf "../${link##*/}.service" "/usr/lib/systemd/system/$link.service"; \
                done; \
                if [ ! -e "/usr/share/polkit-1/actions/org.freedesktop.packagekit.policy" ]; then \
                    sudo install -Dm 644 "crates/daemon/org.freedesktop.packagekit.policy" "/usr/share/polkit-1/actions/org.freedesktop.packagekit.policy"; \
                fi; \
                echo "Zoid systemd services, D-Bus policy and polkit actions installed."; \
                echo "Run 'sudo systemctl enable --now zoid' to start it at boot."; \
            fi; \
        fi; \
    fi
    @if [[ ",{{ WITH_BIN }}," == *",zoios-installer,"* || ",{{ WITH_BIN }}," == *",all,"* ]]; then \
        if [ "{{ IS_WINDOWS }}" = "1" ]; then \
            echo "Error: zoios-installer is not supported on Windows."; \
        else \
            install -m 755 "{{ INSTALLER_SRC_BIN }}" "{{ BINDIR }}/{{ INSTALLER_NAME }}"; \
            echo "ZoiOS installer installed successfully to {{ BINDIR }}/{{ INSTALLER_NAME }}"; \
        fi; \
    fi
    @if [[ ",{{ WITH_BIN }}," == *",zoios-installer-gui,"* ]]; then \
        install -m 755 "{{ GUI_SRC_BIN }}" "{{ BINDIR }}/{{ GUI_NAME }}"; \
        echo "ZoiOS graphical installer installed successfully to {{ BINDIR }}/{{ GUI_NAME }}"; \
    fi
    @if [[ ",{{ WITH_BIN }}," == *",zoi-software-center,"* ]]; then \
        if [ "{{ IS_WINDOWS }}" = "1" ]; then \
            cp -f "{{ CENTER_SRC_BIN }}" "{{ BINDIR }}/{{ CENTER_NAME }}.exe"; \
        else \
            install -m 755 "{{ CENTER_SRC_BIN }}" "{{ BINDIR }}/{{ CENTER_NAME }}"; \
            if [ "{{ OS_NAME }}" = "linux" ]; then \
                install -Dm 755 "target/{{ PROFILE }}/{{ CENTER_HELPER_NAME }}" "{{ LIBEXECDIR }}/{{ CENTER_HELPER_NAME }}"; \
            fi; \
        fi; \
        echo "Software Center installed successfully to {{ BINDIR }}/{{ CENTER_NAME }}{{ EXE_EXT }}"; \
    fi
    @if [[ ",{{ WITH_BIN }}," == *",zoios-media-writer,"* ]]; then \
        if [ "{{ IS_WINDOWS }}" = "1" ]; then \
            cp -f "{{ WRITER_SRC_BIN }}" "{{ BINDIR }}/{{ WRITER_NAME }}.exe"; \
        else \
            install -m 755 "{{ WRITER_SRC_BIN }}" "{{ BINDIR }}/{{ WRITER_NAME }}"; \
        fi; \
        echo "Media Writer installed successfully to {{ BINDIR }}/{{ WRITER_NAME }}{{ EXE_EXT }}"; \
    fi
    @echo "Make sure '{{ BINDIR }}' is in your PATH."

# Install the rendered man pages to `MANDIR`
install-man:
    @if [ "{{ _is_configured }}" != "true" ]; then echo "Error: Project not configured. Run 'just configure' first."; exit 1; fi
    @if ! command -v asciidoctor >/dev/null 2>&1; then echo "Error: 'asciidoctor' is not installed. It is required to render man pages."; exit 1; fi
    @echo "Rendering man pages..."
    @./scripts/man.sh "{{ DEV_MANDIR }}"
    @echo "Installing man pages to {{ MANDIR }}..."
    @sudo install -d -m 755 "{{ MANDIR }}/man1" "{{ MANDIR }}/man3" "{{ MANDIR }}/man5" "{{ MANDIR }}/man8"
    @sudo install -m 644 "{{ DEV_MANDIR }}/zoi.1" "{{ MANDIR }}/man1/zoi.1"
    @sudo install -m 644 "{{ DEV_MANDIR }}/zoi-mini.1" "{{ MANDIR }}/man1/zoi-mini.1"
    @sudo install -m 644 "{{ DEV_MANDIR }}/zoi-rs.3" "{{ MANDIR }}/man3/zoi-rs.3"
    @sudo install -m 644 "{{ DEV_MANDIR }}/zoi-lua.5" "{{ MANDIR }}/man5/zoi-lua.5"
    @sudo install -m 644 "{{ DEV_MANDIR }}/zoid.8" "{{ MANDIR }}/man8/zoid.8"
    @sudo install -m 644 "{{ DEV_MANDIR }}/zoios-installer.8" "{{ MANDIR }}/man8/zoios-installer.8"
    @echo "Man pages installed."

# Uninstall Zoi binary
uninstall:
    @if [ "{{ _is_configured }}" != "true" ]; then echo "Error: Project not configured. Run 'just configure' first."; exit 1; fi
    @echo "Uninstalling binaries from {{ BINDIR }}..."
    @rm -f "{{ BINDIR }}/{{ NAME }}{{ EXE_EXT }}"
    @rm -f "{{ BINDIR }}/{{ MINI_NAME }}{{ EXE_EXT }}"
    @rm -f "{{ BINDIR }}/{{ DAEMON_NAME }}{{ EXE_EXT }}"
    @rm -f "{{ BINDIR }}/{{ INSTALLER_NAME }}{{ EXE_EXT }}"
    @rm -f "{{ BINDIR }}/{{ GUI_NAME }}{{ EXE_EXT }}"
    @rm -f "{{ BINDIR }}/{{ CENTER_NAME }}{{ EXE_EXT }}" "{{ LIBEXECDIR }}/{{ CENTER_HELPER_NAME }}"
    @if [ -f "/usr/lib/systemd/system/zoid.service" ]; then \
        sudo systemctl disable --now zoid 2>/dev/null || true; \
        sudo rm -f "/usr/lib/systemd/system/zoid.service"; \
        sudo rm -f "/usr/share/dbus-1/system.d/org.freedesktop.PackageKit.conf"; \
        sudo systemctl disable --now zoi-tailscale zoi-watchdog zoi-machine-notes zoi-crash-log 2>/dev/null || true; \
        sudo rm -f "/usr/lib/systemd/system/zoi-offline-update.service" \
            "/usr/lib/systemd/system/zoi-tailscale.service" \
            "/usr/lib/systemd/system/zoi-watchdog.service" "/usr/lib/zoi/watchdog" \
            "/usr/lib/systemd/system/zoi-machine-notes.service" "/usr/lib/zoi/machine-notes" \
            "/usr/lib/systemd/system/zoi-crash-log.service" \
            "/usr/lib/systemd/system/system-update.target.wants/zoi-offline-update.service" \
            "/usr/lib/systemd/system/zoi-snapshot-notice.service" \
            "/usr/lib/systemd/system/multi-user.target.wants/zoi-snapshot-notice.service" \
            "/usr/lib/systemd/user/zoi-snapshot-notice.service" \
            "/usr/lib/systemd/user/graphical-session.target.wants/zoi-snapshot-notice.service"; \
        sudo rm -f /usr/lib/systemd/system/zoi-boot-{count,watch,check,good,uncounted}.service \
            /usr/lib/systemd/system/*.{wants,requires}/zoi-boot-{count,watch,check,good,uncounted}.service; \
        sudo rm -rf /usr/lib/zoi/boot-watch /usr/lib/dracut/modules.d/90zoi-boot /usr/lib/systemd/system-sleep/zoi; \
        if grep -qs '<vendor>Zoi</vendor>' "/usr/share/polkit-1/actions/org.freedesktop.packagekit.policy"; then \
            sudo rm -f "/usr/share/polkit-1/actions/org.freedesktop.packagekit.policy"; \
        fi; \
        sudo rm -rf /run/zoid; \
        echo "Zoid systemd service removed."; \
    fi
    @echo "Binaries uninstalled."

# Uninstall the rendered man pages from `MANDIR`
uninstall-man:
    @echo "Removing man pages from {{ MANDIR }}..."
    @sudo rm -f "{{ MANDIR }}/man1/zoi.1"
    @sudo rm -f "{{ MANDIR }}/man1/zoi-mini.1"
    @sudo rm -f "{{ MANDIR }}/man3/zoi-rs.3"
    @sudo rm -f "{{ MANDIR }}/man5/zoi-lua.5"
    @sudo rm -f "{{ MANDIR }}/man8/zoid.8"
    @sudo rm -f "{{ MANDIR }}/man8/zoios-installer.8"
    @echo "Man pages removed."

# Generate man pages from the asciidoc sources in man/
man:
    @./scripts/man.sh "{{ DEV_MANDIR }}"

# Generate shell completions from the release build into DEBUGDIR/completions
completions:
    @if [ ! -x "{{ SRC_BIN }}" ]; then echo "Error: '{{ SRC_BIN }}' not found. Run 'just build' first."; exit 1; fi
    @mkdir -p "{{ DEBUGDIR }}/completions"
    @"{{ SRC_BIN }}" generate-completions bash > "{{ DEBUGDIR }}/completions/{{ NAME }}.bash"
    @"{{ SRC_BIN }}" generate-completions zsh > "{{ DEBUGDIR }}/completions/_{{ NAME }}"
    @"{{ SRC_BIN }}" generate-completions fish > "{{ DEBUGDIR }}/completions/{{ NAME }}.fish"
    @"{{ SRC_BIN }}" generate-completions elvish > "{{ DEBUGDIR }}/completions/{{ NAME }}.elv"
    @"{{ SRC_BIN }}" generate-completions powershell > "{{ DEBUGDIR }}/completions/_{{ NAME }}.ps1"
    @echo "Shell completions written to {{ DEBUGDIR }}/completions."

# Create the source tarball zoi-<version>.tar.gz (from the last commit) in DEBUGDIR
tarball:
    @./scripts/source-tarball.sh "{{ DEBUGDIR }}"

# Clean project artifacts
clean:
    @echo "Cleaning project artifacts..."
    @cargo clean
    @rm -rf dist/
    @echo "Cleaned."

# Configure the Justfile
configure *args:
    ./configure {{ args }}

# Check for unused dependencies
deps:
    @cargo machete --with-metadata

# Format Rust code
fmt:
    @if rustfmt --version 2>/dev/null | grep -q 'nightly'; then \
        cargo fmt --all; \
    elif cargo +nightly --version >/dev/null 2>&1; then \
        cargo +nightly fmt --all; \
    else \
        echo "Error: Nightly rustfmt is required. Install nightly with rustup: rustup toolchain install nightly --component rustfmt"; \
        exit 1; \
    fi

# Check for formating issues in Rust code
fmt-check:
    @if rustfmt --version 2>/dev/null | grep -q 'nightly'; then \
        cargo fmt --all --check; \
    elif cargo +nightly --version >/dev/null 2>&1; then \
        cargo +nightly fmt --all --check; \
    else \
        echo "Error: Nightly rustfmt is required. Install nightly with rustup: rustup toolchain install nightly --component rustfmt"; \
        exit 1; \
    fi

# Check Rust code for error
check: _need-libflatpak
    @{{ SYSTEM_LIBS }}cargo check --workspace --all-targets --tests

# The workspace has the Software Center, which needs Flatpak's library
_need-libflatpak:
    @./scripts/need-libflatpak.sh

# Run lints on Rust code
lint: _need-libflatpak
    @{{ SYSTEM_LIBS }}cargo clippy --workspace --all-targets --all-features

# Run lints on Rust code and apply fixes where possible
lint-fix: _need-libflatpak
    @{{ SYSTEM_LIBS }}cargo clippy --workspace --all-targets --all-features --fix --allow-dirty --allow-staged

# Run Zoi test suite
test: _need-libflatpak
    @{{ SYSTEM_LIBS }}cargo test --workspace --all-targets --all-features

# Build the graphical installer (debug) into DEBUGDIR/bin
gui:
    @{{ SYSTEM_LIBS }}cargo build -p {{ GUI_NAME }}
    @mkdir -p "{{ DEV_BINDIR }}"
    @cp -f "{{ GUI_DEBUG_SRC_BIN }}" "{{ DEV_BINDIR }}/{{ GUI_NAME }}"
    @echo "ZoiOS graphical installer (debug) copied to {{ DEV_BINDIR }}/{{ GUI_NAME }}"

# Run the graphical installer (debug); without args, a dry run that changes nothing
gui-run *args:
    @{{ SYSTEM_LIBS }}cargo run -p {{ GUI_NAME }} -- {{ if args == "" { "--dry-run --distro crates/installer/tests/data/distro.yaml" } else { args } }}

# Run lints on the graphical installer
gui-lint:
    @{{ SYSTEM_LIBS }}cargo clippy -p {{ GUI_NAME }} --all-targets --all-features

# Run the graphical installer's tests (headless windows; they also save screenshots)
gui-test:
    @{{ SYSTEM_LIBS }}cargo test -p {{ GUI_NAME }} --all-targets --all-features

# Build the Software Center (debug) into DEBUGDIR/bin
center: _need-libflatpak
    @{{ SYSTEM_LIBS }}cargo build -p {{ CENTER_NAME }}
    @mkdir -p "{{ DEV_BINDIR }}"
    @cp -f "{{ CENTER_DEBUG_SRC_BIN }}" "{{ DEV_BINDIR }}/{{ CENTER_NAME }}{{ EXE_EXT }}"
    @if [ "{{ OS_NAME }}" = "linux" ]; then cp -f "target/debug/{{ CENTER_HELPER_NAME }}" "{{ DEV_BINDIR }}/"; fi
    @echo "Software Center (debug) copied to {{ DEV_BINDIR }}/{{ CENTER_NAME }}{{ EXE_EXT }}"

# Run the Software Center (debug): it changes this computer when told to
center-run *args: _need-libflatpak
    @{{ SYSTEM_LIBS }}cargo run -p {{ CENTER_NAME }} -- {{ args }}

# Run lints on the Software Center
center-lint: _need-libflatpak
    @{{ SYSTEM_LIBS }}cargo clippy -p {{ CENTER_NAME }} --all-targets --all-features

# Run the Software Center's tests (headless windows; they also save screenshots)
center-test: _need-libflatpak
    @{{ SYSTEM_LIBS }}cargo test -p {{ CENTER_NAME }} --all-targets --all-features

# Build the Media Writer (debug) into DEBUGDIR/bin
writer:
    @{{ SYSTEM_LIBS }}cargo build -p {{ WRITER_NAME }}
    @mkdir -p "{{ DEV_BINDIR }}"
    @cp -f "{{ WRITER_DEBUG_SRC_BIN }}" "{{ DEV_BINDIR }}/{{ WRITER_NAME }}{{ EXE_EXT }}"
    @echo "Media Writer (debug) copied to {{ DEV_BINDIR }}/{{ WRITER_NAME }}{{ EXE_EXT }}"

# Run the Media Writer (debug): it erases the drive that is chosen and confirmed
writer-run *args:
    @{{ SYSTEM_LIBS }}cargo run -p {{ WRITER_NAME }} -- {{ args }}

# Run lints on the Media Writer
writer-lint:
    @{{ SYSTEM_LIBS }}cargo clippy -p {{ WRITER_NAME }} --all-targets --all-features

# Run the Media Writer's tests (headless windows; they also save screenshots)
writer-test:
    @{{ SYSTEM_LIBS }}cargo test -p {{ WRITER_NAME }} --all-targets --all-features

# Bump Zoi version
bump *args:
    @./scripts/bump.sh {{ args }}

# Builds the C helper with CC (default clang) and CFLAGS/LDFLAGS, then runs
# scripts/distro-check/distro-check.sh with ARGS, e.g. `--root ./basetest`
# (with --root, the C checks are compiled and run inside the root instead,
# as root and with the root's compiler).
# Its tests are `sh scripts/distro-check/test.sh`.
# Check a Linux system against freedesktop.org, FHS 3.0 and POSIX.1-2024
[positional-arguments]
distro-check *args:
    #!/usr/bin/env bash
    set -euo pipefail
    cc="${CC:-clang}"
    out="{{ DEBUGDIR }}/distro-check"
    mkdir -p "$out"
    syscheck=()
    # shellcheck disable=SC2086 # CFLAGS and LDFLAGS hold several flags
    if $cc -std=c17 ${CFLAGS:--O2 -Wall -Wextra} -pthread ${LDFLAGS:-} \
        -o "$out/syscheck" scripts/distro-check/syscheck.c; then
        syscheck=(--syscheck "$out/syscheck")
    else
        echo "warning: could not build the C helper with $cc; C library checks are skipped" >&2
    fi
    exec sh scripts/distro-check/distro-check.sh "${syscheck[@]}" --cc "$cc" "$@"

# Print this help message
help:
    @just --list
