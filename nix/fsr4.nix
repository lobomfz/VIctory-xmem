# The FSR4 DLLs setup.sh's `fsr4` step downloads. amdxc64.dll is not here: it
# comes from a Proton install, so `setup fsr4` still copies that one.
{
  stdenvNoCC,
  fetchurl,
  xz,
}:
let
  upscaler = fetchurl {
    url = "https://raw.githubusercontent.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/v2.4.0/Kits/FidelityFX/signedbin/amd_fidelityfx_upscaler_dx12.dll";
    sha256 = "aad4fccccb29084a655f9a4f9f613bd22c8c03fb4a0f8840148cc6543b4ccace";
  };
  framegen = fetchurl {
    url = "https://raw.githubusercontent.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/v2.4.0/Kits/FidelityFX/signedbin/amd_fidelityfx_framegeneration_dx12.dll";
    sha256 = "e6843252f58b0341a0d80f6a20bc0d840643ee95bc48c22cac08745344577bb6";
  };
  # The hash is of the decompressed DLL (as setup.sh checks it), so fetch the
  # .xz as a fixed-output derivation that decompresses on the way in.
  driver = fetchurl {
    url = "https://loathingKernel.github.io/proton-upscalers/amdxcffx64_v4.1.1_398EA93C15D554EFB7ECE1F4CD057554.xz";
    sha256 = "4e7dc37aebea3a90e3d3cc43e24cb2b54176b2535315f20dbe63b3b7cfc56b1e";
    downloadToTemp = true;
    nativeBuildInputs = [ xz ];
    postFetch = ''
      xz -d < "$downloadedFile" > "$out"
    '';
  };
in
stdenvNoCC.mkDerivation {
  pname = "victory-fsr4";
  version = "4.1.1";
  dontUnpack = true;
  installPhase = ''
    runHook preInstall
    mkdir -p $out/system32
    install -m 644 ${upscaler} $out/amd_fidelityfx_upscaler_dx12.dll
    install -m 644 ${framegen} $out/amd_fidelityfx_framegeneration_dx12.dll
    install -m 644 ${driver} $out/system32/amdxcffx64.dll
    runHook postInstall
  '';
  dontFixup = true;
}
