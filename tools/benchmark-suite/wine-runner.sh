#!/usr/bin/env bash
set -euo pipefail

repo=$(cd -- "$(dirname -- "$0")/../.." && pwd)
default_prefix="$repo/local/benchmarks/gpu/wine-prefix"
prefix=${BENCH_WINE_PREFIX:-$default_prefix}
selected_icd=${VK_DRIVER_FILES:-}
source "$repo/env.sh"
export WINEPREFIX="$prefix"
export WINESERVER="$WINESERVER_BIN"
export WINEDLLOVERRIDES=${WINEDLLOVERRIDES:-"d3d12,d3d12core,dxgi=n,b;winemenubuilder.exe=d"}
export MESA_SHADER_CACHE_DIR="$prefix/mesa-cache"
export VKD3D_SHADER_CACHE_PATH="$prefix/vkd3d-cache"

if [[ ${BENCH_GPU_MODE:-hardware} == software ]]; then
    [[ -f ${BENCH_LAVAPIPE_ICD:-} ]] || { echo "Set BENCH_LAVAPIPE_ICD to the Lavapipe Vulkan ICD file." >&2; exit 1; }
    export VK_DRIVER_FILES="$BENCH_LAVAPIPE_ICD"
elif [[ -n $selected_icd ]]; then
    export VK_DRIVER_FILES="$selected_icd"
elif [[ ! -f $VK_DRIVER_FILES ]]; then
    unset VK_DRIVER_FILES
fi

exec "$WINE_BIN" "$@"
