# Portable GPU benchmark extension (experimental, reviewed v3)

Additive prototype for VIctory-xmem #322, pinned to `7250c2d3d89b8b912a49fe307b5af89af1311b38`. The original CPU and D3D12 paths remain available. No game files, VM, Wine or dedicated graphics card are required for the portable CPU path. The optional Vulkan path requires the Vulkan loader, an ICD, the Vulkan SDK development files, CMake, a C++17 compiler and Python 3.9+. On macOS use native ARM64 Vulkan SDK with KosmicKrisp or MoltenVK (hardware), or a compatible Lavapipe ICD (software). On Linux use RADV or another installed Vulkan ICD; on Windows use native Vulkan or an installed software ICD. Existing WARP tests remain separate.

## Build and smoke test

From the separate #322 worktree after applying the package:

```sh
cmake -S tools/benchmark-suite/portable-gpu -B tools/benchmark-suite/portable-gpu/build -DCMAKE_BUILD_TYPE=Release
cmake --build tools/benchmark-suite/portable-gpu/build --config Release
python3 tools/benchmark-suite/portable-gpu/bench.py probe
python3 tools/benchmark-suite/portable-gpu/bench.py smoke --profile quick --out local/portable-gpu/smoke-hardware --mode hardware
python3 tools/benchmark-suite/portable-gpu/bench.py smoke --profile quick --out local/portable-gpu/smoke-software --mode software
```

On Windows use `python` instead of `python3` if necessary. The runner is found in `build/` or `build/Release/`; `--runner` selects an explicit executable. Use `--device INDEX` to choose between multiple GPUs. Software mode requires an installed CPU Vulkan device and never silently falls back to hardware. Auto chooses a physical GPU if supported, then a CPU Vulkan device. Virtual or unknown devices require an explicit device index and cannot yield hardware verdicts. Missing SDK/ICD is an explicit unavailable/failed result, not a pass. No dependencies are automatically downloaded. Vulkan SDK: https://vulkan.lunarg.com/ . On macOS source the SDK's environment script if the loader is not found.

Smoke generates an original deterministic SPIR-V affine compute shader, seeded input and an independent Python integer oracle, then runs A/A. `selftest` additionally runs a deliberately wrong-output shader and requires the oracle to reject it. No GLSL compiler is required. If `spirv-val` is absent, only the exact built-in controls may run without it; arbitrary and production shaders always require the validator. It checks all output bytes, resets buffers for every dispatch, uses fence completion and queue timestamps, and measures initialization, pipeline creation, allocated buffer bytes and submit/wait separately. This proves backend execution only; it is **not** a VIctory optimization result. Timestamp samples from software renderers are never evidence of hardware GPU speed. Memory allocation counters describe the runner's buffer allocations, not device-wide VRAM usage. Host-visible buffers (coherent preferred, with explicit flush/invalidate fallback) are intentionally used for this first portable fixture and may not resemble device-local production memory. No mesh/RT hardware support is implied.

## Compare two buffer-only compute shaders

Provide trusted SPIR-V generated for the same fixture, with identical descriptor interfaces and an independent expected output per buffer:

```json
{
  "protocol": 1,
  "entry": "main",
  "local_size": [64, 1, 1],
  "groups_x": 256,
  "bindings": [
    {"binding": 0, "type": "storage", "input": "input.bin", "expected": "expected.bin"}
  ]
}
```

Files are relative to the manifest. Uniform buffers must remain unchanged and at least one storage output must differ from its initial contents. The runner accepts up to eight explicit uniform or storage bindings from sets 0 and 1, with a fixed local size. Omit `set` for set 0. SPIR-V above 1.3 requires Vulkan 1.3. Vulkan memory model support is checked on the selected device. Descriptor arrays, images, samplers, push constants, subgroup operations, mesh shaders and ray queries are outside this runner's contract. Run trusted shaders with verified dispatch and memory bounds.

```sh
python3 tools/benchmark-suite/portable-gpu/bench.py compare \
  --base base.spv --candidate candidate.spv --manifest fixture.json \
  --base-revision BASE_SHA --candidate-revision HEAD_SHA \
  --profile standard --budget 120 --out local/portable-gpu/example
```

Byte-identical SPIR-V in a normal comparison runs one small ABBA block by default, not the full Standard/Full profile; use `--measure-identical` for explicit A/A calibration. `smoke` and `selftest` always measure their requested profile. Use `smoke --groups 1024` (or another bounded group count) for a larger deterministic workload if dispatch times are near timestamp resolution. Quick = 1 ABBA block, 5 measured dispatches per arm, 2 warmups; Standard = 4 blocks, 15 dispatches and 4 warmups; Full = 8 blocks, 30 dispatches and 6 warmups. These are counts, not guaranteed runtime. Statistical estimates use complete alternating ABBA/BAAB block log ratios; Quick is descriptive only. No classification from zero-resolution timestamps; small native timestamp intervals and >5% median absolute drift in either arm or >15% maximum within-arm drift are flagged as inconclusive. Software/unknown-device timing is descriptive only. The original suite's methodology remains authoritative for existing tests. Inputs and oracles are privately staged and hashed; fresh runs refuse nonempty output directories. The standalone tool writes `results.json`, `summary.md`, `report.html`, `ai-summary.json`, and an atomic checkpoint. `--resume` reuses only complete blocks with exact input, shader, runner, platform, driver, environment and profile fingerprints (within one hour); validates ABBA order, exact shader and output hashes and resource/timing fields, reruns incomplete blocks. Earlier checkpoint schemas are intentionally incompatible. V4 checks raw output artifacts, unique block/arm paths, balanced order and checkpoint metadata; failed resumes clear stale success reports. A host-local renderer lock excludes concurrent copies of the optional Vulkan and PR wrappers. Resumed measurements are diagnostic only; they cannot establish fresh native performance wins. Read `attempt.json` to distinguish a failed resume from an earlier completed report. Do not mix machines or assume thermal stability. Use a fresh run for publication if interrupted or conditions change.

## Export real VIctory DXIL

The installer adds an opt-in export from the real `ctx.adapter.translate_shader_dxil` for the existing deterministic corpus and eligible/rejected shader fixtures. It exports the original guest input, DXIL and an index for each invocation into a unique directory. It does not mark shader execution as supported. Avoid enabling export for timed measurements; do a separate Quick export and compare.

```sh
./tools/benchmark-suite/run --pr 469 --cpu-only --quick --suite shaders \
  --base-env BENCH_EXPORT_DXIL_DIR=/absolute/path/base-dxil \
  --cand-env BENCH_EXPORT_DXIL_DIR=/absolute/path/cand-dxil
```

The exporter is added to the harness, not to the underlying production shader compiler. For exact pinned stacked PRs use `--base-commit FULL_SHA`; it must already exist locally and be a strict ancestor of the verified PR head. For example, #452's isolated baseline is `750e9b7441eceda2c54409e409d03c9ee7d5e7c6`, not upstream main. Preserve the existing automatic feature selection, but prefer explicit per-arm switches for stack experiments (inspect `auto_flags` and activation).

See [CONVERTER.md](CONVERTER.md) for the exact upstream-pinned converter CLI, single-fixture export, and `production_pair.py`. The `convert` command invokes an explicitly chosen DXIL→SPIR-V adapter (no shell), validates the output and stores provenance. It does not guess the pinned dxil-spirv CLI syntax or root/heap descriptor mapping. Example shape, replacing the adapter with a real, verified converter:

```sh
python3 tools/benchmark-suite/portable-gpu/bench.py convert --dxil shader.dxil --out shader.spv -- /path/to/verified-converter '{input}' '{output}'
```

Use the exact project's pinned dxil-spirv library and a reviewed binding remapper, rather than recompiling equivalent HLSL using DXC's SPIR-V target (that bypasses the production translator). Production guest shaders often need heap descriptors, root constants, subgroup or ray features absent from the starter runner. Their real fixture binding and output oracles still need integration. Record exact converter commit/options and compare like-for-like. Do not claim production coverage from the GLSL smoke test.

## Run PR comparisons from any OS

After provisioning the optional runner and pinned converter, the original CLI can run an additional production-compute comparison automatically:

```sh
export BENCH_DXIL_SPIRV=/path/to/dxil-spirv
export BENCH_DXIL_SPIRV_ID=b540c8a2484eecc7c2155994c806bbd8a8706f41
export BENCH_VULKAN_RUNNER=/path/to/victory-vk-bench
./tools/benchmark-suite/run --pr 469
```

Put `spirv-val` and `b3sum` on `PATH`, or use the Python `blake3` package for the digest check. On Windows, set the same variables in PowerShell and invoke `victory-bench.exe --repo-root . --pr 469`. `BENCH_VULKAN_MODE` selects `auto` (default), `hardware` or `software`. Automatic mode prefers a physical device that meets the shader’s Vulkan version, then a software renderer. The sidecar only runs when the selected suites include shader exports. `--cpu-only` disables it entirely. Its `portable-root-uav-*/comparison/ai-summary.json` and HTML retain independent output verification, device provenance and conservative timing verdicts. The sidecar does not establish PR-specific mesh or RT coverage, and the original D3D12 coverage and `--require-gpu` gates are preserved.

The existing `run --pr N` interface stays intact. The optional wrapper builds the Rust harness once, runs Quick then Standard using the cached PR metadata, preserves raw reports, creates compact JSON and a draft GitHub comment. It stops on nonzero Quick exit or explicit correctness/compatibility failure, and reports missing comparable workloads as `needs_coverage` (exit 5); it does not reject a GPU optimization solely on CPU timing. `--quick-only` is useful for iterations. `--trust-pr` is required because Cargo build scripts and tested revisions execute code. Do not run untrusted forks without actual sandbox isolation.

```sh
python3 tools/benchmark-suite/portable-gpu/auto_pr.py --pr 469 --cpu-only --trust-pr --out local/benchmarks/pr469-auto
python3 tools/benchmark-suite/portable-gpu/auto_pr.py --summarize local/benchmarks/pr469-auto/standard/results.json
```

For remote Linux, provision the same extension in a clean checkout, set up SSH key authentication and select a configured host alias:

```sh
python3 tools/benchmark-suite/portable-gpu/auto_pr.py --pr 469 --trust-pr --host bazzite --remote-repo /home/user/VIctory-xmem --remote-out /home/user/bench/pr469 --budget 300
```

This invokes the existing benchmark suite on the remote checkout; it does not upload code, retrieve artifacts, start gameplay or automatically bind a Vulkan production fixture. Copy the remote `ai-summary.json` and reports back via SSH/SCP. Use the existing Wine/D3D12 GPU setup on Bazzite or explicitly invoke `bench.py` there for the new Vulkan fixture. No comments are posted automatically. The generated `pr-comment.md` is a draft to review against the actual head before posting. The original CPU checkpoint files remain intact; resumable native Rust orchestration is not implemented here.

The Quick/Standard wrapper serializes PR orchestration independently of the portable renderer. When the portable sidecar is configured, its child owns the renderer lock, avoiding nested acquisition. CPU/native-only wrapper runs still take the renderer lock. The generated per-phase export destination is not a shader switch; only the internal artifact path is normalized between Quick and Standard. Explicit export paths and all actual switches must still match. Direct native GPU commands and unrelated GPU processes are not serialized by these locks; use an otherwise idle machine.

The wrapper includes a separate `portable_gpu` section in its compact summary and review report when a sidecar exists. It checks matching revisions, SPIR-V bytes and recorded converter/oracle identities against the original sidecar report. It does not rerun or independently recompute GPU results, and it never promotes the native PR verdict or claims that different SPIR-V proves activation. Missing, invalid and identical-control evidence are explicit.

## Remaining integration work

- Validate the current portable runner build and controls on Linux and Windows. The package recorded SwiftShader controls using a temporary Linux x86-64 Vulkan ABI declaration subset. The native macOS ARM64 runner now has full-header CMake/CTest and production execution evidence.
- Add feature-gated subgroup/mesh/ray-query and image fixtures with real backend support queries; report individual missing capabilities. Avoid a dependency on Linux for macOS/Windows.
- Add RGA offline or RADV/ACO compiler-only adapters for AMD GFX10/11/12, as optional separate evidence. RGA is available for Linux and Windows, not native macOS; a remote host can run it without AMD hardware. See https://gpuopen.com/rga/ and the installed version's `rga -s vk-offline-spv -h` (mode aliases vary by version). Pin compiler and architecture; output ISA, VGPR/SGPR/LDS/scratch and any occupancy estimate separately. Never call it measured RADV performance if compiled by RGA. No RGA execution code is included yet.
- Extend production fixture selection and coverage-aware GPU acceptance once more shader interfaces have verified oracles. The current CLI keeps the sidecar distinct from D3D12 coverage and software timing distinct from hardware timing.
- Native CPU checkpoint resume, persistent compatible-result cache, truly adaptive per-workload promotion, full profiling counters, automatic safe publication and gameplay automation remain follow-ups. Do not use global synthetic scores to predict FPS.

## Opt-in CTest gate

```sh
cmake -S tools/benchmark-suite/portable-gpu -B tools/benchmark-suite/portable-gpu/build -DCMAKE_BUILD_TYPE=Release -DBENCH_ENABLE_VULKAN_SELFTEST=ON
cmake --build tools/benchmark-suite/portable-gpu/build --config Release
ctest --test-dir tools/benchmark-suite/portable-gpu/build -C Release --output-on-failure
```

Set `-DBENCH_VULKAN_SELFTEST_MODE=hardware` or `software` to require a specific renderer class. CTest fails if the requested renderer is unavailable. Supply an SDK and driver for each target.

## V4 reliability and reports

Use `selftest --sensitivity --profile standard` optionally to run a heavy/light control in both directions, with the same independent byte oracle. Sensitivity results may be inconclusive on a noisy host even when the expected direction is visible. Software renderer performance is not hardware evidence. The runner checks that warmups and measured dispatches produce the same output. `review.html` from `auto_pr.py` presents a conservative review verdict separate from the original suite's raw labels. It reports confirmed improvements or regressions only with complete paired data, a CI outside ±2%, matching workload and acceptable equivalence; no detected difference is not proof of equivalence. CPU/static, real GPU and software timings are not aggregated into one score. Reports retain scope and coverage. `--resume` requires a new version-5 checkpoint; previous schemas are not accepted. The `production_pair.py` path requires new clean-source exports, and either b3sum or Python blake3 to verify exported DXIL against the Rust index; these dependencies are not needed for CPU or generic Vulkan controls. `review.html` is a static escaped offline report. See the package's `VALIDATION.md` for actual tests.

Final release: native review validates complete raw ABBA schedules, recomputes per-run medians and paired change/interval, verifies matching workload and digest evidence, and displays review-gate reasons plus flags. Fixed native ABBA can still be susceptible to position bias; the portable Vulkan runner uses alternating ABBA/BAAB.

## Native Apple M5 validation

The runner built for ARM64 with CMake and the official MoltenVK 1.4.2 headers and runtime. The hardware CTest passed, including exact-byte output and deliberate oracle failure. The extracted package passed all 67 Python tests, and the installed payload passed 66 with the installer-only test skipped.

The 1,024-group Standard A/A control measured 17.313 and 17.334 µs median device intervals. Both sensitivity directions produced the expected sign but failed the drift gate. These control timings are inconclusive.

## Production root UAV smoke

`portable-root_uav` goes through the normal xmem translator. The pinned dxil-spirv converter emits the root-data uniform buffer at set 0 binding 0 and the raw UAV at set 1 binding 0. The portable runner checks both buffers against an independent oracle. The oracle uses a nonzero view bias and checks canaries on both sides of the written region.

Generate the manifest with `python3 tools/benchmark-suite/portable-gpu/root_uav_fixture.py PATH/portable-root_uav.guest.bin NEW_ORACLE_DIR`. Follow the paired export and conversion commands in [CONVERTER.md](CONVERTER.md), selecting `portable-root_uav` and the manifest from that directory. Run both arms from clean source at the verified revisions.

The Apple M5 Standard run compared `VICTORY_SHADER_OPT=0` and the default on `90214a0`. The exported DXIL and converted SPIR-V differed. Both arms matched all oracle bytes. The device interval medians were 10.208 and 11.021 µs; the drift gate marked timing inconclusive. A separate run with one deliberately wrong UAV byte failed on set 1 binding 0. Coverage is one synthetic compute fixture executed through the production translator and pinned converter.

## Production execution gate

The separate Linux CI workflow builds the exact pinned DXIL converter and runs `ci_production.py` against two actual production-translated variants of the reviewed root UAV fixture. Both must match the independent oracle and have distinct SPIR-V; a one-byte wrong-output oracle must fail explicitly. Software timing is not hardware evidence. The same script can be invoked on a native hardware host with a provisioned benchmark binary, Vulkan runner and pinned converter (`--mode hardware`). Put the output outside the clean source checkout. This gate establishes only the one fixture's execution, not mesh, HWRT, gameplay performance or broad shader coverage.
