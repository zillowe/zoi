#!/usr/bin/env bash
#
# Writes the release notes for the tag $1 (since the tag $2) to stdout.
#
# gct writes them with AI when it can. Anything going wrong there (gct not
# installable, the API refusing, an error printed instead of notes, nothing
# printed) falls back to git-cliff's changelog section for the release, so a
# release never publishes an error message as its notes.
#
# Usage: scripts/release-notes.sh <tag> <previous-tag> > notes.md

set -uo pipefail

TAG="$1"
PREVIOUS="$2"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

# Whether gct's output looks like release notes rather than a failure.
usable() {
    local first
    [ -s "$1" ] || return 1
    first="$(grep -m1 -v '^[[:space:]]*$' "$1")"
    ! printf '%s\n' "$first" | grep -qiE '^(error|warning|fatal|panic)\b'
}

if command -v gct >/dev/null 2>&1 ||
    zoi install @zillowe/gct --scope user --yes >&2; then
    if gct ai log -c "$PREVIOUS" "$TAG" >"$WORK/gct.md" 2>"$WORK/gct.err" &&
        usable "$WORK/gct.md"; then
        cat "$WORK/gct.md"
        exit 0
    fi
    echo ":: gct could not write the notes, using git-cliff:" >&2
    cat "$WORK/gct.err" "$WORK/gct.md" >&2
else
    echo ":: gct could not be installed, using git-cliff." >&2
fi

# The last resort, when git-cliff fails too: the commit subjects.
plain() {
    echo ":: git-cliff failed too, listing the commits." >&2
    git log --no-merges --format='- %s (%h)' "$PREVIOUS..$TAG"
    exit 0
}

if ! command -v git-cliff >/dev/null 2>&1; then
    zoi install @extra/git-cliff --scope user --yes >&2 || plain
fi
# The release's own section, without the changelog's header and footer, and
# without its version heading: the release page already shows the version.
# cliff.toml writes CHANGELOG.md by default, hence the explicit --output. The
# GitLab API only adds merge request titles; without it (rate limits, an
# outage) the commit messages stand in.
cliff() {
    git-cliff "$@" --strip all --output "$WORK/cliff.md" "$PREVIOUS..$TAG"
}
cliff >&2 || cliff --offline >&2 || plain
[ -s "$WORK/cliff.md" ] || plain
sed '0,/^## /{/^## /d}' "$WORK/cliff.md" | sed '/./,$!d'
