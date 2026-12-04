# The wineserver from the flake's own Wine source, with patches/wine.patch
# (the mapped-view tree). Only server/wineserver is built; tools/play-wine.sh
# mounts it over the Wine's own wineserver for a run.
{
  stdenv,
  wine,
  flex,
  bison,
}:
stdenv.mkDerivation {
  pname = "wineserver-victory";
  inherit (wine) version src;

  patches = [ ../patches/wine.patch ];

  strictDeps = true;
  nativeBuildInputs = [
    flex
    bison
  ];

  configureFlags = [
    "--enable-win64"
    "--without-x"
    "--without-wayland"
    "--without-freetype"
    "--without-vulkan"
    "--disable-tests"
    # Only the (ELF) wineserver is built: no PE cross-compiler needed.
    "--without-mingw"
  ];
  enableParallelBuilding = true;
  buildFlags = [ "server/wineserver" ];

  installPhase = ''
    runHook preInstall
    install -Dm755 server/wineserver $out/bin/wineserver
    # play-wine.sh only mounts it over a Wine that reports this version.
    echo "wine-${wine.version}" > $out/version
    runHook postInstall
  '';
}
