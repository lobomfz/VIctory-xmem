# The prebuilt Windows DLLs setup.sh's `dlls` step downloads: DXC (dxcompiler +
# dxil), DXVK's dxgi.dll and d3dcompiler_47.dll. Same URLs and hashes.
{
  stdenvNoCC,
  fetchurl,
  unzip,
}:
let
  dxc = fetchurl {
    url = "https://github.com/microsoft/DirectXShaderCompiler/releases/download/v1.9.2609/dxc_2026_09_29.zip";
    sha256 = "ad31b1fc8443175d204f77a611fdb3ef2ec42759bdc2f1167368de24a4a7e7f1";
  };
  dxvk = fetchurl {
    url = "https://github.com/doitsujin/dxvk/releases/download/v3.1.1/dxvk-3.1.1.tar.gz";
    sha256 = "40565b4a724aadc4433fa4e010b4b23916d9b1f1baeee64e17186db94f54e608";
  };
  d3dcompiler = fetchurl {
    url = "https://raw.githubusercontent.com/mozilla/fxc2/9aba9b11079303d5577e0e3eb455f4d00f3b5946/dll/d3dcompiler_47.dll";
    sha256 = "4432bbd1a390874f3f0a503d45cc48d346abc3a8c0213c289f4b615bf0ee84f3";
  };
in
stdenvNoCC.mkDerivation {
  pname = "victory-win-dlls";
  version = "1";
  dontUnpack = true;
  nativeBuildInputs = [ unzip ];
  installPhase = ''
    runHook preInstall
    mkdir -p $out/dxc
    # The zip's paths may use backslashes; ? matches either separator.
    unzip -q -j ${dxc} 'bin?x64?dxcompiler.dll' 'bin?x64?dxil.dll' -d $out/dxc || [ -f $out/dxc/dxil.dll ]
    tar -xzf ${dxvk} -C $out --strip-components 2 --wildcards '*/x64/dxgi.dll'
    install -m 644 ${d3dcompiler} $out/d3dcompiler_47.dll
    runHook postInstall
  '';
  dontFixup = true;
}
