#!/bin/sh
# Build air2spv (Metal shader pack -> Vulkan SPIR-V) against the system LLVM and SPIRV-Tools.
set -e
cd "$(dirname "$0")/.."
mkdir -p target/release
clang++ -O2 -std=c++17 $(llvm-config --cxxflags) -fexceptions shaderc/air2spv.cpp -o target/release/air2spv \
  $(llvm-config --ldflags --libs) -lSPIRV-Tools-opt -lSPIRV-Tools
echo target/release/air2spv
