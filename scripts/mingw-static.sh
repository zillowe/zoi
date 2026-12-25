#!/usr/bin/env bash
# Sourced before cross-compiling for Windows: links GCC's C++ library into the
# programs. Windows does not have libstdc++-6.dll, so a program that needs it
# does not start there. The linker takes the DLL's import library where it
# finds both, so it is shown a directory with only the static one first.

# In the build directory: others could change it in a shared one. The same
# path every time, or Cargo would build everything again.
MINGW_STATIC="${CARGO_TARGET_DIR:-$PWD/target}/mingw-static"
mkdir -p "$MINGW_STATIC"
ln -sf "$(x86_64-w64-mingw32-g++ -print-file-name=libstdc++.a)" "$MINGW_STATIC/"
export RUSTFLAGS="${RUSTFLAGS:-} -L native=$MINGW_STATIC"

# Fails if one of the given programs needs a DLL of MinGW.
no_mingw_dlls() {
  local program dlls
  for program in "$@"; do
    dlls=$(x86_64-w64-mingw32-objdump -p "$program" | sed -n 's/^\s*DLL Name: //p')
    [ -n "$dlls" ] || { echo "$program: its DLLs cannot be read" >&2; return 1; }
    if grep -iE '^(libstdc|libgcc|libwinpthread|libmcfgthread)' <<<"$dlls"; then
      echo "$program needs these DLLs, which Windows does not have." >&2
      return 1
    fi
  done
}
