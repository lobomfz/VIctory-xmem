# Setting up VIctory xmem

This guide covers the whole setup, and in particular how the patched Mesa
(RADV) is built and how it ends up as the driver the game uses. That part is
never stated in the README; it happens implicitly inside `env.sh`.

## 0. What you need

- **An AMD Radeon card on the `amdgpu` kernel driver.** The whole point of this
  fork is a patched RADV, so Intel and NVIDIA GPUs (and laptops whose only
  discrete GPU is NVIDIA) cannot use it. It has been tested on one RX 9070 XT.
- A 64-bit Wine (11.x, the version in the README status) or a Proton build.
- About 20 GB of disk for `deps/` (Mesa, vkd3d-proton, Wine sources, the Windows
  SDK) plus about 6 GiB for the pipeline cache in `local/`.
- Your own dump of the title.

## Nix (any distro, including NixOS)

`flake.nix` provides every build and run dependency: Rust 1.98.1 with the MSVC
target, MinGW-w64, clang-cl/lld-link/llvm-lib, Meson, a vanilla 64-bit Wine
11.x with Vulkan, and vulkaninfo. It also builds what `setup.sh` would put in
`deps/` into the Nix store, pinned and cached:

| Package (`nix build .#…`) | Replaces setup step | What it is |
|---|---|---|
| `msvc` | `sdk` | MSVC CRT + Windows SDK (nixpkgs' `windows.sdk`, xwin with a pinned manifest) |
| `win-dlls` | `dlls` | DXC, DXVK's `dxgi.dll`, `d3dcompiler_47.dll` |
| `radv` | `mesa` | Mesa 26.3.1 RADV only, with `patches/mesa.patch` |
| `vkd3d-proton` | `vkd3d` | vkd3d-proton cross-built with MinGW, with `patches/vkd3d*.patch` |
| `wineserver` | `wine` | the flake Wine's wineserver with `patches/wine.patch` |
| `fsr4` | `fsr4` (downloads) | the FSR4 DLLs; `amdxc64.dll` still comes from a Proton install |

The scripts find these through `VICTORY_*` variables the flake sets. Without
them they use `deps/` as before. Editing a file in `patches/` rebuilds only
that package. Run it from inside the checkout:

```sh
git add flake.nix nix              # flakes only see tracked files
echo 'GAME=/path/to/your/dump' > run.conf
nix run .#victory -- setup         # creates the prefix and builds victory.exe
nix run .#victory -- check         # is the patched RADV what gets loaded?
nix run .#victory -- shaders
nix run .#victory -- play VICTORY_OUTPUT=2560x1440
nix develop                        # a shell with the same environment
```

Using the flake accepts Microsoft's license terms for the MSVC/Windows SDK
(<https://www.visualstudio.com/license-terms/mt644918/>). Don't push the `msvc`
store path to a public binary cache: it may not be redistributed.

After switching from a plain `./setup.sh` install, only `deps/.nix-gcroot`
(keeps the store builds from being garbage-collected) and `deps/fsr4` (if you
use FSR4) are still used. Delete everything else in `deps/`, for example:

```sh
find deps -mindepth 1 -maxdepth 1 ! -name .nix-gcroot ! -name fsr4 -exec rm -rf {} +
```

To work on a patch, switch that package to dev mode. It checks out the patched
source into `deps/<name>` and builds it there incrementally, and the scripts
use that build instead of the store's:

```sh
nix run .#victory -- dev mesa      # also vkd3d, wine; run again after each edit
nix run .#victory -- patch mesa    # save your edits to patches/mesa.patch
nix run .#victory -- dev off mesa  # back to the store build; deletes deps/mesa
```

Under the flake, the Wine is the flake's own (`USE_SYSTEM_WINE=1`) unless you
set `PROTON=`. Steam's Proton builds don't run outside `steam-run` on NixOS.
Host-only parts are still needed from your system: a systemd user session
(`systemd-run --user`) and unprivileged user namespaces (`unshare -rnm`).

## 1. How the custom Mesa is loaded (the short version)

Nothing is installed system-wide. Your distro's Mesa is left alone.

1. `./setup.sh mesa` clones Mesa `mesa-26.3.1` into `deps/mesa`, applies
   `patches/mesa.patch`, and builds **only RADV** (`-Dvulkan-drivers=amd`, no
   GL, no LLVM, ACO only). It installs to `deps/mesa-inst/`.
2. The install writes a Vulkan ICD manifest:
   `deps/mesa-inst/share/vulkan/icd.d/radeon_icd.x86_64.json`. Its
   `library_path` is an **absolute path** to
   `deps/mesa-inst/lib*/libvulkan_radeon.so`, fixed when Meson was configured.
3. `env.sh` (sourced by `setup.sh`, `build.sh` and `run.sh`) exports
   `VK_DRIVER_FILES` with that manifest's path. This tells the Vulkan loader to use
   **only** that driver and to ignore every system ICD, including your
   distro's RADV.
4. `run.sh` launches
   `systemd-run --scope … unshare -rnm … tools/play-wine.sh … wine victory.exe`.
   The environment is inherited all the way down, so
   winevulkan → host `libvulkan.so.1` → the loader picks up `VK_DRIVER_FILES` →
   the patched `libvulkan_radeon.so` is loaded. vkd3d-proton (`d3d12.dll`) and
   VIctory's own unified-memory code (`crates/victory-gpu/src/um.rs`, through
   `vulkan-1.dll`) both end up on it.
5. VIctory passes a private structure (`VkMemoryAliasInfoRADV`, sType
   `1000999001`) in the `pNext` chain of `vkMapMemory2` and `vkUnmapMemory2`. Only
   the patched RADV understands it. When the driver doesn't answer it,
   VIctory logs one of these lines and **falls back silently** to the slow
   copying path:
   - `unified memory: the driver does not show card memory at an address of ours`
   - `unified memory: the driver does not take the title's address space`
   - `unified memory: the driver does not map title pages on demand …`

   The game still runs, just much slower.

What follows from this:

- **Only `run.sh` uses the custom Mesa.** If you launch `victory.exe` through
  plain `wine`, Lutris, Steam or a desktop shortcut, you get your system's RADV
  unless you export `VK_DRIVER_FILES` yourself (see §6).
- **Moving or renaming the repository breaks the driver.** The manifest still
  points at the old path. The loader then finds no driver and Vulkan
  initialisation fails. Rebuild (see §7).
- Implicit Vulkan layers (MangoHud, OBS vkcapture, the Steam overlay, lsfg-vk)
  still load, because `VK_DRIVER_FILES` only filters drivers. `run.sh` already
  sets `DISABLE_LSFGVK=1`. Disable any others you have while debugging.
- The error message that mentions `RADV_VUM_KEEP` is stale. No code in the
  repo (VIctory or the Mesa patch) reads that variable, so there's nothing to
  set.

The patched driver also reads two optional variables: `RADV_LAZY_L2_WRITEBACK`
(default on; `0` turns it off) and `RADV_VUM_AUDIT` (debugging). `run.sh`
appends `nosam` to `RADV_PERFTEST`.

## 2. Install the build dependencies

`setup.sh` checks for these commands and stops with `install first: …`:

`git curl unzip tar xz python3 ninja glslangValidator clang-cl lld-link llvm-lib
x86_64-w64-mingw32-gcc x86_64-w64-mingw32-strip widl cargo rustup make flex bison
systemd-run unshare` plus `wine` (unless Proton is used).

It does **not** check Mesa's library dependencies. If they are missing, the
Meson step fails and prints the end of `deps/mesa.log`.

### Ubuntu / Debian

```sh
sudo apt install git curl unzip xz-utils python3 python3-venv ninja-build \
  glslang-tools clang lld llvm mingw-w64 mingw-w64-tools make flex bison \
  pkg-config rustup
# Mesa's own library dependencies (needs deb-src lines enabled):
sudo apt build-dep mesa
rustup default stable   # rust-toolchain.toml pins the real version
```

Ubuntu-specific gotchas:

- **`clang-cl` is only installed versioned** (`clang-cl-18`, `clang-cl-20`, …).
  Create the unversioned name:
  `sudo ln -s "$(ls /usr/bin/clang-cl-* | sort -V | tail -1)" /usr/local/bin/clang-cl`.
  `lld-link` and `llvm-lib` usually do exist unversioned. Check with `command -v`.
- `widl` may only exist as `x86_64-w64-mingw32-widl`. If `command -v widl`
  prints nothing, symlink it the same way.
- `python3-venv` is required. `setup.sh` creates `deps/venv` for Meson, Mako
  and PyYAML.
- **Unprivileged user namespaces are restricted by AppArmor** on recent Ubuntu
  releases. `run.sh` uses `unshare -rnm`, which then fails with
  `unshare: write failed /proc/self/uid_map: Operation not permitted`. Either
  allow it system-wide
  (`sudo sysctl kernel.apparmor_restrict_unprivileged_userns=0`, add it to
  `/etc/sysctl.d/` to make it permanent) or write an AppArmor profile for
  `/usr/bin/unshare` with `userns,`.

### Arch

```sh
sudo pacman -S --needed git curl unzip xz python ninja glslang clang lld llvm \
  mingw-w64-gcc make flex bison rustup wine \
  libdrm wayland wayland-protocols libxrandr libxshmfence libx11 libxcb \
  expat zstd libelf
rustup default stable
```

`widl` comes with Arch's `wine` package. If you use Proton only, get it from
`mingw-w64-tools` (AUR).

Mesa 26.3 needs a recent `libdrm`. A current Arch or Ubuntu 26.04 is fine;
older LTS releases may not be.

## 3. Pin the Wine/Proton runtime *before* running setup

`env.sh` **automatically prefers Proton** when it finds one, in this order:
`proton-cachyos-slr`, then `GE-Proton*`, then `Proton - Experimental`, then any
other `Proton*` in your Steam library. It only falls back to system `wine` when
none is found. With Proton:

- the patched wineserver (`patches/wine.patch`) is **not** built or used. It
  only speeds up wineserver and isn't required for the custom Mesa;
- Proton's `files/lib/x86_64-linux-gnu` is prepended to `LD_LIBRARY_PATH`;
- the prefix in `local/prefix` is created with that runtime.

`setup.sh` creates the prefix with whatever runtime it picks, and `env.sh`
reads `run.conf`. So write `run.conf` **first**, not after setup as the README
suggests:

```sh
cat > run.conf <<'EOF'
GAME=/path/to/your/dump
# Pick ONE of these:
USE_SYSTEM_WINE=1                       # the tested setup: system Wine 11.x
# PROTON="$HOME/.local/share/Steam/compatibilitytools.d/GE-Proton10-25"
EOF
```

`proton-cachyos-slr` is built to run inside the Steam Linux Runtime container.
Started directly by these scripts, it may be missing host libraries. Prefer
system Wine or a GE-Proton build.

## 4. Build everything

```sh
git clone https://github.com/lobomfz/VIctory-xmem && cd VIctory-xmem
# write run.conf as above
./setup.sh
```

It runs these steps in order. Each can be rerun on its own, e.g.
`./setup.sh mesa`:

| Step | What it does | Log |
|------|--------------|-----|
| `sdk` | Downloads the MSVC/Windows SDK with `xwin` into `deps/msvc`. Running it accepts Microsoft's license terms (it passes `--accept-license`) | – |
| `dlls` | DXC, DXVK's `dxgi.dll`, `d3dcompiler_47.dll` (hash-checked) | – |
| `mesa` | Patched RADV → `deps/mesa-inst` | `deps/mesa.log` |
| `vkd3d` | Patched vkd3d-proton (mingw cross build) | `deps/vkd3d.log` |
| `wine` | Patched wineserver matching your `wine --version` (system Wine only) | `deps/wineserver.log` |
| `prefix` | Creates `local/prefix` and copies d3d12/dxgi DLLs into it | – |
| `victory` | `cargo build --release` for `x86_64-pc-windows-msvc` | – |
| `fsr4` | Optional: FSR 4 DLLs (needs a Proton install for `amdxc64.dll`) | – |

`deps/mesa` is only refetched when the Mesa tag or the patch changes. If you
edited files in `deps/mesa` and the patch doesn't contain those edits, setup
refuses to overwrite them until you save them with `tools/patch.sh mesa`.

## 5. Verify the custom Mesa before playing

```sh
cd /path/to/VIctory-xmem
ICD=$PWD/deps/mesa-inst/share/vulkan/icd.d/radeon_icd.x86_64.json

# 1. The manifest exists and points into THIS checkout:
grep library_path "$ICD"
ls -l "$(python3 -c 'import json,sys;print(json.load(open(sys.argv[1]))["ICD"]["library_path"])' "$ICD")"

# 2. The loader actually loads it (vulkaninfo is in the vulkan-tools package):
VK_DRIVER_FILES=$ICD VK_LOADER_DEBUG=driver vulkaninfo --summary 2>&1 \
  | grep -E 'libvulkan_radeon|driverName|driverInfo|deviceName'
```

The loader debug output must name the `libvulkan_radeon.so` under
`deps/mesa-inst`, and `driverName` must be `radv`. If `vulkaninfo` lists no
devices, the manifest's path is stale (§7).

After a `./run.sh shaders` or `play`, check the game log:

```sh
grep 'unified memory' local/run/last.log
```

Success looks like
`unified memory: title graphics memory is the card driver's own, shown to the title where it asks`.
Any of the "the driver does not …" lines means the stock RADV was used, or the
patched one couldn't do its job. Go back to step 2 above.

## 6. Running

```sh
./run.sh shaders   # translate the shader archive
./run.sh play      # first run builds ~6 GiB of pipelines, resumable
```

Settings go in `run.conf` or after the mode (`./run.sh play VICTORY_OUTPUT=2560x1440`).
See the README's table for the list.

`run.sh` also:

- caps the game's memory with a systemd scope at *available RAM − 8 GiB*
  (`KEEP_FREE=` in MiB changes the margin);
- runs it with no network (`unshare -n`);
- tries `sudo -n` to keep the GPU's runtime power management on. That's harmless
  if passwordless sudo isn't set up.

Running outside `run.sh` (e.g. under a debugger) needs the environment
`env.sh` and `run.sh` build up. The minimum for the custom driver is:

```sh
source ./env.sh   # sets VK_DRIVER_FILES, WINEPREFIX, caches, runtime
```

and then the `WINEDLLOVERRIDES` and `VICTORY_*` exports from `run.sh`.

### Several GPUs

`VK_DRIVER_FILES` hides non-AMD GPUs. If you have **two** AMD GPUs (e.g. a Ryzen
iGPU plus a Radeon card), VIctory's memory code picks the first *discrete* AMD
device. Make vkd3d-proton use the same one, for example with
`VKD3D_FILTER_DEVICE_NAME="RX 9070"` in `run.conf`. Or disable the iGPU in
firmware.

## 7. Rebuilding the driver

The repo was moved or renamed, `library_path` is stale, or you changed the
patch:

```sh
rm -rf deps/mesa/build deps/mesa-inst
./setup.sh mesa
```

Deleting `deps/mesa/build` is required. Meson caches the old `--prefix`, and a
plain rerun would write the old absolute path into the manifest again.

Editing the driver: change files under `deps/mesa`, run `./setup.sh mesa`
(incremental), and save the result with `tools/patch.sh mesa`. Under the
flake, use `nix run .#victory -- dev mesa` instead (see the Nix section).

## 8. Troubleshooting

| Symptom | Cause / fix |
|---------|-------------|
| `install first: clang-cl` (Ubuntu) | Symlink the versioned `clang-cl-NN` (§2) |
| Setup stops after `building mesa` with a Meson error | Missing Mesa dev libraries: `apt build-dep mesa`, or see `deps/mesa.log` |
| `not built yet: run setup.sh` | `deps/mesa-inst/.../radeon_icd.x86_64.json` or `victory.exe` missing |
| `unshare: write failed /proc/self/uid_map` | AppArmor userns restriction (§2) |
| Vulkan init fails / no device | Stale manifest after moving the repo (§7), or no `amdgpu` |
| Very low fps, log shows "the driver does not …" | Custom RADV not in use; verify with §5 |
| `the system wine changed: run setup.sh wine` | System Wine was upgraded; rebuild the matching wineserver |
| `patches/wine.patch does not apply` | Newer Wine; it falls back to the stock wineserver, which is harmless |
