#!/bin/sh
# Starlight with Intel XeSS: a test build, not a release. Unpack it anywhere and run this script; it leaves an
# installed Starlight alone (settings, Roblox and login are shared with it). To remove it, delete this folder.
#
#   ./xess-test.sh              checks XeSS on this GPU, then opens Starlight: start a game from its window
#   ./xess-test.sh PLACE_ID     the same, but joins that place
#   ./xess-test.sh --check      only the check
#
# In game, F9 switches between XeSS, FSR 1 and Roblox's own stretch. What it found is in xess-report.txt.
# It downloads Intel's libxess.dll (78 MB) from Intel's repository; by running it you accept Intel's licence,
# saved beside it as xess/LICENSE.txt.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
report="$here/xess-report.txt"
base=https://raw.githubusercontent.com/intel/xess/v3.0.2

fetch() { # path sha256
    file="$here/xess/${1##*/}"
    echo "$2  $file" | sha256sum -c --status 2>/dev/null && return
    echo "Downloading ${1##*/} from Intel..."
    curl -fL --retry 3 -o "$file.part" "$base/$1"
    echo "$2  $file.part" | sha256sum -c --status || { rm -f "$file.part"; echo "error: ${1##*/} is not the expected file" >&2; exit 1; }
    mv "$file.part" "$file"
}
mkdir -p "$here/xess"
fetch bin/libxess.dll 251659dd84a3e84de67c886a4186e01f3eca49b00641906fe38bb6b807e5d5b7
fetch LICENSE.txt 784be42c39a4a4d03cf85d88e15e59d75828fca773ce45b8dbfffbd7eaf208df

export STARLIGHT_XESS=1 STARLIGHT_XESS_DIR="$here/xess" STARLIGHT_DEBUG_METAL=1 STARLIGHT_FPS=1
# Used when the render scale in Settings is "native", which leaves nothing to upscale.
export STARLIGHT_RENDER_SCALE="${STARLIGHT_RENDER_SCALE:-0.5}"

check() { "$here/bin/starlight-rt" --xess "$here/xess-picture.ppm" 2>&1; }
{
    echo "== $(date), kernel $(uname -r)"
    command -v vulkaninfo >/dev/null && vulkaninfo --summary 2>/dev/null | grep -E 'deviceName|driverInfo|apiVersion' || true
    echo "== check (still about 32 dB, moving about 29 dB, both flipped ones far lower)"
    if ! check; then
        echo "check FAILED; once more with every call logged:"
        STARLIGHT_DEBUG_XESS=1 check | tail -200 || true
    fi
} | tee "$report"
if grep -q "check FAILED" "$report"; then
    echo "XeSS does not work here yet, so no game was started. Report: $report"
    exit 1
fi
[ "${1:-}" = --check ] && exit
[ $# -eq 0 ] || set -- "$@" ff=FIntDebugForceMSAASamples=1

echo "Starting Starlight. Close the game and its window when done."
log="${XDG_CACHE_HOME:-$HOME/.cache}/starlight/last-launch.log"
"$here/bin/starlight" "$@" </dev/null >"$here/launcher.log" 2>&1 || true
{
    echo "== launcher"
    tail -15 "$here/launcher.log"
    echo "== game"
    # Starlight's own lines only: Roblox's log names the account.
    grep -ahoE 'starlight-rt: (XeSS|upscale|temporal|vres|Metal on Vulkan|signal|[0-9.]+ fps).*' "$log" 2>/dev/null | tail -300
    grep -aE '^  +(at |from |rdi |\[rsp|backtrace|0x)' "$log" 2>/dev/null | head -40 || true   # after a crash
} >>"$report"
echo "Report: $report"
