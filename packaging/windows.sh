#!/bin/sh
# Builds dist/QuayLoad-<version>-x86_64-windows.zip, on Windows in Git Bash. The program inside needs no installing.
# BINARY=<path> packs that file instead of building one.
set -eu
cd "$(dirname "$0")/.."
version=$(sed -n 's/^version = "\(.*\)"/\1/p' crates/app/Cargo.toml)
target=target/windows
name=QuayLoad-$version-x86_64-windows
folder=$target/$name

if [ -z "${BINARY:-}" ]; then
    home=$(cygpath -w "$HOME")
    here=$(pwd -W | tr / '\\')
    # The separator lets folder names have spaces. `crt-static` saves people from installing the Visual C++ runtime.
    separator=$(printf '\037')
    CARGO_ENCODED_RUSTFLAGS="--remap-path-prefix=$home=/build${separator}--remap-path-prefix=$here=/quayload"
    CARGO_ENCODED_RUSTFLAGS="$CARGO_ENCODED_RUSTFLAGS${separator}-Cstrip=symbols${separator}-Ctarget-feature=+crt-static"
    export CARGO_ENCODED_RUSTFLAGS
    cargo build --locked --release -p quayload --target x86_64-pc-windows-msvc --target-dir "$target"
    BINARY=$target/x86_64-pc-windows-msvc/release/quayload.exe
    python packaging/windows.py check "$BINARY" "$home" "$here"
fi

rm -rf "$folder"
mkdir -p "$folder" dist
cp "$BINARY" "$folder/QuayLoad.exe"
cp LICENSE "$folder/LICENSE.txt"
python packaging/licences.py --platform x86_64-pc-windows-msvc "$folder/THIRD-PARTY.txt"
python packaging/windows.py pack "$folder" "dist/$name.zip"
(cd dist && sha256sum "$name.zip" >SHA256SUMS-windows)
