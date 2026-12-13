#!/usr/bin/env bash
# Runs the dev copy of the macOS Roblox client (dev/roblox/current) under starlight-rt.
#
#   dev/run.sh                 play: interactive window (close it to quit; Ctrl+C is ignored);
#                              unresolved calls log and return 0 (STARLIGHT_UNRESOLVED=trap to abort)
#   dev/run.sh log [secs]      discovery: unresolved calls/methods logged and return 0;
#                              killed after secs (default 40); log in dev/logs/latest.txt
#   dev/run.sh fps             play with the frame rate printed every 5 s
#   dev/run.sh dump N          save frame N to dev/evidence/frame.png and quit after 40 s
#   dev/run.sh load            map + bind only: image layout and unresolved count
#   dev/run.sh unresolved      every import still bound to the poison region
#   dev/run.sh imports         the client's imports per library
#
# Extra environment passes through (STARLIGHT_SWAP_INTERVAL=0 for no vsync, STARLIGHT_MTU,
# STARLIGHT_BLOCK_HOSTS, STARLIGHT_HOME, STARLIGHT_DEBUG_UNWIND=1, ...).
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd)
RT=$ROOT/target/release/starlight-rt
APP=$ROOT/dev/roblox/current/RobloxPlayer.app/Contents/MacOS/RobloxPlayer

[ -f "$ROOT/target/darwin/lib/libc++.1.dylib" ] || "$ROOT/sdk/build.sh"
cargo build -q --offline --release --manifest-path "$ROOT/Cargo.toml" -p starlight-rt
mkdir -p "$ROOT/dev/logs" "$ROOT/dev/evidence"

case "${1:-play}" in
    play) STARLIGHT_UNRESOLVED=${STARLIGHT_UNRESOLVED:-log} exec "$RT" "$APP" "${@:2}" ;;
    fps) STARLIGHT_FPS=1 exec "$RT" "$APP" "${@:2}" ;;
    log)
        STARLIGHT_UNRESOLVED=log timeout -s KILL "${2:-40}" "$RT" "$APP" > "$ROOT/dev/logs/latest.txt" 2>&1 || true
        grep -E '^unresolved|^stub class|starlight-rt:' "$ROOT/dev/logs/latest.txt" | sort | uniq -c | sort -rn | head -60
        ;;
    dump)
        ppm=$ROOT/dev/evidence/frame.ppm
        STARLIGHT_UNRESOLVED=log STARLIGHT_DUMP_FRAME="${2:-400}" STARLIGHT_DUMP_PATH="$ppm" timeout -s KILL 40 "$RT" "$APP" > "$ROOT/dev/logs/latest.txt" 2>&1 || true
        python3 -I - "$ppm" "$ROOT/dev/evidence/frame.png" <<'EOF'
import sys, zlib, struct
d = open(sys.argv[1], 'rb').read()
parts = d.split(b'\n', 3); w, h = map(int, parts[1].split()); px = parts[3]
raw = b''.join(b'\0' + px[y*w*3:(y+1)*w*3] for y in range(h))
chunk = lambda t, b: struct.pack('>I', len(b)) + t + b + struct.pack('>I', zlib.crc32(t + b) & 0xffffffff)
open(sys.argv[2], 'wb').write(b'\x89PNG\r\n\x1a\n' + chunk(b'IHDR', struct.pack('>IIBBBBB', w, h, 8, 2, 0, 0, 0)) + chunk(b'IDAT', zlib.compress(raw, 6)) + chunk(b'IEND', b''))
print(f"wrote {sys.argv[2]} ({w}x{h})")
EOF
        ;;
    load) "$RT" --load "$APP" ;;
    unresolved) STARLIGHT_LIST_UNRESOLVED=1 "$RT" --load "$APP" | grep '^    ' ;;
    imports) "$RT" --imports -v "$APP" ;;
    *) sed -n '2,16p' "$0"; exit 1 ;;
esac
