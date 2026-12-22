#!/bin/sh
# Builds the release archive in the Ubuntu 24.04 container (dist/Containerfile). Needs podman (or docker).
#   dist/release.sh            -> dist/out/starlight-linux-x86_64.tar.gz and .sha256
#   dist/release.sh xess-test  -> dist/out/starlight-xess-test.tar.gz: development features on, with
#                                 xess-test.sh to run it from its folder. For testing on another PC; never a release.
# The container's /work (SDL3, LLVM and SPIRV-Tools builds, cargo target) lives in target/release-build, so later
# runs only rebuild Starlight. Crates come from the host's cargo cache (the build is offline).
set -eu
cd "$(dirname "$0")/.."
engine=$(command -v podman || command -v docker || true)
[ -n "$engine" ] || { echo "release.sh needs podman or docker" >&2; exit 1; }
[ -f target/darwin/lib/libc++.1.dylib ] || { echo "build the guest libc++ first: sdk/build.sh" >&2; exit 1; }
"$engine" build -t starlight-release -f dist/Containerfile dist
mkdir -p target/release-build
"$engine" run --rm \
    -v "$PWD:/src:z" -v "$PWD/target/release-build:/work:z" \
    -v "${CARGO_HOME:-$HOME/.cargo}/registry:/opt/cargo/registry:z" \
    ${SUDO_UID:+--user "$SUDO_UID:$SUDO_GID"} \
    -e "FLAVOUR=${1:-release}" starlight-release sh /src/dist/build-in-container.sh
