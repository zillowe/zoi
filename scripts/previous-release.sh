#!/usr/bin/env bash
#
# Prints where the release before the tag $1 ends, for its release notes: the
# release's tag, or, when the history was rewritten since, the commit with the
# same files in the history of $1. Without an earlier release, the first
# commit.
#
# Usage: scripts/previous-release.sh <tag>

set -euo pipefail

TAG="$1"
PREVIOUS="$(git tag --list 'Prod-Release-*' --sort=v:refname |
    awk -v tag="$TAG" '$0 == tag { print last; exit } { last = $0 }')"
if [ -z "$PREVIOUS" ]; then
    git rev-list --max-parents=0 "$TAG" | tail -n 1
elif git merge-base --is-ancestor "$PREVIOUS" "$TAG"; then
    echo "$PREVIOUS"
else
    tree="$(git rev-parse "$PREVIOUS^{tree}")"
    twin="$(git log --format='%T %H' "$TAG" |
        awk -v tree="$tree" '$1 == tree && !found { found = $2 } END { print found }')"
    echo "${twin:-$PREVIOUS}"
fi
