# Mesa's RADV Vulkan driver only, with patches/mesa.patch. The source is
# nixpkgs' Mesa source (the same mesa-26.3.1 tag setup.sh fetches); the
# meson options are step_mesa's.
{
  stdenv,
  mesa,
  meson,
  ninja,
  pkg-config,
  python3,
  glslang,
  wayland-scanner,
  flex,
  bison,
  libs,
}:
stdenv.mkDerivation {
  pname = "radv-victory";
  inherit (mesa) version src;

  patches = [ ../patches/mesa.patch ];

  strictDeps = true;
  depsBuildBuild = [ pkg-config ];
  nativeBuildInputs = [
    meson
    ninja
    pkg-config
    (python3.withPackages (ps: [
      ps.mako
      ps.pyyaml
      ps.packaging
    ]))
    glslang
    wayland-scanner
    flex
    bison
  ];
  buildInputs = libs;

  # nixpkgs' meson hook defaults auto features to enabled; setup.sh leaves
  # them auto (Mesa then refuses glvnd without GLX/EGL).
  mesonAutoFeatures = "auto";
  mesonBuildType = "release";
  mesonFlags = [
    "-Db_ndebug=true"
    "-Dvulkan-drivers=amd"
    "-Dgallium-drivers="
    "-Dplatforms=x11,wayland"
    "-Dllvm=disabled"
    "-Dgles1=disabled"
    "-Dgles2=disabled"
    "-Dopengl=false"
    "-Dgbm=disabled"
    "-Dglx=disabled"
    "-Degl=disabled"
    "-Dvideo-codecs="
    "-Dvulkan-layers="
    "-Dtools="
  ];

  passthru.icd = "share/vulkan/icd.d/radeon_icd.x86_64.json";
}
