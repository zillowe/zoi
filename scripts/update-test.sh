#!/usr/bin/env bash

# Updates an installed system to the registry of today with a Zoi that is
# about to be released, and checks that it still works.
#
#     scripts/update-test.sh [--installed-first] ZOI
#
# ZOI is the program to test. With --installed-first the system's own Zoi
# tries the update before it, as people do who do not know better: whatever
# it leaves has to be put right.
#
# It CHANGES THE SYSTEM IT RUNS ON: use a container of the last released
# Parlex image, as root. CI does, and a release waits for it.
#
# Checked are, after the update: nothing is left to update or held back;
# every package is still installed, split or moved ones as what they became;
# the programs that ran still run; no program or library misses one it had;
# no link points nowhere. Then all of it again after `zoi transaction undo`,
# which has to bring the packages back or say that it cannot and leave them.
# With nothing to update, a package is installed and that is undone.
#
# Exit status: 0 if all is well, 1 if not, 2 on a usage error.

set -uo pipefail

INSTALLED_FIRST=
if [ "${1:-}" = --installed-first ]; then
  INSTALLED_FIRST=1
  shift
fi
if [ $# -ne 1 ] || [ ! -x "$1" ] || [ "$(id -u)" -ne 0 ]; then
  sed -n '3,9s/^# \{0,1\}//p' "$0" >&2
  exit 2
fi

# Neither the program to test nor the tools of this script may depend on what
# the update does to the system.
W=$(mktemp -d /tmp/update-test.XXXXXX)
cp "$1" "$W/zoi"
ZOI=$W/zoi
mkdir "$W/usr"
cp -a /usr/bin /usr/lib "$W/usr/"
LOADER=$(basename "$(ls /usr/lib/ld-linux-*.so.* | head -n 1)")

# tool PROGRAM ARGS...: runs the copy of a program.
tool() {
  local program=$1
  shift
  "$W/usr/lib/$LOADER" --library-path "$W/usr/lib" "$W/usr/bin/$program" "$@"
}

PROBLEMS=0
problem() {
  PROBLEMS=$((PROBLEMS + 1))
  echo "PROBLEM: $1"
  [ -z "${2:-}" ] || tool sed 's/^/    /' <<<"$2"
}

# run LOG COMMAND...: runs it with its output shown and kept in $W/LOG.
run() {
  local log=$W/$1
  shift
  echo
  echo "\$ ${*/#$W\//}"
  "$@" </dev/null 2>&1 | tool tee "$log"
  return "${PIPESTATUS[0]}"
}

PROGRAMS=(
  "sh -c true" "bash -c true" "ls /" "cat /etc/passwd" "ldconfig -p"
  "getent passwd root" "getent services https" "getent hosts localhost"
  "curl --version" "gpg --version" "git --version" "systemctl --version"
  "dbus-daemon --version" "p11-kit --version" "getfacl /etc/passwd"
  "getfattr /etc/passwd" "tar --version" "zstd --version" "find /etc/passwd"
  "zoi --version"
)

# programs: those that run.
programs() {
  local command
  for command in "${PROGRAMS[@]}"; do
    # shellcheck disable=SC2086 # the words of the command
    $command >/dev/null 2>&1 && echo "$command"
  done
}

# links: those that point nowhere.
links() {
  # Licenses and manuals keep nothing from working.
  tool find /usr /etc /bin /lib /lib64 /sbin -xdev -xtype l \
    -not -path '/usr/share/licenses/*' -not -path '/usr/share/doc/*' \
    2>/dev/null | tool sort
}

# libraries: "FILE LIBRARY" for each library a program or library misses.
libraries() {
  local file
  tool find /usr/bin /usr/lib -maxdepth 1 -type f | while read -r file; do
    # What ldd does. (--list stops at the first one that is missing.)
    LD_TRACE_LOADED_OBJECTS=1 "/usr/lib/$LOADER" "$file" 2>/dev/null |
      tool sed -n "s|^[[:space:]]*\([^ ]*\) => not found.*|$file \1|p"
  done | tool sort -u
}

# packages: the names of the installed ones.
packages() {
  "$ZOI" list --names 2>"$W/list.err" || tool cat "$W/list.err" >&2
}

# look NAME: notes how the system is.
look() {
  packages >"$W/$1.packages"
  programs >"$W/$1.programs"
  links >"$W/$1.links"
  libraries >"$W/$1.libraries"
}

# only_in A B: the lines of file A that are not in B.
only_in() {
  tool grep -Fxv -f "$W/$2" "$W/$1"
}

# is_moved PACKAGE: whether the update said that it was renamed or retired.
is_moved() {
  tool cat "$W"/*.log |
    tool grep -Eq "/$1 .*(was moved to|was removed|is retired|no longer)"
}

# compare NAME: reports what got worse since the start.
compare() {
  look "$1"
  local package gone=
  while read -r package; do
    # One that was in one piece can be in several now.
    tool grep -Fxq -e "$package" "$W/$1.packages" ||
      { [[ $package != *:* ]] &&
        tool grep -Fq -e "$package:" "$W/$1.packages"; } ||
      is_moved "$package" || gone+="$package"$'\n'
  done <"$W/before.packages"
  [ -z "$gone" ] || problem "packages are gone:" "$gone"
  local worse
  worse=$(only_in before.programs "$1.programs")
  [ -z "$worse" ] || problem "programs do not run any more:" "$worse"
  worse=$(only_in "$1.links" before.links)
  [ -z "$worse" ] || problem "links point nowhere:" "$worse"
  worse=$(only_in "$1.libraries" before.libraries)
  [ -z "$worse" ] || problem "libraries are missing:" "$worse"
}

echo "Installed: $(zoi --version | tr '\n' ' ')"
echo "Tested:    $("$ZOI" --version | tr '\n' ' ')"
run sync.log "$ZOI" sync >/dev/null || problem "zoi sync failed"
look before
[ -s "$W/before.packages" ] || problem "no packages are installed"
echo "$(tool wc -l <"$W/before.packages") packages," \
  "$(tool wc -l <"$W/before.programs") of ${#PROGRAMS[@]} programs run"

if [ -n "$INSTALLED_FIRST" ]; then
  run installed.log zoi update --all --yes
  echo "The installed Zoi ended with $?. Now the new one:"
fi

run update.log "$ZOI" update --all --yes || problem "the update failed ($?)"
compare after
run again.log "$ZOI" update --all --yes || problem "a second update failed ($?)"
"$ZOI" update --all --dry-run --plan-json >"$W/plan.json" 2>"$W/plan.err"
for count in candidates held_back; do
  if ! tool grep -Eq "\"$count\": *0\b" "$W/plan.json"; then
    # Nothing to plan is no plan.
    tool grep -q "\"$count\"" "$W/plan.json" &&
      problem "not everything is updated ($count):" "$(<"$W/plan.json")"
  fi
done

run doctor.log "$ZOI" doctor
tool grep -q 'recorded but missing' "$W/doctor.log" &&
  problem "the records list packages that are not installed (see above)"

# An image can be as new as the registry. Without an update, the last
# transaction is the one that installed the system: undo another one.
updated=
for log in installed.log update.log; do
  [ ! -e "$W/$log" ] ||
    tool grep -Fq 'All packages are up to date' "$W/$log" || updated=1
done
if [ -z "$updated" ]; then
  echo
  echo "There was nothing to update: undoing an installation instead."
  if tool grep -Fxq tree "$W/before.packages"; then
    problem "tree is installed already, so there is nothing to undo"
  fi
  run install.log "$ZOI" install --yes @main/tree ||
    problem "installing a package failed ($?)"
  packages | tool grep -Fxq tree || problem "the package is not installed"
fi

if run undo.log "$ZOI" transaction undo --yes; then
  compare undone
  [ -n "$updated" ] || ! tool grep -Fxq tree "$W/undone.packages" ||
    problem "the undo left the package"
else
  compare undone
  tool cmp -s "$W/after.packages" "$W/undone.packages" ||
    problem "the undo failed, but changed the packages:" \
      "$(tool diff "$W/after.packages" "$W/undone.packages")"
fi

echo
if [ "$PROBLEMS" -gt 0 ]; then
  echo "$PROBLEMS problem(s), see above."
  exit 1
fi
echo "The update works."
