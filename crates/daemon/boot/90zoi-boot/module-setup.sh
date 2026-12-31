#!/bin/bash
# Restarts a computer that hangs in the initramfs, and counts the start for
# Limine (boot-watch, part of Zoi).

check() {
    [[ -x ${dracutsysrootdir-}/usr/lib/zoi/boot-watch ]] || return 1
    require_binaries mount umount chattr stat || return 1
    return 0
}

depends() {
    echo systemd
    return 0
}

installkernel() {
    # The boot partition is FAT.
    hostonly='' instmods vfat nls_cp437 nls_iso8859-1 nls_ascii nls_utf8
}

install() {
    inst_multiple cat chattr mkdir mount mv rm sleep stat sync systemctl tr umount
    inst_simple /usr/lib/zoi/boot-watch
    local unit
    for unit in zoi-boot-count.service zoi-boot-watch.service; do
        inst_simple "/usr/lib/systemd/system/$unit" "$systemdsystemunitdir/$unit"
        $SYSTEMCTL -q --root "$initdir" add-wants sysinit.target "$unit"
    done
}
