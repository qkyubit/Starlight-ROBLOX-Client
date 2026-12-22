#!/bin/sh
# Starlight installer: play Roblox on Linux.
#
#   curl -fsSL https://starlight.qkyubit.dev/install.sh | sh
#
# Downloads the latest release from GitHub, checks it, installs it for the current user (no root needed) into
# ~/.local/lib/starlight, and registers the app-menu entry and Roblox link handler. Running it again updates
# Starlight and keeps your settings, mods and Roblox login. STARLIGHT_VERSION=0.1.0 picks a release.
# Missing system libraries are listed, and installed with sudo only if you agree. The launcher's updater runs the
# installed copy (~/.local/lib/starlight/install.sh) without a terminal: then it only reports missing packages.
set -eu

REPO="qkyubit/Starlight-ROBLOX-Client"
ASSET="starlight-linux-x86_64.tar.gz"
PREFIX="${XDG_LIB_HOME:-$HOME/.local/lib}/starlight"

say() { printf '\033[1;35m==>\033[0m %s\n' "$*"; }
warn() { printf '\033[1;33mwarning:\033[0m %s\n' "$*" >&2; }
die() { printf '\033[1;31merror:\033[0m %s\n' "$*" >&2; exit 1; }
# Answers come from the terminal: stdin is this script when piped from curl. No terminal: the default answer.
tty=/dev/null
(exec </dev/tty) 2>/dev/null && tty=/dev/tty
ask() {
    printf '%s ' "$1"
    read -r reply <"$tty" || reply=""
    [ "$tty" = /dev/tty ] || echo
    case "$reply" in "") [ "$2" = y ] ;; [Yy]*) true ;; *) false ;; esac
}

[ "$(uname -s)" = Linux ] || die "Starlight runs on Linux only."
[ "$(uname -m)" = x86_64 ] || die "Starlight needs an x86-64 PC (the Roblox client it runs is x86-64)."
[ "$(id -u)" != 0 ] || die "run this as your normal user, not root: Starlight installs into your home folder."
for tool in curl tar sha256sum; do command -v "$tool" >/dev/null || die "$tool is missing; install it and run this again."; done

# ---- system libraries -------------------------------------------------------------------------------------------
# What Starlight loads from the system (SDL3, LLVM and libc++ come with Starlight). Each entry: a library file or a
# command, then the package that provides it on Debian/Ubuntu, Fedora and Arch.
DEPS="
lib:libvulkan.so.1            libvulkan1                    vulkan-loader                 vulkan-icd-loader
lib:libgtk-3.so.0             libgtk-3-0t64                 gtk3                          gtk3
lib:libwebkit2gtk-4.1.so.0    libwebkit2gtk-4.1-0           webkit2gtk4.1                 webkit2gtk-4.1
lib:libcairo.so.2             libcairo2                     cairo                         cairo
lib:libayatana-appindicator3.so.1 libayatana-appindicator3-1 libayatana-appindicator-gtk3 libayatana-appindicator
cmd:glslangValidator          glslang-tools                 glslang                       glslang
cmd:unzip                     unzip                         unzip                         unzip
cmd:ping                      iputils-ping                  iputils                       iputils
cmd:xdg-mime                  xdg-utils                     xdg-utils                     xdg-utils
"
. /etc/os-release 2>/dev/null || true
family=""
for id in ${ID:-} ${ID_LIKE:-}; do
    case "$id" in
        debian|ubuntu) family=apt; break ;;
        fedora|rhel) family=dnf; break ;;
        arch) family=pacman; break ;;
    esac
done
have_lib() { ldconfig -p 2>/dev/null | grep -q "$1" || /sbin/ldconfig -p 2>/dev/null | grep -q "$1"; }
echo "$DEPS" | while read -r what deb fed arch; do
    [ -n "$what" ] || continue
    case "$what" in
        lib:*) have_lib "${what#lib:}" && continue ;;
        cmd:*) command -v "${what#cmd:}" >/dev/null && continue ;;
    esac
    case "$family" in apt) echo "$deb" ;; dnf) echo "$fed" ;; pacman) echo "$arch" ;; *) echo "${what#*:}" ;; esac
done > "${TMPDIR:-/tmp}/starlight-missing.$$"
missing=$(tr '\n' ' ' < "${TMPDIR:-/tmp}/starlight-missing.$$")
rm -f "${TMPDIR:-/tmp}/starlight-missing.$$"
if [ -n "${missing% }" ]; then
    say "Starlight needs these system packages: $missing"
    case "$family" in
        apt) cmd="sudo apt-get install -y $missing" ;;
        dnf) cmd="sudo dnf install -y $missing" ;;
        pacman) cmd="sudo pacman -S --needed --noconfirm $missing" ;;
        *) cmd="" ;;
    esac
    if [ -n "$cmd" ] && [ "$tty" = /dev/tty ] && ask "Install them now with: $cmd ? [Y/n]" y; then
        # Package tools read the terminal, never stdin: with curl | sh, stdin is the rest of this script.
        if [ "$family" = apt ]; then sudo apt-get update <"$tty" || die "apt-get update failed"; fi
        sh -c "$cmd" <"$tty" || die "package installation failed"
    elif [ -n "$cmd" ]; then
        warn "skipped; Starlight may not start until you run: $cmd"
    else
        warn "unknown distribution: install the libraries above with your package manager"
    fi
fi

# ---- download ----------------------------------------------------------------------------------------------------
if [ -n "${STARLIGHT_RELEASE_URL:-}" ]; then
    base="$STARLIGHT_RELEASE_URL"   # testing a release before it is published
elif [ -n "${STARLIGHT_VERSION:-}" ]; then
    base="https://github.com/$REPO/releases/download/v${STARLIGHT_VERSION#v}"
else
    base="https://github.com/$REPO/releases/latest/download"
fi
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT INT TERM
say "Downloading Starlight"
curl -fL --retry 3 --progress-bar -o "$work/$ASSET" "$base/$ASSET" || die "download failed: $base/$ASSET"
curl -fsSL --retry 3 -o "$work/$ASSET.sha256" "$base/$ASSET.sha256" || die "download failed: $base/$ASSET.sha256"
(cd "$work" && sha256sum -c "$ASSET.sha256" >/dev/null) || die "checksum mismatch: the download is damaged, try again"
tar -xzf "$work/$ASSET" -C "$work"
[ -x "$work/starlight/bin/starlight" ] || die "the release archive is incomplete"

# ---- install -----------------------------------------------------------------------------------------------------
# Programs only: settings (~/.config/starlight), data (~/.local/share/starlight) and caches stay as they are.
mkdir -p "$(dirname "$PREFIX")"
rm -rf "$PREFIX.old"
[ -d "$PREFIX" ] && mv "$PREFIX" "$PREFIX.old"
mv "$work/starlight" "$PREFIX"
rm -rf "$PREFIX.old"
version=$(cat "$PREFIX/VERSION" 2>/dev/null || echo "?")
say "Installed Starlight $version in $PREFIX"

# App-menu entry, the `starlight` command in ~/.local/bin, and Roblox links from the browser.
"$PREFIX/bin/starlight" register </dev/null || warn "could not register Roblox links (run: starlight register)"
case ":$PATH:" in
    *":$HOME/.local/bin:"*) ;;
    *) [ "$tty" = /dev/null ] || warn "$HOME/.local/bin is not in your PATH: start Starlight from the app menu, or add it to PATH" ;;
esac
say "Done. Open Starlight from your app menu, or run: starlight"
say "To remove it completely: $PREFIX/uninstall.sh"
