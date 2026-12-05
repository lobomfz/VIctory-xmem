#!/bin/bash
# Assembles the AppDir the AppImage is made from, and optionally makes it.
#
# The AppDir is a Wine install plus what victory.exe loads through it, laid out
# the way AppRun.sh expects:
#
#   AppRun                             from packaging/appimage/AppRun.sh
#   victory.desktop, victory.svg       generated here (see xtask/src/policy.rs:
#                                      a .desktop or .svg in the tree is not a
#                                      file type the repository allows)
#   usr/bin/victory.exe
#   usr/bin/{wine,wineboot,wineserver} and usr/lib/wine/   the bundled Wine
#   usr/lib/victory/mesa/libvulkan_radeon.so              Mesa's RADV
#   usr/lib/victory/drm/libdrm*.so*                       its AMD client
#   usr/bin/{d3d12,d3d12core,dxgi,d3dcompiler_47}.dll     the titles' APIs
#   usr/bin/dxc/{dxcompiler,dxil}.dll                     the DXIL validator
#   usr/share/victory/{run.conf.default,presets,mesa}      the menu's settings
#   usr/share/drirc.d/                                    RADV's own defaults
#
# Usage: packaging/appimage/mkappdir.sh --exe PATH [--deps DIR] [--appdir DIR]
#          [--version TEXT] [--output FILE.AppImage] [--dry-run]
set -euo pipefail
root=$(cd "$(dirname "$(readlink -f "$0")")/../.." && pwd)
deps=$root/deps
appdir=$root/build/appimage/VIctory.AppDir
version=
output=
dry_run=0
exe=

ok() { printf '  %s\n' "$*"; }
die() { echo "mkappdir: $*" >&2; exit 1; }

usage() { sed -n '2,25p' "$0" | sed 's/^# \{0,1\}//'; }

while [ "$#" -gt 0 ]; do
  case "$1" in
    --exe) exe=${2:?--exe needs a path}; shift 2 ;;
    --exe=*) exe=${1#--exe=}; shift ;;
    --deps) deps=${2:?--deps needs a directory}; shift 2 ;;
    --deps=*) deps=${1#--deps=}; shift ;;
    --appdir) appdir=${2:?--appdir needs a directory}; shift 2 ;;
    --appdir=*) appdir=${1#--appdir=}; shift ;;
    --version) version=${2:?--version needs text}; shift 2 ;;
    --version=*) version=${1#--version=}; shift ;;
    --output) output=${2:?--output needs a path}; shift 2 ;;
    --output=*) output=${1#--output=}; shift ;;
    --dry-run) dry_run=1; shift ;;
    -h|--help) usage; exit 0 ;;
    *) die "unknown argument: $1 (see --help)" ;;
  esac
done

[ -n "$exe" ] || die "no --exe: the victory.exe built for Windows"
[ -f "$exe" ] || die "no such file: $exe"
version=${version:-${VIctory_VERSION:-0.1.0}}
[ -d "$deps/wine-inst/usr/bin" ] || die "$deps/wine-inst is missing: run packaging/appimage/build-deps.sh wine"

# meson installs into lib, lib64 or lib/<multiarch>, so a library is found by
# name under the prefix instead of at a path guessed here.
under_libdirs() {
  local pref=$1 d
  shift
  for d in "$pref"/lib "$pref"/lib64 "$pref"/lib/*; do
    [ -d "$d" ] || continue
    find "$d" -maxdepth 1 \( "$@" \) 2>/dev/null
  done | sort
}

copy_file() {
  local from=$1 to=$2
  mkdir -p "$(dirname "$to")"
  install -m 644 "$from" "$to"
}
# Wine's own tree keeps its layout: the loader finds lib/wine beside bin/wine.
copy_tree() {
  local from=$1 to=$2
  [ -d "$from" ] || die "missing $from"
  mkdir -p "$to"
  cp -a "$from/." "$to/"
}

wine_inst=$deps/wine-inst/usr
echo "appdir: $appdir"
rm -rf "$appdir"
mkdir -p "$appdir/usr/bin" "$appdir/usr/lib" "$appdir/usr/share"

echo "wine"
copy_tree "$wine_inst/bin" "$appdir/usr/bin"
copy_tree "$wine_inst/lib/wine" "$appdir/usr/lib/wine"
# A build that installs shared libraries beside lib/wine (a distribution's
# layout) rather than only inside it keeps them findable by AppRun.
for lib in "$wine_inst"/lib/*; do
  [ -d "$lib" ] || continue
  if [ "$(basename "$lib")" != wine ]; then
    copy_tree "$lib" "$appdir/usr/lib/$(basename "$lib")"
  fi
done
[ -d "$wine_inst/share/wine" ] && copy_tree "$wine_inst/share/wine" "$appdir/usr/share/wine"
[ -x "$appdir/usr/bin/wine" ] || die "the Wine install has no bin/wine"
[ -x "$appdir/usr/bin/wineserver" ] || die "the Wine install has no bin/wineserver"
ok "bin/wine, bin/wineserver, lib/wine ($(du -sh "$appdir/usr/lib/wine" | cut -f1))"

echo "victory.exe"
copy_file "$exe" "$appdir/usr/bin/victory.exe"
ok "usr/bin/victory.exe ($(du -h "$exe" | cut -f1))"

echo "mesa"
mesa_so=$(under_libdirs "$deps/mesa-inst" -name libvulkan_radeon.so | head -n 1)
[ -n "$mesa_so" ] || die "no libvulkan_radeon.so under $deps/mesa-inst/lib: run packaging/appimage/build-deps.sh mesa"
copy_file "$mesa_so" "$appdir/usr/lib/victory/mesa/libvulkan_radeon.so"
copy_file "$deps/mesa-inst/share/vulkan/icd.d/radeon_icd.x86_64.json" \
  "$appdir/usr/share/victory/mesa/radeon_icd.x86_64.json"
if [ -d "$deps/mesa-inst/share/drirc.d" ]; then
  copy_tree "$deps/mesa-inst/share/drirc.d" "$appdir/usr/share/drirc.d"
fi
ok "libvulkan_radeon.so ($(du -h "$mesa_so" | cut -f1))"

echo "libdrm"
drm_libs=$(under_libdirs "$deps/libdrm-inst" \
  -name 'libdrm.so*' -o -name 'libdrm_amdgpu.so*')
[ -n "$drm_libs" ] || die "no libdrm under $deps/libdrm-inst/lib: run packaging/appimage/build-deps.sh libdrm"
mkdir -p "$appdir/usr/lib/victory/drm"
for lib in $drm_libs; do
  # Symlinks matter: libdrm_amdgpu.so.1 is found by its soname.
  cp -a "$lib" "$appdir/usr/lib/victory/drm/"
done
ok "libdrm ($(du -sh "$appdir/usr/lib/victory/drm" | cut -f1))"

echo "direct3d"
for dll in d3d12.dll d3d12core.dll dxgi.dll d3dcompiler_47.dll; do
  case "$dll" in
    d3d12.dll|d3d12core.dll) from=$deps/vkd3d/build/libs/${dll%.dll}/"$dll" ;;
    *) from=$deps/"$dll" ;;
  esac
  [ -f "$from" ] || die "no $from: run packaging/appimage/build-deps.sh (vkd3d, dlls)"
  copy_file "$from" "$appdir/usr/bin/$dll"
done
ok "d3d12.dll, d3d12core.dll, dxgi.dll, d3dcompiler_47.dll"
for dll in dxcompiler.dll dxil.dll; do
  copy_file "$deps/dxc/$dll" "$appdir/usr/bin/dxc/$dll"
done
ok "usr/bin/dxc"

echo "settings"
copy_file "$root/run.conf.default" "$appdir/usr/share/victory/run.conf.default"
for preset in "$root"/presets/*.conf; do
  copy_file "$preset" "$appdir/usr/share/victory/presets/$(basename "$preset")"
done
ok "run.conf.default, $(set -- "$root"/presets/*.conf; echo $#) presets"

echo "launcher"
install -m 755 "$root/packaging/appimage/AppRun.sh" "$appdir/AppRun"
cat > "$appdir/victory.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=VIctory
GenericName=VIctory xmem
Comment=Runs the title from your own game folder through the bundled Wine, vkd3d-proton and RADV
Exec=victory play
Icon=victory
Terminal=false
Categories=Game;
Keywords=victory;
X-AppImage-Version=$version
EOF
cat > "$appdir/victory.svg" <<'EOF'
<?xml version="1.0" encoding="UTF-8"?>
<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 256 256" width="256" height="256">
  <defs>
    <linearGradient id="bg" x1="0" y1="0" x2="1" y2="1">
      <stop offset="0" stop-color="#1b2a4a"/>
      <stop offset="1" stop-color="#0a1020"/>
    </linearGradient>
    <linearGradient id="v" x1="0" y1="0" x2="0" y2="1">
      <stop offset="0" stop-color="#7fd4ff"/>
      <stop offset="1" stop-color="#2f8fd8"/>
    </linearGradient>
  </defs>
  <rect x="8" y="8" width="240" height="240" rx="44" fill="url(#bg)"/>
  <rect x="8" y="8" width="240" height="240" rx="44" fill="none" stroke="#3b5a86" stroke-width="6"/>
  <path d="M64 74 L112 182 L128 182 L176 74 L146 74 L120 142 L94 74 Z" fill="url(#v)"/>
  <path d="M96 196 L160 196" stroke="#3b5a86" stroke-width="10" stroke-linecap="round"/>
</svg>
EOF
ok "AppRun, victory.desktop, victory.svg"

echo "size: $(du -sh "$appdir" | cut -f1)"

if [ -z "$output" ] || [ "$dry_run" = 1 ]; then
  echo "appdir ready: $appdir (no AppImage built)"
  exit 0
fi

echo "appimage"
tool=${APPIMAGETOOL:-$deps/tarballs/appimagetool-x86_64.AppImage}
if [ ! -x "$tool" ]; then
  url=https://github.com/AppImage/appimagetool/releases/download/1.9.1/appimagetool-x86_64.AppImage
  sum=ed4ce84f0d9caff66f50bcca6ff6f35aae54ce8135408b3fa33abfc3cb384eb0
  mkdir -p "$(dirname "$tool")"
  curl -fL --retry 3 -sS -o "$tool.part" "$url"
  if ! echo "$sum  $tool.part" | sha256sum -c --status; then
    rm -f "$tool.part"
    die "$url is not the appimagetool expected"
  fi
  mv "$tool.part" "$tool"
  chmod +x "$tool"
fi
mkdir -p "$(dirname "$output")"
# extract-and-run: the build may have no FUSE, and the tool only needs to read
# itself. SOURCE_DATE_EPOCH, when the caller sets it, keeps the build's date.
ARCH=x86_64 ARCH=x86_64 "$tool" --appimage-extract-and-run --no-appstream "$appdir" "$output"
echo "appimage: $output ($(du -h "$output" | cut -f1))"
