#!/bin/sh

# Tests distro-check.sh on small made-up root directories: a good one must
# give no FAIL and no WARN, and each thing broken in it must give exactly the
# expected results. It also tests the options and the output formats.
#
#     sh scripts/distro-check/test.sh
#
# It needs no root and no network, writes only to a temporary directory, and
# takes about 10 seconds. DC_SHELL=dash (or "busybox sh") runs distro-check.sh
# with another shell. python3 or jq, where installed, also checks that the
# JSON is valid. Exit status: 0 if every test passed, 1 otherwise.

set -u
LC_ALL=C
export LC_ALL
unset CDPATH
umask 022

DIR=$(cd -- "$(dirname -- "$0")" && pwd)
DC_SHELL=${DC_SHELL:-sh}
W=$(mktemp -d "${TMPDIR:-/tmp}/distro-check-test.XXXXXX") || exit 1
trap 'rm -rf "$W"' EXIT
trap 'exit 1' HUP INT TERM

GOOD=$W/good
R=$W/root
TESTS=0
FAILED=0

ok() {
    TESTS=$((TESTS + 1))
}

not_ok() {
    TESTS=$((TESTS + 1))
    FAILED=$((FAILED + 1))
    printf 'not ok: %s\n' "$1"
    [ -z "${2:-}" ] || printf '%s\n' "$2" | sed 's/^/    /'
}

# dc ARGS...: runs distro-check.sh; the output is in $W/out and $W/err, the
# exit status in STATUS.
dc() {
    # shellcheck disable=SC2086 # DC_SHELL may be two words
    $DC_SHELL "$DIR/distro-check.sh" "$@" >"$W/out" 2>"$W/err" </dev/null
    STATUS=$?
}

# levels FILE: "LEVEL ID" for the FAIL and WARN results of a JSON run, sorted,
# on one line.
levels() {
    sed -n 's/^    {"id": "\([^"]*\)", "section": "[^"]*", "level": "FAIL".*/FAIL \1/p
        s/^    {"id": "\([^"]*\)", "section": "[^"]*", "level": "WARN".*/WARN \1/p' \
        "$1" | sort -u | tr '\n' ' ' | sed 's/ $//'
}

fresh() {
    rm -rf "$R"
    cp -RPp "$GOOD" "$R"
}

# gives DESCRIPTION SECTION EXPECTED [ARGS...]: checks SECTION of $R, expects
# exactly the FAIL and WARN results EXPECTED ("LEVEL ID ..."), and starts
# with a fresh copy of the good root for the next test. The checks run side by
# side, each on its own root; collect reads their results.
CASES=0
gives() {
    CASES=$((CASES + 1))
    mv "$R" "$W/case$CASES"
    run_case "$W/case$CASES" "$@" &
    [ $((CASES % 8)) != 0 ] || wait
    fresh
}

run_case() {
    c_root=$1 c_name=$2 c_section=$3 c_expected=$4
    shift 4
    # shellcheck disable=SC2086 # DC_SHELL may be two words
    $DC_SHELL "$DIR/distro-check.sh" --root "$c_root" --section "$c_section" \
        --json "$@" >"$c_root.out" 2>"$c_root.err" </dev/null
    c_status=$?
    c_got=$(levels "$c_root.out")
    case "$c_expected" in *FAIL*) c_wanted=1 ;; *) c_wanted=0 ;; esac
    if [ -s "$c_root.err" ]; then
        printf '%s\nit wrote to standard error: %s\n' "$c_name" "$(sed 3q "$c_root.err")"
    elif [ "$(tail -n 1 "$c_root.out")" != "}" ]; then
        printf '%s\nthe report is not complete\n' "$c_name"
    elif [ "$c_status" != "$c_wanted" ]; then
        printf '%s\nexit status %s, expected %s\n' "$c_name" "$c_status" "$c_wanted"
    elif [ "$c_got" != "$c_expected" ]; then
        printf '%s\nexpected: %s\ngot:      %s\n' "$c_name" "$c_expected" "$c_got"
    fi >"$c_root.result"
}

collect() {
    wait
    n=0
    while [ "$n" -lt "$CASES" ]; do
        n=$((n + 1))
        if [ ! -e "$W/case$n.result" ]; then
            not_ok "case $n did not finish"
        elif [ -s "$W/case$n.result" ]; then
            not_ok "$(sed 1q "$W/case$n.result")" "$(sed 1d "$W/case$n.result")"
        else
            ok
        fi
    done
}

# status DESCRIPTION EXPECTED ARGS...: checks the exit status.
status() {
    s_name=$1 s_expected=$2
    shift 2
    dc "$@"
    if [ "$STATUS" = "$s_expected" ]; then
        ok
    else
        not_ok "$s_name" "exit status $STATUS, expected $s_expected
$(sed 3q "$W/err")"
    fi
}

# has DESCRIPTION TEXT, lacks DESCRIPTION TEXT: about the last output.
has() {
    if grep -Fq -- "$2" "$W/out"; then ok; else not_ok "$1" "not in the output: $2"; fi
}
lacks() {
    if grep -Fq -- "$2" "$W/out"; then not_ok "$1" "in the output: $2"; else ok; fi
}

# --- The good root ----------------------------------------------------------

# elf FILE LOADER MACHINE: the start of an ELF program for MACHINE (two
# octal escapes, little-endian) that asks for LOADER.
elf() {
    # shellcheck disable=SC2059 # the escapes are meant
    printf "\\177ELF\\002\\001\\001\\000\\000\\000\\000\\000\\000\\000\\000\\000\\003\\000$3" >"$1"
    printf '\001\000\000\000\000%s\000' "$2" >>"$1"
    chmod 755 "$1"
}

commands='awk basename cat chgrp chmod chown cksum cmp cp cut date dd df diff
dirname du echo env expr false find grep head id kill ln ls mkdir mv od printf
ps pwd rm rmdir sed sleep sort tail tee test touch tr true uname uniq wc xargs
at batch bc comm csplit ed expand file fold gencat getconf iconv join locale
localedef logger logname lp m4 mkfifo newgrp nice nohup paste patch pathchk pax
pr renice split stty tabs time tput tsort tty unexpand uudecode uuencode who
write gettext msgfmt ngettext readlink realpath timeout crontab ex mailx man
mesg more talk vi install mktemp stat sha256sum sha512sum md5sum base64 nproc
seq truncate tac chroot mknod shuf sync less which diff3 sdiff lsblk findmnt
blkid fdisk sfdisk losetup mkswap swapon swapoff su login agetty dmesg flock
unshare nsenter hwclock wipefs column hexdump lscpu setsid mount umount top
free pgrep pkill pidof sysctl uptime watch vmstat killall useradd usermod
userdel groupadd groupmod groupdel passwd chpasswd chsh gpasswd gzip bzip2 xz
zstd tar ip ss ping hostname curl openssl modprobe lsmod depmod insmod rmmod
modinfo fsck mkfs mkfs.ext4 e2fsck shutdown reboot poweroff ldd ldconfig getent
sudo systemctl journalctl loginctl hostnamectl timedatectl localectl busctl
systemd-analyze udevadm systemd-sysusers systemd-tmpfiles nologin'

make_good() {
    mkdir "$GOOD"
    cd "$GOOD" || exit 1
    mkdir -p usr/bin usr/lib usr/lib64 usr/share boot dev etc home media mnt \
        opt proc run/lock srv sys var root tmp \
        etc/opt etc/xdg/autostart etc/pam.d etc/systemd/system etc/tmpfiles.d \
        etc/sysctl.d usr/local/bin usr/local/etc usr/local/games \
        usr/local/include usr/local/lib usr/local/sbin usr/local/share/man \
        usr/local/src usr/share/man usr/share/misc usr/share/applications \
        usr/share/icons/hicolor/48x48/apps usr/share/dbus-1/system.d \
        usr/share/dbus-1/system-services usr/share/zoneinfo/Etc \
        usr/lib/systemd/system usr/lib/tmpfiles.d usr/lib/sysusers.d \
        usr/lib/sysctl.d usr/lib/locale/C.utf8 usr/lib/kbd/keymaps/xkb \
        var/cache var/lib/misc var/local var/log var/opt var/spool var/tmp \
        var/lib/dbus boot/loader/entries usr/lib/modules/6.0/kernel
    ln -s usr/bin bin
    ln -s usr/bin sbin
    ln -s usr/lib lib
    ln -s usr/lib64 lib64
    ln -s bin usr/sbin
    ln -s share/man usr/local/man
    ln -s ../run var/run
    ln -s ../run/lock var/lock
    ln -s ../proc/self/mounts etc/mtab
    chmod 1777 tmp var/tmp
    chmod 700 root

    elf usr/bin/sh /lib64/ld-linux-x86-64.so.2 '\076\000'
    : >usr/lib64/ld-linux-x86-64.so.2
    printf '#!/bin/sh\n' >usr/bin/tool
    chmod 755 usr/bin/tool
    for name in $commands; do
        ln usr/bin/tool "usr/bin/$name"
    done
    # An absolute link, which only exists inside the root.
    ln -sf /usr/bin/tool usr/bin/vim
    for name in su sudo passwd; do
        rm "usr/bin/$name"
        cp usr/bin/tool "usr/bin/$name"
        chmod 4755 "usr/bin/$name"
    done
    : >usr/lib/systemd/systemd
    chmod 755 usr/lib/systemd/systemd
    ln -s ../lib/systemd/systemd usr/bin/init

    cat >usr/lib/os-release <<'EOF'
# A comment, and every kind of value
NAME="Good \"Linux\""
ID=good
ID_LIKE="arch debian"
PRETTY_NAME='Good Linux'
VERSION_ID=1.0~rc1+A
VERSION_CODENAME=""
HOME_URL="https://example.org/"
ANSI_COLOR="0;38;2;60;110;180"
ANSI_COLOR_REVERSE="0;48;5;1"
CPE_NAME="cpe:/o:good:linux:1"
DEFAULT_HOSTNAME="good-????"
SUPPORT_END=2999-12-31
LOGO=good-logo
GOOD_KEY=1
EOF
    ln -s ../usr/lib/os-release etc/os-release
    : >usr/share/icons/hicolor/48x48/apps/good-logo.png
    printf '[Icon Theme]\nName=Hicolor\nDirectories=48x48/apps\n' \
        >usr/share/icons/hicolor/index.theme

    : >etc/machine-id
    echo good >etc/hostname
    printf 'LANG=C.UTF-8\n' >etc/locale.conf
    printf 'KEYMAP=us\nXKBLAYOUT=us\n' >etc/vconsole.conf
    : >usr/lib/kbd/keymaps/xkb/us.map.gz
    for zone in UTC Etc/UTC Europe/London Europe/Berlin America/New_York \
        America/Sao_Paulo Asia/Tokyo Asia/Kolkata Africa/Cairo Australia/Sydney; do
        mkdir -p "usr/share/zoneinfo/${zone%/*}" 2>/dev/null
        rm -rf usr/share/zoneinfo/UTC.d
        [ -d usr/share/zoneinfo/UTC ] && rmdir usr/share/zoneinfo/UTC
        : >"usr/share/zoneinfo/$zone"
    done
    ln -s /usr/share/zoneinfo/Europe/Berlin etc/localtime
    for name in linux xterm xterm-256color vt100 vt220 dumb; do
        first=${name%"${name#?}"}
        mkdir -p "usr/share/terminfo/$first"
        : >"usr/share/terminfo/$first/$name"
    done

    cat >etc/passwd <<'EOF'
root:x:0:0:root:/root:/bin/sh
messagebus:x:81:81:D-Bus:/:/usr/bin/nologin
nobody:x:65534:65534:Nobody:/:/usr/bin/nologin
EOF
    printf 'root:x:0:\nmessagebus:x:81:\nnobody:x:65534:\n' >etc/group
    printf 'root:*:19000::::::\nmessagebus:!*:19000::::::\nnobody:!*:19000::::::\n' >etc/shadow
    chmod 600 etc/shadow
    printf '# shells\n/bin/sh\n' >etc/shells
    : >etc/login.defs
    printf 'passwd: files\nhosts: files dns\n' >etc/nsswitch.conf
    for name in login su passwd other; do : >"etc/pam.d/$name"; done
    : >etc/sudoers
    chmod 440 etc/sudoers
    printf '127.0.0.1\tlocalhost\n' >etc/hosts
    printf 'nameserver 192.0.2.1\n' >etc/resolv.conf
    : >etc/services
    : >etc/protocols
    : >etc/profile
    printf '# none\nUUID=1 / ext4 defaults 0 1\n' >etc/fstab
    mkdir -p etc/ssl/certs
    printf -- '-----BEGIN CERTIFICATE-----\n' >etc/ssl/certs/ca-certificates.crt
    echo cache >etc/ld.so.cache

    cat >usr/share/applications/good.desktop <<'EOF'
# A comment first
[Desktop Entry]
Type=Application
Name=Good
Name[de]=Gut
Exec=env A=1 "/usr/bin/tool" --open %U
Actions=new;

[Desktop Action new]
Name=New
Exec=tool --new
EOF
    printf '[Desktop Entry]\nType=Application\nName=Hidden\nTryExec=missing\nExec=missing\n' \
        >usr/share/applications/hidden.desktop
    : >usr/share/applications/mimeinfo.cache
    printf '[D-BUS Service]\nName=org.example.Good\nExec=/usr/bin/tool\nUser=root\n' \
        >usr/share/dbus-1/system-services/org.example.Good.service
    cat >usr/lib/systemd/system/good.service <<'EOF'
[Service]
ExecStartPre=-/usr/bin/missing-but-optional
ExecStart=!!/usr/bin/tool \
    --long
ExecStop=/usr/bin/%i $MAINPID
EOF
    printf '[Unit]\nConditionPathExists=/usr/bin/missing\n[Service]\nExecStart=/usr/bin/missing\n' \
        >usr/lib/systemd/system/conditional.service
    : >usr/lib/systemd/system/multi-user.target
    : >'usr/lib/systemd/system/getty@.service'
    ln -s multi-user.target usr/lib/systemd/system/default.target
    mkdir etc/systemd/system/multi-user.target.wants
    ln -s /usr/lib/systemd/system/good.service \
        etc/systemd/system/multi-user.target.wants/good.service
    ln -s /somewhere/else/getty@tty1.service \
        etc/systemd/system/multi-user.target.wants/getty@tty1.service
    ln -s /dev/null etc/systemd/system/masked.service
    : >dev/null
    printf 'u messagebus 81 "D-Bus"\ng wheel -\n' >usr/lib/sysusers.d/good.conf
    printf '# comment\nd /run/good 0755 root root -\nL+ /etc/x - - - - ../y\n' \
        >usr/lib/tmpfiles.d/good.conf

    : >boot/vmlinuz-6.0
    : >boot/initramfs-6.0.img
    : >usr/lib/modules/6.0/modules.dep
    printf 'title Good\nlinux /vmlinuz-6.0\ninitrd /initramfs-6.0.img\noptions quiet\n' \
        >boot/loader/entries/good-6.0.conf
    cd "$W" || exit 1
}

make_good
fresh

dc --root "$GOOD" --json
if [ -z "$(levels "$W/out")" ] && [ "$STATUS" = 0 ] && [ ! -s "$W/err" ]; then
    ok
else
    not_ok "the good root has no FAIL and no WARN" "$(levels "$W/out")
$(cat "$W/err")"
fi
sed -n 's/^    {"id": "\([^"]*\)", "section".*/\1/p' "$W/out" | sort >"$W/ids"
if [ -z "$(uniq -d "$W/ids")" ]; then ok; else not_ok "IDs are unique" "$(uniq -d "$W/ids")"; fi
if grep -Eqv '^[a-z0-9-]+\.[a-z0-9-]+$' "$W/ids"; then
    not_ok "IDs have the form section.name" "$(grep -Ev '^[a-z0-9-]+\.[a-z0-9-]+$' "$W/ids")"
else
    ok
fi

# --- os-release -------------------------------------------------------------

osr=$R/usr/lib/os-release
rm "$R/etc/os-release" "$osr"
gives "no os-release" os-release "FAIL os-release.file"
echo 'BAD LINE' >>"$osr"
gives "a line that is no assignment" os-release "FAIL os-release.file-syntax"
echo 'X=a b' >>"$osr"
gives "an unquoted value with a space" os-release "FAIL os-release.file-syntax"
# shellcheck disable=SC2016 # not expanded
echo 'X="$HOME"' >>"$osr"
gives "an unescaped dollar sign" os-release "FAIL os-release.file-syntax"
echo 'ID=good' >>"$osr"
gives "a key twice" os-release "FAIL os-release.file-repeated"
sed 's/^ID=.*/ID=Good/' "$GOOD/usr/lib/os-release" >"$osr"
gives "a capital in ID" os-release "FAIL os-release.id"
sed 's/^VERSION_ID=.*/VERSION_ID="1 0"/' "$GOOD/usr/lib/os-release" >"$osr"
gives "a space in VERSION_ID" os-release "FAIL os-release.version-id"
sed 's/^HOME_URL=.*/HOME_URL=example.org/' "$GOOD/usr/lib/os-release" >"$osr"
gives "a URL without a scheme" os-release "FAIL os-release.home-url"
sed 's/^SUPPORT_END=.*/SUPPORT_END=2999-13-01/' "$GOOD/usr/lib/os-release" >"$osr"
gives "a date that does not exist" os-release "FAIL os-release.support-end"
sed 's/^SUPPORT_END=.*/SUPPORT_END=2001-01-01/' "$GOOD/usr/lib/os-release" >"$osr"
gives "a release out of support" os-release "WARN os-release.support-end"
sed 's/^DEFAULT_HOSTNAME=.*/DEFAULT_HOSTNAME=a_b/' "$GOOD/usr/lib/os-release" >"$osr"
gives "a bad default host name" os-release "FAIL os-release.default-hostname"
ln -sf /usr/lib/os-release "$R/etc/os-release"
gives "an absolute link to os-release" os-release "WARN os-release.link"

# --- identity ---------------------------------------------------------------

echo 00000000000000000000000000000000 >"$R/etc/machine-id"
gives "a machine ID of zeros" identity "FAIL identity.machine-id"
echo 0123456789ABCDEF0123456789ABCDEF >"$R/etc/machine-id"
gives "a machine ID in capitals" identity "FAIL identity.machine-id"
echo 0123456789abcdef0123456789abcdef >"$R/etc/machine-id"
gives "a machine ID in a system" identity ""
echo 0123456789abcdef0123456789abcdef >"$R/etc/machine-id"
gives "a machine ID in an image" identity "WARN identity.machine-id-copied" --profile image
echo 'a_b' >"$R/etc/hostname"
gives "a bad host name" identity "FAIL identity.hostname"
echo 'Good' >"$R/etc/hostname"
gives "a host name with capitals" identity "WARN identity.hostname"
echo 'good-????' >"$R/etc/hostname"
gives "a host name pattern" identity ""
echo 'LC_ALL=C' >>"$R/etc/locale.conf"
gives "LC_ALL in locale.conf" identity "FAIL identity.locale-conf-lc-all"
echo 'LC_TIME=xx_XX.UTF-8' >>"$R/etc/locale.conf"
gives "a locale that is not generated" identity "WARN identity.locale-available"
echo 'LC_TIME=de_DE.UTF-8' >>"$R/etc/locale.conf"
printf '\001\002de_DE.utf8\001' >"$R/usr/lib/locale/locale-archive"
gives "a locale in the archive" identity ""
echo 'KEYMAP=xx' >"$R/etc/vconsole.conf"
gives "a keymap that is not installed" identity "WARN identity.keymap"
for dir in usr/share/keymaps usr/share/kbd/keymaps; do
    mkdir -p "$R/$dir/i386"
    mv "$R/usr/lib/kbd/keymaps/xkb/us.map.gz" "$R/$dir/i386/us.map"
    gives "a keymap in /$dir" identity ""
done
echo 'KEYMAP=@kernel' >"$R/etc/vconsole.conf"
gives "the kernel's keymap" identity ""
ln -sf ../usr/share/zoneinfo/Nowhere "$R/etc/localtime"
gives "a time zone that does not exist" identity "FAIL identity.localtime"

# --- filesystem, and links inside the root ----------------------------------

rmdir "$R/srv"
gives "no /srv" filesystem "FAIL filesystem.root"
rmdir "$R/srv"
ln -s /var/srv "$R/srv"
gives "/srv links into /var, which is filled at boot" filesystem ""
rm "$R/usr/local/man"
gives "only /usr/local/share/man" filesystem ""
rm -r "$R/usr/local/man" "$R/usr/local/share/man"
gives "no manual directory in /usr/local" filesystem "WARN filesystem.usr-local-man"
chmod 755 "$R/tmp"
gives "/tmp closed" filesystem "WARN filesystem.tmp"
mkdir "$R/usr/bin/directory"
gives "a directory in /usr/bin" filesystem "WARN filesystem.bin-subdirectories"
rm "$R/usr/lib64/ld-linux-x86-64.so.2"
gives "no dynamic loader" filesystem "FAIL filesystem.loader"
elf "$R/usr/bin/sh" /lib/ld-linux-riscv64-lp64d.so.1 '\363\000'
gives "another architecture without its loader" filesystem "FAIL filesystem.loader"
elf "$R/usr/bin/sh" /lib/ld-linux-riscv64-lp64d.so.1 '\363\000'
: >"$R/usr/lib/ld-linux-riscv64-lp64d.so.1"
gives "another architecture" filesystem ""
rmdir "$R/etc/opt"
ln -s "$W" "$R/etc/opt"
gives "a link to a directory that exists only outside the root" filesystem "FAIL filesystem.etc"
rmdir "$R/etc/opt"
ln -s ../../../../../../../../opt "$R/etc/opt"
gives "a link above the root stays inside" filesystem ""
rmdir "$R/etc/opt"
ln -s opt "$R/etc/opt"
gives "a link to itself" filesystem "FAIL filesystem.etc"
mkdir "$R/real"
mv "$R/etc" "$R/real/etc"
ln -s /real/etc "$R/etc"
gives "an absolute link in the middle of a path" filesystem,identity,accounts ""

# --- systemd and desktop ----------------------------------------------------

printf '[Service]\nExecStart=/usr/bin/missing\n' >"$R/usr/lib/systemd/system/bad.service"
gives "a unit whose program is missing" systemd "WARN systemd.unit-programs"
printf '[Service]\nExecStart=/usr/bin/missing\n' >"$R/usr/lib/systemd/system/bad.service"
ln -s /dev/null "$R/etc/systemd/system/bad.service"
gives "a masked unit" systemd ""
ln -s /usr/lib/systemd/system/gone.service "$R/etc/systemd/system/multi-user.target.wants/gone.service"
gives "an enabled unit that is gone" systemd "WARN systemd.unit-links"
rm "$R/usr/lib/systemd/system/default.target"
gives "no default.target" systemd "FAIL systemd.default-target"
echo 'nonsense' >>"$R/usr/lib/tmpfiles.d/good.conf"
gives "a bad tmpfiles.d line" systemd "WARN systemd.tmpfiles"

entry=$R/usr/share/applications/bad.desktop
printf '[Desktop Entry]\nName=Bad\nExec=tool\n' >"$entry"
gives "a desktop entry without Type" desktop "WARN desktop.applications-valid WARN desktop.desktop-cache"
printf '[Desktop Entry]\nType=Application\nName=Bad\nExec=tool %%z\n' >"$entry"
touch "$R/usr/share/applications/mimeinfo.cache"
gives "an unknown field code" desktop "WARN desktop.applications-valid"
printf '[Desktop Entry]\nType=Application\nName=Bad\nExec="/opt/my app/run" %%f\n' >"$entry"
touch "$R/usr/share/applications/mimeinfo.cache"
gives "a desktop entry whose program is missing" desktop "WARN desktop.applications-programs"
printf '[D-BUS Service]\nName=org.example.Bad\nExec=/usr/bin/missing\n' \
    >"$R/usr/share/dbus-1/system-services/org.example.Bad.service"
gives "a D-Bus service whose program is missing" desktop "WARN desktop.dbus-services-programs"
mkdir "$R/usr/share/icons/bad"
printf '[Icon Theme]\nName=Bad\nDirectories=a\nInherits=nothing,hicolor\n' >"$R/usr/share/icons/bad/index.theme"
gives "an icon theme without its parent" desktop "WARN desktop.icon-themes"
mkdir "$R/usr/share/theme-files"
printf '[Icon Theme]\nName=Linked\n' >"$R/usr/share/theme-files/index.theme"
ln -s /usr/share/theme-files "$R/usr/share/icons/linked"
gives "an icon theme behind an absolute link" desktop "WARN desktop.icon-themes"

# --- accounts, configuration, locale and boot -------------------------------

echo 'broken:x:5' >>"$R/etc/passwd"
gives "a passwd line with 3 fields" accounts "FAIL accounts.passwd-fields WARN accounts.primary-groups"
echo 'root:x:0:0:again:/root:/bin/sh' >>"$R/etc/passwd"
gives "a user twice" accounts "FAIL accounts.passwd-names WARN accounts.duplicate-uids"
echo 'toor:x:0:0:other root:/root:/bin/none' >>"$R/etc/passwd"
gives "a second root with a shell that is gone" accounts \
    "WARN accounts.duplicate-uids WARN accounts.login-shells WARN accounts.root-accounts"
echo 'user:x:1000:1000::/home/user:/bin/sh' >>"$R/etc/passwd"
gives "a user without a group" accounts "WARN accounts.primary-groups"
sed 's/^root:\*/root:/' "$GOOD/etc/shadow" >"$R/etc/shadow"
gives "an empty password" accounts "WARN accounts.empty-passwords"
chmod 644 "$R/etc/shadow"
gives "an open /etc/shadow" accounts "FAIL accounts.shadow"
chmod 666 "$R/etc/sudoers"
gives "sudoers open to all" accounts "FAIL accounts.sudoers"
rm "$R/etc/ssl/certs/ca-certificates.crt"
gives "no CA certificates" config "FAIL config.ca-bundle"
mkdir -p "$R/usr/etc"
mv "$R/etc/services" "$R/etc/protocols" "$R/usr/etc"
gives "vendor files in /usr/etc" config ""
echo '/dev/sda1 /' >>"$R/etc/fstab"
gives "a short fstab line" config "FAIL config.fstab"
rm "$R/usr/share/terminfo/l/linux"
mkdir "$R/usr/share/terminfo/6c"
: >"$R/usr/share/terminfo/6c/linux"
gives "terminfo in directories named by code" locale ""
printf 'DE\t+5230\tEurope/Nowhere\n' >"$R/usr/share/zoneinfo/zone1970.tab"
gives "a time zone that is missing" locale "WARN locale.zoneinfo"
rm "$R/usr/bin/init"
gives "no init" boot "FAIL boot.init"
rm "$R/usr/bin/init"
gives "no init in a container" boot "" --profile container
echo 'title Bad' >"$R/boot/loader/entries/bad.conf"
gives "a boot entry that starts nothing" boot "FAIL boot.bls-valid"
rm "$R/boot/vmlinuz-6.0"
gives "a boot entry without its kernel" boot "WARN boot.bls-files"
rm "$R/usr/lib/modules/6.0/modules.dep"
gives "modules without modules.dep" boot "WARN boot.modules-dep"

# --- utilities, programs and permissions ------------------------------------

rm "$R/usr/bin/awk"
gives "no awk in the root" posix-utilities "FAIL posix-utilities.essential"
rm "$R/usr/bin/pax"
gives "no pax" posix-utilities "WARN posix-utilities.base"
rm "$R/usr/bin/pax"
gives "no pax, accepted" posix-utilities "" --ignore posix-utilities.base/pax
ln -sf /usr/bin/nothing "$R/usr/bin/pax"
gives "a command that is a broken link" posix-utilities,programs \
    "WARN posix-utilities.base WARN programs.broken-commands"
printf '#!/usr/bin/env python9\n' >"$R/usr/bin/script"
gives "a script without its interpreter" programs "WARN programs.interpreters"
printf 'x' >"$R/etc/open file"
chmod 666 "$R/etc/open file"
gives "a file every user can change" security "FAIL security.world-writable"
mkdir "$R/etc/open"
chmod 777 "$R/etc/open"
gives "a directory every user can change" security "WARN security.world-writable-directories"
mkdir "$R/opt/open"
chmod 777 "$R/opt/open"
gives "one outside /etc, without --deep" security ""
mkdir "$R/opt/open"
chmod 777 "$R/opt/open"
gives "one outside /etc, with --deep" security "WARN security.world-writable-directories" --deep
mkdir "$R/etc/ssh"
echo key >"$R/etc/ssh/ssh_host_rsa_key"
gives "an SSH host key open to all, in an image" security \
    "FAIL security.private-keys WARN security.host-keys" --profile image

collect

# --- Options and output -----------------------------------------------------

status "an unknown option" 2 --nonsense
status "--root without a value" 2 --root
status "a root that does not exist" 2 --root "$W/nothing"
status "an unknown section" 2 --section nothing
status "an unknown format" 2 --format xml
status "an unknown profile" 2 --profile nothing
status "an ignore file that does not exist" 2 --ignore-file "$W/nothing"
status "--version" 0 --version
has "--version names the script" "distro-check "
status "--help" 0 --help
has "--help names the standard" "POSIX.1-2024"
status "--list" 0 --list
has "--list has the sections" "posix-behaviour"

rm "$R/etc/ssl/certs/ca-certificates.crt"
chmod 755 "$R/tmp"
status "a failure" 1 --root "$R" --section config
status "a warning" 0 --root "$R" --section filesystem
status "a warning with --strict" 1 --root="$R" --section=filesystem --strict
status "an accepted warning with --strict" 0 --root "$R" --section filesystem --strict -i 'filesystem.t*'
printf '# known\nconfig.ca-bundle # no HTTPS\n' >"$W/ignore"
status "an ignore file" 0 --root "$R" --section config --ignore-file "$W/ignore"
has "accepted results are shown" "Accepted FAIL: No CA certificate bundle"
status "--quiet" 1 --root "$R" --section config,boot --quiet --no-color
lacks "--quiet leaves PASS out" "PASS"
has "--quiet shows FAIL" "FAIL  No CA"
has "a hint and the ID" "[config.ca-bundle] Install"
status "--skip" 0 --root "$R" --skip config --quiet
lacks "--skip leaves the section out" "config.ca-bundle"

status "TAP" 1 --root "$R" --section config --format tap
has "TAP version" "TAP version 14"
has "TAP failure" "not ok"
plan=$(sed -n 's/^1\.\.//p' "$W/out")
if [ "$plan" = "$(grep -Ec '^(not )?ok ' "$W/out")" ]; then ok; else not_ok "the TAP plan"; fi
status "Markdown" 1 --root "$R" --section config --format markdown
# shellcheck disable=SC2016 # no command
has "a Markdown table" '| FAIL | `config.ca-bundle` |'

# Values that could break the output: quotes, a backslash, an escape
# sequence, a tab, bytes that are not UTF-8, and a pattern.
printf 'NAME="a\\\\b \\" \033[31m\t \351 \303\251 * | #"\nID=*\n' >"$R/usr/lib/os-release"
: >"$W/list"
for format in text json tap markdown; do
    dc --root "$R" --section os-release --format $format
    if grep -q "$(printf '\033')" "$W/out"; then
        not_ok "no escape sequences in $format"
    else
        ok
    fi
    [ "$format" = json ] && cp "$W/out" "$W/hostile.json"
done
dc --root "$GOOD" --json
cp "$W/out" "$W/good.json"
for file in "$W/hostile.json" "$W/good.json"; do
    if command -v python3 >/dev/null 2>&1; then
        python3 -I -c 'import json, sys
data = json.load(open(sys.argv[1], encoding="utf-8"))
total = sum(data["summary"][k] for k in ("pass", "fail", "warn", "info"))
assert total == len(data["results"]) > 0' "$file" 2>"$W/err"
        valid=$?
    elif command -v jq >/dev/null 2>&1; then
        jq -e '.results | length > 0' "$file" >/dev/null 2>"$W/err"
        valid=$?
    else
        continue
    fi
    if [ "$valid" = 0 ]; then ok; else not_ok "valid JSON (${file##*/})" "$(sed '$!d' "$W/err")"; fi
done

# Nothing is left behind, also after a signal.
mkdir "$W/tmp"
TMPDIR=$W/tmp dc --root "$GOOD" --section boot
if [ -z "$(ls -A "$W/tmp")" ]; then ok; else not_ok "no temporary files are left"; fi
# shellcheck disable=SC2086
TMPDIR=$W/tmp $DC_SHELL "$DIR/distro-check.sh" --root "$GOOD" >/dev/null 2>&1 &
sleep 1 2>/dev/null
kill -TERM $! 2>/dev/null
wait $! 2>/dev/null
if [ -z "$(ls -A "$W/tmp")" ]; then ok; else not_ok "no temporary files are left after a signal"; fi

if [ "$FAILED" -gt 0 ]; then
    printf '%d of %d tests failed\n' "$FAILED" "$TESTS"
    exit 1
fi
printf 'All %d tests passed\n' "$TESTS"
