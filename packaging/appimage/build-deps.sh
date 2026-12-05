#!/bin/bash
# Everything the VIctory AppImage carries, built under deps/:
#
#   libdrm 2.4.133             Mesa's RADV client needs it at runtime
#   wayland-protocols 1.49     Mesa's meson asks for >= 1.49
#   glslang 16.7.0             Mesa's meson asks for glslangValidator >= 12.2
#   Mesa 26.3.1 RADV           built by setup.sh mesa, at this libdrm
#   vkd3d-proton               built by setup.sh vkd3d
#   dxgi/d3dcompiler_47/dxc    fetched by setup.sh dlls
#   Wine 11.20                 patches/wine.patch applies to it (offset only)
#   pathcch import library     the one link jammy's mingw-w64 is missing
#
# Nothing here bundles glibc, so the build host sets the floor: CI uses
# ubuntu-22.04 (glibc 2.35) so the image runs on hosts at least that new.
#
# Usage: packaging/appimage/build-deps.sh \
#          [libdrm|wayland-protocols|glslang|pathcch|mesa|vkd3d|dlls|wine]...
#        (default: every step, in that order)
#        packaging/appimage/build-deps.sh bundle [FILE]
#        packaging/appimage/build-deps.sh unbundle FILE
#
# bundle/unbundle carry the built trees between machines: the dependency job
# makes one and publishes it, the AppImage job unpacks it instead of building.
set -euo pipefail
root=$(cd "$(dirname "$(readlink -f "$0")")/../.." && pwd)
deps=$root/deps
tarballs=$deps/tarballs

# name, the folder it is unpacked into under deps/, url, sha256
LIBDRM=(libdrm-2.4.133 libdrm-src \
  https://dri.freedesktop.org/libdrm/libdrm-2.4.133.tar.xz \
  fc68f9d0ba2ea63c9432a299e14fea09fad7a8a66e8039fcd7802ca59f77b4f5)
WAYLAND_PROTOCOLS=(wayland-protocols-1.49 wayland-protocols-src \
  https://gitlab.freedesktop.org/wayland/wayland-protocols/-/releases/1.49/downloads/wayland-protocols-1.49.tar.xz \
  ec4c8f74942d6dff7ace8b4ce4764f0ef9ff618a935d974ea77edee2ad240b14)
WINE=(wine-11.20 wine-src \
  https://dl.winehq.org/wine/source/11.x/wine-11.20.tar.xz \
  eac8ca448f9c0087f963026b4dc276d1e2b7fbb64056edc093e59bbb7e56fe28)
GLSLANG=(glslang-16.7.0 glslang-src \
  https://github.com/KhronosGroup/glslang/archive/refs/tags/16.7.0.tar.gz \
  68b6beb0d4575fdac61b0530a46a427993543124f751fd08954048b4bf6ec04e)
# one file rather than a tarball: name, url, sha256
PATHCCH=(api-ms-win-core-path-l1-1-0.def \
  https://raw.githubusercontent.com/mingw-w64/mingw-w64/v12.0.0/mingw-w64-crt/lib-common/api-ms-win-core-path-l1-1-0.def \
  946658a2f6df814110b250883adf49d81414b7eae1661951d5ccc5b139fbeed4)

fetch() {
  local name=$1 url=$2 sum=$3 to=$tarballs/$(basename "${2%%#*}")
  if [ -f "$to" ] && echo "$sum  $to" | sha256sum -c --status; then return; fi
  mkdir -p "$tarballs"
  echo "fetching $name"
  curl -fL --retry 3 -sS -o "$to.part" "$url"
  if ! echo "$sum  $to.part" | sha256sum -c --status; then
    echo "$url is not the file expected" >&2
    exit 1
  fi
  mv "$to.part" "$to"
}

# A single file lands in deps/ under its own name.
fetch_file() {
  local url=$1 name=$2 sum=$3 to=$deps/$2
  if [ -f "$to" ] && echo "$sum  $to" | sha256sum -c --status; then return; fi
  mkdir -p "$(dirname "$to")"
  echo "fetching $name"
  curl -fL --retry 3 -sS -o "$to.part" "$url"
  if ! echo "$sum  $to.part" | sha256sum -c --status; then
    echo "$url is not the file expected" >&2
    exit 1
  fi
  mv "$to.part" "$to"
}

unpack() {
  local name=$1 dir=$deps/$2 url=$3 sum=$4
  fetch "$name" "$url" "$sum"
  if [ -d "$dir" ]; then return; fi
  mkdir -p "$dir"
  # -x alone, so an xz or a gz tarball both unpack.
  tar -xf "$tarballs/$(basename "$url")" -C "$dir" --strip-components 1
}

# The meson setup tools come from setup.sh's venv, the one it makes for Mesa.
ensure_meson() {
  if ! "$deps/venv/bin/meson" --version >/dev/null 2>&1; then
    python3 -m venv --clear "$deps/venv"
    "$deps/venv/bin/pip" install -q --disable-pip-version-check \
      meson mako pyyaml packaging
  fi
  # setup.sh leaves ninja to the host; here the build may be the only thing on
  # the machine that needs it, so it comes with meson when the host has none.
  if ! command -v ninja >/dev/null 2>&1 && ! "$deps/venv/bin/ninja" --version >/dev/null 2>&1; then
    "$deps/venv/bin/pip" install -q --disable-pip-version-check ninja
  fi
  export PATH=$deps/venv/bin:$PATH
}

# meson installs into lib, lib64 or lib/<multiarch> depending on the host, so
# the .pc files are found rather than assumed.
libdirs() {
  local pref=$1 d
  for d in "$pref"/lib "$pref"/lib64 "$pref"/lib/*; do
    if [ -d "$d" ]; then printf '%s\n' "$d"; fi
  done
}

pkg_config_path() {
  local d out=("$deps/wayland-protocols-inst/share/pkgconfig")
  while read -r d; do out+=("$d/pkgconfig"); done < <(libdirs "$deps/libdrm-inst")
  ( IFS=:; printf '%s' "${out[*]}" )
}

step_libdrm() {
  ensure_meson
  unpack "${LIBDRM[@]}"
  local b=$deps/libdrm-build
  if [ ! -f "$b/build.ninja" ]; then
    meson setup "$b" "$deps/libdrm-src" --prefix "$deps/libdrm-inst" --buildtype release \
      -Dtests=false -Dman-pages=disabled -Dvalgrind=disabled -Dudev=false \
      -Damdgpu=enabled -Dradeon=disabled -Dintel=disabled -Dnouveau=disabled \
      -Dvmwgfx=disabled -Dfreedreno=disabled -Dvc4=disabled -Detnaviv=disabled
  fi
  meson install -C "$b"
}

step_wayland_protocols() {
  ensure_meson
  unpack "${WAYLAND_PROTOCOLS[@]}"
  local b=$deps/wayland-protocols-build
  if [ ! -f "$b/build.ninja" ]; then
    meson setup "$b" "$deps/wayland-protocols-src" --prefix "$deps/wayland-protocols-inst" \
      --buildtype release -Dtests=false
  fi
  meson install -C "$b"
}

# Mesa's meson refuses to configure RADV without glslangValidator >= 12.2
# (deps/mesa/meson.build:757, for the BVH preambles), and jammy ships 11.8.
# cmake is the one tool this step needs that the others do not.
step_glslang() {
  unpack "${GLSLANG[@]}"
  command -v cmake >/dev/null 2>&1 || { echo "cmake: not installed" >&2; exit 1; }
  local b=$deps/glslang-build inst=$deps/glslang-inst gen=()
  if [ ! -f "$b/build.ninja" ]; then
    if command -v ninja >/dev/null 2>&1; then gen=(-G Ninja); fi
    cmake -S "$deps/glslang-src" -B "$b" "${gen[@]}" -DCMAKE_BUILD_TYPE=Release \
      -DCMAKE_INSTALL_PREFIX="$inst" -DENABLE_OPT=OFF -DENABLE_CTEST=OFF \
      -DGLSLANG_TESTS=OFF -DBUILD_EXTERNAL=OFF
  fi
  cmake --build "$b" -j"$(nproc)"
  cmake --install "$b"
  "$inst/bin/glslangValidator" --version | head -1
}

# setup.sh's own steps, with the pinned libdrm and wayland-protocols in front
# of the host's, the glslang built above ahead of any the host has, and the
# Wine built below on PATH for its tool check.
setup_step() {
  PKG_CONFIG_PATH="$(pkg_config_path)${PKG_CONFIG_PATH:+:$PKG_CONFIG_PATH}" \
  LD_LIBRARY_PATH="$deps/wine-inst/usr/lib/x86_64-linux-gnu:$deps/wine-inst/usr/lib:$deps/libdrm-inst/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}" \
  PATH="$deps/glslang-inst/bin:$deps/wine-inst/usr/bin:$PATH" \
    "$root/setup.sh" "$@"
}

# vkd3d-proton links -lpathcch (deps/vkd3d/meson.build:108) for the
# PathCchCombineEx and PathCchRemoveFileSpec calls in
# deps/vkd3d/libs/vkd3d-common/platform.c. jammy's mingw-w64 is 8.0.0 and ships
# pathcch.h without the import library, while bookworm's and trixie's ship both.
# The library only maps the apiset api-ms-win-core-path-l1-1-0, which Wine and
# Windows 8+ export, and mingw-w64 generates it from this .def, so dlltool can
# make the same one here rather than borrow a newer distro's binary.
#
# It has to go into the toolchain's own lib directory: meson finds libraries
# with the compiler, and a cross driver ignores LIBRARY_PATH (checked: the link
# still resolved the toolchain copy), while the cross file setup.sh uses is
# vkd3d's own and names the compiler by bare name.
step_pathcch() {
  local dir=/usr/x86_64-w64-mingw32/lib probe=$deps/pathcch-probe.exe
  local def=$deps/${PATHCCH[0]} lib=$deps/mingw-compat/libpathcch.a
  if printf 'int main(void){return 0;}' |
     x86_64-w64-mingw32-gcc -x c - -o "$probe" -lpathcch 2>/dev/null; then
    rm -f "$probe"
    echo "pathcch: the toolchain has it"
    return 0
  fi
  rm -f "$probe"
  command -v x86_64-w64-mingw32-dlltool >/dev/null 2>&1 || {
    echo "x86_64-w64-mingw32-dlltool: not installed" >&2
    exit 1
  }
  fetch_file "${PATHCCH[1]}" "${PATHCCH[0]}" "${PATHCCH[2]}"
  mkdir -p "$(dirname "$lib")"
  x86_64-w64-mingw32-dlltool -k -d "$def" -l "$lib"
  if ! install -m644 "$lib" "$dir/libpathcch.a" 2>/dev/null; then
    # A CI runner has passwordless sudo; a dev machine may not, and -n keeps
    # this from stopping to ask in the middle of a build.
    sudo -n install -m644 "$lib" "$dir/libpathcch.a" 2>/dev/null || {
      echo "pathcch goes into $dir, which needs root:" >&2
      echo "  sudo install -m644 $lib $dir/libpathcch.a" >&2
      exit 1
    }
  fi
  echo "pathcch: $dir/libpathcch.a"
}

step_dlls() { ensure_meson; setup_step dlls; }
step_mesa() { ensure_meson; setup_step mesa; }
step_vkd3d() { ensure_meson; setup_step vkd3d; }

step_wine() {
  unpack "${WINE[@]}"
  local src=$deps/wine-src plain=$deps/wine-build inst=$deps/wine-inst
  if [ ! -f "$src/.victory-patched" ]; then
    # setup.sh only patches the server of the Wine a host already runs, and
    # silently falls back to the system wineserver when the patch does not
    # apply. The image has one Wine and it must be the patched one.
    if ! git -C "$src" apply --check "$root/patches/wine.patch" 2>"$src/.victory-apply.log"; then
      echo "patches/wine.patch does not apply to ${WINE[0]}: rebase it on a newer Wine" >&2
      cat "$src/.victory-apply.log" >&2
      exit 1
    fi
    git -C "$src" apply "$root/patches/wine.patch"
    touch "$src/.victory-patched"
  fi
  mkdir -p "$plain"
  if [ ! -f "$plain/Makefile" ]; then
    ( cd "$plain" && "$src/configure" --prefix=/usr --enable-win64 --disable-tests )
  fi
  echo "building wine (this is the long step)"
  make -C "$plain" -j"$(nproc)"
  rm -rf "$inst"
  make -C "$plain" install DESTDIR="$inst"
  # Debug info is most of an unstripped Wine; the image ships stripped ones.
  if [ "${NOSTRIP:-0}" != 1 ]; then
    find "$inst" -name '*.so' -o -name '*.so.*' | xargs -r strip --strip-unneeded
    find "$inst" -name '*.dll' -o -name '*.exe' -o -name '*.drv' | xargs -r x86_64-w64-mingw32-strip
  fi
  # The patched wineserver is the point: check that it is there and runs.
  [ -x "$inst/usr/bin/wineserver" ] || { echo "no wineserver in the Wine install" >&2; exit 1; }
  [ -x "$inst/usr/bin/wine" ] || { echo "no wine in the Wine install" >&2; exit 1; }
  echo "wine: $(LD_LIBRARY_PATH="$inst/usr/lib/x86_64-linux-gnu:$inst/usr/lib" "$inst/usr/bin/wine" --version)"
}

# What the bundle carries: the installed trees mkappdir.sh reads, and nothing
# it does not (no sources, no build directories, no venv).
BUNDLE=(libdrm-inst wayland-protocols-inst glslang-inst wine-inst mesa-inst dxc dlls
  vkd3d/build/libs)

need_zstd() {
  command -v zstd >/dev/null 2>&1 || { echo "zstd: not installed" >&2; exit 1; }
}

bundle() {
  local out=${1:-$deps/victory-deps.tar.zst} have=() d
  need_zstd
  for d in "${BUNDLE[@]}"; do
    if [ -e "$deps/$d" ]; then have+=("$d"); fi
  done
  for d in wine-inst mesa-inst; do
    [ -e "$deps/$d" ] || { echo "nothing to bundle: deps/$d is missing" >&2; exit 1; }
  done
  mkdir -p "$(dirname "$out")"
  echo "bundling ${have[*]}"
  # Fixed ownership and order so the same trees make the same archive, which
  # is what lets a checksum stand for a rebuild.
  tar --sort=name --owner=0 --group=0 --numeric-owner -C "$deps" \
    -I 'zstd -T0 -3 -q' -cf "$out" "${have[@]}"
  ( cd "$(dirname "$out")" &&
    sha256sum "$(basename "$out")" > "$(basename "$out").sha256" )
  echo "bundle: $out ($(du -h "$out" | cut -f1))"
}

unbundle() {
  local in=${1:-} dir
  [ -n "$in" ] || { echo "usage: $0 unbundle FILE" >&2; exit 1; }
  [ -f "$in" ] || { echo "$in: no such bundle" >&2; exit 1; }
  need_zstd
  if [ -f "$in.sha256" ]; then
    dir=$(dirname "$in")
    ( cd "$dir" && sha256sum -c -- "$(basename "$in").sha256" ) ||
      { echo "$in is not the file its checksum names" >&2; exit 1; }
  fi
  mkdir -p "$deps"
  tar -I 'zstd -d -q' -xf "$in" -C "$deps"
  echo "unpacked $in into $deps"
}

if (( $# == 0 )); then
  set -- libdrm wayland-protocols wine glslang mesa pathcch vkd3d dlls
fi
while (( $# )); do
  case "$1" in
    bundle) shift; bundle "$@"; exit 0 ;;
    unbundle) shift; unbundle "$@"; exit 0 ;;
    libdrm|wayland-protocols|glslang|pathcch|wine|mesa|vkd3d|dlls)
      "step_${1//-/_}" ;;
    *)
      echo "usage: $0 [libdrm|wayland-protocols|glslang|pathcch|wine|mesa|vkd3d|dlls]..." >&2
      echo "       $0 bundle [FILE] | unbundle FILE" >&2
      exit 1
      ;;
  esac
  shift
done
