# Replaces a file with what Flatpak's applications may do for everyone, as
# root for the Software Center. The new one comes on the standard input.
#
# $1 is the directory and $2 the name of the file; $3 is the checksum it had
# when the change was shown, and $4 the one of the new file, each "none"
# without a file.
umask 022
file=$1/$2

fail() {
  echo "Error: $1" >&2
  exit 1
}

sum() {
  if [ -e "$1" ]; then
    sha256sum < "$1" | cut -d ' ' -f 1
  else
    echo none
  fi
}

mkdir -p "$1" || exit 1
# A link stays one.
target=$(readlink -f "$file") || exit 1
[ "$(sum "$target")" = "$3" ] ||
  fail "The file was changed in the meantime. Look at your changes again."
if [ "$4" = none ] && [ ! -L "$file" ]; then
  rm -f "$target" || exit 1
  exit 0
fi
new=$(mktemp "$target.XXXXXX") || exit 1
trap 'rm -f "$new"' EXIT
if [ -e "$target" ]; then
  # With its owner and who may read it.
  cp -p "$target" "$new" || exit 1
else
  chmod 644 "$new" || exit 1
fi
cat > "$new" || exit 1
[ "$4" = none ] || [ "$(sum "$new")" = "$4" ] ||
  fail "The new file did not arrive in full, so nothing was changed."
mv -f "$new" "$target" || exit 1
