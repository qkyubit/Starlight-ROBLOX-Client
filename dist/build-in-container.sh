#!/bin/sh
# Runs inside the dist/Containerfile image (started by dist/release.sh): builds the release in /work (a cache kept
# between runs) and writes dist/out/starlight-linux-x86_64.tar.gz (+ .sha256) into the source tree at /src.
#   - SDL3 (shared, bundled: Ubuntu 24.04 has no SDL3), from source
#   - LLVM with only the SPIR-V target and SPIRV-Tools, static, from source, for air2spv
#   - starlight and starlight-rt with --no-default-features (no development tooling)
set -eu
SDL_TAG=release-3.4.22
LLVM_TAG=llvmorg-23.1.7
SPIRV_TAG=vulkan-sdk-1.4.370.0
JOBS=$(nproc)
SRC=/src
WORK=/work
mkdir -p "$WORK"
cd "$WORK"

clone() { # url tag dir [sparse paths...]
    url=$1 tag=$2 dir=$3; shift 3
    [ -d "$dir/.git" ] && return
    git clone --quiet --depth 1 --branch "$tag" --filter=blob:none ${1:+--sparse} "$url" "$dir"
    [ $# -gt 0 ] && git -C "$dir" sparse-checkout set "$@"
    true
}

# ---- SDL3 ----
if [ ! -f sdl/lib/libSDL3.so.0 ]; then
    clone https://github.com/libsdl-org/SDL.git "$SDL_TAG" sdl-src
    cmake -S sdl-src -B sdl-build -G Ninja -DCMAKE_BUILD_TYPE=Release -DCMAKE_INSTALL_PREFIX="$WORK/sdl" \
        -DCMAKE_INSTALL_LIBDIR=lib -DSDL_SHARED=ON -DSDL_STATIC=OFF -DSDL_TESTS=OFF -DSDL_EXAMPLES=OFF
    cmake --build sdl-build -j "$JOBS"
    cmake --install sdl-build
fi

# ---- LLVM (SPIR-V backend only, static) ----
if [ ! -f llvm/lib/cmake/llvm/LLVMConfig.cmake ]; then
    clone https://github.com/llvm/llvm-project.git "$LLVM_TAG" llvm-src llvm cmake third-party libc
    cmake -S llvm-src/llvm -B llvm-build -G Ninja -DCMAKE_BUILD_TYPE=Release -DCMAKE_INSTALL_PREFIX="$WORK/llvm" \
        -DLLVM_TARGETS_TO_BUILD=SPIRV -DLLVM_ENABLE_PROJECTS= -DLLVM_INCLUDE_TESTS=OFF -DLLVM_INCLUDE_BENCHMARKS=OFF \
        -DLLVM_INCLUDE_EXAMPLES=OFF -DLLVM_INCLUDE_DOCS=OFF -DLLVM_BUILD_TOOLS=OFF -DLLVM_INCLUDE_TOOLS=OFF \
        -DLLVM_BUILD_UTILS=OFF -DLLVM_INCLUDE_UTILS=OFF -DLLVM_ENABLE_ZLIB=OFF -DLLVM_ENABLE_ZSTD=OFF \
        -DLLVM_ENABLE_LIBXML2=OFF -DLLVM_ENABLE_TERMINFO=OFF -DLLVM_ENABLE_LIBEDIT=OFF -DLLVM_ENABLE_BINDINGS=OFF \
        -DLLVM_ENABLE_RTTI=ON -DLLVM_ENABLE_ASSERTIONS=OFF
    cmake --build llvm-build -j "$JOBS"
    cmake --install llvm-build
fi

# ---- SPIRV-Tools (static) ----
if [ ! -f spirv/lib/libSPIRV-Tools-opt.a ]; then
    clone https://github.com/KhronosGroup/SPIRV-Headers.git "$SPIRV_TAG" spirv-headers
    clone https://github.com/KhronosGroup/SPIRV-Tools.git "$SPIRV_TAG" spirv-tools
    cmake -S spirv-tools -B spirv-build -G Ninja -DCMAKE_BUILD_TYPE=Release -DCMAKE_INSTALL_PREFIX="$WORK/spirv" \
        -DCMAKE_INSTALL_LIBDIR=lib -DSPIRV-Headers_SOURCE_DIR="$WORK/spirv-headers" -DSPIRV_SKIP_TESTS=ON \
        -DSPIRV_SKIP_EXECUTABLES=ON -DSPIRV_WERROR=OFF -DBUILD_SHARED_LIBS=OFF -DSPIRV_TOOLS_BUILD_STATIC=ON
    cmake --build spirv-build -j "$JOBS"
    cmake --install spirv-build
fi

# ---- air2spv, linked statically against both (and libstdc++) ----
mkdir -p air2spv-build
cat > air2spv-build/CMakeLists.txt <<EOF
cmake_minimum_required(VERSION 3.20)
project(air2spv CXX)
find_package(LLVM REQUIRED CONFIG PATHS $WORK/llvm NO_DEFAULT_PATH)
add_executable(air2spv $SRC/shaderc/air2spv.cpp)
set_target_properties(air2spv PROPERTIES CXX_STANDARD 17)
target_include_directories(air2spv PRIVATE \${LLVM_INCLUDE_DIRS} $WORK/spirv/include)
target_compile_definitions(air2spv PRIVATE \${LLVM_DEFINITIONS})
llvm_map_components_to_libnames(LLVM_LIBS bitreader core passes support targetparser target mc spirvcodegen spirvdesc spirvinfo)
target_link_libraries(air2spv PRIVATE \${LLVM_LIBS} $WORK/spirv/lib/libSPIRV-Tools-opt.a $WORK/spirv/lib/libSPIRV-Tools.a
    -static-libstdc++ -static-libgcc)
EOF
cmake -S air2spv-build -B air2spv-build/out -G Ninja -DCMAKE_BUILD_TYPE=Release
cmake --build air2spv-build/out -j "$JOBS"

# ---- Starlight ----
export CARGO_TARGET_DIR="$WORK/target"
# starlight-rt links SDL3 from the release's lib/ (beside bin/).
export RUSTFLAGS="-L $WORK/sdl/lib -C link-arg=-Wl,-rpath,\$ORIGIN/../lib"
cd "$SRC"
case "${FLAVOUR:-release}" in
    release) name=starlight-linux-x86_64 features=--no-default-features ;;
    xess-test) name=starlight-xess-test features= ;;
    *) echo "unknown flavour $FLAVOUR" >&2; exit 1 ;;
esac
cargo build --release --offline --locked $features
version=$(sed -n 's/^version = "\(.*\)"/\1/p' launcher/Cargo.toml | head -1)

# ---- package ----
pkg="$WORK/pkg/starlight"
rm -rf "$WORK/pkg"
mkdir -p "$pkg/bin" "$pkg/lib" "$pkg/darwin/lib" "$pkg/licenses"
cp "$WORK/target/release/starlight" "$WORK/target/release/starlight-rt" "$WORK/air2spv-build/out/air2spv" "$pkg/bin/"
strip "$pkg/bin/air2spv"   # symbols only; the Starlight binaries keep line tables for crash reports
install -m 755 "$WORK/sdl/lib/libSDL3.so.0" "$pkg/lib/"
cp "$SRC/target/darwin/lib/libc++.1.dylib" "$pkg/darwin/lib/"   # Mach-O, from sdk/build.sh (LLVM libc++ source)
cp "$SRC/launcher/uninstall.sh" "$pkg/"
cp "$SRC/dist/install.sh" "$pkg/"   # the launcher's updater runs it (Settings → Updates, `starlight update`)
cp "$SRC/LICENSE" "$pkg/"
cp "$WORK/llvm-src/llvm/LICENSE.TXT" "$pkg/licenses/LLVM.txt"          # air2spv (static LLVM), libc++.1.dylib
cp "$WORK/sdl-src/LICENSE.txt" "$pkg/licenses/SDL3.txt"
cp "$WORK/spirv-tools/LICENSE" "$pkg/licenses/SPIRV-Tools.txt"
cp "$SRC/runtime/src/metal/fsr1/LICENSE.txt" "$pkg/licenses/AMD-FSR1.txt"
cp "$SRC/runtime/src/metal/fsr3/LICENSE.txt" "$pkg/licenses/AMD-FSR3.txt"
cp "$SRC/dist/NOTICE.txt" "$pkg/"
echo "$version" > "$pkg/VERSION"
if [ "$name" = starlight-xess-test ]; then
    rm "$pkg/install.sh" "$pkg/uninstall.sh"   # it runs from its folder
    install -m 755 "$SRC/dist/xess-test.sh" "$pkg/"
fi
strip --strip-unneeded "$pkg/lib/libSDL3.so.0"

# Every shared library the binaries need must be on the target system or in lib/.
for b in "$pkg/bin/"*; do
    LD_LIBRARY_PATH="$pkg/lib" ldd "$b" | grep "not found" && { echo "missing libraries for $b" >&2; exit 1; }
done
objdump -T "$pkg/bin/"* "$pkg/lib/"* | grep -o 'GLIBC_[0-9.]*' | sort -Vu | tail -1

mkdir -p "$SRC/dist/out"
out="$SRC/dist/out/$name.tar.gz"
tar -C "$WORK/pkg" --owner=0 --group=0 -czf "$out" starlight
(cd "$SRC/dist/out" && sha256sum "$name.tar.gz" > "$name.tar.gz.sha256")
ls -la "$SRC/dist/out"
echo "Starlight $version packaged"
