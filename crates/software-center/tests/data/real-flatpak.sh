#!/bin/sh
# Makes a signed remote with small applications for tests/flatpak.rs, and a
# `flatpak` and a `helper` (the program $2) that keep everything in the
# directory $1. Or it only changes something in the remote:
#   DIR paint VERSION PERMISSIONS   another version of Paint
#   DIR words VERSION               another version of Words and its languages
#   DIR beta                        a beta branch of Paint
#   DIR drives                      its things can be copied to a drive
#   DIR rename                      Paint is called Canvas from now on
#   DIR bundle WHO ADDRESS FILE     Paint as it is now in a file by WHO: own,
#                                   other or nobody, who signs nothing
#   DIR neighbour ADDRESS FILE      another application called Paint in a file
set -eu
dir=$1
gpg="$dir/gpg"
name=org.example

export_ref() { # directory, branch, further options
  from=$1 branch=$2
  shift 2
  flatpak build-export --disable-sandbox --no-update-summary \
    --gpg-homedir="$gpg" --gpg-sign="$(cat "$dir/key")" "$@" \
    "$dir/repo" "$from" "$branch"
}

app() { # name, version, permissions, further metadata
  to="$dir/build/$1-$2"
  mkdir -p "$to/files/bin" "$to/files/share/app-info/xmls" "$to/export"
  printf '#!/bin/sh\necho %s\n' "$2" > "$to/files/bin/run"
  chmod +x "$to/files/bin/run"
  arch=$(flatpak --default-arch)
  cat > "$to/metadata" <<END
[Application]
name=$name.$1
runtime=$name.Platform/$arch/1
sdk=$name.Platform/$arch/1
command=run

[Context]
$3

[Extension $name.$1.Plugin]
directory=plugins
version=1
subdirectories=true
no-autodownload=true
${4:-}
END
  gzip > "$to/files/share/app-info/xmls/$name.$1.xml.gz" <<END
<?xml version="1.0" encoding="UTF-8"?>
<components version="0.8" origin="flatpak">
  <component type="desktop-application">
    <id>$name.$1</id><name>$1</name><summary>Made for a test</summary>
    <releases><release version="$2" timestamp="1700000000"/></releases>
  </component>
</components>
END
}

publish() {
  flatpak build-update-repo --gpg-homedir="$gpg" \
    --gpg-sign="$(cat "$dir/key")" --title=Tests "$dir/repo"
}

words() { # version
  app Words "$1" 'shared=ipc;' "[Extension $name.Words.Locale]
directory=share/runtime/locale
autodelete=true
locale-subset=true"
  export_ref "$dir/build/Words-$1" stable
  to="$dir/build/words-locale-$1"
  mkdir -p "$to/files/de" "$to/files/fr"
  echo "$1" > "$to/files/de/words"
  echo "$1" > "$to/files/fr/words"
  cat > "$to/metadata" <<END
[Runtime]
name=$name.Words.Locale

[ExtensionOf]
ref=app/$name.Words/$(flatpak --default-arch)/stable
END
  export_ref "$to" stable --runtime
}

case $2 in
paint)
  app Paint "$3" "$4"
  echo "$3" > "$dir/paint"
  export_ref "$dir/build/Paint-$3" stable
  publish
  exit
  ;;
beta)
  app Paint beta 'shared=ipc;'
  export_ref "$dir/build/Paint-beta" beta
  publish
  exit
  ;;
drives)
  flatpak build-update-repo --gpg-homedir="$gpg" \
    --gpg-sign="$(cat "$dir/key")" --collection-id=$name.Tests "$dir/repo"
  app Stick 1 'shared=ipc;'
  export_ref "$dir/build/Stick-1" stable
  export_ref "$dir/build/platform" 1 --runtime
  publish
  exit
  ;;
words)
  words "$3"
  publish
  exit
  ;;
bundle)
  from=$dir/repo keys=$dir/key.gpg
  if [ "$3" != own ]; then
    from=$dir/repo-$3 keys=$dir/$3.gpg
    set -- "$@" "$dir/build/Paint-$(cat "$dir/paint")" stable
    if [ "$3" = other ]; then
      flatpak build-export --disable-sandbox --gpg-homedir="$dir/gpg-other" \
        --gpg-sign="$(cat "$dir/key-other")" "$from" "$6" "$7"
    else
      flatpak build-export --disable-sandbox "$from" "$6" "$7"
    fi
  fi
  file=$5
  if [ -n "$4" ]; then
    set -- --repo-url="$4"
  else
    set --
  fi
  [ ! -e "$keys" ] || set -- "$@" --gpg-keys="$keys"
  flatpak build-bundle "$@" "$from" "$file" $name.Paint stable
  exit
  ;;
neighbour)
  to="$dir/build/neighbour"
  if [ ! -e "$to" ]; then
    cp -r "$dir/build/Paint-1" "$to"
    rm -r "$to/files/share/app-info"
    sed -i "s/$name\.Paint/org.other.Paint/g" "$to/metadata"
    flatpak build-export --disable-sandbox --gpg-homedir="$dir/gpg-other" \
      --gpg-sign="$(cat "$dir/key-other")" "$dir/repo-neighbour" "$to" stable
  fi
  flatpak build-bundle --repo-url="$3" --gpg-keys="$dir/other.gpg" \
    "$dir/repo-neighbour" "$4" org.other.Paint stable
  exit
  ;;
rename)
  flatpak build-commit-from --gpg-homedir="$gpg" \
    --gpg-sign="$(cat "$dir/key")" --no-update-summary --force \
    --end-of-life=Renamed \
    --end-of-life-rebase="$name.Paint=$name.Canvas" \
    --src-ref="app/$name.Paint/$(flatpak --default-arch)/stable" \
    "$dir/repo" "app/$name.Paint/$(flatpak --default-arch)/stable"
  publish
  exit
  ;;
esac

mkdir -p "$gpg" "$dir/build" "$dir/user" "$dir/system" "$dir/run" "$dir/home"
new_key() { # directory of the keys, and the files for its name and itself
  mkdir -p "$1"
  chmod 700 "$1"
  gpg --homedir "$1" --batch --passphrase '' \
    --quick-gen-key tests@example.org rsa2048 sign never
  gpg --homedir "$1" --with-colons --list-keys |
    awk -F: '$1 == "fpr" { print $10; exit }' > "$2"
  gpg --homedir "$1" --export > "$3"
}
new_key "$gpg" "$dir/key" "$dir/key.gpg"
new_key "$dir/gpg-other" "$dir/key-other" "$dir/other.gpg"

# The programs that are tested. Being replaced by the real ones, they are
# ended by the same signals.
wrap() { # name, program
  cat > "$dir/$1" <<END
#!/bin/sh
export FLATPAK_USER_DIR='$dir/user' FLATPAK_SYSTEM_DIR='$dir/system'
export FLATPAK_RUN_DIR='$dir/run' HOME='$dir/home'
exec '$2' "\$@"
END
  chmod +x "$dir/$1"
}
wrap flatpak "$(command -v flatpak)"
wrap helper "$2"

to="$dir/build/platform"
mkdir -p "$to/usr/bin" "$to/files"
echo runtime > "$to/usr/bin/what"
printf '[Runtime]\nname=%s.Platform\n' "$name" > "$to/metadata"
export_ref "$to" 1 --runtime

to="$dir/build/plugin"
# Unlike that of a runtime, the content of an add-on is in files/.
mkdir -p "$to/files/share/app-info/xmls"
echo blur > "$to/files/blur"
cat > "$to/metadata" <<END
[Runtime]
name=$name.Paint.Plugin.Blur

[ExtensionOf]
ref=app/$name.Paint/$(flatpak --default-arch)/stable
END
gzip > "$to/files/share/app-info/xmls/$name.Paint.Plugin.Blur.xml.gz" <<END
<?xml version="1.0" encoding="UTF-8"?>
<components version="0.8" origin="flatpak">
  <component type="addon">
    <id>$name.Paint.Plugin.Blur</id><extends>$name.Paint</extends>
    <name>Blur</name><summary>Made for a test</summary>
  </component>
</components>
END
export_ref "$to" 1 --runtime

app Paint 1 'shared=ipc;'
export_ref "$dir/build/Paint-1" stable
words 1
app Canvas 1 'shared=ipc;'
export_ref "$dir/build/Canvas-1" stable
# Large, and nothing that can be packed smaller.
app Large 1 'shared=ipc;'
head -c 60000000 /dev/urandom > "$dir/build/Large-1/files/large"
export_ref "$dir/build/Large-1" stable
publish
