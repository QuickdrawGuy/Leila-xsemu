#!/usr/bin/env bash
set -euo pipefail

cxx=${CXX:-x86_64-w64-mingw32-clang++}
headers=${1:-/usr/include/directx}
shim="$(dirname "$0")/../d3d12ma/shim.cpp"

if [[ ! -r "$headers/d3d12.h" ]]; then
    echo "Pass the directory containing Microsoft's DirectX-Headers d3d12.h." >&2
    exit 2
fi

"$cxx" -std=c++17 -fsyntax-only "$shim"

"$cxx" -std=c++17 -fsyntax-only -I"$headers" -include "$headers/d3d12.h" -include "$shim" -x c++ - <<'CPP'
#if !defined(__MINGW32__) || defined(_MSC_VER)
#error This regression requires a Windows GNU target.
#endif
#include <type_traits>
using Query = decltype(&ID3D12Device::GetResourceAllocationInfo);
static_assert(std::is_invocable_r_v<D3D12_RESOURCE_ALLOCATION_INFO*, Query,
    ID3D12Device*, D3D12_RESOURCE_ALLOCATION_INFO*, UINT, UINT, const D3D12_RESOURCE_DESC*>);
CPP
