#!/bin/sh
# Builds dist/QuayLoad-<version>-x86_64.AppImage. It runs on systems with the same glibc as this one, or newer.
# APPIMAGETOOL and RUNTIME are the paths of appimagetool and the AppImage runtime.
# BINARY=<path> packs that file instead of building one.
set -eu
cd "$(dirname "$0")/.."
version=$(sed -n 's/^version = "\(.*\)"/\1/p' crates/app/Cargo.toml)
target=target/appimage
app=$target/AppDir

if [ -z "${BINARY:-}" ]; then
    # Finds the bundled libraries, and keeps the builder's folders out of the file.
    export RUSTFLAGS="--remap-path-prefix=$HOME=/build -C strip=symbols -C link-arg=-Wl,--disable-new-dtags,-rpath,\$ORIGIN/../lib"
    cargo build --locked --release -p quayload --target-dir "$target"
    BINARY=$target/release/quayload
    if grep -aqF "$HOME/" "$BINARY"; then
        echo "The build contains paths from $HOME" >&2
        exit 1
    fi
fi

rm -rf "$app"
install -D -m 755 "$BINARY" "$app/usr/bin/quayload"
install -D -m 644 packaging/quayload.desktop "$app/quayload.desktop"
install -D -m 644 crates/app/assets/icon.png "$app/quayload.png"
install -D -m 644 LICENSE "$app/usr/share/doc/quayload/LICENSE"
ln -s usr/bin/quayload "$app/AppRun"
ln -s quayload.png "$app/.DirIcon"

# Not every desktop has these. The rest come with any desktop.
bundled=
for name in libxkbcommon.so.0 libxkbcommon-x11.so.0 libxcb-xkb.so.1; do
    path=$(ldd "$BINARY" | awk -v name="$name" '$1 == name { print $3 }')
    [ -n "$path" ] || { echo "$name wasn't found" >&2; exit 1; }
    install -D -m 644 "$path" "$app/usr/lib/$name"
    bundled="$bundled $path"
done
# shellcheck disable=SC2086
python3 packaging/licences.py "$app/usr/share/doc/quayload/THIRD-PARTY.txt" $bundled

mkdir -p dist
ARCH=x86_64 "$APPIMAGETOOL" --appimage-extract-and-run --no-appstream --runtime-file "$RUNTIME" \
    "$app" "dist/QuayLoad-$version-x86_64.AppImage"
(cd dist && sha256sum "QuayLoad-$version-x86_64.AppImage" >SHA256SUMS)
