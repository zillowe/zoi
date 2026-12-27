#!/bin/sh
# Makes a signed remote with small applications for tests/flatpak.rs, and a
# `flatpak` that keeps everything in the directory $1. With a version as $2 it
# only puts that one of Paint, with the permissions $3, into the remote.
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

app() { # name, version, permissions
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

if [ $# -gt 1 ]; then
  app Paint "$2" "$3"
  export_ref "$dir/build/Paint-$2" stable
  publish
  exit
fi

mkdir -p "$gpg" "$dir/build" "$dir/user" "$dir/system" "$dir/run" "$dir/home"
chmod 700 "$gpg"
gpg --homedir "$gpg" --batch --passphrase '' \
  --quick-gen-key tests@example.org rsa2048 sign never
gpg --homedir "$gpg" --with-colons --list-keys |
  awk -F: '$1 == "fpr" { print $10; exit }' > "$dir/key"
gpg --homedir "$gpg" --export > "$dir/key.gpg"

# The program that is tested. Being replaced by Flatpak, it is ended by the
# same signal.
cat > "$dir/flatpak" <<END
#!/bin/sh
export FLATPAK_USER_DIR='$dir/user' FLATPAK_SYSTEM_DIR='$dir/system'
export FLATPAK_RUN_DIR='$dir/run' HOME='$dir/home'
exec '$(command -v flatpak)' "\$@"
END
chmod +x "$dir/flatpak"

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
# Large, and nothing that can be packed smaller.
app Large 1 'shared=ipc;'
head -c 60000000 /dev/urandom > "$dir/build/Large-1/files/large"
export_ref "$dir/build/Large-1" stable
publish
