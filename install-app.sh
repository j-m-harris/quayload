#!/bin/sh
# Installs the app for the current user, with an entry in the desktop menu. Run it again to update.
# `./install-app.sh --uninstall` removes what this installed, and leaves the app's settings.
# BINARY=<path> installs that file instead of building one.
set -e
cd "$(dirname "$0")"
bin="$HOME/.local/bin/quayload"
data="${XDG_DATA_HOME:-$HOME/.local/share}"
# The window has the same id, so the taskbar shows it under this entry.
entry="$data/applications/quayload.desktop"
icons="$data/icons/hicolor"

refresh() {
    # Most desktops notice by themselves. This makes it immediate where the tools exist.
    if command -v update-desktop-database >/dev/null; then
        update-desktop-database "$data/applications" 2>/dev/null || true
    fi
    if command -v kbuildsycoca6 >/dev/null; then
        kbuildsycoca6 >/dev/null 2>&1 || true
    fi
}

case "${1:-}" in
--uninstall)
    rm -f "$bin" "$entry" "$icons/256x256/apps/quayload.png" "$icons/scalable/apps/quayload.svg"
    refresh
    echo "Removed QuayLoad."
    exit
    ;;
"") ;;
*)
    echo "Usage: $0 [--uninstall]" >&2
    exit 2
    ;;
esac

if [ -z "${BINARY:-}" ]; then
    PATH="$HOME/.rustup/toolchains/1.100.0-x86_64-unknown-linux-gnu/bin:$PATH"
    cargo build --release -p quayload --target-dir target/app
    BINARY=target/app/release/quayload
fi

# `install` replaces the file, so a copy that is running isn't disturbed.
install -D -m 755 "$BINARY" "$bin"
install -D -m 644 crates/app/assets/icon.png "$icons/256x256/apps/quayload.png"
install -D -m 644 crates/app/assets/icon.svg "$icons/scalable/apps/quayload.svg"
mkdir -p "$(dirname "$entry")"
# The full path, because ~/.local/bin isn't always searched.
{
    grep -v '^Exec=' packaging/quayload.desktop
    echo "Exec=\"$bin\""
} >"$entry"
refresh
echo "Installed QuayLoad. Look for it in the desktop menu."
