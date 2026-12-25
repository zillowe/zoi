#!/bin/sh

# Checks a Linux distribution against the specifications programs and users
# rely on, section by section, each citing what it checks:
#
#   - freedesktop.org / systemd system files: os-release(5),
#     machine-id(5), hostname(5), machine-info(5), locale.conf(5),
#     vconsole.conf(5), localtime(5), systemd.unit(5), sysusers.d(5)
#   - Filesystem Hierarchy Standard 3.0, and systemd's file-hierarchy(7)
#   - UAPI Group: the Boot Loader Specification
#   - freedesktop.org desktop specifications: XDG Base Directory, Icon
#     Theme, Shared MIME-info, Desktop Entry, Autostart, D-Bus
#   - POSIX.1-2024 (IEEE Std 1003.1-2024, The Open Group Base
#     Specifications Issue 8): the utilities of each option group, the
#     shell's built-in utilities, a set of behaviour checks, the headers
#     (with --cc) and, through the C helper syscheck, the C library's
#     versions, options, limits and functions
#   - common practice on mainstream distributions (Arch, Debian, Fedora):
#     accounts, system configuration, boot files, utilities, programs that
#     can start, and file permissions
#
# It checks the running system, or an unbooted root such as the folder
# `zoi system distro build` creates (--root). With --root, nothing from the
# root is run, except the root's own compiler and the C helper it builds,
# through chroot when run as root. Links are followed inside the root.
#
# Every result is one of:
#   PASS  present, valid, or working
#   FAIL  missing or invalid where the specification requires it, or most
#         programs rely on it
#   WARN  missing where the specification recommends it, or most
#         distributions provide it
#   INFO  optional, or worth knowing
#
# Every result has an ID, such as os-release.id, that stays the same between
# versions, so a known result can be accepted with --ignore.
#
# This is not a conformance certification (The Open Group's test suites
# run thousands of behaviour tests); it checks presence, validity and a set
# of behaviours.
#
# POSIX sh, so it runs where bash is missing. It needs the core utilities,
# find, grep, sed and awk; every other tool is optional. Exit status: 1 if
# any check failed (with --strict, also on a warning), 2 on a usage error,
# 0 otherwise.
#
# `just distro-check [ARGS]` builds syscheck with clang and runs this.
# test.sh, next to this file, tests it on small made-up roots.

# Some functions are only called by name, through each_dir and trap.
# shellcheck disable=SC2329

# The version of this script (not Zoi's: the script is also used alone).
VERSION=2.0.0

set -u
# File names and values from the checked system are never expanded as
# patterns; globbing is switched on only where a pattern is meant.
set -f
unset CDPATH
IFS=' 	
'
# Tools print and sort the same way everywhere, and treat files as bytes.
LC_ALL=C
export LC_ALL

ROOT=""
NETWORK=0
SYSCHECK=""
CC_CMD=""
COLOR=1
FORMAT=text
QUIET=0
STRICT=0
DEEP=0
VERBOSE=0
PROFILE=auto
ONLY=""
SKIP=""
IGNORES=""
[ -t 1 ] && [ -z "${NO_COLOR:-}" ] || COLOR=0

# The sections in the order they run: ID, then title.
SECTIONS='os-release os-release
identity System identity files
filesystem Filesystem layout
systemd systemd
desktop freedesktop.org desktop
accounts Accounts and authentication
config System configuration
locale Locale, time and terminal
boot Boot and kernel
posix-utilities POSIX utilities
posix-behaviour POSIX behaviour
utilities Common Linux utilities
posix-interfaces POSIX system interfaces
programs Programs
security Permissions and security
runtime Runtime'

usage() {
    cat <<'EOF'
Usage: distro-check.sh [OPTIONS]

Check a Linux distribution against freedesktop.org, FHS 3.0, POSIX.1-2024
and common practice.

What to check:
  -r, --root DIR       Check the unbooted root in DIR instead of this system.
  -p, --profile NAME   What the system is for: system (a full system), image
                       (a root copied to many machines), container (no kernel,
                       init or hardware), or auto (the default: container
                       when running inside one, system otherwise).
      --section LIST   Run only these sections (comma-separated, see --list).
      --skip LIST      Leave these sections out.
      --deep           Also run the slow checks: libraries each program needs,
                       and permissions in the whole file system.
  -n, --network        Also check DNS and HTTPS (running system only).
  -s, --syscheck FILE  Run the C helper FILE for the C library checks
                       (versions, options, limits and functions) on this
                       system. By default syscheck.c is compiled with cc;
                       with --root it is compiled and run inside DIR (as
                       root, with DIR's compiler), so DIR's own C library
                       answers.
  -c, --cc COMPILER    Compile-test the POSIX headers with COMPILER (with
                       --root, against DIR's headers via --sysroot).

Results:
  -i, --ignore IDS     Accept these results (comma-separated IDs, * matches
                       anything): they are shown as INFO. ID/NAME accepts one
                       item of a list, such as posix-utilities.base/pax.
      --ignore-file F  Read such IDs from F, one per line; # starts a comment.
      --strict         Warnings fail too (exit status 1).
  -q, --quiet          Show only FAIL and WARN.
  -v, --verbose        Show every item of a long list.
  -f, --format FORMAT  text (the default), json, tap or markdown.
      --json           The same as --format json.
      --no-color       Do not color the output (also with NO_COLOR set).

  -l, --list           List the sections.
  -V, --version        Show the version.
  -h, --help           Show this help.

Exit status: 1 if any check failed, 2 on a usage error, 0 otherwise.
EOF
}

# die MESSAGE: a usage error.
die() {
    printf 'Error: %s\n' "$1" >&2
    exit 2
}

need_arg() {
    [ "$2" -ge 2 ] || die "$1 needs a value."
}

# add_ignores LIST: LIST is separated by commas or spaces.
add_ignores() {
    IGNORES="$IGNORES $(printf '%s' "$1" | tr ',\t\n' '   ')"
}

read_ignore_file() {
    if [ ! -f "$1" ] || [ ! -r "$1" ]; then
        die "cannot read the ignore file '$1'."
    fi
    while IFS= read -r line || [ -n "$line" ]; do
        add_ignores "${line%%#*}"
    done <"$1"
}

# section_list OPTION LIST: checks that every name in LIST is a section, and
# puts the names, separated by spaces, in LIST_OUT.
section_list() {
    LIST_OUT=$(printf '%s' "$2" | tr ',' ' ')
    for s in $LIST_OUT; do
        printf '%s\n' "$SECTIONS" | grep -q "^$s " ||
            die "$1: no section '$s' (see --list)."
    done
    [ -n "${LIST_OUT# }" ] || die "$1 needs a section."
}

while [ $# -gt 0 ]; do
    # --name=value is read as --name value.
    case $1 in
    --root=* | --profile=* | --section=* | --skip=* | --syscheck=* | --cc=* | \
        --ignore=* | --ignore-file=* | --format=*)
        opt=${1%%=*}
        value=${1#*=}
        shift
        set -- "$opt" "$value" "$@"
        ;;
    esac
    case $1 in
    -r | --root | -p | --profile | --section | --skip | -s | --syscheck | \
        -c | --cc | -i | --ignore | --ignore-file | -f | --format)
        need_arg "$1" $#
        case $1 in
        -r | --root)
            [ -n "$2" ] || die "$1 needs a directory."
            ROOT=$2
            ;;
        -p | --profile)
            case $2 in
            auto | system | image | container) PROFILE=$2 ;;
            *) die "no profile '$2' (auto, system, image or container)." ;;
            esac
            ;;
        --section)
            section_list "$1" "$2"
            ONLY="$ONLY $LIST_OUT"
            ;;
        --skip)
            section_list "$1" "$2"
            SKIP="$SKIP $LIST_OUT"
            ;;
        -s | --syscheck) SYSCHECK=$2 ;;
        -c | --cc) CC_CMD=$2 ;;
        -i | --ignore) add_ignores "$2" ;;
        --ignore-file) read_ignore_file "$2" ;;
        -f | --format)
            case $2 in
            text | json | tap | markdown) FORMAT=$2 ;;
            *) die "no format '$2' (text, json, tap or markdown)." ;;
            esac
            ;;
        esac
        shift
        ;;
    -n | --network) NETWORK=1 ;;
    --deep) DEEP=1 ;;
    --json) FORMAT=json ;;
    --strict) STRICT=1 ;;
    -q | --quiet) QUIET=1 ;;
    -v | --verbose) VERBOSE=1 ;;
    --no-color) COLOR=0 ;;
    -l | --list)
        printf '%s\n' "$SECTIONS" | while read -r id title; do
            printf '%-18s %s\n' "$id" "$title"
        done
        exit 0
        ;;
    -V | --version)
        echo "distro-check $VERSION"
        exit 0
        ;;
    -h | --help)
        usage
        exit 0
        ;;
    *)
        echo "Error: unknown option '$1'." >&2
        usage >&2
        exit 2
        ;;
    esac
    shift
done

if [ -n "$ROOT" ]; then
    [ -d "$ROOT" ] || die "'$ROOT' is not a directory."
    # An absolute path without a trailing slash, so "$ROOT/etc" is clean and
    # never looks like an option.
    ROOT=$(cd -- "$ROOT" 2>/dev/null && pwd -P) ||
        die "the root directory cannot be entered."
    [ "$ROOT" = / ] && ROOT=""
fi

have_awk=1
command -v awk >/dev/null 2>&1 || have_awk=0
if [ "$have_awk" = 0 ] && [ "$FORMAT" != text ]; then
    die "--format $FORMAT needs awk."
fi

# --- Temporary files --------------------------------------------------------

# T is a private directory for everything this script writes; ROOT_TMP is one
# inside the checked root, while the C helper is built there.
T=""
ROOT_TMP=""
cleanup() {
    [ -z "$ROOT_TMP" ] || rm -rf "$ROOT_TMP"
    [ -z "$T" ] || rm -rf "$T"
}
trap cleanup EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM

umask 077
if command -v mktemp >/dev/null 2>&1; then
    T=$(mktemp -d "${TMPDIR:-/tmp}/distro-check.XXXXXX") || T=""
else
    # mkdir fails if the name exists, so nobody else can have made it.
    T="${TMPDIR:-/tmp}/distro-check.$$"
    mkdir "$T" 2>/dev/null || T=""
fi
[ -n "$T" ] || die "cannot create a temporary directory in ${TMPDIR:-/tmp}."
umask 022
# One line per result: level, section, ID, message, hint and, for an
# accepted result, the level it had; separated by tabs.
RESULTS=$T/results
SECTIONS_RUN=$T/sections
: >"$RESULTS"
: >"$SECTIONS_RUN"

# --- Reporting --------------------------------------------------------------

TAB=$(printf '\t')
ESC=$(printf '\033')
NL='
'
# The first byte of the C1 control characters in UTF-8, some of which
# terminals obey, and the pattern for them.
C1=$(printf '\302')
C1_RE=$(printf '\302[\200-\237]')

if [ "$COLOR" = 1 ] && [ "$FORMAT" = text ]; then
    C_PASS="${ESC}[32m" C_FAIL="${ESC}[31m" C_WARN="${ESC}[33m"
    C_INFO="${ESC}[36m" C_HEAD="${ESC}[1m" C_DIM="${ESC}[2m" C_OFF="${ESC}[0m"
else
    C_PASS="" C_FAIL="" C_WARN="" C_INFO="" C_HEAD="" C_DIM="" C_OFF=""
fi

# clean TEXT: puts TEXT without control characters in CLEAN, so a value from
# the checked system can neither break the output nor steer the terminal.
clean() {
    CLEAN=$1
    case $CLEAN in
    *"$TAB"* | *"$NL"* | *"$ESC"* | *"$C1"* | *[[:cntrl:]]*)
        CLEAN=$(printf '%s' "$CLEAN" | tr '\t\n' '  ' |
            tr -d '\001-\037\177' | sed "s/$C1_RE//g")
        ;;
    esac
}

HEAD_PENDING=""
S_ID=""

# section ID TITLE SPEC: starts a section; SPEC names what it checks against.
section() {
    S_ID=$1
    printf '%s\t%s\t%s\n' "$1" "$2" "$3" >>"$SECTIONS_RUN"
    [ "$FORMAT" = text ] || return 0
    HEAD_PENDING="$NL$C_HEAD== $2 ==$C_OFF$NL   $3"
    [ "$QUIET" = 1 ] || print_head
}

print_head() {
    [ -z "$HEAD_PENDING" ] || printf '%s\n' "$HEAD_PENDING"
    HEAD_PENDING=""
}

# ignored ID: whether --ignore or --ignore-file accepts the result ID.
ignored() {
    for i_pattern in $IGNORES; do
        # A pattern on purpose, so * works.
        # shellcheck disable=SC2254
        case $1 in
        $i_pattern) return 0 ;;
        esac
    done
    return 1
}

# report LEVEL ID MESSAGE [HINT]: one result. ID is without the section's
# part; HINT says how to fix a FAIL or WARN.
report() {
    r_level=$1
    r_id=$S_ID.$2
    r_was=""
    clean "$3"
    r_message=$CLEAN
    clean "${4:-}"
    r_hint=$CLEAN
    case $r_level in
    FAIL | WARN)
        if ignored "$r_id"; then
            r_was=$r_level
            r_level=INFO
            r_message="Accepted $r_was: $r_message"
            r_hint=""
        fi
        ;;
    *) r_hint="" ;;
    esac
    printf '%s\t%s\t%s\t%s\t%s\t%s\n' "$r_level" "$S_ID" "$r_id" \
        "$r_message" "$r_hint" "$r_was" >>"$RESULTS"
    [ "$FORMAT" = text ] || return 0
    case $r_level in
    PASS) r_color=$C_PASS ;;
    FAIL) r_color=$C_FAIL ;;
    WARN) r_color=$C_WARN ;;
    *) r_color=$C_INFO ;;
    esac
    case $r_level in
    PASS | INFO)
        [ "$QUIET" = 1 ] ||
            printf '%s%s%s  %s\n' "$r_color" "$r_level" "$C_OFF" "$r_message"
        ;;
    *)
        print_head
        printf '%s%s%s  %s\n' "$r_color" "$r_level" "$C_OFF" "$r_message"
        printf '      %s[%s]%s%s\n' "$C_DIM" "$r_id" "${r_hint:+ $r_hint}" \
            "$C_OFF"
        ;;
    esac
}

# report_list LEVEL ID GOOD BAD ITEMS [HINT]: ITEMS, one per line, are what
# is wrong. Reports PASS with GOOD when there are none (or all are accepted
# as ID/ITEM), and otherwise LEVEL with BAD, their number and the first ones.
report_list() {
    l_level=$1 l_id=$2 l_good=$3 l_bad=$4 l_hint=${6:-}
    l_count=0
    l_text=""
    while IFS= read -r l_item; do
        [ -n "$l_item" ] || continue
        if [ -n "$IGNORES" ] && ignored "$S_ID.$l_id/$l_item"; then
            continue
        fi
        l_count=$((l_count + 1))
        if [ "$l_count" -le 8 ] || [ "$VERBOSE" = 1 ]; then
            l_text="$l_text${l_text:+, }$l_item"
        fi
    done <<EOF
$5
EOF
    if [ "$l_count" = 0 ]; then
        [ -z "$l_good" ] || report PASS "$l_id" "$l_good"
        return 0
    fi
    if [ "$l_count" -gt 8 ] && [ "$VERBOSE" = 0 ]; then
        l_text="$l_text and $((l_count - 8)) more (--verbose shows all)"
    fi
    report "$l_level" "$l_id" "$l_bad ($l_count): $l_text" "$l_hint"
}

# --- Files of the checked system --------------------------------------------

# Whether the running system is checked (not an unbooted root).
live() { [ -z "$ROOT" ]; }

# resolve_links PATH: puts PATH with every symlink in it followed in
# RESOLVED. Absolute links start again at ROOT, and .. stops there, as in a
# chroot, so nothing outside the checked root is read. Parts that do not
# exist are kept. Fails on a loop.
resolve_links() {
    v_rest=$1
    v_done=""
    v_hops=0
    while [ -n "$v_rest" ]; do
        v_part=${v_rest%%/*}
        case $v_rest in
        */*) v_rest=${v_rest#*/} ;;
        *) v_rest="" ;;
        esac
        case $v_part in
        '' | .) continue ;;
        ..)
            v_done=${v_done%/*}
            continue
            ;;
        esac
        if [ -L "$ROOT$v_done/$v_part" ]; then
            v_hops=$((v_hops + 1))
            if [ "$v_hops" -gt 40 ]; then
                RESOLVED=$v_done/$v_part
                return 1
            fi
            v_target=$(readlink "$ROOT$v_done/$v_part")
            case $v_target in
            /*) v_done="" ;;
            esac
            v_rest=$v_target/$v_rest
        else
            v_done=$v_done/$v_part
        fi
    done
    RESOLVED=${v_done:-/}
}

# resolve PATH: the same, but on the running system the kernel follows links,
# so PATH itself will do.
resolve() {
    if live; then
        RESOLVED=$1
    else
        resolve_links "$1"
    fi
}

# exists TEST PATH: `test TEST` on PATH inside the checked root.
exists() {
    resolve "$2" && test "$1" "$ROOT$RESOLVED"
}

# hidden PATH: whether this user may not look at PATH, so that it only seems
# to be missing.
hidden() {
    resolve_links "$1"
    h_path=""
    h_rest=${RESOLVED#/}
    while [ -n "$h_rest" ]; do
        if [ -d "$ROOT$h_path/" ] && [ ! -x "$ROOT$h_path/" ]; then
            return 0
        fi
        h_path=$h_path/${h_rest%%/*}
        case $h_rest in
        */*) h_rest=${h_rest#*/} ;;
        *) h_rest="" ;;
        esac
    done
    return 1
}

# gone PATH: whether PATH is really missing.
gone() {
    exists -e "$1" && return 1
    hidden "$1" && return 1
    return 0
}

# is_link PATH: whether PATH itself is a link (its directory may lead through
# others), and its path without those in LINK.
is_link() {
    resolve "${1%/*}/"
    LINK=${RESOLVED%/}/${1##*/}
    [ -L "$ROOT$LINK" ]
}

# link_target PATH: the text of the link PATH.
link_target() { is_link "$1" && readlink "$ROOT$LINK"; }

# matching DIR PATTERN...: the files in DIR whose names match a PATTERN, one
# per line.
matching() {
    resolve_links "$1"
    n_dir=$ROOT${RESOLVED%/}
    shift
    set +f
    for n_pattern in "$@"; do
        # shellcheck disable=SC2231 # a pattern on purpose
        for n_file in "$n_dir"/$n_pattern; do
            if [ -e "$n_file" ] || [ -L "$n_file" ]; then
                printf '%s\n' "${n_file#"$ROOT"}"
            fi
        done
    done
    set -f
}

# read_file PATH: prints a regular file of the checked root (nothing if it is
# missing or unreadable).
read_file() {
    if exists -f "$1"; then
        cat "$ROOT$RESOLVED" 2>/dev/null
    fi
}

# etc_file NAME: finds the configuration file /etc/NAME, or the vendor's copy
# in /usr/etc (openSUSE) or /usr/lib, and puts its path in ETC_FILE.
etc_file() {
    for e_dir in /etc /usr/etc /usr/lib; do
        if exists -e "$e_dir/$1"; then
            ETC_FILE=$e_dir/$1
            return 0
        fi
    done
    ETC_FILE=/etc/$1
    return 1
}

# meta PATH: puts PATH's mode string (such as drwxrwxrwt) and numeric owner
# in MODE and OWNER. POSIX has no portable stat(1); only
# the fixed first columns of ls are read.
meta() {
    MODE="" OWNER=""
    resolve_links "$1"
    # shellcheck disable=SC2012
    m_line=$(ls -ldn "$ROOT$RESOLVED" 2>/dev/null | sed 1q)
    [ -n "$m_line" ] || return 1
    read -r MODE _ OWNER _ <<EOF
$m_line
EOF
    # Without the mark for an ACL or a security context.
    MODE=${MODE%[.+@]}
}

# in_dirs DIR...: puts the directories that exist, resolved and without
# repeats, one per line in DIRS.
in_dirs() {
    DIRS=""
    for n_dir in "$@"; do
        resolve_links "$n_dir" || continue
        [ -d "$ROOT$RESOLVED" ] || continue
        case "$NL$DIRS$NL" in
        *"$NL$RESOLVED$NL"*) ;;
        *) DIRS="$DIRS${DIRS:+$NL}$RESOLVED" ;;
        esac
    done
}

# each_dir COMMAND [ARGS...]: runs COMMAND ARGS DIR for every DIR of DIRS.
each_dir() {
    d_list=$DIRS
    while IFS= read -r d_dir; do
        [ -n "$d_dir" ] || continue
        "$@" "$d_dir"
    done <<EOF
$d_list
EOF
}

# slug NAME: NAME (a key or a path) as a part of a result ID.
slug() { printf '%s' "$1" | tr 'A-Z_/' 'a-z--'; }

# matches STRING ERE: whether STRING matches the extended regular
# expression ERE entirely.
matches() { printf '%s\n' "$1" | grep -Eqx -- "$2"; }

# The directories commands are looked up in: on the running system PATH first
# (it may name others), then the usual ones, which a user's PATH may lack.
STD_DIRS="/usr/local/sbin /usr/local/bin /usr/sbin /usr/bin /sbin /bin"
# shellcheck disable=SC2086 # a list of names without spaces
in_dirs $STD_DIRS
BIN_DIRS=$DIRS
CMD_DIRS=$BIN_DIRS
if live; then
    CMD_DIRS=$(printf '%s' "${PATH:-}" | tr ':' '\n' | grep '^/')$NL$BIN_DIRS
fi

# has_cmd NAME: whether NAME is an executable file, and which (CMD_FILE).
has_cmd() {
    c_ifs=$IFS
    IFS=$NL
    for c_dir in $CMD_DIRS; do
        IFS=$c_ifs
        CMD_FILE=$c_dir/$1
        if live; then
            [ -f "$CMD_FILE" ] && [ -x "$CMD_FILE" ] && return 0
        elif [ -e "$ROOT$CMD_FILE" ] || [ -L "$ROOT$CMD_FILE" ]; then
            resolve_links "$CMD_FILE"
            [ -f "$ROOT$RESOLVED" ] && [ -x "$ROOT$RESOLVED" ] && return 0
        fi
    done
    IFS=$c_ifs
    CMD_FILE=""
    return 1
}

# program_gone PROGRAM: whether PROGRAM, a path or a name, cannot be found.
program_gone() {
    case $1 in
    /*) gone "$1" ;;
    *)
        has_cmd "$1" && return 1
        return 0
        ;;
    esac
}

# check_cmds LEVEL ID LABEL HINT CMD...: one line for the group, naming any
# missing commands.
check_cmds() {
    g_level=$1 g_id=$2 g_label=$3 g_hint=$4
    shift 4
    g_total=$#
    g_missing=""
    g_count=0
    for g_cmd in "$@"; do
        has_cmd "$g_cmd" && continue
        ignored "$S_ID.$g_id/$g_cmd" && continue
        g_missing="$g_missing $g_cmd"
        g_count=$((g_count + 1))
    done
    if [ -z "$g_missing" ]; then
        report PASS "$g_id" "$g_label ($g_total/$g_total)"
    else
        report "$g_level" "$g_id" \
            "$g_label ($((g_total - g_count))/$g_total), missing:$g_missing" \
            "$g_hint"
    fi
}

# check_any LEVEL ID LABEL HINT CMD...: passes if at least one command exists.
check_any() {
    a_level=$1 a_id=$2 a_label=$3 a_hint=$4
    shift 4
    for a_cmd in "$@"; do
        if has_cmd "$a_cmd"; then
            report PASS "$a_id" "$a_label ($a_cmd)"
            return 0
        fi
    done
    report "$a_level" "$a_id" "$a_label: none of $*" "$a_hint"
}

# check_path LEVEL ID TEST PATH DESCRIPTION [HINT]
check_path() {
    if exists "$3" "$4"; then
        report PASS "$2" "$5 ($4)"
    else
        report "$1" "$2" "$5 missing ($4)" "${6:-}"
    fi
}

# at_boot PATH: whether PATH, missing from an unbooted root, leads into a
# directory that is only filled or mounted at boot: /run, or /var where
# another directory links there (ostree and other read-only systems).
at_boot() {
    live && return 1
    resolve_links "$1"
    case $RESOLVED in
    /run/*) return 0 ;;
    /var/* | /sysroot/*)
        case $1 in
        /var/*) return 1 ;;
        *) return 0 ;;
        esac
        ;;
    esac
    return 1
}

# check_dirs LEVEL ID LABEL HINT DIR...
check_dirs() {
    t_level=$1 t_id=$2 t_label=$3 t_hint=$4
    shift 4
    t_missing=""
    for t_dir in "$@"; do
        exists -d "$t_dir" && continue
        at_boot "$t_dir" && continue
        ignored "$S_ID.$t_id/$t_dir" && continue
        t_missing="$t_missing $t_dir"
    done
    if [ -z "$t_missing" ]; then
        report PASS "$t_id" "$t_label ($#/$#)"
    else
        report "$t_level" "$t_id" "$t_label, missing:$t_missing" "$t_hint"
    fi
}

# --- Files of KEY=VALUE lines (the os-release(5) syntax) --------------------

# A value as a shell reads it without expansions: quoted with " (and
# backslashes before the special characters), quoted with ', or unquoted
# without any character that is special there.
KV_VALUE='("([^"\\$`]|\\.)*"|'"'[^']*'"'|[^][:space:]"'"'"'\\$`;&|<>()[]*)'

# kv_load FILE: reads FILE for kv_get.
kv_load() { KV_TEXT=$(read_file "$1"); }

# kv_get KEY: puts the value of KEY in KV, without its quotes and escapes.
# The last one counts when KEY repeats.
kv_get() {
    KV=""
    while IFS= read -r k_line || [ -n "$k_line" ]; do
        case $k_line in
        "$1="*) KV=${k_line#*=} ;;
        esac
    done <<EOF
$KV_TEXT
EOF
    case $KV in
    \"*\")
        KV=${KV#\"}
        KV=${KV%\"}
        case $KV in
        *\\*) KV=$(printf '%s\n' "$KV" | sed 's/\\\(["$`\\]\)/\1/g') ;;
        esac
        ;;
    \'*\')
        KV=${KV#\'}
        KV=${KV%\'}
        ;;
    esac
}

# kv_check FILE ID: reports lines that are not assignments and keys that
# repeat, and puts the keys, one per line, in KV_KEYS.
kv_check() {
    kv_load "$1"
    x_bad=$(printf '%s\n' "$KV_TEXT" | grep -Ev '^[[:space:]]*([#;].*)?$' |
        grep -Ev "^[A-Za-z_][A-Za-z0-9_]*=${KV_VALUE}[[:space:]]*\$")
    report_list FAIL "$2-syntax" "$1: every line is a KEY=VALUE assignment" \
        "$1: lines that are not valid assignments" "$x_bad" \
        "Quote values with spaces or special characters, and escape \" \$ \` and backslash."
    KV_KEYS=$(printf '%s\n' "$KV_TEXT" |
        sed -n 's/^\([A-Za-z_][A-Za-z0-9_]*\)=.*/\1/p')
    x_repeated=$(printf '%s\n' "$KV_KEYS" | sort | uniq -d)
    report_list "${3:-WARN}" "$2-repeated" "" "$1: keys set more than once" \
        "$x_repeated" "Keep one line for each key; the last one counts."
}

# unknown_keys ERE: the keys of KV_KEYS that do not match ERE.
unknown_keys() {
    printf '%s\n' "$KV_KEYS" | grep -Evx -- "$1" | grep .
}

# --- What is checked --------------------------------------------------------

# in_container: whether this script runs inside a container.
in_container() {
    [ -e /run/.containerenv ] || [ -e /.dockerenv ] ||
        [ -e /run/systemd/container ] || [ -n "${container:-}" ] && return 0
    [ -r /proc/1/environ ] || return 1
    tr '\0' '\n' </proc/1/environ | grep -q '^container=.'
}

if [ "$PROFILE" = auto ]; then
    PROFILE=system
    if live && in_container; then
        PROFILE=container
    fi
fi

# The level of a result that depends on the profile: L_REQ for what a
# specification requires or most programs need, L_BOOT for what a system
# needs to start, L_SYS for what most full systems have, and L_COPY for
# what must not be copied to several machines.
L_REQ=FAIL L_BOOT=FAIL L_SYS=WARN L_COPY=INFO
case $PROFILE in
image) L_COPY=WARN ;;
container) L_REQ=WARN L_BOOT=INFO L_SYS=INFO L_COPY=WARN ;;
esac

# The init system: what /sbin/init is, or what runs.
resolve_links /sbin/init
INIT=$RESOLVED
exists -e /sbin/init || INIT=""
HAS_SYSTEMD=0
case $INIT in
*systemd*) HAS_SYSTEMD=1 ;;
esac
if live && [ -d /run/systemd/system ]; then
    HAS_SYSTEMD=1
fi

# elf_machine FILE: puts the architecture of the ELF file FILE (a path on
# this machine) in ARCH, by its header (elf(5)).
elf_machine() {
    # shellcheck disable=SC2046 # one word for each byte
    set -- $(od -A n -t x1 -N 20 "$1" 2>/dev/null)
    ARCH=""
    [ $# = 20 ] && [ "$1$2$3$4" = 7f454c46 ] || return 1
    z_class=$5
    if [ "$6" = 02 ]; then
        z_machine=${19}${20}
    else
        z_machine=${20}${19}
    fi
    case $z_machine:$z_class in
    003e:02) ARCH=x86_64 ;;
    0003:*) ARCH=i386 ;;
    00b7:*) ARCH=aarch64 ;;
    0028:*) ARCH=arm ;;
    00f3:02) ARCH=riscv64 ;;
    0015:*) if [ "$6" = 01 ]; then ARCH=ppc64le; else ARCH=ppc64; fi ;;
    0016:02) ARCH=s390x ;;
    0102:02) ARCH=loongarch64 ;;
    *) ARCH="ELF machine 0x$z_machine" ;;
    esac
}

# The architecture is the checked system's, read from its own shell (the
# host's says nothing about a --root).
ARCH=""
ARCH_FILE=""
for f in /bin/sh /usr/bin/env /bin/ls /bin/busybox /sbin/init; do
    if exists -f "$f" && elf_machine "$ROOT$RESOLVED"; then
        ARCH_FILE=$RESOLVED
        break
    fi
done

# Whether file owners mean anything: a root unpacked by a normal user has
# every file owned by that user, and a user namespace may map nobody.
OWNERS=1
if meta /etc && [ "$OWNER" != 0 ] && meta /usr && [ "$OWNER" != 0 ]; then
    OWNERS=0
fi

# A full desktop, which needs more than a server: it has a session to log
# in to.
HAS_DESKTOP=0
if [ -n "$(matching /usr/share/wayland-sessions '*.desktop')" ] ||
    [ -n "$(matching /usr/share/xsessions '*.desktop')" ]; then
    HAS_DESKTOP=1
fi

if live; then
    TARGET="this system ($(uname -sr))"
else
    TARGET=$ROOT
fi

# --- os-release(5) ----------------------------------------------------------

# id_check KEY FAMILY: checks KEY's characters. FAMILY is id (lowercase
# only) or version (capitals and ~^+ are allowed, lowercase recommended).
id_check() {
    kv_get "$1"
    [ -n "$KV" ] || return 0
    y_id=$(slug "$1")
    if matches "$KV" '[a-z0-9._-]+'; then
        report PASS "$y_id" "$1=$KV is valid"
    elif [ "$2" = version ] && matches "$KV" '[A-Za-z0-9._~^+-]+'; then
        case $KV in
        *[A-Z]*) report INFO "$y_id" "$1=$KV has capitals; os-release(5) recommends lowercase" ;;
        *) report PASS "$y_id" "$1=$KV is valid" ;;
        esac
    else
        report FAIL "$y_id" "$1=$KV has characters os-release(5) does not allow" \
            "Use only a-z, 0-9, \".\", \"_\" and \"-\"."
    fi
}

check_os_release() {
    section os-release "os-release" "freedesktop.org os-release(5)"

    if exists -f /etc/os-release; then
        file=/etc/os-release
    elif exists -f /usr/lib/os-release; then
        file=/usr/lib/os-release
    else
        report FAIL file "No os-release (/etc/os-release or /usr/lib/os-release)" \
            "Write /usr/lib/os-release and link /etc/os-release to ../usr/lib/os-release."
        return 0
    fi
    report PASS file "os-release found ($file)"
    if exists -f /usr/lib/os-release; then
        report PASS vendor-file "/usr/lib/os-release exists (the vendor copy)"
    else
        report WARN vendor-file "/usr/lib/os-release missing; os-release(5) puts the vendor's file there" \
            "Move the file to /usr/lib and link /etc/os-release to it."
    fi
    if is_link /etc/os-release; then
        target=$(link_target /etc/os-release)
        case $target in
        /*) report WARN link "/etc/os-release is an absolute link ($target); os-release(5) wants a relative one, which also works in a chroot" \
            "ln -sf ../usr/lib/os-release /etc/os-release" ;;
        *) report PASS link "/etc/os-release links to $target" ;;
        esac
    elif exists -f /etc/os-release && exists -f /usr/lib/os-release; then
        report WARN link "/etc/os-release is a copy; os-release(5) recommends a relative symlink to ../usr/lib/os-release" \
            "ln -sf ../usr/lib/os-release /etc/os-release"
    fi

    kv_check "$file" file FAIL
    known="NAME|ID|ID_LIKE|PRETTY_NAME|FANCY_NAME|CPE_NAME|VARIANT|VARIANT_ID"
    known="$known|VERSION|VERSION_ID|VERSION_CODENAME|BUILD_ID|IMAGE_ID"
    known="$known|IMAGE_VERSION|RELEASE_TYPE|HOME_URL|DOCUMENTATION_URL"
    known="$known|SUPPORT_URL|BUG_REPORT_URL|PRIVACY_POLICY_URL|SUPPORT_END"
    known="$known|LOGO|ANSI_COLOR|ANSI_COLOR_REVERSE|VENDOR_NAME|VENDOR_URL"
    known="$known|EXPERIMENT|EXPERIMENT_URL|DEFAULT_HOSTNAME|ARCHITECTURE"
    known="$known|SYSEXT_LEVEL|CONFEXT_LEVEL|SYSEXT_SCOPE|CONFEXT_SCOPE"
    known="$known|PORTABLE_PREFIXES"
    report_list INFO unknown-keys "" \
        "Keys os-release(5) does not define (allowed, for vendor use)" \
        "$(unknown_keys "$known")"

    for key in NAME PRETTY_NAME; do
        kv_get "$key"
        id=$(slug "$key")
        if [ -n "$KV" ]; then
            report PASS "$id" "$key=\"$KV\""
        else
            report WARN "$id" "$key is not set (programs fall back to \"Linux\")" \
                "Set $key in $file."
        fi
    done

    kv_get ID
    if [ -z "$KV" ]; then
        report WARN id "ID is not set (programs fall back to \"linux\")" \
            "Set ID to the distribution's name in lowercase."
    else
        id_check ID id
    fi
    if [ "$KV" = nixos ] || [ "$KV" = guix ]; then
        report INFO store "$KV keeps programs in its own store and does not follow the FHS; --skip filesystem leaves that section out"
    fi
    for key in VARIANT_ID IMAGE_ID RELEASE_TYPE SYSEXT_LEVEL CONFEXT_LEVEL; do
        id_check "$key" id
    done
    for key in VERSION_ID VERSION_CODENAME IMAGE_VERSION; do
        id_check "$key" version
    done

    kv_get ID_LIKE
    if [ -n "$KV" ]; then
        if matches "$KV" '[a-z0-9._-]+( +[a-z0-9._-]+)*'; then
            report PASS id-like "ID_LIKE=\"$KV\" is a valid list of IDs"
        else
            report FAIL id-like "ID_LIKE=\"$KV\" is not a space-separated list of IDs" \
                "List other distributions' ID values, separated by spaces."
        fi
    fi
    kv_get VERSION_ID
    release=$KV
    for key in BUILD_ID IMAGE_VERSION; do
        kv_get "$key"
        release=$release$KV
    done
    if [ -n "$release" ]; then
        report PASS release "VERSION_ID, BUILD_ID or IMAGE_VERSION identifies the release"
    else
        # Each of them is optional.
        report INFO release "None of VERSION_ID, BUILD_ID and IMAGE_VERSION is set (usual for a rolling release)"
    fi

    for key in HOME_URL DOCUMENTATION_URL SUPPORT_URL BUG_REPORT_URL \
        PRIVACY_POLICY_URL VENDOR_URL EXPERIMENT_URL; do
        kv_get "$key"
        id=$(slug "$key")
        if [ -z "$KV" ]; then
            case $key in
            HOME_URL) report WARN "$id" "HOME_URL is not set" \
                "Set it to the distribution's home page." ;;
            BUG_REPORT_URL) report INFO "$id" "BUG_REPORT_URL is not set" ;;
            esac
        elif matches "$KV" '(https?|mailto|tel):[^[:space:]]+'; then
            report PASS "$id" "$key is a valid URL"
        else
            report FAIL "$id" "$key=\"$KV\" is not a single http(s), mailto or tel URL" \
                "Give one full URL."
        fi
    done

    kv_get CPE_NAME
    if [ -n "$KV" ]; then
        if matches "$KV" 'cpe:/[aho]?(:[^[:space:]:]*){0,6}'; then
            report PASS cpe-name "CPE_NAME is a CPE name in URI binding"
        elif matches "$KV" 'cpe:2\.3:[aho*-](:[^[:space:]]+)+'; then
            report INFO cpe-name "CPE_NAME is a CPE 2.3 formatted string; os-release(5) names the URI binding (cpe:/o:...)"
        else
            report FAIL cpe-name "CPE_NAME=\"$KV\" is not a CPE name" \
                "Use the form cpe:/o:VENDOR:PRODUCT:VERSION."
        fi
    fi
    kv_get SUPPORT_END
    if [ -n "$KV" ]; then
        if ! matches "$KV" '[0-9]{4}-(0[1-9]|1[0-2])-(0[1-9]|[12][0-9]|3[01])'; then
            report FAIL support-end "SUPPORT_END=\"$KV\" is not a date (YYYY-MM-DD)" \
                "Write the first day without support as YYYY-MM-DD."
        elif [ "$(date +%Y%m%d)" -ge "$(printf '%s' "$KV" | tr -d -)" ]; then
            report WARN support-end "SUPPORT_END=$KV has passed: this release gets no more updates" \
                "Upgrade to a supported release."
        else
            report PASS support-end "SUPPORT_END=$KV is a date"
        fi
    fi
    for key in ANSI_COLOR ANSI_COLOR_REVERSE; do
        kv_get "$key"
        [ -n "$KV" ] || continue
        id=$(slug "$key")
        if matches "$KV" '[0-9]*([;:][0-9]*)*'; then
            report PASS "$id" "$key=\"$KV\" is an SGR sequence"
        else
            report FAIL "$id" "$key=\"$KV\" is not an SGR sequence (digits and ;)" \
                "Give only what goes between ESC[ and m, such as 1;34."
        fi
    done
    kv_get DEFAULT_HOSTNAME
    if [ -n "$KV" ]; then
        if [ "${#KV}" -le 64 ] && matches "$KV" "$HOST_TEMPLATE"; then
            report PASS default-hostname "DEFAULT_HOSTNAME=$KV is a valid host name"
        else
            report FAIL default-hostname "DEFAULT_HOSTNAME=\"$KV\" is not a valid host name" \
                "Use lowercase letters, digits and -, at most 64 characters."
        fi
    fi

    kv_get LOGO
    case $KV in
    '') report INFO logo "LOGO is not set" ;;
    *[!A-Za-z0-9._+-]*)
        report WARN logo "LOGO=\"$KV\" does not look like an icon name" \
            "Give the icon's name without a directory or suffix."
        ;;
    *)
        in_dirs /usr/share/icons /usr/share/pixmaps
        found=$(each_dir find_logo "$KV" | sed 1q)
        if [ -n "$found" ]; then
            report PASS logo "LOGO=$KV is an installed icon (${found#"$ROOT"})"
        elif [ "$HAS_DESKTOP" = 1 ]; then
            report WARN logo "LOGO=$KV names no icon in /usr/share/icons or /usr/share/pixmaps" \
                "Install the icon in the hicolor theme."
        else
            report INFO logo "LOGO=$KV is not installed (only desktops show it)"
        fi
        ;;
    esac
}

find_logo() {
    find "$ROOT$2" \( -name "$1.svg" -o -name "$1.png" -o -name "$1.xpm" \) \
        -print 2>/dev/null
}

# --- System identity files --------------------------------------------------

# A host name in lowercase, any host name, and one that may have the
# wildcards systemd fills in from the machine ID.
label='[a-z0-9]([a-z0-9-]*[a-z0-9])?'
HOST_LOWER="$label(\\.$label)*"
label='[A-Za-z0-9]([A-Za-z0-9-]*[A-Za-z0-9])?'
HOST_ANY="$label(\\.$label)*"
label='[a-z0-9?$]([a-z0-9?$-]*[a-z0-9?$])?'
HOST_TEMPLATE="$label(\\.$label)*"

# locale_available NAME: whether the C library of the checked system has the
# locale NAME.
locale_available() {
    case $1 in C | POSIX) return 0 ;; esac
    # The C library compares code sets in lowercase without punctuation.
    y_base=${1%%[.@]*}
    y_codeset=""
    y_modifier=""
    case $1 in *.*)
        y_codeset=${1#*.}
        y_codeset=$(printf '%s' "${y_codeset%%@*}" |
            tr '[:upper:]' '[:lower:]' | tr -cd '[:lower:][:digit:]')
        ;;
    esac
    case $1 in *@*) y_modifier=@${1#*@} ;; esac
    y_norm=$y_base${y_codeset:+.$y_codeset}$y_modifier
    for y_name in "$1" "$y_norm"; do
        exists -d "/usr/lib/locale/$y_name" && return 0
        exists -d "/usr/share/locale/$y_name/LC_CTYPE" && return 0
    done
    if is_musl; then
        # musl takes any name; its only code set is UTF-8.
        case $y_codeset in '' | utf8) return 0 ;; *) return 1 ;; esac
    fi
    if exists -f /usr/lib/locale/locale-archive &&
        grep -Fq -- "$y_norm" "$ROOT$RESOLVED" 2>/dev/null; then
        return 0
    fi
    if live && has_cmd locale; then
        "$CMD_FILE" -a 2>/dev/null | grep -Fqx -e "$1" -e "$y_norm"
        return
    fi
    return 1
}

is_musl() {
    [ -z "${MUSL:-}" ] || return "$MUSL"
    MUSL=1
    [ -z "$(matching /lib 'ld-musl-*.so.1')" ] || MUSL=0
    return "$MUSL"
}

check_machine_id() {
    if ! exists -f /etc/machine-id; then
        if ! live; then
            report INFO machine-id "/etc/machine-id missing: systemd creates it at first boot"
        elif [ "$HAS_SYSTEMD" = 1 ]; then
            report FAIL machine-id "/etc/machine-id missing" "Run systemd-machine-id-setup."
        elif exists -s /var/lib/dbus/machine-id; then
            report INFO machine-id "No /etc/machine-id, but D-Bus has its own (/var/lib/dbus/machine-id)"
        elif has_cmd dbus-daemon; then
            report WARN machine-id "No machine ID, which D-Bus needs (/etc/machine-id)" \
                "Run dbus-uuidgen --ensure=/etc/machine-id."
        else
            report INFO machine-id "/etc/machine-id missing (systemd and D-Bus use it)"
        fi
        return 0
    fi
    if [ ! -r "$ROOT$RESOLVED" ]; then
        report WARN machine-id "/etc/machine-id is not readable by every user" \
            "chmod 444 /etc/machine-id"
        return 0
    fi
    MID=$(read_file /etc/machine-id)
    if [ -z "$MID" ]; then
        if live && [ "$PROFILE" != container ]; then
            report FAIL machine-id "/etc/machine-id is empty on a running system" \
                "Run systemd-machine-id-setup."
        else
            report INFO machine-id "/etc/machine-id is empty: it is set at boot (right for images)"
        fi
    elif [ "$MID" = uninitialized ]; then
        if live; then
            report WARN machine-id "/etc/machine-id still says \"uninitialized\" (first boot did not finish)" \
                "See why first-boot-complete.target was not reached."
        else
            report INFO machine-id "/etc/machine-id is \"uninitialized\": systemd runs first-boot setup"
        fi
    elif [ "$MID" = 00000000000000000000000000000000 ]; then
        report FAIL machine-id "/etc/machine-id is all zeros, which machine-id(5) forbids" \
            "Empty the file, then run systemd-machine-id-setup."
    elif matches "$MID" '[0-9a-f]{32}'; then
        report PASS machine-id "/etc/machine-id is 32 lowercase hexadecimal characters"
        if ! live; then
            report "$L_COPY" machine-id-copied "The root carries a fixed machine ID; every copy of an image built from it shares it" \
                "Empty /etc/machine-id before making the image."
        fi
    else
        report FAIL machine-id "/etc/machine-id is not 32 lowercase hexadecimal characters" \
            "Empty the file, then run systemd-machine-id-setup."
    fi
}

check_hostname() {
    if ! exists -f /etc/hostname; then
        if live; then
            report "$L_SYS" hostname "/etc/hostname missing (the host name is DEFAULT_HOSTNAME or \"localhost\")" \
                "Run hostnamectl hostname NAME, or write the name to /etc/hostname."
        else
            report INFO hostname "/etc/hostname missing (usually set by the installer)"
        fi
        return 0
    fi
    HN=$(read_file /etc/hostname | sed '/^[[:space:]]*#/d; /^[[:space:]]*$/d' | sed 1q)
    if [ -z "$HN" ]; then
        if live; then
            report "$L_SYS" hostname "/etc/hostname is empty" "Write the host name to it."
        else
            report INFO hostname "/etc/hostname is empty (usually set by the installer)"
        fi
    elif [ "${#HN}" -gt 64 ]; then
        report FAIL hostname "/etc/hostname is longer than 64 characters" "Shorten it."
    elif matches "$HN" "$HOST_LOWER"; then
        report PASS hostname "/etc/hostname \"$HN\" is a valid host name"
    elif matches "$HN" "$HOST_ANY"; then
        report WARN hostname "/etc/hostname \"$HN\" has capitals; hostname(5) recommends lowercase" \
            "Use lowercase letters."
    elif matches "$HN" "$HOST_TEMPLATE"; then
        report PASS hostname "/etc/hostname \"$HN\" is a pattern systemd completes from the machine ID"
    else
        report FAIL hostname "/etc/hostname \"$HN\" is not a valid host name (hostname(5))" \
            "Use letters, digits and -, with dots between labels."
    fi
}

check_machine_info() {
    if ! exists -f /etc/machine-info; then
        report INFO machine-info "/etc/machine-info missing (optional)"
        return 0
    fi
    kv_check /etc/machine-info machine-info
    # Programs must ignore the others, so they are not wrong.
    report_list INFO machine-info-keys "/etc/machine-info uses only machine-info(5) keys" \
        "/etc/machine-info has keys machine-info(5) does not define" \
        "$(unknown_keys 'PRETTY_HOSTNAME|ICON_NAME|CHASSIS|DEPLOYMENT|LOCATION|TAGS|HARDWARE_(VENDOR|MODEL|SKU|VERSION)')"
    kv_get CHASSIS
    case $KV in
    '' | desktop | laptop | convertible | server | tablet | handset | watch | \
        embedded | vm | container) ;;
    *) report WARN chassis "CHASSIS=$KV is not a type machine-info(5) defines" \
        "Use desktop, laptop, convertible, server, tablet, handset, watch, embedded, vm or container." ;;
    esac
}

check_locale_conf() {
    if exists -f /etc/locale.conf; then
        file=/etc/locale.conf
    elif exists -f /etc/default/locale; then
        file=/etc/default/locale
    elif exists -f /etc/sysconfig/i18n; then
        file=/etc/sysconfig/i18n
    else
        report "$L_SYS" locale-conf "/etc/locale.conf missing (the system locale is C)" \
            "Write LANG=C.UTF-8, or another locale, to /etc/locale.conf."
        return 0
    fi
    kv_check "$file" locale-conf
    known='LANG|LANGUAGE|LC_(CTYPE|NUMERIC|TIME|COLLATE|MONETARY|MESSAGES|PAPER|NAME|ADDRESS|TELEPHONE|MEASUREMENT|IDENTIFICATION)'
    if [ "$file" = /etc/locale.conf ]; then
        if printf '%s\n' "$KV_KEYS" | grep -qx LC_ALL; then
            report FAIL locale-conf-lc-all "/etc/locale.conf sets LC_ALL, which locale.conf(5) forbids" \
                "Set LANG, and LC_ variables for the exceptions."
        fi
        report_list WARN locale-conf-keys "/etc/locale.conf uses only locale.conf(5) keys" \
            "/etc/locale.conf has unknown keys" "$(unknown_keys "$known|LC_ALL")" \
            "Remove them; systemd ignores them."
    fi
    kv_get LANG
    if [ -z "$KV" ]; then
        report WARN lang "$file does not set LANG" "Set LANG, for example to C.UTF-8."
    fi
    bad=""
    good=""
    for key in $KV_KEYS; do
        case $key in LANG | LC_*) ;; *) continue ;; esac
        kv_get "$key"
        [ -n "$KV" ] || continue
        if locale_available "$KV"; then
            [ "$key" != LANG ] || good=$KV
        else
            bad="$bad$key=$KV$NL"
        fi
    done
    report_list WARN locale-available "The locales in $file are available${good:+ (LANG=$good)}" \
        "$file names locales that are not generated" "$bad" \
        "Generate them with locale-gen or localedef, or install the language pack."
}

# kbd_file NAME SUFFIX DIR...: whether a keymap or font called NAME (with or
# without its suffix) is in one of the DIRs.
kbd_file() {
    k_name=$1 k_suffix=$2
    shift 2
    in_dirs "$@"
    KBD_DIRS=$DIRS
    [ -n "$(each_dir find_kbd "$k_name" "$k_suffix" | sed 1q)" ]
}

find_kbd() {
    find "$ROOT$3" \( -name "$1" -o -name "$1.gz" -o -name "$1.$2" -o \
        -name "$1.$2.*" \) ! -type d -print 2>/dev/null
}

check_vconsole() {
    if ! exists -f /etc/vconsole.conf; then
        report INFO vconsole "/etc/vconsole.conf missing (the default is the us keymap)"
        return 0
    fi
    kv_check /etc/vconsole.conf vconsole
    # localed also keeps the X11 layout here.
    report_list WARN vconsole-keys "/etc/vconsole.conf uses only vconsole.conf(5) keys" \
        "/etc/vconsole.conf has unknown keys" \
        "$(unknown_keys 'KEYMAP|KEYMAP_TOGGLE|FONT|FONT_MAP|FONT_UNIMAP|FONT_SCALE|XKB(LAYOUT|MODEL|VARIANT|OPTIONS)')" \
        "Remove them; systemd ignores them."
    for key in KEYMAP KEYMAP_TOGGLE FONT; do
        kv_get "$key"
        id=$(slug "$key")
        case $KV in
        '' | @kernel) continue ;;
        /*)
            if gone "$KV"; then
                report WARN "$id" "$key=$KV does not exist" "Install it, or name another."
            else
                report PASS "$id" "$key=$KV exists"
            fi
            continue
            ;;
        *[!A-Za-z0-9._+-]*)
            report WARN "$id" "$key=\"$KV\" is not a file name" "Give the name of a file."
            continue
            ;;
        esac
        # The directories of systemd (kbd-util.h), and kbd's own.
        if [ "$key" = FONT ]; then
            kbd_file "$KV" psf /usr/share/consolefonts \
                /usr/share/kbd/consolefonts /usr/lib/kbd/consolefonts ||
                kbd_file "$KV" psfu /usr/share/consolefonts \
                    /usr/share/kbd/consolefonts /usr/lib/kbd/consolefonts
        else
            kbd_file "$KV" map /usr/share/keymaps /usr/share/kbd/keymaps \
                /usr/lib/kbd/keymaps /etc/kbd/keymaps
        fi
        status=$?
        if [ "$status" = 0 ]; then
            report PASS "$id" "$key=$KV is installed"
        elif [ -z "$KBD_DIRS" ]; then
            report "$L_SYS" "$id" "$key=$KV is set, but no console keymaps or fonts are installed" \
                "Install kbd (or console-data)."
        else
            report WARN "$id" "$key=$KV is not in $(printf '%s' "$KBD_DIRS" | tr '\n' ' ')" \
                "See localectl list-keymaps, or install the missing file."
        fi
    done
}

check_localtime() {
    if is_link /etc/localtime; then
        LT=$(link_target /etc/localtime)
        case $LT in
        */zoneinfo/*)
            if exists -f /etc/localtime; then
                report PASS localtime "/etc/localtime links to $LT"
            elif exists -d /usr/share/zoneinfo; then
                report FAIL localtime "/etc/localtime links to $LT, which does not exist" \
                    "ln -sf ../usr/share/zoneinfo/ZONE /etc/localtime"
            else
                report WARN localtime "/etc/localtime links to $LT, but no time zones are installed" \
                    "Install tzdata."
            fi
            ;;
        *) report WARN localtime "/etc/localtime links outside /usr/share/zoneinfo ($LT); localtime(5) expects a link into it" \
            "ln -sf ../usr/share/zoneinfo/ZONE /etc/localtime" ;;
        esac
    elif exists -f /etc/localtime; then
        report "$L_SYS" localtime "/etc/localtime is a copy; localtime(5) expects a symlink so the zone name can be read" \
            "ln -sf ../usr/share/zoneinfo/ZONE /etc/localtime"
    else
        report INFO localtime "/etc/localtime missing (the time zone is UTC)"
    fi
}

check_identity() {
    section identity "System identity files" \
        "machine-id(5), hostname(5), machine-info(5), locale.conf(5), vconsole.conf(5), localtime(5)"
    check_machine_id
    check_hostname
    check_machine_info
    check_locale_conf
    check_vconsole
    check_localtime
}

# --- FHS 3.0 ----------------------------------------------------------------

# sticky DIR: checks that DIR is a world-writable, sticky directory.
sticky() {
    meta "$1" || return 0
    id=$(slug "${1#/}")
    case $MODE in
    drwxrwxrw[tT]) report PASS "$id" "$1 is world-writable and sticky ($MODE)" ;;
    *)
        if live; then
            level=FAIL
        else
            # Something may be mounted over it at boot.
            level=WARN
        fi
        report "$level" "$id" "$1 is not world-writable and sticky ($MODE; expected drwxrwxrwt)" \
            "chmod 1777 $1"
        ;;
    esac
}

# subdirs DIR: the directories in DIR, one per line.
subdirs() {
    set +f
    for u_dir in "$ROOT$1"/*/; do
        u_dir=${u_dir%/}
        if [ -d "$u_dir" ] && [ ! -L "$u_dir" ]; then
            printf '%s\n' "${u_dir#"$ROOT"}"
        fi
    done
    set -f
}

check_loader() {
    if [ -z "$ARCH_FILE" ]; then
        report INFO loader "The dynamic loader is not checked: found no program to read the architecture from"
        return 0
    fi
    # The names compilers write into programs (the psABI documents and musl).
    case $ARCH in
    x86_64) loaders="/lib64/ld-linux-x86-64.so.2 /lib/ld-musl-x86_64.so.1" ;;
    i386) loaders="/lib/ld-linux.so.2 /lib/ld-musl-i386.so.1" ;;
    aarch64) loaders="/lib/ld-linux-aarch64.so.1 /lib/ld-musl-aarch64.so.1" ;;
    arm) loaders="/lib/ld-linux-armhf.so.3 /lib/ld-linux.so.3 /lib/ld-musl-armhf.so.1 /lib/ld-musl-arm.so.1" ;;
    riscv64) loaders="/lib/ld-linux-riscv64-lp64d.so.1 /lib/ld-linux-riscv64-lp64.so.1 /lib/ld-musl-riscv64.so.1" ;;
    ppc64le) loaders="/lib64/ld64.so.2 /lib/ld-musl-powerpc64le.so.1" ;;
    ppc64) loaders="/lib64/ld64.so.1 /lib64/ld64.so.2 /lib/ld-musl-powerpc64.so.1" ;;
    s390x) loaders="/lib/ld64.so.1 /lib/ld-musl-s390x.so.1" ;;
    loongarch64) loaders="/lib64/ld-linux-loongarch-lp64d.so.1 /lib/ld-musl-loongarch64.so.1" ;;
    *) loaders="" ;;
    esac
    # The loader the program itself asks for is near its start.
    wanted=$(dd if="$ROOT$ARCH_FILE" bs=4096 count=1 2>/dev/null |
        tr -c '!-~' '\n' | grep '^/.*/ld[^/]*\.so' | sed 1q)
    found=""
    for l in $wanted $loaders; do
        if exists -e "$l"; then
            found=$l
            break
        fi
    done
    if [ -n "$found" ]; then
        report PASS loader "Dynamic loader for $ARCH at its ABI path ($found)"
    elif [ -z "$wanted" ]; then
        report INFO loader "No dynamic loader ($ARCH_FILE is statically linked)"
    else
        report FAIL loader "Dynamic loader missing ($wanted, which $ARCH_FILE needs)" \
            "Install the C library, or add the link to the loader."
    fi
}

check_filesystem() {
    section filesystem "Filesystem layout" \
        "Filesystem Hierarchy Standard 3.0"

    check_dirs "$L_REQ" root "Required in / (FHS 3.2)" \
        "Create the directories (links to directories are fine too)." \
        /bin /boot /dev /etc /lib /media /mnt /opt /run /sbin /srv /tmp /usr /var
    check_dirs WARN root-optional "Optional in / (FHS 3.3)" \
        "Create them, unless home directories are elsewhere." /home /root
    check_dirs "$L_REQ" kernel-mounts "Mount points of the kernel's file systems (common practice; /proc is FHS 6.1.5, /sys 6.1.7)" \
        "Create the empty directories." /proc /sys
    check_dirs "$L_REQ" etc "Required in /etc (FHS 3.7.2)" \
        "mkdir /etc/opt" /etc/opt
    check_dirs INFO etc-optional "Optional in /etc (FHS 3.7.3)" "" \
        /etc/X11 /etc/sgml /etc/xml
    check_dirs "$L_REQ" usr "Required in /usr (FHS 4.2)" \
        "Create the directories (links to directories are fine too)." \
        /usr/bin /usr/lib /usr/local /usr/sbin /usr/share
    if has_cmd cc || has_cmd gcc || has_cmd clang; then
        check_dirs WARN usr-include "Header files, for the installed C compiler (FHS 4.5)" \
            "Install the C library's development files." /usr/include
    else
        check_dirs INFO usr-include "Header files, for C development (FHS 4.5)" "" \
            /usr/include
    fi
    check_dirs INFO usr-optional "Optional in /usr (FHS 4.3)" "" \
        /usr/games /usr/libexec /usr/src
    if is_link /usr/local && ! exists -d /usr/local && at_boot /usr/local; then
        report INFO usr-local "/usr/local links to $(link_target /usr/local), filled at boot"
    else
        check_dirs WARN usr-local "Required in /usr/local (FHS 4.9.2)" \
            "Create the empty directories." \
            /usr/local/bin /usr/local/etc /usr/local/games /usr/local/include \
            /usr/local/lib /usr/local/sbin /usr/local/share /usr/local/src
        if exists -d /usr/local/man; then
            report PASS usr-local-man "Required in /usr/local: man (FHS 4.9.2)"
        elif exists -d /usr/local/share/man; then
            report INFO usr-local-man "No /usr/local/man, but /usr/local/share/man; FHS 4.9.2 requires the first and calls it deprecated (note 34)"
        else
            report WARN usr-local-man "No /usr/local/man (FHS 4.9.2) and no /usr/local/share/man" \
                "mkdir -p /usr/local/share/man && ln -s share/man /usr/local/man"
        fi
    fi
    check_dirs "$L_REQ" usr-share "Required in /usr/share (FHS 4.11.2)" \
        "Create the directories." /usr/share/man /usr/share/misc
    check_dirs INFO usr-share-optional "Optional in /usr/share (FHS 4.11.3)" "" \
        /usr/share/dict /usr/share/doc /usr/share/info /usr/share/locale \
        /usr/share/terminfo /usr/share/zoneinfo
    check_dirs "$L_REQ" var "Required in /var (FHS 5.2)" \
        "Create the directories (links to directories are fine too)." \
        /var/cache /var/lib /var/local /var/lock /var/log /var/opt /var/run \
        /var/spool /var/tmp
    check_dirs WARN var-lib "Required in /var/lib (FHS 5.8.2)" \
        "mkdir /var/lib/misc" /var/lib/misc
    check_dirs INFO var-optional "Optional in /var (FHS 5.3)" "" \
        /var/games /var/mail /var/crash
    if [ -L "$ROOT/var" ]; then
        resolve_links /var
        if [ "$RESOLVED" = /usr ]; then
            report FAIL var-link "/var links to /usr, which FHS 5.1 forbids" \
                "Link /var to /usr/var instead."
        fi
    fi

    # Directories in the command directories: FHS 3.4.2, 3.16.2, 4.4.2 and
    # 4.10.2 allow none.
    report_list WARN bin-subdirectories "No directories in /bin, /sbin, /usr/bin and /usr/sbin (FHS 3.4.2, 3.16.2, 4.4.2, 4.10.2)" \
        "Directories where FHS 3.4.2, 3.16.2, 4.4.2 and 4.10.2 allow only commands" \
        "$(in_dirs /bin /sbin /usr/bin /usr/sbin && each_dir subdirs)" \
        "Move them to /usr/lib or /usr/libexec."

    resolve_links /usr/sbin/sendmail
    case $RESOLVED in
    # Not a mail server, only a command that hands mail to one.
    */busybox) ;;
    *) if exists -x /usr/sbin/sendmail && ! exists -e /usr/lib/sendmail; then
        report WARN sendmail "/usr/lib/sendmail does not link to the installed sendmail (FHS 4.6.2)" \
            "ln -s ../sbin/sendmail /usr/lib/sendmail"
    fi ;;
    esac

    sticky /tmp
    sticky /var/tmp
    if meta /root; then
        case $MODE in
        d??????---) report PASS root-home "/root is private ($MODE)" ;;
        *) report WARN root-home "/root is open to other users ($MODE)" "chmod 700 /root" ;;
        esac
    fi
    # file-hierarchy(7) defines /var/run as a link; FHS only allows it.
    for pair in /var/run:/run /var/lock:/run/lock; do
        from=${pair%%:*} to=${pair#*:}
        id=$(slug "${from#/}")
        if is_link "$from"; then
            report PASS "$id" "$from links to $(link_target "$from")"
        elif ! exists -d "$from"; then
            continue
        elif [ "$from" = /var/run ] && [ "$HAS_SYSTEMD" = 1 ]; then
            report WARN "$id" "$from is not a link to $to (file-hierarchy(7))" \
                "Replace the directory with a link to $to."
        else
            report INFO "$id" "$from is a directory of its own, not a link to $to"
        fi
    done
    if is_link /etc/mtab; then
        report PASS mtab "/etc/mtab links to $(link_target /etc/mtab)"
    elif exists -e /etc/mtab; then
        report WARN mtab "/etc/mtab is a file, which goes out of date; it should link to /proc/self/mounts" \
            "ln -sf ../proc/self/mounts /etc/mtab"
    else
        report "$L_SYS" mtab "/etc/mtab missing (older programs read the mounts from it)" \
            "ln -s ../proc/self/mounts /etc/mtab"
    fi

    merged=""
    for d in /bin /sbin /lib; do
        [ -L "$ROOT$d" ] && merged="$merged $d"
    done
    case $merged in
    " /bin /sbin /lib")
        if is_link /usr/sbin; then
            report INFO usr-merge "Merged /usr (/bin, /sbin and /lib link into /usr), and /usr/sbin links to $(link_target /usr/sbin)"
        else
            report INFO usr-merge "Merged /usr (/bin, /sbin and /lib link into /usr)"
        fi
        ;;
    "") report INFO usr-merge "Split /usr (/bin, /sbin and /lib are real directories)" ;;
    *) report INFO usr-merge "Partly merged /usr (links:$merged)" ;;
    esac
    check_loader
}

# --- systemd ----------------------------------------------------------------

# Prints, for each unit file with an Exec line that must not fail, the unit,
# the program, and the paths its conditions ask for.
# shellcheck disable=SC2016 # awk's own $
AWK_UNITS='
function flush_file(  i) {
    for (i = 1; i <= n; i++) print unit "\t" prog[i] "\t" conditions
    n = 0; conditions = "-"; joined = ""
}
FNR == 1 { flush_file(); unit = FILENAME }
{ sub(/\r$/, ""); line = joined $0; joined = "" }
line ~ /^[ \t]*[#;]/ { next }
line ~ /\\$/ { sub(/\\$/, " ", line); joined = line; next }
line ~ /^Condition(PathExists|FileIsExecutable|FileNotEmpty|PathIsDirectory)[ \t]*=/ {
    sub(/^[^=]*=[ \t]*/, "", line)
    if (line ~ /^\//) conditions = conditions " " line
    next
}
line ~ /^Exec(Condition|StartPre|Start|StartPost|Reload|Stop|StopPost)[ \t]*=/ {
    sub(/^[^=]*=[ \t]*/, "", line)
    # "-" means a missing program is fine.
    prefix = line; sub(/[^-@:+!|].*$/, "", prefix)
    if (prefix ~ /-/) next
    line = substr(line, length(prefix) + 1)
    sub(/^[ \t]+/, "", line)
    if (line ~ /^"/) { line = substr(line, 2); sub(/".*$/, "", line) }
    else sub(/[ \t].*$/, "", line)
    if (line ~ /^\// && line !~ /[%$*\\]/) prog[++n] = line
}
END { flush_file() }'

# dangling DIR: the links in DIR that lead nowhere, one per line.
dangling() {
    set +f
    for q_file in "$ROOT$1"/*; do
        set -f
        [ -L "$q_file" ] || continue
        q_path=${q_file#"$ROOT"}
        if live && [ -e "$q_file" ]; then
            continue
        fi
        gone "$q_path" && printf '%s\n' "$q_path"
    done
    set -f
}

# unit_links DIR: the links in DIR and its .wants, .requires and .upholds
# directories whose unit does not exist under any name.
unit_links() {
    set +f
    for q_file in "$ROOT$1"/*.* "$ROOT$1"/*.wants/* "$ROOT$1"/*.requires/* \
        "$ROOT$1"/*.upholds/*; do
        set -f
        [ -L "$q_file" ] || continue
        q_path=${q_file#"$ROOT"}
        gone "$q_path" || continue
        # systemd uses only the name of the target.
        q_unit=$(readlink "$q_file")
        q_unit=${q_unit##*/}
        unit_exists "$q_unit" || printf '%s\n' "$q_path"
    done
    set -f
}

# unit_exists UNIT: whether a unit file (or the template of an instance)
# called UNIT is installed.
unit_exists() {
    case $1 in
    *@*.*) u_template=${1%%@*}@.${1##*.} ;;
    *) u_template=$1 ;;
    esac
    for u_dir in /etc/systemd/system /usr/lib/systemd/system \
        /lib/systemd/system /usr/local/lib/systemd/system \
        /etc/systemd/user /usr/lib/systemd/user; do
        for u_name in "$1" "$u_template"; do
            exists -e "$u_dir/$u_name" && return 0
        done
    done
    return 1
}

find_conf() {
    find "$ROOT$2/." ! -name . -prune -type f -name "$1" -print 2>/dev/null
}

check_units() {
    in_dirs /etc/systemd/system /etc/systemd/user \
        /usr/lib/systemd/system /usr/lib/systemd/user /lib/systemd/system
    unit_dirs=$DIRS
    : >"$T/exec"
    if [ "$have_awk" = 1 ]; then
        each_dir units_exec >"$T/exec"
    fi
    bad=""
    while IFS=$TAB read -r unit prog conditions; do
        [ -n "$prog" ] || continue
        program_gone "$prog" || continue
        # The unit does not start when a condition is not met.
        skip=0
        for path in ${conditions#-}; do
            gone "$path" && skip=1
        done
        [ "$skip" = 0 ] || continue
        unit=${unit#"$ROOT"}
        case $unit in
        /usr/lib/systemd/* | /lib/systemd/*)
            # Replaced or masked in /etc.
            unit_kind=${unit%/*}
            unit_kind=${unit_kind##*/}
            [ "$unit_kind" = . ] && unit_kind=system
            exists -e "/etc/systemd/$unit_kind/${unit##*/}" && continue
            ;;
        esac
        item="${unit##*/} ($prog)"
        case "$NL$bad" in
        *"$NL$item$NL"*) ;;
        *) bad="$bad$item$NL" ;;
        esac
    done <"$T/exec"
    [ "$have_awk" = 0 ] ||
        report_list WARN unit-programs "The programs systemd units start exist" \
            "Units start programs that do not exist" "$bad" \
            "Install the program, or remove the unit."

    DIRS=$unit_dirs
    report_list WARN unit-links "Every enabled or linked unit exists" \
        "Links to units that do not exist" "$(each_dir unit_links)" \
        "Remove the link (systemctl disable NAME), or install the unit."
}

units_exec() {
    find "$ROOT$1/." ! -name . -prune -type f \( -name '*.service' -o \
        -name '*.socket' -o -name '*.mount' -o -name '*.swap' \) \
        -exec awk "$AWK_UNITS" {} + 2>/dev/null | sed 's|/\./|/|'
}

# sysusers_missing: the users that sysusers.d(5) files declare and
# /etc/passwd lacks.
sysusers_missing() {
    {
        read_file /etc/passwd | sed 's/^\([^:]*\):.*/passwd \1/'
        # The vendor's accounts, where they are kept apart (nss-altfiles).
        read_file /usr/lib/passwd | sed 's/^\([^:]*\):.*/passwd \1/'
        in_dirs /usr/lib/sysusers.d /etc/sysusers.d
        each_dir find_conf '*.conf' | while IFS= read -r file; do
            sed -n 's/^[[:space:]]*u!\{0,1\}[[:space:]]\{1,\}"\{0,1\}\([A-Za-z0-9_.-]*\).*/user \1/p' \
                "$file" 2>/dev/null
        done
    } | awk '$1 == "passwd" { have[$2] = 1 }
        $1 == "user" && $2 != "" && !have[$2]++ { print $2 }'
}

# bad_tmpfiles: tmpfiles.d(5) lines whose type or path cannot be right.
bad_tmpfiles() {
    in_dirs /usr/lib/tmpfiles.d /etc/tmpfiles.d
    each_dir find_conf '*.conf' | while IFS= read -r file; do
        awk -v name="${file##*/}" '/^[ \t]*(#|$)/ { next }
            $1 !~ /^"?[A-Za-z][-+!=~^$?]*"?$/ || $2 !~ /^["\047]?[\/%]/ {
                print name ":" FNR
            }' "$file" 2>/dev/null
    done
}

check_systemd() {
    section systemd "systemd" \
        "systemd file-hierarchy(7), systemd.unit(5), sysusers.d(5), tmpfiles.d(5)"
    if [ "$HAS_SYSTEMD" = 0 ]; then
        report INFO init "Not checked: the init system is not systemd (${INIT:-no /sbin/init})"
        return 0
    fi
    check_dirs WARN vendor-directories "Vendor configuration in /usr/lib" \
        "Install systemd's own files." \
        /usr/lib/systemd/system /usr/lib/tmpfiles.d /usr/lib/sysusers.d \
        /usr/lib/sysctl.d
    check_dirs INFO vendor-optional "Optional vendor configuration" "" \
        /usr/lib/modules-load.d /usr/lib/systemd/system-preset
    check_dirs WARN local-directories "Local configuration in /etc" \
        "Create the empty directories." \
        /etc/systemd/system /etc/tmpfiles.d /etc/sysctl.d
    if live; then
        check_dirs WARN state "systemd state" "Create /var/lib/systemd." /var/lib/systemd
    fi
    if unit_exists default.target; then
        report PASS default-target "default.target exists"
    else
        report "$L_BOOT" default-target "No default.target: systemd does not know what to start" \
            "systemctl set-default multi-user.target"
    fi
    check_units
    if [ "$have_awk" = 1 ]; then
        level=INFO
        ! live || level=WARN
        report_list "$level" sysusers "The users in sysusers.d exist" \
            "Users in sysusers.d without an account (systemd-sysusers creates them at boot)" \
            "$(sysusers_missing)" "Run systemd-sysusers."
        report_list WARN tmpfiles "The lines in tmpfiles.d have a type and a path" \
            "tmpfiles.d lines without a valid type and path" "$(bad_tmpfiles)" \
            "See tmpfiles.d(5)."
    fi
    if [ "$DEEP" = 1 ] && live && has_cmd systemd-analyze; then
        report_list WARN verify "systemd-analyze verify finds nothing wrong" \
            "systemd-analyze verify complains" \
            "$(systemd-analyze verify default.target 2>&1 | sort -u)" \
            "See systemd-analyze verify default.target."
    fi
}

# --- freedesktop.org desktop specifications ---------------------------------

# Reads .desktop files (Desktop Entry 1.5) and D-Bus service files. Prints
# "bad FILE PROBLEM" for what the specification does not allow, and
# "exec FILE PROGRAM TRYEXEC" for the program an entry starts.
# shellcheck disable=SC2016 # awk's own $
AWK_DESKTOP='
function bad(text) { print "bad\t" file "\t" text }
function program(v,  i, c, out) {
    # The string type has its own escapes before the quoting of Exec.
    gsub(/\\\\/, "\\", v)
    sub(/^[ \t]+/, "", v)
    if (v ~ /^"/) {
        out = ""
        for (i = 2; i <= length(v); i++) {
            c = substr(v, i, 1)
            if (c == "\\") { i++; out = out substr(v, i, 1); continue }
            if (c == "\"") break
            out = out c
        }
        rest = substr(v, i + 1)
        return out
    }
    match(v, /^[^ \t]*/)
    out = substr(v, 1, RLENGTH)
    rest = substr(v, RLENGTH + 1)
    return out
}
function flush_file(  prog, base, codes) {
    if (file == "") return
    if (!found) { bad("no [" want "] group"); return }
    if (key["Name"] == "") bad("no Name")
    if (dbus) {
        if (!("Exec" in key)) bad("no Exec")
    } else {
        if (!("Type" in key)) bad("no Type")
        if (key["Type"] == "Link" && key["URL"] == "") bad("no URL")
        if (key["Type"] == "Application" && key["Exec"] == "" &&
            key["DBusActivatable"] != "true") bad("no Exec")
    }
    if (key["Exec"] != "" && (dbus || key["Type"] == "Application")) {
        if (!dbus) {
            codes = key["Exec"]
            gsub(/%%/, "", codes)
            gsub(/%[fFuUick]/, "", codes)
            # Deprecated ones, to be removed when read.
            gsub(/%[dDnNvm]/, "", codes)
            if (codes ~ /%/) bad("unknown field code in Exec")
        }
        prog = program(key["Exec"])
        base = prog; sub(/^.*\//, "", base)
        # env [-i] [NAME=VALUE...] PROGRAM
        while (base == "env" && rest ~ /[^ \t]/) {
            prog = program(rest)
            if (prog ~ /^-u$/) { program(rest); continue }
            if (prog ~ /^-/ || prog ~ /^[A-Za-z_][A-Za-z0-9_]*=/) continue
            base = ""
        }
        if (key["Hidden"] != "true" && prog != "" && prog !~ /\t/)
            print "exec\t" file "\t" prog "\t" \
                (key["TryExec"] == "" ? "-" : key["TryExec"])
    }
}
FNR == 1 {
    flush_file()
    file = FILENAME; dbus = file ~ /\.service$/
    want = dbus ? "D-BUS Service" : "Desktop Entry"
    found = 0; group = ""
    for (k in key) delete key[k]
    for (k in seen) delete seen[k]
}
{ sub(/\r$/, "") }
/^[ \t]*(#|$)/ { next }
/^\[/ {
    group = $0; sub(/^\[/, "", group); sub(/\][ \t]*$/, "", group)
    if (group in seen) bad("group [" group "] twice")
    seen[group] = 1
    if (group == want) found = 1
    next
}
group == "" { if (!early) bad("text before the first group"); early = 1; next }
group == want {
    i = index($0, "=")
    if (i == 0) { bad("line " FNR " is not KEY=VALUE"); next }
    k = substr($0, 1, i - 1); sub(/[ \t]+$/, "", k)
    v = substr($0, i + 1); sub(/^[ \t]+/, "", v); sub(/[ \t]+$/, "", v)
    if (k in key) bad(k " twice")
    key[k] = v
}
END { flush_file() }'

entries_scan() {
    find "$ROOT$2" -type f -name "$1" -exec awk "$AWK_DESKTOP" {} + 2>/dev/null
}

# entries ID NAME PATTERN DIR...: checks the desktop entries (or D-Bus
# services) in the DIRs.
entries() {
    f_id=$1 f_name=$2 f_pattern=$3
    shift 3
    in_dirs "$@"
    [ -n "$DIRS" ] && [ "$have_awk" = 1 ] || return 0
    each_dir entries_scan "$f_pattern" >"$T/entries"
    f_bad=""
    f_gone=""
    f_total=0
    while IFS=$TAB read -r kind file what try; do
        file=${file##*/}
        case $kind in
        bad) f_bad="$f_bad$file ($what)$NL" ;;
        exec)
            f_total=$((f_total + 1))
            # TryExec hides the entry when its program is missing.
            if [ "$try" != - ] && program_gone "$try"; then
                continue
            fi
            program_gone "$what" && f_gone="$f_gone$file ($what)$NL"
            ;;
        esac
    done <"$T/entries"
    report_list WARN "$f_id-valid" "$f_name are valid" \
        "$f_name with errors" "$f_bad" "See desktop-file-validate FILE."
    report_list WARN "$f_id-programs" "$f_name start programs that exist ($f_total)" \
        "$f_name start programs that do not exist" "$f_gone" \
        "Install the program, or remove the file."
}

# newer ID CACHE DIR PATTERN TEXT HINT: checks that CACHE exists and that
# nothing in DIR is newer.
newer() {
    exists -d "$3" || return 0
    source_dir=$ROOT$RESOLVED
    [ -n "$(find "$source_dir" -name "$4" -print 2>/dev/null | sed 1q)" ] || return 0
    if ! exists -f "$2"; then
        report WARN "$1" "$5 missing ($2)" "$6"
    elif [ -n "$(find "$source_dir" -name "$4" -newer "$ROOT$RESOLVED" -print 2>/dev/null | sed 1q)" ]; then
        report WARN "$1" "$5 is older than the files it is made from ($2)" "$6"
    else
        report PASS "$1" "$5 is up to date ($2)"
    fi
}

check_icon_themes() {
    if ! exists -f /usr/share/icons/hicolor/index.theme; then
        level=INFO
        [ "$HAS_DESKTOP" = 0 ] || level=WARN
        report "$level" hicolor "No hicolor icon theme, the Icon Theme fallback (desktops need it)" \
            "Install hicolor-icon-theme."
    else
        report PASS hicolor "hicolor icon theme, the Icon Theme fallback"
    fi
    in_dirs /usr/share/icons
    [ -n "$DIRS" ] || return 0
    bad=""
    set +f
    for theme in "$ROOT$DIRS"/*; do
        set -f
        name=${theme##*/}
        # Not through links as the running system would follow them.
        exists -f "$DIRS/$name/index.theme" || continue
        theme=$ROOT$RESOLVED
        if ! grep -q '^\[Icon Theme\]' "$theme" 2>/dev/null; then
            bad="$bad$name (no [Icon Theme] group)$NL"
            continue
        fi
        # Themes with only mouse pointers have no Directories.
        if ! exists -d "$DIRS/$name/cursors" && [ "$name" != default ]; then
            for key in Name Directories; do
                grep -q "^${key}[[:space:]]*=" "$theme" || bad="$bad$name (no $key)$NL"
            done
        fi
        for parent in $(sed -n 's/^Inherits[[:space:]]*=//p' "$theme" | sed 1q | tr ',;' '  '); do
            case $parent in
            */* | .*) continue ;;
            esac
            exists -d "/usr/share/icons/$parent" ||
                bad="$bad$name (inherits $parent, which is not installed)$NL"
        done
    done
    set -f
    report_list WARN icon-themes "Icon themes are valid, and the themes they inherit from exist" \
        "Icon themes with errors" "$bad" \
        "Install the theme it inherits from, or fix its index.theme."
}

check_desktop() {
    section desktop "freedesktop.org desktop" \
        "XDG Base Directory 0.8, Icon Theme 0.13, Shared MIME-info 0.21, Desktop Entry 1.5, Autostart 0.5, D-Bus"

    check_path "$L_SYS" config-dir -d /etc/xdg "XDG system configuration directory (XDG_CONFIG_DIRS default)" \
        "mkdir /etc/xdg"
    check_path "$L_REQ" data-dir -d /usr/share "XDG system data directory (XDG_DATA_DIRS default)" \
        "mkdir /usr/share"
    check_path INFO local-data-dir -d /usr/local/share "XDG local data directory (XDG_DATA_DIRS default)"
    if live; then
        for var in XDG_CONFIG_HOME XDG_DATA_HOME XDG_STATE_HOME XDG_CACHE_HOME XDG_RUNTIME_DIR; do
            eval "value=\${$var:-}"
            [ -n "$value" ] || continue
            id=$(slug "$var")
            case $value in
            /*) report PASS "$id" "$var is absolute ($value)" ;;
            *) report FAIL "$id" "$var=$value is relative; the specification says to ignore it" \
                "Set it to an absolute path." ;;
            esac
        done
        if [ -n "${XDG_RUNTIME_DIR:-}" ]; then
            if ! meta "$XDG_RUNTIME_DIR"; then
                report FAIL runtime-dir "XDG_RUNTIME_DIR does not exist ($XDG_RUNTIME_DIR)" \
                    "Log in through systemd-logind or elogind, which make it."
            elif [ "$MODE" != drwx------ ]; then
                report FAIL runtime-dir "XDG_RUNTIME_DIR is not mode 0700 ($MODE)" "chmod 700 it."
            elif [ "$OWNER" != "$(id -u)" ]; then
                report WARN runtime-dir "XDG_RUNTIME_DIR belongs to UID $OWNER, not to this user" \
                    "Unset it when switching users (su -, sudo -i)."
            else
                report PASS runtime-dir "XDG_RUNTIME_DIR is private and this user's ($MODE)"
            fi
        else
            report INFO runtime-dir "XDG_RUNTIME_DIR is not set (no login session, or no systemd-logind)"
        fi
    fi

    entries applications "Desktop entries" '*.desktop' /usr/share/applications /usr/local/share/applications
    entries autostart "Autostart entries" '*.desktop' /etc/xdg/autostart
    entries sessions "Login sessions" '*.desktop' /usr/share/wayland-sessions /usr/share/xsessions
    check_icon_themes
    newer mime-cache /usr/share/mime/mime.cache /usr/share/mime/packages '*.xml' \
        "Shared MIME-info database" "update-mime-database /usr/share/mime"
    newer desktop-cache /usr/share/applications/mimeinfo.cache /usr/share/applications '*.desktop' \
        "Desktop entry MIME cache" "update-desktop-database"
    newer schemas-cache /usr/share/glib-2.0/schemas/gschemas.compiled /usr/share/glib-2.0/schemas '*.xml' \
        "Compiled GSettings schemas" "glib-compile-schemas /usr/share/glib-2.0/schemas"

    if [ "$HAS_SYSTEMD" = 1 ] || exists -d /usr/share/dbus-1; then
        check_path "$L_SYS" dbus-policy -d /usr/share/dbus-1/system.d "D-Bus system bus policy directory" \
            "Install D-Bus."
        entries dbus-services "D-Bus services" '*.service' \
            /usr/share/dbus-1/system-services /usr/share/dbus-1/services
        if live; then
            if [ -S /run/dbus/system_bus_socket ]; then
                report PASS dbus-socket "D-Bus system bus socket (/run/dbus/system_bus_socket)"
            else
                report "$L_SYS" dbus-socket "No D-Bus system bus socket at /run/dbus/system_bus_socket" \
                    "Start the dbus service."
            fi
        fi
    fi

    # What a desktop needs next to its own programs.
    if [ "$HAS_DESKTOP" = 0 ]; then
        report INFO desktop "No login session is installed; what only desktops need is not checked"
        return 0
    fi
    check_path WARN fontconfig -f /etc/fonts/fonts.conf "Font configuration" "Install fontconfig."
    in_dirs /usr/share/fonts /usr/local/share/fonts
    if [ -n "$(each_dir find_fonts | sed 1q)" ]; then
        report PASS fonts "Fonts are installed"
    else
        report WARN fonts "No fonts in /usr/share/fonts" "Install a font package."
    fi
    in_dirs /usr/share/xdg-desktop-portal/portals
    if [ -n "$(each_dir find_conf '*.portal' | sed 1q)" ]; then
        report PASS portal "A desktop portal backend is installed"
    else
        report WARN portal "No desktop portal backend (sandboxed programs need one)" \
            "Install the desktop's xdg-desktop-portal package."
    fi
    in_dirs /usr/share/polkit-1/actions
    if [ -n "$(each_dir find_conf '*.policy' | sed 1q)" ]; then
        report PASS polkit "polkit actions are installed"
    else
        report WARN polkit "No polkit actions (desktops ask through polkit for an administrator's password)" \
            "Install polkit."
    fi
    in_dirs /etc/xdg/menus
    if [ -n "$(each_dir find_conf '*applications.menu' | sed 1q)" ]; then
        report PASS menu "An application menu is defined (Desktop Menu 1.1)"
    else
        report INFO menu "No applications.menu in /etc/xdg/menus (some desktops have their own)"
    fi
    in_dirs /usr/share/metainfo
    if [ -n "$(each_dir find_conf '*.xml' | sed 1q)" ]; then
        report PASS appstream "AppStream metadata is installed (/usr/share/metainfo)"
    else
        report INFO appstream "No AppStream metadata in /usr/share/metainfo (software centers show it)"
    fi
    check_path INFO sound-theme -f /usr/share/sounds/freedesktop/index.theme "freedesktop sound theme"
}

find_fonts() {
    find "$ROOT$1" \( -name '*.ttf' -o -name '*.otf' -o -name '*.ttc' -o \
        -name '*.pcf*' -o -name '*.pfb' \) -print 2>/dev/null
}

# --- Accounts and authentication --------------------------------------------

# accounts_awk PROGRAM: runs awk PROGRAM on /etc/passwd, with the group IDs
# of /etc/group in gids[].
accounts_awk() {
    {
        read_file /etc/group | sed 's/^/g:/'
        read_file /etc/passwd | sed 's/^/p:/'
    } | awk -F: '$1 == "g" { gids[$4] = 1; next }
        $2 ~ /^[+#-]/ || NF < 2 { next }
        '"$1"
}

check_databases() {
    if read_file /etc/passwd | grep -q '^root:[^:]*:0:'; then
        report PASS root "root account with UID 0 (/etc/passwd)"
    else
        report FAIL root "No root account with UID 0 in /etc/passwd" \
            "Add root:x:0:0:root:/root:/bin/sh."
    fi
    # Field counts of passwd(5), group(5) and shadow(5).
    for spec in passwd:7 group:4 shadow:9; do
        name=${spec%:*} fields=${spec#*:}
        exists -f "/etc/$name" && [ -r "$ROOT$RESOLVED" ] || continue
        [ "$have_awk" = 1 ] || continue
        bad=$(awk -F: -v n="$fields" 'NF != n && NF && !/^[+#-]/ { print "line " NR }' \
            "$ROOT$RESOLVED")
        report_list FAIL "$name-fields" "Every /etc/$name entry has $fields fields" \
            "/etc/$name entries without $fields fields" "$bad" \
            "Correct the lines (pwck and grpck find them too)."
        dups=$(cut -d: -f1 "$ROOT$RESOLVED" | grep -v '^[+#-]' | sort | uniq -d)
        report_list FAIL "$name-names" "" "Names that are more than once in /etc/$name" \
            "$dups" "Remove the extra entries."
    done
    check_path FAIL group -f /etc/group "Group database" "Create /etc/group."
    [ "$have_awk" = 1 ] || return 0
    # shellcheck disable=SC2016 # awk's own $
    report_list WARN duplicate-uids "No two users share a UID" "UIDs of more than one user" \
        "$(accounts_awk '{ n[$4]++; who[$4] = who[$4] " " $2 }
            END { for (u in n) if (n[u] > 1) print u ":" who[u] }' | sort)" \
        "Give each user its own UID."
    # shellcheck disable=SC2016
    report_list WARN duplicate-gids "No two groups share a GID" "GIDs of more than one group" \
        "$(read_file /etc/group | awk -F: 'NF > 2 && !/^[+#-]/ {
            n[$3]++; who[$3] = who[$3] " " $1 }
            END { for (g in n) if (n[g] > 1) print g ":" who[g] }' | sort)" \
        "Give each group its own GID."
    # shellcheck disable=SC2016
    report_list WARN primary-groups "Every user's primary group exists" \
        "Users whose primary group does not exist" \
        "$(accounts_awk '!($5 in gids) { print $2 " (GID " $5 ")" }')" \
        "Add the group to /etc/group."
    bad=""
    # shellcheck disable=SC2016
    accounts_awk '$8 != "" { print $8 }' | sort -u >"$T/shells"
    while IFS= read -r file; do
        gone "$file" && bad="$bad$file$NL"
    done <"$T/shells"
    report_list WARN login-shells "Every user's shell exists" \
        "Shells in /etc/passwd that do not exist" "$bad" \
        "Install the shell, or change it with usermod -s."
    # shellcheck disable=SC2016
    report_list WARN root-accounts "" "Accounts other than root with UID 0" \
        "$(accounts_awk '$4 == "0" && $2 != "root" { print $2 }')" \
        "Give them their own UID."
}

check_shadow() {
    if ! exists -f /etc/shadow; then
        report "$L_SYS" shadow "/etc/shadow missing (passwords would be in /etc/passwd)" \
            "Run pwconv."
        return 0
    fi
    shadow=$ROOT$RESOLVED
    meta /etc/shadow
    case $MODE in
    ???????[r]* | ????????[w]*) report FAIL shadow "/etc/shadow is open to every user ($MODE)" \
        "chmod 640 /etc/shadow" ;;
    *) report PASS shadow "/etc/shadow is private ($MODE)" ;;
    esac
    if [ ! -r "$shadow" ]; then
        report INFO empty-passwords "Empty passwords are not checked (reading /etc/shadow needs root)"
        return 0
    fi
    [ "$have_awk" = 1 ] || return 0
    # shellcheck disable=SC2016
    report_list "$L_SYS" empty-passwords "No account has an empty password" \
        "Accounts that need no password" \
        "$(awk -F: 'NF > 1 && $2 == "" && !/^[+#-]/ { print $1 }' "$shadow"
            accounts_awk '$3 == "" { print $2 }')" \
        "Lock the account with passwd -l NAME, or set a password."
}

check_accounts() {
    section accounts "Accounts and authentication" \
        "common practice; passwd(5), shadow(5), group(5), sudoers(5)"
    check_databases
    check_shadow
    check_path INFO gshadow -f /etc/gshadow "Group password database"
    if read_file /etc/passwd | grep -q '^nobody:' ||
        { live && has_cmd getent && getent passwd nobody >/dev/null 2>&1; }; then
        report PASS nobody "nobody user"
    else
        report WARN nobody "No nobody user (used by NFS, daemons and sandboxes)" \
            "Add a nobody user with UID 65534."
    fi

    if etc_file shells; then
        file=$ETC_FILE
        bad=""
        while IFS= read -r shell || [ -n "$shell" ]; do
            shell=${shell%%[ "$TAB"#]*}
            case $shell in
            /*) gone "$shell" && bad="$bad$shell$NL" ;;
            esac
        done <<EOF
$(read_file "$file")
EOF
        # Some distributions list every shell they package.
        report_list INFO shells "Every shell in $file exists" \
            "$file lists shells that are not installed" "$bad"
    else
        report "$L_SYS" shells "/etc/shells missing (chsh and some SSH setups use it)" \
            "List the full paths of the installed shells in it."
    fi

    for spec in "login.defs:Login defaults" "nsswitch.conf:Name service switch config"; do
        name=${spec%%:*}
        id=${name%.*}
        if etc_file "$name"; then
            report PASS "$id" "${spec#*:} ($ETC_FILE)"
        elif [ "$name" = nsswitch.conf ] && is_musl; then
            report INFO "$id" "No /etc/nsswitch.conf (musl does not use it)"
        else
            report "$L_SYS" "$id" "${spec#*:} missing (/etc/$name)" \
                "Install the package that ships it (shadow or the C library)."
        fi
    done
    if exists -d /etc/pam.d || exists -d /usr/lib/pam.d; then
        report PASS pam "PAM configuration (pam.d)"
        missing=""
        for name in login su passwd; do
            # Only for the programs that are there.
            has_cmd "$name" || continue
            etc_file "pam.d/$name" || missing="$missing$name$NL"
        done
        etc_file pam.d/other ||
            missing="${missing}other (the default)$NL"
        report_list "$L_SYS" pam-services "PAM knows login, su, passwd and other" \
            "PAM services without a file" "$missing" \
            "Install the files, or programs use the service \"other\"."
    else
        report "$L_SYS" pam "No PAM configuration (/etc/pam.d)" \
            "Install PAM, unless the distribution does not use it."
    fi
    check_any "$L_SYS" privilege "Privilege tool" "Install sudo or doas." sudo sudo-rs doas run0
    if has_cmd sudo && etc_file sudoers; then
        meta "$ETC_FILE"
        case $MODE:$OWNERS:$OWNER in
        ????????w*) report FAIL sudoers "$ETC_FILE can be changed by every user ($MODE)" "chmod 440 $ETC_FILE" ;;
        *:1:0 | *:0:*) report PASS sudoers "sudo configuration ($ETC_FILE, $MODE)" ;;
        *) report FAIL sudoers "$ETC_FILE does not belong to root (UID $OWNER), so sudo refuses to run" \
            "chown root:root $ETC_FILE" ;;
        esac
    elif has_cmd sudo; then
        hidden /etc/sudoers ||
            report WARN sudoers "sudo is installed, but not its configuration (/etc/sudoers)" \
                "Reinstall sudo."
    fi
    if [ "$OWNERS" = 1 ]; then
        bad=""
        for name in su sudo passwd; do
            has_cmd "$name" || continue
            meta "$CMD_FILE" || continue
            case $MODE in
            ???[sS]*) ;;
            *) [ "$OWNER" != 0 ] || bad="$bad$name ($MODE)$NL" ;;
            esac
        done
        report_list "$L_SYS" setuid-tools "su, sudo and passwd can change the user ID" \
            "Programs that need the set-user-ID bit and lack it" "$bad" \
            "chmod u+s the program (copying files without their modes loses it)."
    fi
    for name in subuid subgid; do
        exists -f "/etc/$name" ||
            report INFO "$name" "/etc/$name missing (rootless containers need it)"
    done
}

# --- System configuration ---------------------------------------------------

check_config() {
    section config "System configuration" \
        "common practice; hosts(5), resolv.conf(5), services(5), protocols(5), fstab(5), ld.so(8)"

    if read_file /etc/hosts | sed 's/#.*//' | grep -Eq '[[:space:]]localhost([[:space:]]|$)'; then
        report PASS hosts "/etc/hosts names localhost"
    elif read_file /etc/nsswitch.conf | grep -Eq '^hosts:.*myhostname'; then
        report INFO hosts "/etc/hosts lacks localhost, but nss-myhostname answers for it"
    else
        report "$L_SYS" hosts "/etc/hosts missing or lacks localhost" \
            "Add \"127.0.0.1 localhost\" and \"::1 localhost\"."
    fi
    if exists -e /etc/resolv.conf; then
        report PASS resolv "DNS resolver config (/etc/resolv.conf)"
    elif is_link /etc/resolv.conf; then
        report INFO resolv "/etc/resolv.conf links to $(link_target /etc/resolv.conf), created at runtime"
    elif live; then
        report WARN resolv "/etc/resolv.conf missing" \
            "Set up systemd-resolved or NetworkManager, or write it by hand."
    else
        report INFO resolv "/etc/resolv.conf missing (usually made when the network starts)"
    fi
    for spec in "services:Service names (getservbyname)" \
        "protocols:Protocol names (getprotobyname)" \
        "profile:Login shell profile"; do
        name=${spec%%:*}
        if etc_file "$name"; then
            report PASS "$name" "${spec#*:} ($ETC_FILE)"
        else
            report "$L_SYS" "$name" "${spec#*:} missing (/etc/$name)" \
                "Install the package that ships it (iana-etc, netbase or setup)."
        fi
    done
    check_path INFO profile-d -d /etc/profile.d "Login shell profile snippets"

    if exists -f /etc/fstab; then
        # shellcheck disable=SC2016
        [ "$have_awk" = 0 ] || report_list FAIL fstab "Filesystem table (/etc/fstab)" \
            "/etc/fstab lines without at least 4 fields" \
            "$(read_file /etc/fstab | awk '!/^[ \t]*(#|$)/ && NF < 4 { print "line " NR }')" \
            "Give the device, mount point, type and options (fstab(5))."
    elif live; then
        report "$L_SYS" fstab "Filesystem table missing (/etc/fstab)" \
            "Create it; it may be empty where partitions are found by type."
    else
        report INFO fstab "Filesystem table missing (/etc/fstab; usually written by the installer)"
    fi

    ca=""
    for file in /etc/ssl/certs/ca-certificates.crt /etc/ssl/cert.pem \
        /etc/pki/tls/certs/ca-bundle.crt /etc/ssl/ca-bundle.pem \
        /etc/pki/ca-trust/extracted/pem/tls-ca-bundle.pem \
        /var/lib/ca-certificates/ca-bundle.pem \
        /etc/ca-certificates/extracted/tls-ca-bundle.pem; do
        if exists -s "$file"; then
            ca=$file
            break
        fi
    done
    if [ -z "$ca" ]; then
        report "$L_REQ" ca-bundle "No CA certificate bundle (HTTPS cannot verify servers)" \
            "Install ca-certificates."
    elif grep -q 'BEGIN \(TRUSTED \)\{0,1\}CERTIFICATE' "$ROOT$RESOLVED" 2>/dev/null; then
        report PASS ca-bundle "CA certificate bundle ($ca)"
    else
        report "$L_REQ" ca-bundle "$ca holds no certificates" "Run update-ca-certificates or update-ca-trust."
    fi

    if ! is_musl && [ -n "$ARCH_FILE" ] && has_cmd ldconfig; then
        if exists -s /etc/ld.so.cache; then
            report PASS ld-cache "Library cache (/etc/ld.so.cache)"
        else
            report WARN ld-cache "No library cache; libraries outside the standard directories are not found" \
                "Run ldconfig (ldconfig -r DIR for a root)."
        fi
    fi
    in_dirs /etc
    report_list INFO broken-links "No broken links in /etc" "Broken links in /etc" \
        "$(each_dir dangling)"
}

# --- Locale, time and terminal ----------------------------------------------

# terminfo_has NAME: whether the terminal description NAME is installed, in
# a directory named by its first letter or that letter's code.
terminfo_has() {
    w_first=${1%"${1#?}"}
    w_code=$(printf '%x' "'$w_first")
    for w_dir in /etc/terminfo /lib/terminfo /usr/share/terminfo /usr/lib/terminfo; do
        exists -f "$w_dir/$w_first/$1" && return 0
        exists -f "$w_dir/$w_code/$1" && return 0
    done
    return 1
}

check_locale() {
    section locale "Locale, time and terminal" \
        "common practice; locale(7), tzfile(5), terminfo(5)"

    if locale_available C.UTF-8; then
        report PASS c-utf8 "The C.UTF-8 locale is available"
    else
        report "$L_SYS" c-utf8 "No C.UTF-8 locale (programs use it when no language is set)" \
            "Install it (glibc 2.35 has it), or run localedef -i C -f UTF-8 C.UTF-8."
    fi

    if ! exists -d /usr/share/zoneinfo; then
        report "$L_SYS" zoneinfo "No time zone database (/usr/share/zoneinfo)" "Install tzdata."
    else
        bad=""
        for zone in UTC Etc/UTC Europe/London Europe/Berlin America/New_York \
            America/Sao_Paulo Asia/Tokyo Asia/Kolkata Africa/Cairo Australia/Sydney; do
            exists -f "/usr/share/zoneinfo/$zone" || bad="$bad$zone$NL"
        done
        # tzdata's own list, where it is installed.
        for name in zone1970.tab zone.tab; do
            exists -f "/usr/share/zoneinfo/$name" || continue
            read_file "/usr/share/zoneinfo/$name" | grep -v '^#' | cut -f3 >"$T/zones"
            while IFS= read -r zone; do
                exists -f "/usr/share/zoneinfo/$zone" || bad="$bad$zone$NL"
            done <"$T/zones"
            break
        done
        report_list WARN zoneinfo "Time zone database (/usr/share/zoneinfo)" \
            "Time zones missing from /usr/share/zoneinfo" "$(printf '%s' "$bad" | sort -u)" \
            "Reinstall tzdata."
    fi

    missing=""
    for name in linux xterm xterm-256color vt100 vt220 dumb; do
        terminfo_has "$name" || missing="$missing$name$NL"
    done
    report_list "$L_SYS" terminfo "Terminal descriptions for linux, xterm, xterm-256color, vt100, vt220 and dumb" \
        "Terminal descriptions missing" "$missing" "Install ncurses' terminfo files."
    missing=""
    for name in tmux-256color screen-256color alacritty xterm-kitty foot ghostty; do
        terminfo_has "$name" || missing="$missing$name$NL"
    done
    report_list INFO terminfo-more "Terminal descriptions for newer terminals" \
        "Terminal descriptions for newer terminals missing (SSH logins from them need these)" "$missing"
}

# --- Boot and kernel --------------------------------------------------------

# Prints, for each Boot Loader Specification entry, "FILE KEY VALUE".
# shellcheck disable=SC2016
AWK_BLS='
FNR == 1 { if (file != "") print file "\tend\t-"; file = FILENAME }
{ sub(/\r$/, "") }
/^[ \t]*(#|$)/ { next }
{
    k = $1; v = $0
    sub(/^[ \t]*[^ \t]+[ \t]*/, "", v); sub(/[ \t]+$/, "", v)
    if (v == "") v = "-"
    if (k == "initrd") { n = split(v, part, /[ \t]+/)
        for (i = 1; i <= n; i++) print file "\t" k "\t" part[i] }
    else print file "\t" k "\t" v
}
END { if (file != "") print file "\tend\t-" }'

bls_scan() {
    find "$ROOT$1/." ! -name . -prune -type f -name '*.conf' \
        -exec awk "$AWK_BLS" {} + 2>/dev/null | sed 's|/\./|/|'
}

# check_bls: entries of the UAPI Group's Boot Loader Specification, and the
# files they start.
check_bls() {
    total=0
    invalid=""
    missing=""
    uki=0
    # Several of these are often the same directory.
    boots=$(in_dirs /boot /efi /boot/efi; printf '%s' "$DIRS")
    printf '%s\n' "$boots" >"$T/boots"
    while IFS= read -r boot; do
        [ -n "$boot" ] || continue
        set +f
        for file in "$ROOT$boot"/EFI/Linux/*.efi; do
            [ -f "$file" ] && uki=$((uki + 1))
        done
        set -f
        if exists -d "$boot/loader/entries" && [ ! -r "$ROOT$RESOLVED" ]; then
            report INFO bls "Boot loader entries in $boot are not checked (reading them needs root)"
            continue
        fi
        [ "$have_awk" = 1 ] || continue
        in_dirs "$boot/loader/entries"
        each_dir bls_scan >"$T/bls"
        starts=0
        while IFS=$TAB read -r file key value; do
            name=${file##*/}
            case $key in
            linux | efi | uki | initrd | devicetree)
                [ "$key" = initrd ] || [ "$key" = devicetree ] || starts=1
                # GRUB also puts variables here.
                case $value in
                *'$'* | -) continue ;;
                esac
                # Relative to the partition, or to / when /boot is not one.
                if gone "$boot/$value" && gone "/$value"; then
                    missing="$missing$name ($value)$NL"
                fi
                ;;
            uki-url) starts=1 ;;
            end)
                total=$((total + 1))
                [ "$starts" = 1 ] || invalid="$invalid$name (no linux or efi)$NL"
                case $name in
                *[!A-Za-z0-9+._-]*) invalid="$invalid$name (characters outside A-Z a-z 0-9 + - _ .)$NL" ;;
                esac
                starts=0
                ;;
            esac
        done <"$T/bls"
    done <"$T/boots"
    if [ "$total" -gt 0 ]; then
        report_list FAIL bls-valid "Boot loader entries are valid ($total)" \
            "Boot loader entries the Boot Loader Specification does not allow" "$invalid" \
            "Each entry needs a linux, efi or uki line."
        report_list WARN bls-files "The kernels and initrds of the boot loader entries exist" \
            "Boot loader entries whose files are missing" "$missing" \
            "Remove the entry, or reinstall its kernel."
    fi
    [ "$uki" = 0 ] || report PASS uki "Unified kernel images in EFI/Linux ($uki)"
}

check_boot() {
    section boot "Boot and kernel" \
        "common practice; FHS 3.5, Boot Loader Specification, depmod(8)"

    if exists -x /sbin/init; then
        if [ "$INIT" = /sbin/init ] || [ "$INIT" = /usr/sbin/init ]; then
            report PASS init "init (/sbin/init)"
        else
            report PASS init "init (/sbin/init is $INIT)"
        fi
    elif live && [ "$PROFILE" = system ] && [ -r /proc/1/comm ]; then
        report WARN init "No /sbin/init, which the kernel starts by default (running: $(cat /proc/1/comm))" \
            "Link /sbin/init to the init system."
    else
        report "$L_BOOT" init "No init (/sbin/init)" \
            "Install an init system, such as systemd, OpenRC, runit or s6."
    fi

    kernels=$({
        matching /boot 'vmlinu[xz]*' 'Image*' 'kernel*' '*/linux'
        matching / vmlinuz
        matching /usr/lib/modules '*/vmlinuz'
    } | grep -c .)
    set +f
    versions=""
    no_dep=""
    in_dirs /usr/lib/modules /lib/modules
    while IFS= read -r dir; do
        [ -n "$dir" ] || continue
        for m in "$ROOT$dir"/*/kernel; do
            [ -d "$m" ] || continue
            m=${m%/kernel}
            versions="$versions ${m##*/}"
            [ -f "$m/modules.dep" ] || [ -f "$m/modules.dep.bin" ] ||
                no_dep="$no_dep${m##*/}$NL"
        done
    done <<EOF
$DIRS
EOF
    set -f
    initramfs=$(matching /boot 'initramfs*' 'initrd*' '*/initrd*' |
        sed 's|.*/||' | tr '\n' ' ')
    initramfs=${initramfs% }
    if [ "$kernels" -gt 0 ]; then
        report PASS kernel "Kernel images ($kernels)"
    else
        report INFO kernel "No kernel image in /boot or /usr/lib/modules (fine for containers)"
    fi
    if [ -n "$versions" ]; then
        report PASS modules "Kernel modules for:$versions"
        report_list WARN modules-dep "modules.dep exists for each kernel" \
            "Kernels whose modules cannot be loaded by name (no modules.dep)" "$no_dep" \
            "Run depmod VERSION (depmod -b DIR VERSION for a root)."
    else
        report INFO modules "No kernel modules in /usr/lib/modules (fine for containers)"
    fi
    if [ -n "$initramfs" ]; then
        report PASS initramfs "initramfs in /boot: $initramfs"
    else
        report INFO initramfs "No initramfs in /boot"
    fi
    check_any INFO bootloader "Boot loader tools" "" grub-install grub2-install \
        bootctl limine refind-install syslinux efibootmgr zipl
    check_bls
}

# --- POSIX.1-2024 utilities -------------------------------------------------

check_posix_utilities() {
    section posix-utilities "POSIX utilities" \
        "POSIX.1-2024 (Issue 8), Shell and Utilities volume, chapter 3"

    # The Issue 8 utilities by margin code: no code (every system), UP (User
    # Portability), SD/CD (software and C-language development), XSI (X/Open
    # System Interfaces), FR (FORTRAN) and UU (UUCP). XCU 1.7 requires every
    # one as a file, not only as a shell built-in, except the intrinsic
    # utilities.
    check_cmds "$L_REQ" essential "Base utilities everything relies on" \
        "Install coreutils, findutils, grep, sed, awk, diffutils, procps and util-linux." \
        sh awk basename cat chgrp chmod chown cksum cmp cp cut date dd df diff \
        dirname du echo env expr false find grep head id kill ln ls mkdir mv \
        od printf ps pwd rm rmdir sed sleep sort tail tee test touch tr true \
        uname uniq wc xargs
    check_cmds "$L_SYS" base "Base utilities" \
        "Install the packages that ship them (each is required by POSIX)." \
        at batch bc comm csplit ed expand file fold gencat getconf iconv \
        join locale localedef logger logname lp m4 mkfifo newgrp nice nohup \
        paste patch pathchk pax pr renice split stty tabs time tput tsort \
        tty unexpand uudecode uuencode who write
    check_cmds "$L_SYS" new "Base utilities new in Issue 8" \
        "Install coreutils and gettext." \
        gettext msgfmt ngettext readlink realpath timeout
    check_cmds "$L_SYS" user "User Portability (UP)" \
        "Install the packages that ship them." \
        crontab ex mailx man mesg more talk vi
    check_cmds INFO development "Software development (SD, CD)" "" \
        ar c17 ctags lex make nm strings strip xgettext yacc
    check_cmds INFO xsi "X/Open System Interfaces (XSI)" "" \
        admin cal cflow compress cxref delta fuser get ipcrm ipcs link nl prs \
        rmdel sact sccs uncompress unget unlink val what zcat
    check_cmds INFO other "FORTRAN (FR) and UUCP (UU)" "" asa uucp uustat uux

    if live; then
        # The intrinsic utilities (1.7); only a running shell can be asked.
        # shellcheck disable=SC2016 # that shell expands it
        missing=$("$SH" -c 'for b in alias bg cd command fc fg getopts hash \
            jobs kill read type ulimit umask unalias wait; do
                PATH=/nonexistent command -v "$b" >/dev/null 2>&1 || echo "$b"
            done' 2>/dev/null)
        # The User Portability option has bg, fc, fg and jobs.
        optional=$(printf '%s\n' "$missing" | grep -Ex 'bg|fc|fg|jobs')
        missing=$(printf '%s\n' "$missing" | grep -Evx 'bg|fc|fg|jobs')
        report_list FAIL intrinsic "$SH provides the intrinsic utilities" \
            "$SH lacks intrinsic utilities" "$missing" "Use a POSIX shell as /bin/sh."
        report_list WARN intrinsic-user "" \
            "$SH lacks the intrinsic utilities of the User Portability option" "$optional" \
            "Use a shell built with history and job control."
    fi
}

# --- POSIX behaviour --------------------------------------------------------

# behaves ID DESCRIPTION EXPECTED SCRIPT [UTILITY...]: runs SCRIPT with the
# system's sh in the C locale and compares its output with EXPECTED. $T is a
# directory it may write to. Skipped when one of the UTILITY commands is
# missing (the utilities section reports that).
behaves() {
    behaves_as FAIL "" "$@"
}

# The same for what Issue 8 (2024) added: a warning, as systems made before
# it are not broken.
behaves_new() {
    behaves_as WARN " (new in POSIX.1-2024)" "$@"
}

behaves_as() {
    b_level=$1 b_note=$2 b_id=$3 b_desc=$4 b_expected=$5 b_script=$6
    shift 6
    for b_cmd in "$@"; do
        if ! has_cmd "$b_cmd"; then
            report INFO "$b_id" "$b_desc: skipped, $b_cmd is missing"
            return 0
        fi
    done
    b_out=$(cd "$T/work" && T=$T/work "$SH" -c "$b_script" 2>/dev/null </dev/null)
    if [ "$b_out" = "$b_expected" ]; then
        report PASS "$b_id" "$b_desc"
    else
        report "$b_level" "$b_id" "$b_desc$b_note (expected \"$b_expected\", got \"$b_out\")" \
            "Update or replace the utility."
    fi
}

# The scripts are single-quoted on purpose: the system's sh expands them.
# shellcheck disable=SC2016
check_posix_behaviour() {
    section posix-behaviour "POSIX behaviour" \
        "POSIX.1-2024 requirements of the shell and utilities, checked by running them"
    if ! live; then
        report INFO skipped "Skipped: --root runs nothing from the root"
        return 0
    fi
    mkdir "$T/work"

    behaves sh-arithmetic "sh: arithmetic expansion" "7 10 1" \
        'echo $((1 + 2 * 3)) $((0xa)) $((3 > 2 && 1))'
    behaves sh-parameters "sh: parameter expansion operators" "b.c a def 3" \
        'f=a/b.c; unset u; n=abc; echo "${f##*/} ${f%%/*} ${u:-def} ${#n}"'
    behaves sh-substitution "sh: nested command substitution" "a b" \
        'echo "$(echo a $(echo b))"'
    behaves sh-case "sh: case with patterns" "yes class" \
        'case abc in a*c) printf "yes ";; esac; case 5 in [[:digit:]]) echo class;; esac'
    behaves sh-functions "sh: functions and return status" 3 'f() { return 3; }; f; echo $?'
    behaves sh-getopts "sh: getopts" "a:x b" \
        'set -- -a x -b; while getopts a:b o; do case $o in a) printf "a:%s " "$OPTARG";; b) echo b;; esac; done'
    behaves sh-read "sh: read -r keeps backslashes" 'a\b' \
        'printf "a\\\\b\n" | { read -r v; printf "%s" "$v"; }'
    behaves sh-heredoc "sh: here-documents, quoted and with tabs" 'x 1
$((1))' 'cat <<E
x $((1))
E
cat <<-"E"
	$((1))
	E'
    behaves sh-nounset "sh: set -u fails on an unset variable" fail \
        'set -u; (echo "$undefined_variable") 2>/dev/null || echo fail'
    behaves sh-errexit "sh: set -e exits, but not in a condition" "a 1" \
        '(set -e; if false; then :; fi; printf "a "; false; echo no); echo $?'
    behaves sh-trap "sh: trap on EXIT and on a signal" "term bye" \
        'trap "echo bye" EXIT; trap "printf \"term \"" TERM; kill -TERM $$; :'
    behaves sh-arguments "sh: \"\$@\" keeps arguments, \$* joins them with IFS" "2 a b:c" \
        'set -- "a b" c; n=$#; IFS=:; echo "$n $*"'
    behaves sh-splitting "sh: field splitting with IFS" "3 b" \
        'IFS=:; v=a:b:c; set -- $v; echo "$# $2"'
    behaves sh-glob "sh: pathname expansion" "g1 g2 gx*" \
        'mkdir g && cd g && : >g1 && : >g2 && echo g[0-9] gx*'
    behaves sh-redirection "sh: redirection and noclobber" "err kept" \
        'echo kept >r; { echo err >&2; } 2>&1 | tr "\n" " "; (set -C; echo no >r) 2>/dev/null; cat r'
    behaves sh-wait "sh: wait returns a background job's status" 5 '(exit 5) & wait $!; echo $?'
    behaves sh-command "sh: command -v and command -p" "cd ok" \
        'printf "%s " "$(command -v cd)"; command -p echo ok'
    behaves printf "printf: formats and escapes" "0042|ff|a	b|   x|3." \
        'printf "%04d|%x|%b|%4s|%#.0f" 42 255 "a\\tb" x 3 2>/dev/null || :' printf
    behaves test "test: string, integer and file operators" ok \
        'test -n a && test 2 -gt 1 && test -d / && ! test -e nothing && ln -s / t && test -L t && echo ok'
    behaves expr "expr: arithmetic and matching" "5 3 b" \
        'echo "$(expr 2 + 3) $(expr abc : "a.*") $(expr abc : "a\(.\)c")"' expr
    behaves basename "basename and dirname" "c b /a . /" \
        'echo "$(basename /a/b/c.h .h) $(basename /a/b/) $(dirname /a/b) $(dirname a) $(dirname /)"'
    behaves cut "cut: fields and characters" "b cd a:c" \
        'echo "$(echo a:b:c | cut -d: -f2) $(echo abcd | cut -c3-) $(echo a:b:c | cut -d: -f1,3)"' cut
    behaves tr "tr: delete, squeeze, ranges and classes" "ac b ABC x" \
        'echo "$(echo abc | tr -d b) $(echo bbb | tr -s b) $(echo abc | tr a-c A-C) $(printf "x 1" | tr -cd "[:alpha:]")"' tr
    behaves sed "sed: addresses, groups and hold space" "X2 ba 2,1" \
        'echo "$(printf "1\n2\n" | sed -n "2s/^/X/p") $(echo ab | sed "s/\(a\)\(b\)/\2\1/") $(printf "1\n2\n" | sed -n "1h;2{G;s/\n/,/;p;}")"' sed
    behaves awk "awk: fields, arrays, functions and printf" "3.50 2 a-b 3 X" \
        'echo "1 2.5" | awk "function f(s) { return toupper(s) } { n = split(\"a-b\", p, \"-\"); c[\"x\"] = 3; printf \"%.2f %d %s %d %s\n\", \$1 + \$2, n, p[1] \"-\" p[2], c[\"x\"], f(\"x\") }"' awk
    behaves awk-variables "awk: -v, ENVIRON, gsub and match" "v e b.b. 2,1" \
        'E=e awk -v v=v "BEGIN { s = \"baba\"; gsub(/a/, \".\", s); match(\"xyz\", /y/); print v, ENVIRON[\"E\"], s, RSTART \",\" RLENGTH }"' awk
    behaves sort "sort: keys, reverse, unique and check" "2 b|10 a|b|a|a|no" \
        '{ printf "10 a\n2 b\n" | sort -n -k1,1; printf "a\nb\n" | sort -r; printf "a\na\n" | sort -u; printf "b\na\n" | sort -c 2>/dev/null || echo no; } | paste -sd"|" -' sort paste
    behaves uniq "uniq and wc" "2 1 b 3" \
        'echo $(printf "a\na\nb\n" | uniq | wc -l) $(printf "a\na\nb\n" | uniq -u | uniq -c) $(printf abc | wc -c)' uniq wc
    behaves grep-ere "grep: extended expressions and counts" "2 1" \
        'echo "$(printf "a+\nab\naab\n" | grep -Ec "^a+b$") $(printf "a\nb\n" | grep -vc a)"' grep
    behaves grep-fixed "grep: fixed strings and whole lines" "a+" \
        'printf "a+\na+b\n" | grep -Fx "a+"' grep
    behaves grep-status "grep: exit status" "0 1 2" \
        'echo a | grep -q a; a=$?; echo a | grep -q b; b=$?; grep a nothing 2>/dev/null; [ $? -gt 1 ] && c=2; echo $a $b $c' grep
    behaves head-tail "head and tail" "2 9 2" \
        'echo "$(printf "1\n2\n3\n" | head -n 2 | tail -n 1) $(printf "8\n9\n" | tail -n 1) $(printf "1\n2\n" | tail -n +2)"' head tail
    behaves od "od: bytes in hexadecimal" "61 62" 'echo $(printf ab | od -A n -t x1)' od
    behaves cksum "cksum: the CRC" "4294967295 0 1219131554 3" \
        'echo $(printf "" | cksum) $(printf abc | cksum)' cksum
    behaves join "join: lines with a common field" "a 1 x" \
        'printf "a 1\n" >j1; printf "a x\n" >j2; join j1 j2' join
    behaves comm "comm: lines of one file" b \
        'printf "a\nb\n" >c1; printf "a\n" >c2; comm -23 c1 c2' comm
    behaves find "find: -name, -type, -exec, -prune and -newer" "f/x/y f/x/y new" \
        'mkdir -p f/x f/p; : >f/x/y; : >f/p/y; echo "$(find f -name p -prune -o -type f -print) $(find f/x -type f -exec echo {} +) $(touch -t 200001010000 old; find f/x -type f -newer old -exec echo new \;)"' find
    behaves xargs "xargs: -n and -I" "1 2|3|<a>" \
        '{ printf "1\n2\n3\n" | xargs -n 2 echo; echo a | xargs -I X echo "<X>"; } | paste -sd"|" -' xargs paste
    behaves date "date: TZ and a format" "UTC ok" \
        'case $(date -u +%Y-%m-%dT%H:%M:%S) in [0-9][0-9][0-9][0-9]-[0-1][0-9]-[0-3][0-9]T*:*:*) echo "$(TZ=UTC0 date +%Z) ok";; esac' date
    behaves links "ln: hard and symbolic links" "same l" \
        'echo same >l1; ln l1 l2; ln -s l1 l3; cat l2 | tr "\n" " "; rm l1; test ! -e l3 && test -L l3 && echo l' ln
    behaves cp "cp: -R and -p" "x 2000" \
        'mkdir -p d/e; echo x >d/e/f; touch -t 200001010000 d/e/f; cp -R -p d d2; echo "$(cat d2/e/f) $(find d2 -type f ! -newer d/e/f -exec echo 2000 \;)"' cp find
    behaves mkdir "mkdir: -p and -m" "drwx------" 'mkdir -p -m 700 m/n && ls -ld m/n | cut -c1-10' mkdir
    behaves chmod "chmod: symbolic modes" "-rwxr-x---" \
        ': >h; chmod u=rwx,g=rx,o= h; ls -l h | cut -c1-10' chmod
    behaves rm "rm: -f accepts a missing file" "0 1" \
        'rm -f nothing; a=$?; rm nothing 2>/dev/null </dev/null || b=1; echo $a $b' rm
    behaves mkfifo "mkfifo: a pipe with a name" hi 'mkfifo p; echo hi >p & cat p' mkfifo
    behaves env "env: -i and assignments" "A=1" 'env -i A=1 "$(command -v env)" | grep "^A="' env
    behaves dd "dd: bs, skip and count" cd 'printf abcdef | dd bs=1 skip=2 count=2 2>/dev/null' dd
    behaves dd-conversion "dd: conv=ucase" ABC 'printf abc | dd conv=ucase 2>/dev/null' dd
    behaves tee "tee: copies its input" "a a" 'echo a | tee t1 | tr "\n" " "; cat t1' tee
    behaves umask "umask: -S" "u=rwx,g=rx,o=rx" 'umask 022; umask -S'
    behaves kill "kill: -l names a signal" "TERM" 'kill -l 15'
    behaves diff "diff: -u marks changed lines" "-a +b 1" \
        'echo a >d1; echo b >d2p; diff -u d1 d2p >o; s=$?; echo $(grep "^[-+][ab]" o) $s' diff
    behaves cmp "cmp: exit status" "0 1" \
        'echo a >k1; echo a >k2; echo b >k3; cmp -s k1 k2; a=$?; cmp -s k1 k3; echo $a $?' cmp
    behaves patch "patch: applies a diff" b \
        'printf "a\n" >pa; printf "b\n" >pb; diff -u pa pb >pd; patch pa <pd >/dev/null && cat pa' patch diff
    behaves split "split and csplit" "a b|1" \
        'printf "a\nb\n" >s; split -l 1 s sp; echo "$(cat spaa) $(cat spab)|$(csplit -s s /b/ && grep -c a xx00)"' split csplit
    behaves fold "fold, expand and unexpand" "abc|def|a       b" \
        'echo "$(printf abcdef | fold -w 3 | paste -sd"|" -)|$(printf "a\tb" | expand)"' fold expand paste
    behaves tsort "tsort: orders pairs" "a b c" 'echo $(printf "a b\nb c\n" | tsort)' tsort
    behaves ed "ed: edits a file from a script" hello \
        'printf "x\n" >e; printf "1c\nhello\n.\nw\nq\n" | ed -s e && cat e' ed
    behaves bc "bc: arbitrary precision" "1267650600228229401496703205376 .33" \
        'echo $(echo "2^100; scale=2; 1/3" | bc)' bc
    behaves m4 "m4: macros" "b 3" 'printf "define(a,b)a eval(1+2)" | m4' m4
    behaves getconf "getconf: PATH and limits" ok \
        'test -n "$(getconf PATH)" && test "$(getconf NAME_MAX /)" -ge 14 && echo ok' getconf
    behaves pathchk "pathchk: -p rejects non-portable names" no \
        'pathchk -p "a*b" 2>/dev/null && echo yes || echo no' pathchk
    behaves locale "locale: lists the POSIX locale" ok \
        'locale -a | grep -qx -e C -e POSIX && echo ok' locale
    behaves iconv "iconv: converts between encodings" c3a9 \
        'printf "\351" | iconv -f ISO-8859-1 -t UTF-8 | od -A n -t x1 | tr -d " \n"' iconv od
    behaves uuencode "uuencode and uudecode" abc \
        'printf abc >u; uuencode u un | uudecode && cat un' uuencode uudecode
    behaves pax "pax: writes and reads an archive" "x/f" \
        'mkdir -p x; : >x/f; pax -w x/f | pax' pax
    behaves make "make: rules, macros and inference" "cc a" \
        'printf "C = cc\nall: a.o\n.SUFFIXES: .c .o\n.c.o:\n\t@echo \$(C) \$*\n" >mf; : >a.c; make -f mf' make
    behaves nice "nice, nohup and time" "a b c" \
        'echo "$(nice echo a) $(nohup echo b 2>/dev/null) $(command -p env time -p echo c 2>/dev/null)"' nice nohup time

    behaves_new sh-pipefail "sh: set -o pipefail" 1 'set -o pipefail && { false | true; echo $?; }'
    behaves_new sh-dollar-quotes "sh: \$'...' quoting" "a	b'" "printf '%s' \$'a\\tb\\''"
    behaves_new sh-case-fallthrough "sh: ;& falls through in case" "a b" \
        'case x in x) printf "a ";& y) echo b;; esac'
    behaves_new sh-read-delimiter "sh: read -d" a 'printf "a\0b\0" | { IFS= read -r -d "" v; echo "$v"; }'
    behaves_new test-files "test: -nt, -ot, -ef and string order" ok \
        ': >n2; touch -t 200001010000 n1; ln n1 n3; test n2 -nt n1 && test n1 -ot n2 && test n1 -ef n3 && test a "<" b && echo ok'
    behaves_new find-print0 "find -print0 and xargs -0" "a b" \
        'mkdir z; : >"z/a b"; cd z; find . -type f -print0 | xargs -0 -n 1 basename' find xargs
    behaves_new find-iname "find: -iname" i/ABC 'mkdir i; : >i/ABC; find i -iname abc' find
    behaves_new xargs-r "xargs: -r runs nothing without input" "" 'printf "" | xargs -r echo no' xargs
    behaves_new sed-ere "sed: -E and the i flag" "b-a X" \
        'echo "$(echo ab | sed -E "s/(a)(b)/\2-\1/") $(echo a | sed "s/A/X/i")"' sed
    behaves_new head-bytes "head: -c" ab 'printf abc | head -c 2' head
    behaves_new rm-directory "rm: -d removes an empty directory" gone \
        'mkdir rd; rm -d rd 2>/dev/null; test -d rd || echo gone' rm
    behaves_new readlink "readlink -n and realpath" "target ok" \
        ': >target; ln -s target link; r=$(realpath link); case $r in */target) echo "$(readlink -n link) ok";; esac' readlink realpath
    behaves_new timeout "timeout: exit status 124" 124 'timeout 0.1 sleep 5; echo $?' timeout
    behaves_new date-epoch "date: %s" ok 'test "$(date +%s)" -gt 1000000000 && echo ok' date
    behaves_new awk-new "awk: nextfile, fflush and delete of an array" "1 0" \
        'printf "1\n2\n" >w; awk "{ a[1]; delete a; n = 0; for (i in a) n++; print \$0, n; fflush(); nextfile }" w' awk
    behaves_new make-new "make: ::=, ?=, +=, != and .PHONY" "a b c" \
        'printf "A ::= a\nB ?= b\nA += \$(B)\nC != echo c\n.PHONY: all\nall:\n\t@echo \$(A) \$(C)\n" >mn; make -f mn' make
    # Not in GNU coreutils and dash yet, so only worth knowing.
    behaves_as INFO " (new in POSIX.1-2024)" printf-numbered "printf: numbered arguments" "b a" \
        "printf '%2\$s %1\$s' a b" printf
    behaves_as INFO " (new in POSIX.1-2024)" tail-reverse "tail: -r" "2 1" 'echo $(printf "1\n2\n" | tail -r)' tail
}

# --- Common Linux utilities -------------------------------------------------

check_utilities() {
    section utilities "Common Linux utilities" "common practice on Arch, Debian and Fedora"

    check_cmds WARN coreutils "coreutils beyond POSIX" "Install coreutils." \
        install mktemp stat sha256sum sha512sum md5sum base64 nproc seq \
        truncate tac chroot mknod shuf sync
    check_cmds "$L_SYS" text "Text tools" "Install less, which and diffutils." \
        less which diff3 sdiff
    check_cmds "$L_SYS" util-linux "util-linux" "Install util-linux." \
        lsblk findmnt blkid fdisk sfdisk losetup mkswap swapon swapoff su \
        login agetty dmesg flock unshare nsenter hwclock wipefs column hexdump \
        lscpu setsid mount umount
    check_cmds "$L_SYS" processes "Processes (procps, psmisc)" "Install procps and psmisc." \
        top free pgrep pkill pidof sysctl uptime watch vmstat killall
    check_cmds "$L_SYS" users "Users and groups (shadow)" "Install shadow." \
        useradd usermod userdel groupadd groupmod groupdel passwd chpasswd \
        chsh gpasswd
    check_cmds "$L_SYS" compression "Compression" "Install the packages of the same names." \
        gzip bzip2 xz zstd tar
    check_cmds INFO compression-more "More compression" "" unzip zip 7z lz4 cpio
    check_cmds "$L_SYS" network "Networking" "Install iproute2, iputils and hostname." \
        ip ss ping hostname
    check_any "$L_SYS" http "HTTP client" "Install curl." curl wget
    check_cmds INFO network-more "More networking" "" dig ssh rsync nc traceroute
    check_any "$L_SYS" tls "TLS toolkit" "Install openssl." openssl gnutls-cli
    check_any INFO openpgp "OpenPGP" "" gpg gpg2 sq
    check_cmds "$L_SYS" kmod "Kernel modules (kmod)" "Install kmod." \
        modprobe lsmod depmod insmod rmmod modinfo
    check_cmds "$L_SYS" filesystems "Filesystems" "Install util-linux and e2fsprogs." \
        fsck mkfs mkfs.ext4 e2fsck
    check_cmds "$L_SYS" shutdown "Power (FHS 3.16.2 requires shutdown)" \
        "Install the init system's tools." shutdown reboot poweroff
    check_cmds INFO filesystems-more "More filesystems" "" \
        mkfs.vfat mkfs.btrfs mkfs.xfs cryptsetup lvm
    if is_musl; then
        check_cmds "$L_SYS" libc "C library tools" "Install musl's utilities." ldd getent iconv
    else
        check_cmds "$L_SYS" libc "C library tools" "Install the C library's utilities." \
            ldd ldconfig getent iconv
    fi
    check_any "$L_SYS" editor "Editor" "Install a text editor." vi vim nvim nano
    check_any "$L_SYS" manual "Manual page viewer" "Install man-db or mandoc." man mandoc
    check_cmds INFO shells "Shells" "" bash zsh dash fish
    check_cmds INFO toolchain "Developer toolchain" "" cc make pkg-config ld as gdb
    if [ "$HAS_SYSTEMD" = 1 ]; then
        check_cmds WARN systemd "systemd tools" "Install all of systemd." \
            systemctl journalctl loginctl hostnamectl timedatectl localectl \
            busctl systemd-analyze udevadm systemd-sysusers systemd-tmpfiles
        check_cmds INFO systemd-network "systemd network tools" "" resolvectl networkctl
    elif [ "$PROFILE" != container ]; then
        check_any INFO services "Service manager" "" rc-service sv s6-rc dinitctl herd service
        check_any "$L_SYS" devices "Device manager" "Install eudev, udev or mdevd." udevadm mdevd mdev
    fi
    check_any INFO package-manager "Package manager" "" \
        zoi pacman apt dnf dnf5 microdnf zypper apk xbps-install emerge nix-env guix eopkg
}

# --- POSIX system interfaces ------------------------------------------------

# compile_syscheck CC SOURCE OUTPUT: builds the C helper with the newest C
# standard CC knows.
compile_syscheck() {
    for s_std in c17 c11 c99; do
        # shellcheck disable=SC2086 # CC may carry flags
        $1 "-std=$s_std" -O2 -pthread -o "$3" "$2" -ldl 2>/dev/null && return 0
        # shellcheck disable=SC2086
        $1 "-std=$s_std" -O2 -pthread -o "$3" "$2" 2>/dev/null && return 0
    done
    return 1
}

# run_syscheck: prints the C helper's results for the checked system, or a
# note when it cannot run. The helper must answer from the checked system's
# own C library, so with --root it is compiled and run inside the root by
# the root's compiler; a binary built elsewhere would report the C library
# it was linked against.
SYSCHECK_SRC=$(dirname -- "$0")/syscheck.c
run_syscheck() {
    if live; then
        if [ -n "$SYSCHECK" ]; then
            "$SYSCHECK"
            return
        fi
        for s_cc in cc gcc clang; do
            has_cmd "$s_cc" || continue
            if compile_syscheck "$s_cc" "$SYSCHECK_SRC" "$T/syscheck"; then
                "$T/syscheck"
                return
            fi
        done
        printf 'INFO\tskipped\tC library checks skipped: no working compiler (cc) and no --syscheck\n'
        return 0
    fi
    if [ "$(id -u)" != 0 ]; then
        printf 'INFO\tskipped\tC library checks skipped: checking a --root needs root (chroot)\n'
        return 0
    fi
    s_cc=""
    for s_name in cc gcc clang; do
        has_cmd "$s_name" && s_cc=$CMD_FILE && break
    done
    if [ -z "$s_cc" ]; then
        printf 'INFO\tskipped\tC library checks skipped: the root has no compiler (install @core/base:dev into it)\n'
        return 0
    fi
    if chroot "$ROOT" "$s_cc" -std=c99 -O2 -pthread -o "$ROOT_TMP_IN/syscheck" \
        "$ROOT_TMP_IN/syscheck.c" -ldl >/dev/null 2>&1; then
        chroot "$ROOT" "$ROOT_TMP_IN/syscheck"
        return
    fi
    printf "WARN\tskipped\tThe root's compiler could not build the C helper\n"
}

# prepare_root_tmp: makes a private directory inside the root for the C
# helper, with a name nobody can have prepared a link under. Its path is
# resolved inside the root first, as /tmp may be a link.
prepare_root_tmp() {
    ROOT_TMP_IN=""
    live && return 0
    [ "$(id -u)" = 0 ] && [ -f "$SYSCHECK_SRC" ] || return 0
    resolve_links /tmp
    [ -d "$ROOT$RESOLVED" ] || resolve_links /
    ROOT_TMP=$(mktemp -d "$ROOT${RESOLVED%/}/distro-check.XXXXXX" 2>/dev/null) ||
        ROOT_TMP=""
    [ -n "$ROOT_TMP" ] || return 0
    ROOT_TMP_IN=${ROOT_TMP#"$ROOT"}
    cp "$SYSCHECK_SRC" "$ROOT_TMP/syscheck.c"
}

# The headers of POSIX.1-2024 Base Definitions, chapter 14, without
# devctl.h (Device Control option) and ndbm.h (XSI), which are apart.
POSIX_HEADERS="aio.h arpa/inet.h assert.h complex.h cpio.h ctype.h dirent.h
dlfcn.h endian.h errno.h fcntl.h fenv.h float.h fmtmsg.h fnmatch.h ftw.h
glob.h grp.h iconv.h inttypes.h iso646.h langinfo.h libgen.h libintl.h
limits.h locale.h math.h monetary.h mqueue.h net/if.h netdb.h
netinet/in.h netinet/tcp.h nl_types.h poll.h pthread.h pwd.h regex.h sched.h
search.h semaphore.h setjmp.h signal.h spawn.h stdalign.h stdarg.h
stdatomic.h stdbool.h stddef.h stdint.h stdio.h stdlib.h stdnoreturn.h
string.h strings.h sys/ipc.h sys/mman.h sys/msg.h sys/resource.h sys/select.h
sys/sem.h sys/shm.h sys/socket.h sys/stat.h sys/statvfs.h sys/time.h
sys/times.h sys/types.h sys/uio.h sys/un.h sys/utsname.h sys/wait.h syslog.h
tar.h termios.h tgmath.h threads.h time.h uchar.h unistd.h utmpx.h wchar.h
wctype.h wordexp.h"

# compiles HEADER...: whether a program that includes them all compiles.
compiles() {
    for o_header in "$@"; do
        printf '#include <%s>\n' "$o_header"
    done >"$T/h.c"
    echo 'int main(void) { return 0; }' >>"$T/h.c"
    # shellcheck disable=SC2086 # CC_CMD may carry flags
    $CC_CMD ${CC_ROOT:+"$CC_ROOT"} "$CC_STD" -D_XOPEN_SOURCE=800 -fsyntax-only \
        "$T/h.c" >/dev/null 2>&1
}

check_headers() {
    if [ -z "$CC_CMD" ]; then
        report INFO headers "Headers not checked: pass --cc (just distro-check passes clang)"
        return 0
    fi
    if ! exists -f /usr/include/stdio.h; then
        report INFO headers "Headers not checked: no /usr/include/stdio.h (install the C library's development files; @core/base:dev on ZoiOS)"
        return 0
    fi
    CC_ROOT=""
    live || CC_ROOT=--sysroot=$ROOT
    CC_STD=""
    for std in c17 c11; do
        CC_STD=-std=$std
        compiles stdio.h && break
        CC_STD=""
    done
    if [ -z "$CC_STD" ]; then
        report WARN headers "$CC_CMD cannot compile a program that includes stdio.h" \
            "Give a working compiler with --cc."
        return 0
    fi
    # All at once, and one by one only if that fails.
    # shellcheck disable=SC2086 # a list
    set -- $POSIX_HEADERS
    missing=""
    if ! compiles "$@"; then
        for h in "$@"; do
            compiles "$h" || missing="$missing$h$NL"
        done
    fi
    report_list WARN headers "POSIX headers compile ($#/$#, ${CC_STD#-std=})" \
        "POSIX headers that are missing or do not compile" "$missing" \
        "Install the C library's development files."
    for h in ndbm.h devctl.h; do
        case $h in
        ndbm.h) note="XSI; gdbm has it" ;;
        *) note="Device Control option, new in POSIX.1-2024" ;;
        esac
        if compiles "$h"; then
            report PASS "header-${h%.h}" "$h compiles ($note)"
        else
            report INFO "header-${h%.h}" "No $h ($note)"
        fi
    done
    CC_STD=-std=c23
    if compiles stdio.h stdbit.h stdckdint.h; then
        report PASS c23 "$CC_CMD compiles C23, with stdbit.h and stdckdint.h"
    else
        report INFO c23 "$CC_CMD or the C library does not support C23 yet"
    fi
}

check_posix_interfaces() {
    section posix-interfaces "POSIX system interfaces" \
        "POSIX.1-2024 Base Definitions (limits, options, headers) and System Interfaces"

    if [ -n "$SYSCHECK" ] && live && { [ ! -f "$SYSCHECK" ] || [ ! -x "$SYSCHECK" ]; }; then
        report FAIL syscheck "--syscheck $SYSCHECK is not an executable file" "Give the built helper."
    elif { live && [ -n "$SYSCHECK" ]; } || [ -f "$SYSCHECK_SRC" ]; then
        prepare_root_tmp
        run_syscheck >"$T/syscheck.out" 2>"$T/syscheck.err"
        status=$?
        [ -z "$ROOT_TMP" ] || rm -rf "$ROOT_TMP"
        ROOT_TMP=""
        while IFS=$TAB read -r level id message; do
            case $level in
            PASS | FAIL | WARN | INFO)
                # A helper built from an older source prints no ID.
                [ -n "$message" ] || { message=$id; id=syscheck; }
                report "$level" "$id" "$message"
                ;;
            esac
        done <"$T/syscheck.out"
        if [ "$status" != 0 ]; then
            report FAIL syscheck "The C helper failed (exit $status): $(sed 3q "$T/syscheck.err" | tr '\n' ' ')" \
                "Build it with the system's own compiler and C library."
        fi
    elif live && has_cmd getconf; then
        # Without the C helper, getconf(1) answers the main questions.
        v=$(getconf _POSIX_VERSION 2>/dev/null)
        case $v in '' | *[!0-9]*) v=0 ;; esac
        if [ "$v" -ge 200809 ]; then
            report PASS posix-version "POSIX.1 version $v (getconf)"
        else
            report FAIL posix-version "POSIX.1 version $v, older than POSIX.1-2008 (getconf)" \
                "Update the C library."
        fi
        v=$(getconf _XOPEN_VERSION 2>/dev/null)
        case $v in '' | *[!0-9]*) v=0 ;; esac
        if [ "$v" -ge 700 ]; then
            report PASS xopen-version "X/Open (SUS) version $v (getconf)"
        else
            report WARN xopen-version "X/Open (SUS) version $v (getconf)" "Update the C library."
        fi
        report INFO skipped "Options and limits not checked: $SYSCHECK_SRC not found, and no --syscheck"
    else
        report INFO skipped "C library checks skipped: $SYSCHECK_SRC not found, and no --syscheck"
    fi
    check_headers
}

# --- Programs ---------------------------------------------------------------

# interpreters DIR: "SCRIPT TAB FIRST LINE" for the scripts in DIR that every
# user can read (awk stops at a file it cannot open).
interpreters() {
    # shellcheck disable=SC2016
    find "$ROOT$1/." ! -name . -prune -type f -perm -0004 -exec awk \
        'FNR == 1 && /^#!/ { print FILENAME "\t" substr($0, 3, 200) } { nextfile }' \
        {} + 2>/dev/null | sed 's|/\./|/|'
}

check_scripts() {
    DIRS=$BIN_DIRS
    each_dir interpreters >"$T/scripts"
    bad=""
    total=0
    while IFS=$TAB read -r file line; do
        total=$((total + 1))
        # shellcheck disable=SC2086 # the kernel splits at spaces
        set -- $line
        interpreter=${1:-}
        case $interpreter in
        */env)
            program_gone "$interpreter" || {
                shift
                while [ $# -gt 0 ]; do
                    case $1 in -* | *=*) shift ;; *) break ;; esac
                done
                interpreter=${1:-}
            }
            ;;
        esac
        [ -n "$interpreter" ] || continue
        case $interpreter in
        # A placeholder, or one relative to where it is run.
        *[!A-Za-z0-9./_+-]*) continue ;;
        esac
        program_gone "$interpreter" && bad="$bad${file##*/} ($interpreter)$NL"
    done <"$T/scripts"
    report_list WARN interpreters "The interpreters of the scripts in the command directories exist ($total)" \
        "Scripts whose interpreter does not exist" "$bad" "Install the interpreter."
}

# library_dirs: the directories the loader searches: the standard ones and
# those of ld.so.conf(5), or of musl's path file.
library_dirs() {
    printf '%s\n' /lib /lib64 /usr/lib /usr/lib64 /lib32 /usr/lib32 \
        /usr/libx32 /usr/local/lib /usr/local/lib64
    matching /usr/lib '*-linux-gnu*' '*-linux-musl*'
    {
        read_file /etc/ld.so.conf
        in_dirs /etc/ld.so.conf.d
        each_dir find_conf '*.conf' | while IFS= read -r j_file; do
            cat "$j_file" 2>/dev/null
        done
        for j_arch in x86_64 aarch64 i386 armhf riscv64 powerpc64le s390x loongarch64; do
            read_file "/etc/ld-musl-$j_arch.path" | tr ':' '\n'
        done
    } | sed 's/#.*//; s/[[:space:]]*$//' | grep '^/'
}

list_names() {
    # A link to a file that is gone is no library.
    set +f
    for l_file in "$ROOT$1"/*; do
        [ ! -L "$l_file" ] || exists -e "$1/${l_file##*/}" || continue
        printf 'L %s\n' "${l_file##*/}"
    done
    set -f
}

elf_files() {
    find "$ROOT$1/." ! -name . -prune -type f -perm -0004 \
        \( -perm -0100 -o -name '*.so*' \) -exec readelf -Wld "$RESULTS" {} + \
        2>/dev/null | sed -n 's|/\./|/|; s/^File: \(.*\)$/F \1/p
            s/.*(NEEDED).*\[\(.*\)\].*/N \1/p
            s/.*(R\(UN\)\{0,1\}PATH).*\[\(.*\)\].*/R \2/p
            s/.*program interpreter: \(.*\)\].*/I \1/p'
}

# check_libraries: that the libraries and the loader every program and
# library asks for exist. readelf only reads the files; ldd would run them.
check_libraries() {
    if ! command -v readelf >/dev/null 2>&1; then
        report INFO libraries "Libraries are not checked: readelf (binutils) is missing"
        return 0
    fi
    list=$(library_dirs)
    IFS=$NL
    # shellcheck disable=SC2086 # one directory per line
    in_dirs $list
    IFS=" $TAB$NL"
    lib_dirs=$DIRS
    each_dir list_names >"$T/names"
    in_dirs /usr/libexec
    DIRS=$BIN_DIRS$NL$DIRS$NL$lib_dirs
    # A directory may be in both lists.
    DIRS=$(printf '%s\n' "$DIRS" | awk 'NF && !seen[$0]++')
    # shellcheck disable=SC2016
    each_dir elf_files | awk -v names="$T/names" '
        BEGIN { while ((getline line < names) > 0) have[substr(line, 3)] = 1 }
        function flush_file(  i) {
            for (i = 1; i <= n; i++) if (!(need[i] in have) && need[i] !~ /^\//)
                print file "\t" need[i] "\t" (path == "" ? "-" : path)
            n = 0; path = ""
        }
        $1 == "F" { flush_file(); file = substr($0, 3); files++ }
        $1 == "N" { need[++n] = substr($0, 3) }
        $1 == "R" { path = substr($0, 3) }
        $1 == "I" { loader[substr($0, 3)] = file }
        END { flush_file()
            for (l in loader) print loader[l] "\t" l "\tloader" }' >"$T/needed"
    bad=""
    while IFS=$TAB read -r file lib path; do
        file=${file#"$ROOT"}
        if [ "$path" = loader ]; then
            gone "$lib" && bad="$bad${file} ($lib)$NL"
            continue
        fi
        found=0
        if [ "$path" != - ]; then
            origin=${file%/*}
            IFS=:
            for dir in $path; do
                case $dir in
                \$ORIGIN*) dir=$origin${dir#\$ORIGIN} ;;
                \$\{ORIGIN\}*) dir=$origin${dir#\$\{ORIGIN\}} ;;
                esac
                exists -e "$dir/$lib" && found=1
            done
            IFS=" $TAB$NL"
        fi
        [ "$found" = 1 ] || bad="$bad$file ($lib)$NL"
    done <"$T/needed"
    report_list WARN libraries "Every program and library finds the libraries it needs" \
        "Programs that need a library or loader that does not exist" "$bad" \
        "Install the library, or rebuild the program."
}

check_programs() {
    section programs "Programs" \
        "common practice; execve(2), ld.so(8), elf(5)"
    DIRS=$BIN_DIRS
    report_list WARN broken-commands "No broken links among the commands" \
        "Commands that are broken links" "$(each_dir dangling)" \
        "Remove the link, or install what it points to."
    in_dirs /lib /lib64 /usr/lib /usr/lib64
    report_list WARN broken-libraries "No broken links among the libraries" \
        "Broken links in the library directories" "$(each_dir dangling)" \
        "Remove the link, or install what it points to."
    if [ "$have_awk" = 0 ]; then
        report INFO interpreters "The interpreters of scripts are not checked: awk is missing"
        return 0
    fi
    check_scripts
    if [ "$DEEP" = 1 ]; then
        check_libraries
    else
        report INFO libraries "The libraries programs need are not checked (use --deep)"
    fi
}

# --- Permissions and security -----------------------------------------------

# scan_dir DIR: "KIND FILE" for the files under DIR with unusual permissions,
# without leaving its file system or entering what belongs to users and other
# systems. "-o ! -name ''" is true for every file, so each test is made
# whatever the one before it said.
scan_dir() {
    (
        cd "$ROOT$1" 2>/dev/null || exit 0
        # shellcheck disable=SC2086 # words of a find(1) expression
        find . -xdev \( -path ./proc -o -path ./sys -o -path ./dev -o \
            -path ./run -o -path ./home -o -path ./var/home -o -path ./media -o \
            -path ./mnt -o -path ./tmp -o -path ./var/tmp -o \
            -path ./var/lib/containers -o -path ./var/lib/docker -o \
            -path ./.snapshots \) -prune -o \
            \( -type f -perm -0002 -exec printf 'write %s\n' {} + -o ! -name '' \) \
            \( -type d -perm -0002 ! -perm -1000 -exec printf 'sticky %s\n' {} + -o ! -name '' \) \
            \( -type f \( -perm -4000 -o -perm -2000 \) -exec printf 'setuid %s\n' {} + -o ! -name '' \) \
            ${OWNER_TEST:-! -name ''} 2>/dev/null
    ) | while read -r c_kind c_file; do
        c_file=${c_file#.}
        printf '%s %s\n' "$c_kind" "${1%/}$c_file"
    done
}

# found KIND: the files scan_dir listed as KIND.
found() { sed -n "s/^$1 //p" "$T/scan" | sort -u; }

# id_tests OPTION FILE: find(1) tests for an ID (-user or -group) that FILE
# does not have.
id_tests() {
    read_file "$2" | cut -d: -f3 | grep -E '^[0-9]+$' | sort -u |
        sed "s/^/! $1 /"
}

# user_files DIR: the files in DIR that a normal user owns.
user_files() {
    # shellcheck disable=SC2012 # the columns before the name are fixed
    ls -ln "$ROOT$1" 2>/dev/null | awk -v dir="$1" \
        '/^-/ && $3 >= 1000 && $3 < 65534 { print dir "/" $9 }'
}

check_files() {
    if [ "$DEEP" = 1 ]; then
        scope="the whole file system"
        DIRS=/
        # Those that are file systems of their own.
        for dir in /usr /var /boot /etc /opt; do
            mounted "$ROOT$dir" && DIRS="$DIRS$NL$dir"
        done
    else
        scope="/etc and the command directories"
        in_dirs /etc
        DIRS="$DIRS$NL$BIN_DIRS"
    fi
    # Every file is looked at once; OWNER_TEST is the last test.
    OWNER_TEST=""
    if [ "$OWNERS" = 1 ] && exists -f /etc/passwd && exists -f /etc/group; then
        if live && find /etc/passwd -prune -nouser >/dev/null 2>&1; then
            # Accounts may come from a directory service.
            OWNER_TEST="( -nouser -o -nogroup )"
        else
            OWNER_TEST="( $(id_tests -user /etc/passwd | tr '\n' ' ') -o $(id_tests -group /etc/group | tr '\n' ' ') )"
        fi
        # One word, as the test is split at spaces.
        OWNER_TEST="$OWNER_TEST -exec printf owner\\040%s\\n {} +"
        # A find without these tests would stop, and so find nothing at all.
        # shellcheck disable=SC2086
        find "$T" -prune $OWNER_TEST >/dev/null 2>&1 || OWNER_TEST=""
    fi
    each_dir scan_dir >"$T/scan"

    report_list FAIL world-writable "No system file can be changed by every user ($scope)" \
        "Files every user can change" "$(found write)" "chmod o-w the files."
    report_list WARN world-writable-directories \
        "World-writable directories are sticky ($scope)" \
        "World-writable directories without the sticky bit" "$(found sticky)" \
        "chmod o-w the directories, or chmod +t them."
    # Not a fault, but the list an administrator should know.
    report_list INFO setuid "No set-user-ID or set-group-ID programs" \
        "Programs that run as another user or group (set-user-ID, set-group-ID)" \
        "$(found setuid)"
    if [ "$OWNERS" = 0 ]; then
        report INFO owners "File owners are not checked: the files do not belong to root (unpacked by a normal user?)"
        return 0
    fi
    [ -n "$OWNER_TEST" ] || report INFO owners "File owners are not checked: find or the account files do not allow it"
    [ -z "$OWNER_TEST" ] || report_list WARN owners "Every file belongs to a known user and group ($scope)" \
        "Files whose user or group does not exist" \
        "$(found owner)" \
        "chown them, or add the account (sysusers.d)."
    [ "$have_awk" = 1 ] || return 0
    in_dirs /bin /sbin /usr/bin /usr/sbin
    report_list FAIL command-owners "Every command belongs to root or a system account" \
        "Commands a normal user owns, and so can replace" \
        "$(each_dir user_files)" "chown root:root the files."
}

open_keys() {
    find "$ROOT$1" -type f -perm -0004 \( -name 'ssh_host_*_key' -o \
        -name '*.key' -o -path '*/wireguard/*.conf' -o -name '*.nmconnection' -o \
        -name '*.psk' \) -print 2>/dev/null | while IFS= read -r file; do
        printf '%s\n' "${file#"$ROOT"}"
    done
}

check_keys() {
    # Where private keys are, and nothing else in them should be open.
    in_dirs /etc/ssh /etc/ssl/private /etc/pki/tls/private /etc/wireguard \
        /etc/NetworkManager/system-connections /etc/iwd /var/lib/iwd
    report_list FAIL private-keys "No private key or password file is readable by every user" \
        "Private keys and passwords every user can read" \
        "$(each_dir open_keys)" "chmod 600 the files."
}

# check_leftovers: what must not be copied with an image to many machines,
# or only makes it larger.
check_leftovers() {
    report_list "$L_COPY" host-keys "No SSH host keys in the root" \
        "SSH host keys in the root: every copy would have the same ones" \
        "$(matching /etc/ssh 'ssh_host_*_key')" \
        "Delete them; sshd's key service makes new ones at boot."
    items=""
    # systemd.io/BUILDING_IMAGES lists the first three.
    for file in /var/lib/systemd/random-seed /var/lib/systemd/credential.secret \
        /boot/loader/random-seed /var/lib/dbus/machine-id /root/.bash_history \
        /root/.ash_history /root/.ssh/authorized_keys /etc/hostid; do
        # A link to /etc/machine-id has nothing of its own.
        is_link "$file" && continue
        exists -s "$file" && items="$items$file$NL"
    done
    report_list "$L_COPY" machine-files "No other files of one machine in the root" \
        "Files of one machine in the root" "$items" "Delete them before making the image."
    items=""
    for dir in /var/cache/apt/archives /var/lib/apt/lists /var/cache/dnf \
        /var/cache/libdnf5 /var/cache/yum /var/cache/pacman/pkg \
        /var/cache/zypp/packages /var/cache/apk /var/cache/xbps \
        /var/cache/zoi; do
        exists -d "$dir" || continue
        [ -z "$(find "$ROOT$RESOLVED" -type f -size +100 -print 2>/dev/null | sed 1q)" ] ||
            items="$items$dir$NL"
    done
    report_list INFO package-cache "No package cache in the root" \
        "Package caches in the root, which make an image larger" "$items"
}

# sysctl_value NAME: puts the kernel setting NAME in SYSCTL.
sysctl_value() {
    SYSCTL=""
    s_file=/proc/sys/$(printf '%s' "$1" | tr . /)
    [ -r "$s_file" ] || return 1
    # Some can be opened but not read.
    SYSCTL=$(cat "$s_file" 2>/dev/null)
    [ -n "$SYSCTL" ]
}

check_kernel_security() {
    if [ -r /sys/kernel/security/lsm ]; then
        report INFO lsm "Security modules: $(cat /sys/kernel/security/lsm)"
    fi
    if [ -r /sys/fs/selinux/enforce ]; then
        case $(cat /sys/fs/selinux/enforce) in
        1) report INFO mac "SELinux is enforcing" ;;
        *) report INFO mac "SELinux is permissive (it only logs)" ;;
        esac
    elif [ "$(cat /sys/module/apparmor/parameters/enabled 2>/dev/null)" = Y ]; then
        report INFO mac "AppArmor is enabled"
    else
        report INFO mac "No SELinux or AppArmor"
    fi
    if [ ! -d /sys/firmware/efi ]; then
        report INFO secure-boot "Secure Boot: not a UEFI boot"
    else
        # The last byte of the variable, after 4 bytes of attributes.
        state=$(od -A n -t u1 /sys/firmware/efi/efivars/SecureBoot-8be4df61-93ca-11d2-aa0d-00e098032b8c 2>/dev/null |
            awk '{ v = $NF } END { print v }' 2>/dev/null)
        case $state in
        1) report INFO secure-boot "Secure Boot is on" ;;
        0) report INFO secure-boot "Secure Boot is off" ;;
        *) report INFO secure-boot "Secure Boot: unknown" ;;
        esac
    fi
    # These have a value every distribution uses.
    for spec in kernel.randomize_va_space:2 fs.protected_symlinks:1 fs.protected_hardlinks:1; do
        name=${spec%:*}
        id=$(printf '%s' "$name" | tr '._' '--')
        sysctl_value "$name" || continue
        if [ "$SYSCTL" -ge "${spec#*:}" ] 2>/dev/null; then
            report PASS "$id" "$name = $SYSCTL"
        else
            report WARN "$id" "$name = $SYSCTL (expected ${spec#*:})" \
                "Set it in /etc/sysctl.d (systemd's 50-default.conf does)."
        fi
    done
    settings=""
    for name in kernel.kptr_restrict kernel.dmesg_restrict kernel.yama.ptrace_scope \
        kernel.unprivileged_bpf_disabled kernel.kexec_load_disabled \
        kernel.perf_event_paranoid fs.protected_fifos fs.protected_regular fs.suid_dumpable; do
        sysctl_value "$name" && settings="$settings $name=$SYSCTL"
    done
    [ -z "$settings" ] || report INFO hardening "Kernel hardening settings:$settings"
}

check_security() {
    section security "Permissions and security" \
        "common practice; sshd(8), shadow(5), systemd.io/BUILDING_IMAGES, the kernel's sysctl documentation"
    check_files
    check_keys
    if live; then
        [ "$PROFILE" = container ] || check_kernel_security
    fi
    if ! live || [ "$PROFILE" != system ]; then
        check_leftovers
    fi
}

# --- Runtime ----------------------------------------------------------------

# mounted DIR: whether something is mounted on DIR.
mounted() {
    [ -r /proc/mounts ] || return 1
    while read -r _ m_dir _; do
        [ "$m_dir" = "$1" ] && return 0
    done </proc/mounts
    return 1
}

check_runtime() {
    section runtime "Runtime" "common practice on a running Linux system; FHS 6.1.3"
    if ! live; then
        report INFO skipped "Skipped: --root checks files only"
        return 0
    fi
    PID1=$(cat /proc/1/comm 2>/dev/null)
    [ -z "$PID1" ] || report INFO pid1 "PID 1 is $PID1"

    for m in /proc /sys /dev /run; do
        id=mount-${m#/}
        if mounted "$m"; then
            report PASS "$id" "$m is mounted"
        elif [ "$m" = /run ]; then
            report "$L_SYS" "$id" "/run is not a file system of its own, so it is not emptied at boot (FHS 3.15)" \
                "Mount a tmpfs on it."
        else
            report "$L_REQ" "$id" "$m is not mounted" "Mount it early at boot."
        fi
    done
    for m in /dev/pts /dev/shm; do
        id=mount-$(slug "${m#/}")
        if mounted "$m"; then
            report PASS "$id" "$m is mounted"
        else
            report WARN "$id" "$m is not mounted" "Mount devpts or tmpfs on it."
        fi
    done
    for d in /dev/null /dev/zero /dev/tty /dev/random /dev/urandom /dev/full; do
        id=$(slug "${d#/}")
        if [ -c "$d" ]; then
            report PASS "$id" "$d is a character device"
        else
            case $d in
            /dev/null | /dev/zero | /dev/tty) level=FAIL ;;
            /dev/urandom) level=$L_REQ ;;
            *) level=WARN ;;
            esac
            report "$level" "$id" "$d is missing or not a character device" "Mount devtmpfs on /dev."
        fi
    done
    meta /dev/null
    case $MODE in
    crw-rw-rw-) ;;
    *) report WARN dev-null-mode "/dev/null is not crw-rw-rw- ($MODE)" "chmod 666 /dev/null" ;;
    esac
    for spec in /dev/fd:/proc/self/fd /dev/stdin:/proc/self/fd/0; do
        [ -e "${spec%%:*}" ] ||
            report WARN "$(slug "${spec#/}" | cut -d: -f1)" "${spec%%:*} is missing" \
                "Link it to ${spec#*:}."
    done

    if [ -f /sys/fs/cgroup/cgroup.controllers ]; then
        report PASS cgroup "cgroup v2 (unified hierarchy)"
    else
        report "$L_SYS" cgroup "No cgroup v2 at /sys/fs/cgroup" \
            "Mount cgroup2 there; systemd 258 and newer need it."
    fi
    if sysctl_value user.max_user_namespaces && [ "$SYSCTL" -gt 0 ]; then
        report PASS userns "User namespaces enabled (max $SYSCTL)"
    else
        report INFO userns "User namespaces disabled (bubblewrap and rootless containers need them)"
    fi
    if grep -q '^Seccomp:' /proc/self/status 2>/dev/null; then
        report PASS seccomp "seccomp supported"
    else
        report INFO seccomp "seccomp not supported by the kernel"
    fi
    release=$(uname -r)
    if [ "$PROFILE" != container ]; then
        if [ -d "/usr/lib/modules/$release" ] || [ -d "/lib/modules/$release" ]; then
            report PASS running-modules "Modules for the running kernel ($release)"
        elif [ ! -e /proc/modules ]; then
            report INFO running-modules "The running kernel $release has no loadable modules"
        else
            report WARN running-modules "No modules for the running kernel $release (after a kernel update, reboot)" \
                "Reboot, or reinstall the kernel."
        fi
    fi
    if has_cmd getent; then
        if getent hosts localhost >/dev/null 2>&1; then
            report PASS localhost "localhost resolves"
        else
            report "$L_SYS" localhost "localhost does not resolve (getent hosts localhost)" \
                "Add it to /etc/hosts."
        fi
        if getent passwd root >/dev/null 2>&1; then
            report PASS nss "NSS resolves the root account (getent passwd root)"
        else
            report FAIL nss "NSS does not resolve the root account" \
                "Check the passwd line of /etc/nsswitch.conf."
        fi
    else
        report INFO nss "Name lookups are not checked: getent is missing"
    fi

    if [ "$PID1" = systemd ] && has_cmd systemctl; then
        state=$(systemctl is-system-running 2>/dev/null)
        case $state in
        running) report PASS systemd-state "systemd state: running" ;;
        starting | initializing) report INFO systemd-state "systemd state: $state" ;;
        *) report WARN systemd-state "systemd state: ${state:-unknown}" "See systemctl --failed." ;;
        esac
        report_list WARN failed-units "No failed units" "Failed units" \
            "$(systemctl --failed --no-legend --plain 2>/dev/null | cut -d' ' -f1)" \
            "See systemctl status UNIT."
        if has_cmd timedatectl; then
            case $(timedatectl show -p NTPSynchronized --value 2>/dev/null) in
            yes) report PASS clock "Clock is synchronized (NTP)" ;;
            *) report INFO clock "Clock is not synchronized (NTP)" ;;
            esac
        fi
    fi

    if [ "$NETWORK" = 0 ]; then
        report INFO network "Network checks skipped (use --network)"
        return 0
    fi
    if has_cmd getent; then
        if getent hosts example.org >/dev/null 2>&1; then
            report PASS dns "DNS resolves example.org"
        else
            report WARN dns "DNS cannot resolve example.org" "Check /etc/resolv.conf and the connection."
        fi
    fi
    if has_cmd curl; then
        curl -sSfI --max-time 15 https://example.org >/dev/null 2>&1
        status=$?
    elif has_cmd wget; then
        wget -q -T 15 -O /dev/null https://example.org >/dev/null 2>&1
        status=$?
    else
        report INFO https "HTTPS not checked: no curl or wget"
        return 0
    fi
    if [ "$status" = 0 ]; then
        report PASS https "HTTPS works (certificate verified)"
    else
        report WARN https "HTTPS to example.org failed (network or CA bundle)" "Check the connection and ca-certificates."
    fi
}

# --- Output -----------------------------------------------------------------

# Prints the results as JSON, TAP 14 or Markdown. The first file has the
# sections, the second the results.
# shellcheck disable=SC2016
AWK_OUTPUT='
# ("&&": awks differ in what backslashes in a replacement mean.)
function quote(s) {
    gsub(/\\/, "&&", s); gsub(/"/, "\\\"", s)
    return "\"" s "\""
}
# Bytes that are not UTF-8 become "?", as JSON must be UTF-8.
function utf8(s,  i, c, n, k, out, ok) {
    if (s !~ /[^ -~]/) return s
    out = ""
    for (i = 1; i <= length(s); i++) {
        c = substr(s, i, 1)
        if (!(c in code)) { out = out c; continue }
        n = code[c]
        k = n < 194 ? 0 : n < 224 ? 1 : n < 240 ? 2 : n < 245 ? 3 : 0
        ok = k > 0
        for (j = 1; j <= k; j++) {
            c = substr(s, i + j, 1)
            if (!(c in code) || code[c] > 191) ok = 0
            else if (j == 1 && ((n == 224 && code[c] < 160) ||
                (n == 237 && code[c] > 159) || (n == 240 && code[c] < 144) ||
                (n == 244 && code[c] > 143))) ok = 0
        }
        if (ok) { out = out substr(s, i, k + 1); i += k }
        else out = out "?"
    }
    return out
}
function cell(s) { gsub(/\|/, "\\|", s); gsub(/</, "\\&lt;", s); return s }
function counts(s) {
    return "\"pass\": " count[s, "PASS"] + 0 ", \"fail\": " count[s, "FAIL"] + 0 \
        ", \"warn\": " count[s, "WARN"] + 0 ", \"info\": " count[s, "INFO"] + 0
}
BEGIN {
    FS = "\t"
    for (i = 128; i < 256; i++) code[sprintf("%c", i)] = i
}
{ $0 = utf8($0) }
NR == FNR { sections++; sid[NR] = $1; title[NR] = $2; spec[NR] = $3; next }
{
    n++; level[n] = $1; section[n] = $2; id[n] = $3; text[n] = $4
    hint[n] = $5; was[n] = $6
    count[$2, $1]++; count["", $1]++
}
END {
    scored = count["", "PASS"] + count["", "FAIL"] + count["", "WARN"]
    score = scored ? int(count["", "PASS"] * 100 / scored) : 0
    target = utf8(ENVIRON["O_TARGET"]); version = ENVIRON["O_VERSION"]
    profile = ENVIRON["O_PROFILE"]
    if (ENVIRON["O_FORMAT"] == "json") {
        print "{"
        print "  \"tool\": \"distro-check\","
        print "  \"version\": " quote(version) ","
        print "  \"schema\": 1,"
        print "  \"target\": " quote(target) ","
        print "  \"profile\": " quote(profile) ","
        print "  \"summary\": {" counts("") ", \"score\": " score "},"
        print "  \"sections\": ["
        for (i = 1; i <= sections; i++)
            print "    {\"id\": " quote(sid[i]) ", \"title\": " quote(title[i]) \
                ", \"spec\": " quote(spec[i]) ", " counts(sid[i]) "}" (i < sections ? "," : "")
        print "  ],"
        print "  \"results\": ["
        for (i = 1; i <= n; i++) {
            line = "    {\"id\": " quote(id[i]) ", \"section\": " quote(section[i]) \
                ", \"level\": " quote(level[i]) ", \"message\": " quote(text[i])
            if (hint[i] != "") line = line ", \"hint\": " quote(hint[i])
            if (was[i] != "") line = line ", \"accepted\": " quote(was[i])
            print line "}" (i < n ? "," : "")
        }
        print "  ]"
        print "}"
    } else if (ENVIRON["O_FORMAT"] == "tap") {
        print "TAP version 14"
        print "1.." n
        for (i = 1; i <= n; i++) {
            line = text[i]; gsub(/\\/, "&&", line); gsub(/#/, "\\#", line)
            bad = level[i] == "FAIL" || level[i] == "WARN"
            line = (bad ? "not ok " : "ok ") i " - " id[i] ": " line
            # A TODO test may fail without failing the run.
            if (level[i] == "WARN" && ENVIRON["O_STRICT"] != 1) line = line " # TODO warning"
            if (level[i] == "INFO") line = line " # SKIP note"
            print line
            if (hint[i] != "") print "# " hint[i]
        }
    } else {
        print "# distro-check: " target "\n"
        printf "%d passed, %d failed, %d warnings, %d notes (score %d%%, profile %s)\n\n", \
            count["", "PASS"], count["", "FAIL"], count["", "WARN"], count["", "INFO"], score, profile
        print "| Section | Pass | Fail | Warn |\n| --- | --- | --- | --- |"
        for (i = 1; i <= sections; i++)
            printf "| %s | %d | %d | %d |\n", title[i], count[sid[i], "PASS"], \
                count[sid[i], "FAIL"], count[sid[i], "WARN"]
        for (i = 1; i <= sections; i++) {
            shown = 0
            for (j = 1; j <= n; j++) {
                if (section[j] != sid[i]) continue
                if (ENVIRON["O_QUIET"] == 1 && level[j] != "FAIL" && level[j] != "WARN") continue
                if (!shown++) print "\n## " title[i] "\n\n" spec[i] \
                    "\n\n| Result | ID | Message |\n| --- | --- | --- |"
                print "| " level[j] " | `" id[j] "` | " cell(text[j]) \
                    (hint[j] == "" ? "" : "<br>" cell(hint[j])) " |"
            }
        }
    }
}'

# count LEVEL [SECTION]: how many results have LEVEL, in all or in SECTION.
count() { grep -c "^$1$TAB${2:+$2$TAB}" "$RESULTS"; }

print_summary() {
    printf '\n%s== Summary ==%s\n' "$C_HEAD" "$C_OFF"
    while IFS=$TAB read -r id title _; do
        printf '%-48s %3d pass %3d fail %3d warn\n' "$title" \
            "$(count PASS "$id")" "$(count FAIL "$id")" "$(count WARN "$id")"
    done <"$SECTIONS_RUN"
    passed=$(count PASS)
    scored=$((passed + N_WARN + N_FAIL))
    score=0
    [ "$scored" = 0 ] || score=$((passed * 100 / scored))
    printf '\n%s%d passed%s, %s%d failed%s, %s%d warnings%s, %s%d notes%s\n' \
        "$C_PASS" "$passed" "$C_OFF" "$C_FAIL" "$N_FAIL" "$C_OFF" \
        "$C_WARN" "$N_WARN" "$C_OFF" "$C_INFO" "$(count INFO)" "$C_OFF"
    printf 'Score: %d%% (passed out of passed, failed and warnings)\n' "$score"
}

# --- Main -------------------------------------------------------------------

# The system's own sh, for the behaviour checks.
SH=/bin/sh
[ -x "$SH" ] || SH="sh"

if [ "$FORMAT" = text ]; then
    clean "$TARGET"
    [ "$QUIET" = 1 ] ||
        printf '%sChecking %s%s (profile: %s)\n' "$C_HEAD" "$CLEAN" "$C_OFF" "$PROFILE"
fi

# wanted SECTION: whether --section and --skip leave SECTION in.
wanted() {
    case " $SKIP " in *" $1 "*) return 1 ;; esac
    [ -n "$ONLY" ] || return 0
    case " $ONLY " in *" $1 "*) return 0 ;; esac
    return 1
}

printf '%s\n' "$SECTIONS" | cut -d' ' -f1 >"$T/order"
while IFS= read -r name <&3; do
    wanted "$name" || continue
    case $name in
    os-release) check_os_release ;;
    identity) check_identity ;;
    filesystem) check_filesystem ;;
    systemd) check_systemd ;;
    desktop) check_desktop ;;
    accounts) check_accounts ;;
    config) check_config ;;
    locale) check_locale ;;
    boot) check_boot ;;
    posix-utilities) check_posix_utilities ;;
    posix-behaviour) check_posix_behaviour ;;
    utilities) check_utilities ;;
    posix-interfaces) check_posix_interfaces ;;
    programs) check_programs ;;
    security) check_security ;;
    runtime) check_runtime ;;
    esac
done 3<"$T/order"

N_FAIL=$(count FAIL)
N_WARN=$(count WARN)
if [ "$FORMAT" = text ]; then
    print_summary
else
    clean "$TARGET"
    O_TARGET=$CLEAN O_VERSION=$VERSION O_PROFILE=$PROFILE O_FORMAT=$FORMAT \
        O_STRICT=$STRICT O_QUIET=$QUIET \
        awk "$AWK_OUTPUT" "$SECTIONS_RUN" "$RESULTS" || exit 2
fi

[ "$N_FAIL" = 0 ] || exit 1
[ "$STRICT" = 0 ] || [ "$N_WARN" = 0 ] || exit 1
exit 0
