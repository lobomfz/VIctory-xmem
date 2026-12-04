# vkd3d-proton at the commit setup.sh pins, with patches/vkd3d.patch (and its
# dxil-spirv submodule patch), cross-built with MinGW. Call it with the
# MinGW package set's callPackage, so stdenv is the cross one and meson gets
# nixpkgs' generated cross file instead of build-win64.txt.
{
  lib,
  stdenv,
  fetchgit,
  meson,
  ninja,
  glslang,
  python3,
  windows,
  # widl, from the flake's (native) Wine
  widl,
}:
let
  rev = "71cae091b06571e51446cf2a937f0b04c237c04d";
in
stdenv.mkDerivation {
  pname = "vkd3d-proton-victory";
  version = "3.2.0-${lib.substring 0 7 rev}";

  src = fetchgit {
    url = "https://github.com/HansKristian-Work/vkd3d-proton";
    inherit rev;
    fetchSubmodules = true;
    hash = "sha256-4EHYkhyZwrAJ52btQB//UtRTl5oNnnCpD+sNpAMMz44=";
  };

  patches = [ ../patches/vkd3d.patch ];
  postPatch = ''
    patch -p1 -d subprojects/dxil-spirv < ${../patches/vkd3d.dxil-spirv.patch}
    # No .git in the store: give vcs_tag the version git describe would print.
    substituteInPlace meson.build \
      --replace-fail "fallback : '12345678'" "fallback : '${lib.substring 0 15 rev}'" \
      --replace-fail "fallback : '301000'" "fallback : '${lib.substring 0 7 rev}'"
  '';

  strictDeps = true;
  nativeBuildInputs = [
    meson
    ninja
    glslang
    python3
    widl
  ];
  buildInputs = [
    windows.pthreads
    windows.mcfgthreads
  ];

  mesonBuildType = "release";
  mesonFlags = [
    "-Denable_tests=false"
    "-Denable_extras=false"
  ];

  # Only the two DLLs the prefix needs, stripped (as step_prefix did), plus
  # any threading runtime they import: the prefix gets everything in bin/.
  installPhase = ''
    runHook preInstall
    mkdir -p $out/bin
    for dll in libs/d3d12/d3d12.dll libs/d3d12core/d3d12core.dll; do
      $STRIP -o $out/bin/$(basename $dll) $dll
    done
    for dep in $($OBJDUMP -p $out/bin/*.dll | awk '/DLL Name:/{print $3}' | grep -Ei '^lib(mcfgthread|winpthread)' | sort -u); do
      find ${lib.getBin windows.mcfgthreads} ${lib.getLib windows.mcfgthreads} ${lib.getBin windows.pthreads} ${lib.getLib windows.pthreads} -name "$dep" -exec install -m 644 {} $out/bin/ \; -quit
    done
    runHook postInstall
  '';
  dontFixup = true;
}
