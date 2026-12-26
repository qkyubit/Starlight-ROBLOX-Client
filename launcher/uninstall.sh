#!/bin/sh
# Removes Starlight completely: the program, its app-menu entry and Roblox link handler (the previous handler comes
# back), and everything it stored: settings, mods, the downloaded Roblox client and its login, DLSS and XeSS files, caches.
#
#   ~/.local/lib/starlight/uninstall.sh        (asks first)
#   ~/.local/lib/starlight/uninstall.sh --yes  (no question)
set -eu

PREFIX="${XDG_LIB_HOME:-$HOME/.local/lib}/starlight"
DATA="${XDG_DATA_HOME:-$HOME/.local/share}/starlight"
CONFIG="${XDG_CONFIG_HOME:-$HOME/.config}/starlight"
CACHE="${XDG_CACHE_HOME:-$HOME/.cache}/starlight"
WEB_CACHE="${XDG_CACHE_HOME:-$HOME/.cache}/starlight-rt" # Roblox's web pages, up to 0.2.0
WEB_DATA="${XDG_DATA_HOME:-$HOME/.local/share}/starlight-rt"
APPS="${XDG_DATA_HOME:-$HOME/.local/share}/applications"
BIN="$HOME/.local/bin/starlight"

echo "This removes Starlight and everything it stored:"
for p in "$PREFIX" "$BIN" "$DATA" "$CONFIG" "$CACHE" "$WEB_CACHE" "$WEB_DATA" "$APPS/starlight.desktop" "$APPS/starlight-roblox.desktop" "$APPS/starlight-studio.desktop"; do
    if [ -e "$p" ] || [ -L "$p" ]; then echo "  $p"; fi
done
echo "including all profiles: mods, Starlight settings and the Roblox logins stored by Starlight. Roblox itself is not affected, and places
saved by Studio stay where they are."
if [ "${1:-}" != "--yes" ] && [ "${1:-}" != "-y" ]; then
    printf 'Remove all of it? [y/N] '
    if [ -r /dev/tty ]; then read -r reply </dev/tty || reply=""; else reply=""; fi
    case "$reply" in [Yy]*) ;; *) echo "Nothing removed."; exit 0 ;; esac
fi

# A running game keeps files open and would write them back: ask to quit it first.
if pgrep -f "$PREFIX/bin/starlight-rt" >/dev/null 2>&1; then
    echo "Roblox is running under Starlight: quit it first, then run this again." >&2
    exit 1
fi

# Give Roblox links back to the previous handler and drop the menu entries and the launcher copy.
for exe in "$BIN" "$PREFIX/bin/starlight"; do
    if [ -x "$exe" ]; then
        "$exe" studio unregister >/dev/null 2>&1 || true
        "$exe" unregister >/dev/null 2>&1 || true
        break
    fi
done
rm -rf "$PREFIX" "$DATA" "$CONFIG" "$CACHE" "$WEB_CACHE" "$WEB_DATA"
rm -f "$BIN" "$APPS/starlight.desktop" "$APPS/starlight-roblox.desktop" "$APPS/starlight-studio.desktop"
rm -f "${XDG_RUNTIME_DIR:-/nonexistent}"/starlight[-.]*.sock 2>/dev/null || true
rm -rf "${XDG_RUNTIME_DIR:-/nonexistent}"/starlight-web-* 2>/dev/null || true
command -v update-desktop-database >/dev/null && update-desktop-database "$APPS" 2>/dev/null || true
echo "Starlight is removed."
