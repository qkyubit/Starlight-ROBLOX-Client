#!/usr/bin/env bash
# Builds the Darwin pieces starlight-rt loads into the guest: a header sysroot assembled from
# Apple's open-source releases, then LLVM libc++, libc++abi and libunwind as x86_64 Mach-O
# dylibs (clang -target x86_64-apple-macos + ld64.lld). Everything lands in target/darwin.
#
#   sdk/build.sh            fetch sources, assemble the sysroot, build the dylibs
#   sdk/build.sh sysroot    stop after the sysroot
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
OUT=$ROOT/target/darwin
SRC=$OUT/src
SYSROOT=$OUT/sysroot
INC=$SYSROOT/usr/include
TARGET=x86_64-apple-macos13.0
LLVM_TAG=llvmorg-23.1.5
APPLE=https://github.com/apple-oss-distributions

mkdir -p "$SRC"

clone() { # url tag dir sparse-paths...
    local url=$1 tag=$2 dir=$SRC/$3
    shift 3
    [ -d "$dir/.git" ] && return
    git clone -q --depth 1 --filter=blob:none --sparse --branch "$tag" "$url" "$dir"
    if [ $# -gt 0 ]; then git -C "$dir" sparse-checkout set --no-cone "$@"; else git -C "$dir" sparse-checkout disable; fi
}

clone https://github.com/llvm/llvm-project.git $LLVM_TAG llvm \
    /libcxx /libcxxabi /libunwind /runtimes /cmake /llvm/cmake /llvm/utils/llvm-lit /llvm/utils/lit /third-party/benchmark/ /libc
clone $APPLE/Libc.git Libc-1752.120.2 Libc /include /gen /stdtime /locale /stdio /stdlib /string /pthreads /darwin
clone $APPLE/xnu.git xnu-12377.121.6 xnu /bsd/sys /bsd/i386 /bsd/machine /bsd/arm /bsd/net /bsd/netinet \
    /bsd/netinet6 /bsd/uuid /bsd/bsm /bsd/security /bsd/vfs /bsd/miscfs /bsd/libkern /bsd/kern /osfmk/mach /osfmk/i386 /osfmk/machine /osfmk/mach_debug /osfmk/libsa \
    /libsyscall/wrappers /libsyscall/mach /EXTERNAL_HEADERS /libkern/os /libkern/libkern
clone $APPLE/libpthread.git libpthread-539.100.4 libpthread /include /private
clone $APPLE/Libm.git Libm-2026 Libm '/Source/Intel/*.h' '/Source/*.h'
clone $APPLE/libmalloc.git libmalloc-812.100.31 libmalloc /include
clone $APPLE/libplatform.git libplatform-375.120.2 libplatform /include /private
clone $APPLE/dyld.git dyld-1378 dyld /include
clone $APPLE/copyfile.git copyfile-240 copyfile /copyfile.h
clone $APPLE/AvailabilityVersions.git AvailabilityVersions-157.2 AvailabilityVersions

# ---- sysroot ------------------------------------------------------------------------------
rm -rf "$SYSROOT"
mkdir -p "$INC"
copy() { mkdir -p "$2" && cp -R "$1"/. "$2"/; }

# Availability*.h: generated from Apple's DSL by its own script.
AV=$OUT/gen-avail
mkdir -p "$AV"
python3 -I "$SRC/AvailabilityVersions/availability" --preprocess "$SRC/AvailabilityVersions/availability" "$AV/availability"
for t in "$SRC"/AvailabilityVersions/templates/*; do
    python3 -I "$AV/availability" --preprocess "$t" "$INC/$(basename "$t")"
done

# Kernel headers first, then userland ones on top (Libc's win where both exist).
copy "$SRC/xnu/bsd/sys" "$INC/sys"
copy "$SRC/xnu/bsd/i386" "$INC/i386"
copy "$SRC/xnu/bsd/machine" "$INC/machine"
copy "$SRC/xnu/bsd/net" "$INC/net"
copy "$SRC/xnu/bsd/netinet" "$INC/netinet"
copy "$SRC/xnu/bsd/netinet6" "$INC/netinet6"
copy "$SRC/xnu/bsd/uuid" "$INC/uuid"
copy "$SRC/xnu/bsd/bsm" "$INC/bsm"
copy "$SRC/xnu/bsd/security" "$INC/security"
copy "$SRC/xnu/bsd/vfs" "$INC/vfs"
copy "$SRC/xnu/bsd/miscfs" "$INC/miscfs"
copy "$SRC/xnu/osfmk/mach" "$INC/mach"
copy "$SRC/xnu/osfmk/mach_debug" "$INC/mach_debug"
copy "$SRC/xnu/libsyscall/mach/mach" "$INC/mach"
cp "$SRC/xnu/osfmk/i386/eflags.h" "$SRC/xnu/osfmk/i386/user_ldt.h" "$INC/i386/"
copy "$SRC/xnu/libkern/os" "$INC/os"
copy "$SRC/xnu/libkern/libkern" "$INC/libkern"
copy "$SRC/Libc/include" "$INC"
cp "$SRC/xnu/bsd/sys/cdefs.h" "$INC/sys/cdefs.h" # Libc's copy is its internal wrapper
cp -n "$SRC"/Libc/include/FreeBSD/*.h "$INC/"   # installed at the top level
cp "$SRC/copyfile/copyfile.h" "$INC/"
# Libc's install drops the //Begin-Libc ... //End-Libc blocks (its own build's includes).
grep -rlZ '^//Begin-Libc' "$INC" | xargs -0 -r sed -i '/^\/\/Begin-Libc/,/^\/\/End-Libc/d'
copy "$SRC/libpthread/include" "$INC"
copy "$SRC/libplatform/include" "$INC"
copy "$SRC/libmalloc/include" "$INC"
copy "$SRC/xnu/EXTERNAL_HEADERS/mach-o" "$INC/mach-o"
copy "$SRC/xnu/EXTERNAL_HEADERS/architecture" "$INC/architecture"
copy "$SRC/dyld/include" "$INC"
# libpthread installs these at the top level too.
cp "$INC/pthread/pthread.h" "$INC/pthread/pthread_impl.h" "$INC/pthread/sched.h" "$INC/pthread/pthread_spis.h" "$INC/"
W=$SRC/xnu/libsyscall/wrappers
cp "$W/gethostuuid.h" "$W/spawn/spawn.h" "$W/libproc/libproc.h" "$INC/"
cp "$SRC/Libm/Source/Intel/math.h" "$SRC/Libm/Source/Intel/fenv.h" "$INC/"

# Our own headers last: they fill gaps the open-source releases leave.
copy "$ROOT/sdk/include" "$INC"

# dyld's public header uses a macro only its internal build defines.
sed -i 's|^#include <TargetConditionals.h>$|&\n#ifndef DYLD_EXCLAVEKIT_UNAVAILABLE\n#define DYLD_EXCLAVEKIT_UNAVAILABLE\n#endif|' "$INC/mach-o/dyld.h"

# Headers xnu generates at build time.
mkdir -p "$AV/sdk/usr/local/libexec"
cp "$AV/availability" "$AV/sdk/usr/local/libexec/availability.pl"
(cd "$SRC/xnu/bsd/sys" && bash make_symbol_aliasing.sh "$AV/sdk" "$INC/sys/_symbol_aliasing.h")
(cd "$SRC/xnu/bsd/sys" && sh make_posix_availability.sh "$INC/sys/_posix_availability.h")

echo "sysroot: $SYSROOT"
[ "${1:-}" = sysroot ] && exit 0

# ---- libc++ / libc++abi / libunwind ---------------------------------------------------------
# One libc++.1.dylib with libc++abi and libunwind linked in (Apple's libc++ re-exports
# libc++abi; libunwind lives in libSystem). There is no libSystem to link against: undefined
# symbols become flat lookups that starlight-rt resolves at load.
BUILD=$OUT/build-libcxx
cmake -S "$SRC/llvm/runtimes" -B "$BUILD" -G "Unix Makefiles" \
    -DCMAKE_BUILD_TYPE=Release \
    -DCMAKE_SYSTEM_NAME=Darwin \
    -DCMAKE_OSX_SYSROOT="$SYSROOT" \
    -DCMAKE_OSX_DEPLOYMENT_TARGET=13.0 \
    -DCMAKE_OSX_ARCHITECTURES=x86_64 \
    -DCMAKE_C_COMPILER=clang -DCMAKE_CXX_COMPILER=clang++ \
    -DCMAKE_C_COMPILER_TARGET=$TARGET -DCMAKE_CXX_COMPILER_TARGET=$TARGET -DCMAKE_ASM_COMPILER_TARGET=$TARGET \
    -DCMAKE_AR="$(command -v llvm-ar)" -DCMAKE_RANLIB="$(command -v llvm-ranlib)" \
    -DCMAKE_INSTALL_NAME_TOOL="$(command -v llvm-install-name-tool)" \
    -DCMAKE_LINKER_TYPE=LLD \
    -DCMAKE_TRY_COMPILE_TARGET_TYPE=STATIC_LIBRARY \
    -DCMAKE_SHARED_LINKER_FLAGS="-nostdlib -Wl,-undefined,dynamic_lookup -Wl,-no_fixup_chains" \
    -DLLVM_ENABLE_RUNTIMES="libcxx;libcxxabi;libunwind" \
    `# the probes cannot link (no libSystem); every library comes from the runtime` \
    -DLIBCXX_HAS_GCC_LIB=OFF -DLIBCXX_HAS_GCC_S_LIB=OFF -DLIBCXX_HAS_C_LIB=OFF -DLIBCXX_HAS_PTHREAD_LIB=OFF -DLIBCXX_HAS_M_LIB=OFF -DLIBCXX_HAS_RT_LIB=OFF -DLIBCXX_HAS_ATOMIC_LIB=OFF -DLIBCXXABI_HAS_C_LIB=OFF -DLIBCXXABI_HAS_PTHREAD_LIB=OFF -DLIBCXXABI_HAS_GCC_LIB=OFF -DLIBCXXABI_HAS_GCC_S_LIB=OFF -DLIBCXXABI_HAS_DL_LIB=OFF -DLIBUNWIND_HAS_C_LIB=OFF -DLIBUNWIND_HAS_GCC_LIB=OFF -DLIBUNWIND_HAS_GCC_S_LIB=OFF -DLIBUNWIND_HAS_PTHREAD_LIB=OFF -DLIBUNWIND_HAS_DL_LIB=OFF \
    -DLIBCXX_ENABLE_SHARED=ON -DLIBCXX_ENABLE_STATIC=OFF \
    -DLIBCXX_CXX_ABI=libcxxabi \
    -DLIBCXX_ENABLE_STATIC_ABI_LIBRARY=ON \
    -DLIBCXX_INCLUDE_TESTS=OFF -DLIBCXX_INCLUDE_BENCHMARKS=OFF \
    -DLIBCXX_HARDENING_MODE=none \
    -DLIBCXXABI_ENABLE_SHARED=OFF -DLIBCXXABI_ENABLE_STATIC=ON \
    -DLIBCXXABI_USE_LLVM_UNWINDER=ON -DLIBCXXABI_ENABLE_STATIC_UNWINDER=ON \
    -DLIBCXXABI_STATICALLY_LINK_UNWINDER_IN_STATIC_LIBRARY=ON \
    -DLIBCXXABI_INCLUDE_TESTS=OFF \
    -DLIBUNWIND_ENABLE_SHARED=OFF -DLIBUNWIND_ENABLE_STATIC=ON -DLIBUNWIND_INCLUDE_TESTS=OFF \
    > "$OUT/cmake.log"
make -C "$BUILD" -j"$(nproc)" cxx > "$OUT/make.log"
mkdir -p "$OUT/lib"
cp "$BUILD/lib/libc++.1.0.dylib" "$OUT/lib/libc++.1.dylib" 2>/dev/null || cp "$BUILD/lib/libc++.1.dylib" "$OUT/lib/libc++.1.dylib"
echo "built: $OUT/lib/libc++.1.dylib"
