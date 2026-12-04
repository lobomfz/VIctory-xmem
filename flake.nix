{
  description = "VIctory xmem: every build and runtime dependency, plus the repo's scripts wrapped as `nix run .#victory`";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs =
    {
      self,
      nixpkgs,
      rust-overlay,
    }:
    let
      system = "x86_64-linux";
      inherit (nixpkgs) lib;
      pkgs = import nixpkgs {
        inherit system;
        overlays = [ rust-overlay.overlays.default ];
        # The MSVC/Windows SDK (nixpkgs' windows.sdk, fetched with xwin) is
        # under Microsoft's license terms: using this flake accepts them
        # (https://www.visualstudio.com/license-terms/mt644918/), as
        # setup.sh's xwin --accept-license does. Don't push it to a public
        # binary cache: it is not redistributable.
        config = {
          microsoftVisualStudioLicenseAccepted = true;
          allowUnfreePredicate =
            p:
            builtins.elem (lib.getName p) [
              "win-sdk"
              "xwin-fetch-msvc"
            ];
        };
      };

      # ---------------------------------------------------------------- Rust
      # Exactly what rust-toolchain.toml asks for (1.98.1 + the
      # x86_64-pc-windows-msvc std), so rustup is never needed.
      rustToolchain = pkgs.rust-bin.fromRustupToolchainFile ./rust-toolchain.toml;

      # setup.sh only checks that a `rustup` command exists.
      rustupStub = pkgs.writeShellScriptBin "rustup" ''
        echo "rustup: the Rust toolchain comes from the flake (${rustToolchain.name}); nothing to do" >&2
      '';

      # --------------------------------------------- Windows cross compilers
      # MinGW-w64 for vkd3d-proton (build-win64.txt: x86_64-w64-mingw32-*).
      mingw = pkgs.pkgsCross.mingw-msvcrt-x86_64;
      mingwCC = mingw.buildPackages.gcc;
      mingwBintools = mingw.buildPackages.binutils;
      # Meson's dependency('threads') passes -pthread, which makes MinGW gcc
      # link -lpthread: winpthreads has to be on the cross wrapper's paths.
      winpthreads = mingw.windows.pthreads;
      mcfgthreads = mingw.windows.mcfgthreads;

      # clang-cl / lld-link / llvm-lib for the MSVC-target Rust build. The
      # unwrapped clang is used on purpose: the cc-wrapper would add glibc
      # flags to a Windows build. Its resource dir is an absolute store path.
      llvm = pkgs.llvmPackages;

      # ----------------------------------------------------------- Python
      # Replaces the pip venv setup.sh would create in deps/venv.
      python = pkgs.python3.withPackages (ps: [
        ps.meson
        ps.mako
        ps.pyyaml
        ps.packaging
      ]);

      # ------------------------------------------- Mesa (RADV only) libraries
      # meson setup … -Dvulkan-drivers=amd -Dplatforms=x11,wayland -Dllvm=disabled
      mesaLibs = with pkgs; [
        libdrm
        expat
        zlib
        zstd
        elfutils
        libdisplay-info
        wayland
        wayland-protocols
        wayland-scanner
        libx11
        libxcb
        libxext
        libxfixes
        libxrandr
        libxrender # Xrandr.h includes X11/extensions/Xrender.h
        libxshmfence
        libxxf86vm
        xorgproto
      ];

      # Nix wine: vanilla (no staging patches, so the patched wineserver that
      # setup.sh builds from the matching wine tag speaks the same protocol),
      # 64-bit WoW64 build with Vulkan; it also ships `widl`.
      wine = pkgs.wineWow64Packages.unstable;

      # ------------------------------------- what setup.sh would put in deps/
      # Built (or fetched) into the store; the scripts find them through the
      # VICTORY_* variables `environment` exports, and fall back to deps/.

      # MSVC CRT + Windows SDK in the /winsysroot layout build.sh links with.
      msvc = pkgs.windows.sdk.overrideAttrs (o: {
        pname = "win-sdk";
        xwinArgs = o.xwinArgs ++ [ "--use-winsysroot-style" ];
        # The download (nixpkgs' pinned manifest, fetched with xwin 0.10.0),
        # hashed here rather than trusting nixpkgs' hash to match this xwin.
        src = o.src.overrideAttrs { outputHash = "sha256-laAT9Eis4sNnT1feGjBvYjf8ruZf9f7UYwAdtOnOjtI="; };
      });
      winDlls = pkgs.callPackage ./nix/win-dlls.nix { };
      fsr4 = pkgs.callPackage ./nix/fsr4.nix { };
      radv = pkgs.callPackage ./nix/radv.nix { libs = mesaLibs; };
      vkd3d-proton = mingw.callPackage ./nix/vkd3d-proton.nix { widl = wine; };
      wineserver = pkgs.callPackage ./nix/wineserver.nix { inherit wine; };

      # GC-rooted in deps/: the store builds, and what a dev-mode build in
      # deps/ links against.
      pinned = pkgs.writeText "victory-pinned" (
        lib.concatMapStringsSep "\n" toString (
          [
            msvc
            winDlls
            fsr4
            radv
            vkd3d-proton
            wineserver
            pkgs.stdenv.cc
            pkgs.stdenv.cc.libc
            wine
          ]
          ++ map lib.getLib mesaLibs
        )
      );

      tools = [
        rustToolchain
        rustupStub
        python
        mingwCC
        mingwBintools
        llvm.clang-unwrapped
        llvm.lld
        llvm.llvm
        wine
      ]
      ++ (with pkgs; [
        # setup.sh's step_tools list
        git
        curl
        unzip
        gnutar
        xz
        ninja
        glslang
        wayland-scanner
        gnumake
        flex
        bison
        util-linux # unshare, mount
        # native toolchain for Mesa, the wineserver and cargo build scripts
        gcc
        binutils # ar, nm, strip for Meson's static libraries
        pkg-config
        # plain shell utilities the scripts use
        coreutils
        findutils
        gnugrep
        gnused
        gawk
        gzip
        which
        # verification
        vulkan-tools
      ]);

      # Host-provided things that should win when present (systemd-run must talk
      # to the host's systemd; sudo must be the host's setuid one). These go
      # at the END of PATH as fallbacks only.
      fallbacks = with pkgs; [
        systemd # systemd-run
        pulseaudio # pactl, for MUTE=1
      ];

      pkgConfigPath = lib.concatStringsSep ":" (
        map (p: "${lib.getDev p}/lib/pkgconfig") mesaLibs
        ++ map (p: "${lib.getDev p}/share/pkgconfig") mesaLibs
        ++ map (p: "${p}/share/pkgconfig") mesaLibs
      );

      # Mesa, vkd3d-proton and the wineserver from the store, unless one of
      # them is in dev mode (`victory dev <name>`: deps/.dev-<name> exists),
      # in which case the scripts use the deps/ build instead. $root must be
      # set before this runs.
      provide = ''
        provide() { # VAR value dev-name
          if [ -n "''${3:-}" ] && [ -e "$root/deps/.dev-$3" ]; then unset "$1"; else export "$1=$2"; fi
        }
        export VICTORY_NIX=1
        provide VICTORY_MSVC ${msvc}
        provide VICTORY_WIN_DLLS ${winDlls}
        provide VICTORY_FSR4 ${fsr4}
        provide VICTORY_RADV_ICD ${radv}/${radv.icd} mesa
        provide VICTORY_VKD3D ${vkd3d-proton}/bin vkd3d
        provide VICTORY_WINESERVER ${wineserver} wine
      '';

      environment = ''
        export PATH=${lib.makeBinPath tools}:$PATH:${lib.makeBinPath fallbacks}
        # Proton from a Steam library does not run outside steam-run on NixOS:
        # default to the flake's Wine unless PROTON is set explicitly.
        if [ -z "''${PROTON:-}" ]; then export USE_SYSTEM_WINE=''${USE_SYSTEM_WINE:-1}; fi
      '';

      mesaLibDirs = lib.concatMapStringsSep " " (p: "-L${lib.getLib p}/lib") mesaLibs;

      # Only for building Mesa / vkd3d-proton / the wineserver in deps/
      # (dev mode, and the dev shell).
      devEnvironment = ''
        export PKG_CONFIG_PATH=${pkgConfigPath}''${PKG_CONFIG_PATH:+:$PKG_CONFIG_PATH}
        # Only the native gcc wrapper reads these. They stand in for /usr/include
        # and /usr/lib, as stdenv would set them: Mesa includes some headers
        # (X11/Xlib.h in src/x11) from targets that don't declare the dependency.
        export NIX_CFLAGS_COMPILE_${pkgs.gcc.suffixSalt}="${
          lib.concatMapStringsSep " " (p: "-isystem ${lib.getDev p}/include") mesaLibs
        } ''${NIX_CFLAGS_COMPILE_${pkgs.gcc.suffixSalt}:-}"
        export NIX_LDFLAGS_${pkgs.binutils.suffixSalt}="${mesaLibDirs} ''${NIX_LDFLAGS_${pkgs.binutils.suffixSalt}:-}"
        # nixpkgs' meson keeps the store RPATHs listed in the (unsuffixed)
        # NIX_LDFLAGS on install; without it the deps/ RADV can't find
        # libdisplay-info and the loader skips it. The wrappers ignore it.
        export NIX_LDFLAGS="${mesaLibDirs} ''${NIX_LDFLAGS:-}"
        # Only the MinGW wrapper reads these (suffixed with its target triple).
        # libstdc++'s gthr-default.h includes mcfgthread/gthr.h (mcf thread model).
        export NIX_CFLAGS_COMPILE_${mingwCC.suffixSalt}="-isystem ${lib.getDev winpthreads}/include -isystem ${lib.getDev mcfgthreads}/include ''${NIX_CFLAGS_COMPILE_${mingwCC.suffixSalt}:-}"
        export NIX_LDFLAGS_${mingwBintools.suffixSalt}="-L${lib.getLib winpthreads}/lib -L${lib.getLib mcfgthreads}/lib ''${NIX_LDFLAGS_${mingwBintools.suffixSalt}:-}"
      '';

      victory = pkgs.writeShellApplication {
        name = "victory";
        # PATH is set in `environment` (prepend tools, append fallbacks).
        runtimeInputs = [ ];
        bashOptions = [
          "errexit"
          "nounset"
          "pipefail"
        ];
        text = ''
          ${environment}

          usage() {
            cat <<'EOF'
          usage: nix run .#victory -- <command> [args...]
            (run from inside your VIctory-xmem checkout, or set VICTORY_ROOT)

            setup [steps...]       ./setup.sh   (prefix victory | fsr4; sdk dlls mesa vkd3d
                                   wine come from the flake and are skipped)
            build [cargo args...]  ./build.sh
            shaders|warm|play [VAR=value...]
                                   ./run.sh
            check                  show which Vulkan driver the run would load
            dev mesa|vkd3d|wine    build that one from a patched checkout in deps/ instead
                                   of the store, for editing (incremental rebuilds: run it again)
            dev off mesa|vkd3d|wine
                                   back to the flake's build; deletes the deps/ checkout
            patch mesa|vkd3d|wine  tools/patch.sh: save deps/<name> edits to patches/
            shell                  a bash with every dependency on PATH
          EOF
          }

          find_root() {
            if [ -n "''${VICTORY_ROOT:-}" ]; then
              echo "$VICTORY_ROOT"
              return
            fi
            local d=$PWD
            while [ "$d" != / ]; do
              if [ -f "$d/.victory-root" ] && [ -x "$d/setup.sh" ]; then
                echo "$d"
                return
              fi
              d=$(dirname "$d")
            done
            echo "not inside a VIctory-xmem checkout (no .victory-root found above $PWD); cd into it or set VICTORY_ROOT" >&2
            exit 1
          }

          # Keep the store paths the scripts point at (and that dev-mode
          # builds in deps/ link against) from being garbage-collected, and
          # say when a flake update left a dev-mode build linked against the
          # old ones.
          pin() {
            local deps=$root/deps n
            mkdir -p "$deps"
            if command -v nix-store >/dev/null; then
              nix-store --add-root "$deps/.nix-gcroot" --realise ${pinned} >/dev/null 2>&1 || true
            fi
            for n in mesa wine; do
              if [ -e "$deps/.dev-$n" ] && [ "$(cat "$deps/.dev-$n")" != ${pinned} ]; then
                echo "the flake changed since deps/ built $n in dev mode: rebuild it with: nix run .#victory -- dev $n" >&2
              fi
            done
          }

          # dev <name>: build that package from a patched checkout in deps/
          # (incremental, editable; save edits with `patch <name>`) and use
          # it instead of the store build. dev off <name>: back to the store.
          dev() {
            local name=''${1:-} dirs
            case "$name" in
              mesa | vkd3d | wine) ;;
              off)
                name=''${2:-}
                case "$name" in
                  mesa) dirs=(mesa mesa-inst mesa.log) ;;
                  vkd3d) dirs=(vkd3d vkd3d.log) ;;
                  wine) dirs=(wine wineserver wineserver.log) ;;
                  *) usage; exit 1 ;;
                esac
                local src=$root/deps/$name
                # Saved if the checkout's diff matches .git/um-patch in either
                # index form, as setup.sh's source_of accepts.
                # shellcheck disable=SC1091 # env.sh defines `patched`
                if [ -f "$src/.git/um-patch" ] &&
                  ! (cd "$root" && source ./env.sh && saved=$(sha256sum < "$src/.git/um-patch") &&
                    { [ "$(patched "$src" | sha256sum)" = "$saved" ] || [ "$(patched "$src" --abbrev=7 | sha256sum)" = "$saved" ]; }); then
                  echo "deps/$name has changes patches/$name.patch does not: save them first with: nix run .#victory -- patch $name" >&2
                  exit 1
                fi
                rm -f "$root/deps/.dev-$name"
                (cd "$root/deps" && rm -rf "''${dirs[@]}")
                echo "$name: back to the flake's build"
                return
                ;;
              *) usage; exit 1 ;;
            esac
            echo ${pinned} > "$root/deps/.dev-$name"
            provide_all
            ${devEnvironment}
            "$root/setup.sh" "$name"
          }

          provide_all() {
            ${provide}
          }

          cmd=''${1:-}
          if [ -z "$cmd" ] || [ "$cmd" = help ] || [ "$cmd" = --help ] || [ "$cmd" = -h ]; then
            usage
            exit 0
          fi
          shift
          root=$(find_root)
          provide_all
          pin

          case "$cmd" in
            setup) exec "$root/setup.sh" "$@" ;;
            build) exec "$root/build.sh" "$@" ;;
            shaders | warm | play) exec "$root/run.sh" "$cmd" "$@" ;;
            patch) exec "$root/tools/patch.sh" "$@" ;;
            dev) dev "$@" ;;
            check)
              icd=''${VICTORY_RADV_ICD:-$root/deps/mesa-inst/share/vulkan/icd.d/radeon_icd.x86_64.json}
              if [ ! -f "$icd" ]; then echo "no patched RADV in deps/ yet: nix run .#victory -- dev mesa"; exit 1; fi
              echo "manifest: $icd"
              grep library_path "$icd"
              VK_DRIVER_FILES=$icd VK_LOADER_DEBUG=driver vulkaninfo --summary 2>&1 \
                | grep -E 'libvulkan_radeon|driverName|driverInfo|deviceName' || {
                  echo "the loader found no device through this manifest"
                  exit 1
                }
              ;;
            shell)
              ${devEnvironment}
              cd "$root"
              exec bash
              ;;
            *)
              usage
              exit 1
              ;;
          esac
        '';
      };
    in
    {
      packages.${system} = {
        inherit
          victory
          msvc
          radv
          vkd3d-proton
          wineserver
          fsr4
          ;
        win-dlls = winDlls;
        default = victory;
      };

      apps.${system} = {
        victory = {
          type = "app";
          program = "${victory}/bin/victory";
          meta.description = "Build and run VIctory xmem from a checkout (setup, build, shaders, play, check)";
        };
        default = self.apps.${system}.victory;
      };

      devShells.${system}.default = pkgs.mkShellNoCC {
        name = "victory-xmem";
        shellHook = ''
          ${environment}
          root=$(git rev-parse --show-toplevel 2>/dev/null || echo "$PWD")
          ${provide}
          ${devEnvironment}
          unset root
        '';
      };

      formatter.${system} = pkgs.nixfmt;
    };
}
