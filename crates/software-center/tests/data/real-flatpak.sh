#!/bin/sh
# Makes a signed remote with small applications for tests/flatpak.rs, and a
# `flatpak` and a `helper` (the program $2) that keep everything in the
# directory $1. Or it only changes something in the remote:
#   DIR paint VERSION PERMISSIONS   another version of Paint
#   DIR words VERSION               another version of Words and its languages
#   DIR rename                      Paint is called Canvas from now on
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
  export_ref "$dir/build/Paint-$3" stable
  publish
  exit
  ;;
words)
  words "$3"
  publish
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
chmod 700 "$gpg"
gpg --homedir "$gpg" --batch --passphrase '' \
  --quick-gen-key tests@example.org rsa2048 sign never
gpg --homedir "$gpg" --with-colons --list-keys |
  awk -F: '$1 == "fpr" { print $10; exit }' > "$dir/key"
gpg --homedir "$gpg" --export > "$dir/key.gpg"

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
