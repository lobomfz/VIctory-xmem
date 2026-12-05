#!/usr/bin/env bash
# AppRun for the VIctory AppImage.
#
# The image carries everything a checkout would have built: Wine (with
# patches/wine.patch in its server), vkd3d-proton's d3d12, DXVK's dxgi,
# d3dcompiler_47, DXC and Mesa's RADV. What it cannot carry is the user's game
# dump, so the game folder is asked for on first use, kept in the user's
# run.conf and overridable with --game-dir or VICTORY_GAME_DIR.
#
# The environment below mirrors run.sh: a preset, then run.conf, then the
# command line, with every path victory.exe reads as a Windows path.
set -euo pipefail

appdir=$(dirname "$(readlink -f "$0")")
usr=$appdir/usr
share=$usr/share/victory
wine=$usr/bin/wine
wineserver=$usr/bin/wineserver
exe=$usr/bin/victory.exe
data=${VICTORY_DATA_HOME:-${XDG_DATA_HOME:-$HOME/.local/share}/victory}
cache=${XDG_CACHE_HOME:-$HOME/.cache}/victory
prefix=${VICTORY_WINEPREFIX:-$data/prefix}
run_conf=$data/run.conf
drops=$data/dlls

win() { printf 'Z:%s' "${1//\//\\}"; }
die() { echo "$*" >&2; exit 1; }

# A folder picker that works however the game was started: the desktop entry
# has no terminal, so a dialog stands in for the prompt there. It prints the
# folder only once it holds the title's executable, and says why when it does
# not, so a wrong pick never becomes the saved setting.
pick_folder() {
  local answer attempts=0
  if [ -t 0 ] && [ -t 1 ]; then
    while :; do
      read -r -e -p 'Game folder: ' answer || return 1
      answer=${answer/#\~/$HOME}
      answer=${answer%/}
      if [ -f "$answer/game_scarlett_master.exe" ]; then
        printf '%s' "$answer"
        return 0
      fi
      echo "No game_scarlett_master.exe in '$answer'. Try again (Ctrl+C to quit)."
    done
  fi
  while [ "$attempts" -lt 3 ]; do
    attempts=$((attempts + 1))
    if command -v zenity >/dev/null 2>&1; then
      answer=$(zenity --file-selection --directory --title="Where is your VIctory game folder?" 2>/dev/null) || return 1
    elif command -v kdialog >/dev/null 2>&1; then
      answer=$(kdialog --getexistingdirectory "$HOME" --title "Where is your VIctory game folder?" 2>/dev/null) || return 1
    else
      echo "No folder picker here: pass --game-dir, or run this from a terminal." >&2
      return 1
    fi
    answer=${answer%/}
    [ -n "$answer" ] || return 1
    if [ -f "$answer/game_scarlett_master.exe" ]; then
      printf '%s' "$answer"
      return 0
    fi
    echo "No game_scarlett_master.exe in '$answer'." >&2
  done
  return 1
}

usage() {
  cat <<EOF
usage: $0 [play|shaders|warm] [--game-dir DIR] [VAR=value...] [-- args...]

  play      run the title (default)
  shaders   translate every shader the title ships into the shader cache
  warm      make the host pipelines earlier runs used (VICTORY_WARM)

  --game-dir DIR   the folder with game_scarlett_master.exe
  VAR=value        a setting for this run only (see usr/share/victory/run.conf.default)
  -- args...       passed to victory.exe

First run: the game folder is asked for once and saved in $run_conf.
Settings: $run_conf, or the in-game menu (F1). Cache: $cache.
Optional FSR 4 DLLs: drop them in $drops (see docs/BUILD.md, "AppImage").
EOF
}

mode=
game_arg=
assigns=()
passthrough=()
while [ "$#" -gt 0 ]; do
  case "$1" in
    -h|--help) usage; exit 0 ;;
    --game-dir) [ "$#" -ge 2 ] || die "--game-dir needs a folder"; game_arg=$2; shift 2 ;;
    --game-dir=*) game_arg=${1#--game-dir=}; shift ;;
    play|shaders|warm) mode=$1; shift ;;
    --) shift; passthrough+=("$@"); break ;;
    *=*) assigns+=("$1"); shift ;;
    *) die "unknown argument: $1 (see --help)" ;;
  esac
done
mode=${mode:-play}

[ -x "$wine" ] || die "the AppImage is incomplete: no $wine"
[ -x "$wineserver" ] || die "the AppImage is incomplete: no $wineserver"
[ -f "$exe" ] || die "the AppImage is incomplete: no $exe"

mkdir -p "$data" "$data/local" "$drops" "$cache/cache" "$cache/data" "$cache/icd.d"

# The user's settings file. Its descriptions come from the bundled
# run.conf.default, so the in-game menu has something to show.
if [ ! -f "$run_conf" ]; then
  {
    printf '# Written by the VIctory AppImage. Open it to see the settings the\n'
    printf '# in-game menu has, or press F1 in the game. Nothing here applies\n'
    printf '# until a line is written (the defaults are what the game uses).\n'
    printf '\n# GAME=/path/to/your/dump\n'
  } > "$run_conf"
fi

# A preset is a base below run.conf, which is below the command line.
preset=$(sed -n 's/^VICTORY_PRESET=//p' "$run_conf" 2>/dev/null | tail -n 1)
for kv in ${assigns[@]+"${assigns[@]}"}; do
  case "$kv" in VICTORY_PRESET=*) preset=${kv#VICTORY_PRESET=} ;; esac
done
case "$preset" in
  "") ;;
  potato|low|medium|high|ultra)
    if [ -f "$share/presets/$preset.conf" ]; then
      set -a
      # shellcheck disable=SC1090
      . "$share/presets/$preset.conf"
      set +a
      echo "preset: $preset"
    else
      echo "warning: preset '$preset' has no presets/$preset.conf" >&2
    fi
    ;;
  *) echo "warning: unknown preset '$preset' (potato, low, medium, high, ultra)" >&2 ;;
esac
set -a
# shellcheck disable=SC1090
. "$run_conf"
set +a
for kv in ${assigns[@]+"${assigns[@]}"}; do
  [[ $kv == *=* ]] || continue
  # shellcheck disable=SC2163 # the value is NAME=value, so this is meant
  export "$kv"
done

# The game folder: --game-dir, then GAME (run.conf or environment), then
# VICTORY_GAME_DIR, then ask once on a terminal.
game=${game_arg:-${GAME:-${VICTORY_GAME_DIR:-}}}
if [ -n "$game" ] && [[ $game != [A-Za-z]:\\* ]]; then
  game=${game/#\~/$HOME}
  game=${game%/}
fi
missing=
if [ -n "$game" ] && [[ $game != [A-Za-z]:\\* ]] && [ ! -f "$game/game_scarlett_master.exe" ]; then
  echo "No game_scarlett_master.exe in '$game'." >&2
  missing=1
elif [ -z "$game" ]; then
  missing=1
fi
# A folder the caller named is not guessed at a second time: a wrong
# --game-dir is an error, not a reason to ask.
if [ -n "$missing" ] && [ -n "$game_arg" ]; then
  die "--game-dir '$game_arg' has no game_scarlett_master.exe"
fi
if [ -n "$missing" ]; then
  [ -t 0 ] && echo "Where is your game folder (the one with game_scarlett_master.exe)?"
  if game=$(pick_folder) && [ -n "$game" ]; then
    game=${game%/}
    if grep -q '^GAME=' "$run_conf" 2>/dev/null; then
      sed -i "s|^GAME=.*|GAME=$(printf '%q' "$game")|" "$run_conf"
    else
      {
        printf 'GAME=%q\n' "$game"
        cat "$run_conf"
      } > "$run_conf.new" && mv "$run_conf.new" "$run_conf"
    fi
    echo "Saved to $run_conf"
    missing=
  fi
fi
if [ -n "$missing" ]; then
  die "no game: pass --game-dir /path/to/your/dump, set GAME in $run_conf, or set VICTORY_GAME_DIR"
fi
if [[ $game != [A-Za-z]:\\* ]]; then
  game_win=$(win "$game")
else
  game_win=$game
fi

# Wine: the bundled one, its patched wineserver, and a prefix of the user's.
export WINEPREFIX=$prefix
export WINESERVER=$wineserver
export WINEDEBUG=${WINEDEBUG:--all}
export WINEFSYNC=${WINEFSYNC:-1}
export GLIBC_TUNABLES=${GLIBC_TUNABLES:-glibc.pthread.rseq=0}
# RADV is built against the image's libdrm (Mesa wants 2.4.133 or newer), so
# that one comes first. Wine's own libraries are beside its loader and need no
# path; a build that also installs into lib/<multiarch> is covered as well.
libs=$appdir/usr/lib/victory/drm
if [ -d "$appdir/usr/lib/x86_64-linux-gnu" ]; then
  libs=$libs:$appdir/usr/lib/x86_64-linux-gnu
fi
export LD_LIBRARY_PATH=$libs${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}

# The Vulkan driver the image carries. Its ICD json names an absolute path and
# the AppImage's mount point changes between runs, so it is written here.
sed "s|\"library_path\": *\"[^\"]*\"|\"library_path\": \"$usr/lib/victory/mesa/libvulkan_radeon.so\"|" \
  "$share/mesa/radeon_icd.x86_64.json" > "$cache/icd.d/radeon_icd.x86_64.json"
export VK_DRIVER_FILES=$cache/icd.d/radeon_icd.x86_64.json
export VK_ICD_FILENAMES=$VK_DRIVER_FILES
export MESA_SHADER_CACHE_DIR=$cache/mesa
export VKD3D_SHADER_CACHE_PATH=$cache/vkd3d
export SDL_JOYSTICK_DISABLE_UDEV=1
export RADV_PERFTEST="${RADV_PERFTEST:+$RADV_PERFTEST,}nosam"
if [ "${VERBOSE:-0}" != 1 ]; then
  export VKD3D_DEBUG=none VKD3D_SHADER_DEBUG=none DXVK_LOG_LEVEL=none
fi

# What victory.exe reads, as run.sh sets it: the same cache and data folders,
# DXC for the DXIL validator, and the menu's file and state.
export VICTORY_GAME_DIR=$game_win
export VICTORY_CACHE_DIR=$(win "$cache/cache") VICTORY_DATA_DIR=$(win "$cache/data")
export VICTORY_DXC=$(win "$usr/bin/dxc") VICTORY_DXIL=$(win "$usr/bin/dxc/dxil.dll")
export VICTORY_MENU_FILE=$(win "$run_conf") VICTORY_MENU_STATE=$(win "$data/local")
export VICTORY_MENU_DEFS=$(win "$share/run.conf.default")
export VICTORY_BVH_BUILDER=1 VICTORY_BVH_IN_PLACE=1
export WINEDLLOVERRIDES='mmdevapi=b;d3d12,d3d12core,dxgi=n;d3dcompiler_47=n,b;winemenubuilder.exe=d'

# The first run makes the prefix: the same wineboot setup.sh runs, then our
# DLLs go beside the prefix's own so the title's imports resolve to them.
if [ ! -f "$prefix/system.reg" ]; then
  echo "First run: creating the Wine prefix in $prefix (a few seconds)."
  WINEDLLOVERRIDES='mscoree,mshtml=d;winemenubuilder.exe=d' "$wine" wineboot -u
  "$wineserver" -w
fi
sys32=$prefix/drive_c/windows/system32
mkdir -p "$sys32"
dlls=(d3d12.dll d3d12core.dll dxgi.dll d3dcompiler_47.dll)
want=
want=$(sha256sum "${dlls[@]/#/$usr/bin/}" | sha256sum | cut -c1-16)
if [ "$(cat "$sys32/.victory-dlls" 2>/dev/null || true)" != "$want" ]; then
  install -m 644 "${dlls[@]/#/$usr/bin/}" "$sys32/"
  echo "$want" > "$sys32/.victory-dlls"
fi

# FSR 4's DLLs are AMD's, so the image does not carry them: a user who has
# them drops them in $drops and they are installed into the prefix here.
if [ -f "$drops/amdxcffx64.dll" ] || [ -f "$drops/amdxc64.dll" ]; then
  install -m 644 "$drops/amdxcffx64.dll" "$drops/amdxc64.dll" "$sys32/" 2>/dev/null || true
fi
if [ -f "$drops/amd_fidelityfx_upscaler_dx12.dll" ]; then
  export VICTORY_FIDELITYFX_DIR=$(win "$drops")
  export FSR4_UPGRADE=1
fi

unset MLFG_UPGRADE FSR_FG_WATERMARK || true
# Wine runs the title with this as its working folder, so what a shader or log
# leaves behind lands in the user's data, not wherever the image was started.
cd "$data"

echo "Runtime: bundled Wine $("$wine" --version) | Game: $game_win | Cache: $cache"
case "$mode" in
  shaders) set -- shaders "$game_win\\shaders.rpf" ;;
  warm) set -- warm --used ;;
  play) set -- run "$game_win\\game_scarlett_master.exe" --execute --console "${CONSOLE:-series-x}" ;;
esac
exec "$wine" "$exe" "$@" ${passthrough[@]+"${passthrough[@]}"}
