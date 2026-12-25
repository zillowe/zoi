#!/usr/bin/env bash
# Makes one program of the integration tests in crates/tests, for CI jobs that
# run the tests on another machine than the one that builds them: each file is
# a program of its own otherwise, and 150 of them are several gigabytes.
#
# Only for `cargo nextest`, which runs every test in its own process: in one
# process the tests of two files would change the environment at the same time.
# It changes the checkout, so do not run it in one you work in.

set -euo pipefail

cd "$(dirname "$0")/../crates/tests"

{
  echo '//! The integration tests, as one program (scripts/one-test-program.sh).'
  for file in tests/*.rs; do
    name=$(basename "$file" .rs)
    [ "$name" = all ] && continue
    printf '#[path = "%s.rs"]\nmod %s;\n' "$name" "$name"
  done
} >tests/all.rs.new
mv tests/all.rs.new tests/all.rs

grep -q '^autotests' Cargo.toml && exit 0
sed -i 's/^publish = false$/publish = false\nautotests = false/' Cargo.toml
printf '\n[[test]]\nname = "all"\npath = "tests/all.rs"\n' >>Cargo.toml
