# VIctory Synthetic Benchmark Suite

Fast, standalone, deterministic Rust benchmark suite for **VIctory-xmem** and compatible forks.
Measures real production implementations (shader translation/structurisation, texture layout & tile/detile streaming, pipeline cache, D3D12.X descriptor heaps, `XTaskQueue` + fence sync, RDNA2 BVH traversal, residency/mapping policies, and repeated multi-subsystem synthetic frames) **without** requiring game files, game installation, or launching the game.

## Quick Start

```sh
./tools/benchmark-suite/run
./tools/benchmark-suite/run --pr 305
./tools/benchmark-suite/run --pr 305 --offline --cpu-only
./tools/benchmark-suite/run compare main HEAD
./tools/benchmark-suite/run compare-flags --base-env VICTORY_SHADER_OPT=0 --cand-env VICTORY_SHADER_OPT=63 --suite shaders
./tools/benchmark-suite/run --suite shaders
./tools/benchmark-suite/run --cpu-only
./tools/benchmark-suite/run --quick
```

Additional commands:

```sh
./tools/benchmark-suite/run --list
./tools/benchmark-suite/run capabilities
./tools/benchmark-suite/run env
./tools/benchmark-suite/run verify-sensitivity
./tools/benchmark-suite/run compare-forks /path/to/fork-a /path/to/fork-b
./tools/benchmark-suite/run compare-json base/results.json cand/results.json
```

## Suites (Protocol v1)

| Suite | Workloads | What it exercises |
|---|---|---|
| `shaders` | `translate_corpus`, `guest_load_clusters`, `guest_load_clusters_extended`, `uniform_guest_loads`, `uniform_smem_and_wide_loads`, `structurise_guard_runs`, `node_probe_emit` | Production FSPX/DXBC-to-DXIL translation and instruction inspection (including `saddr`, `v_mul_lo`, shifted/wide SMEM `x8`/`x16`, and rejected boundary fallbacks). Whole-shader GPU execution remains unsupported without live GPU hardware. |
| `memory` | `bandwidth_and_pointer_chase`, `pipeline_cache_blake3`, `submission_front_plan`, `gpu_guest_access_*` | Copy and pointer chasing, pipeline cache lookups, cached submission refresh fronts (`host/front_plan.rs`, `VICTORY_RECORD_REFRESH_FRONT=1`), and eight timestamped D3D12 memory access cases through `host::benchmark_rtbench`. |
| `residency` | `prefetch_admission_policy`, `migration_planning`, `promotion_ranking`, `promotion_ranking_shadow`, `vram_pressure_budget`, `um_page_migration` | Production staging admission, weighted page selection, shadow cohort diffing (`um/residency_ranking.rs`, `VICTORY_POOL_ACCESS_RANK`), and adaptive VRAM headroom hysteresis (`um/pressure_budget.rs`, `VICTORY_POOL_PRESSURE_BUDGET=1`). Live RADV page migration remains unsupported. |
| `textures` | `layout_thousands`, `tile_detile_streaming`, `bake_candidate_policy`, `stream_queue_policy` | Production layout for 4,096 to 50,000 descriptors, bit-exact tile/detile round trips, draw-time bake slot discovery, and `by_due`-indexed frame-budgeted texture streaming (`descriptor/stream_policy.rs`, `VICTORY_TEXTURE_STREAM_FRAME=1`). |
| `raytracing` | `bvh_build_and_traverse`, `gpu_hw_node_probe` | Multi-level RDNA2 BVH construction + `victory_shader::bvh::intersect` traversal with brute-force triangle hit/distance parity checks, plus optional hardware `victory node-probe` |
| `sync` | `worker_pool_and_fences`, `xasync_and_d3d12x_fence`, `write_watch_asking_ranges`, `write_watch_clean_ranges`, `write_watch_mixed_ranges`, `gpu_barrier_and_fence` | Multi-threaded work queue + atomic fence contention, sorted disjoint write-watch interval tracking (`watch/asking_ranges.rs`, `VICTORY_ASK_AHEAD_SCOPED=1`), production write-watch clean-bitmap predicate (`clean_guard` clean and mixed wide ranges), plus `victory_hle` `XTaskQueue` & `victory_gpu` `CreateFence` on Windows/Wine builds |
| `descriptors` | `shader_resource_tracking`, `d3d12x_heap_and_copy` | Real `victory_shader::resource::track` descriptor/waterfall analysis (all platforms), plus `victory_gpu::device::create` COM descriptor heaps & copies on Windows/Wine builds |
| `mapping` | `radv_shown_cursor_model`, `radv_dirty_range_sort_model`, `radv_um_alias` | Faithful standalone CPU patch models of `patches/mesa.patch` (`radv_amdgpu_um_show` cursor reuse and `radv_amdgpu_um_flush_locked` unsorted-skip; explicitly marked `partial` / `cpu_patch_model_only`), plus `radv_um_alias` (`Unsupported` without Linux + RADV UM hardware) |
| `frame` | `synthetic_workload` | Repeated synthetic frames driving descriptors, textures, BVH traversal, shader cache, and `XTaskQueue`/fence sync per frame using real production paths only |

Online PR mode verifies both fetched object IDs against GitHub metadata and benchmarks the head against its actual merge base. A subsequent `--offline` run reuses that verified snapshot and locally cached Cargo dependencies. Use `--base-env` and `--cand-env` to control feature switches explicitly. Automatic opt-in detection is a heuristic; verify activation and coverage in the report. Coverage can be verified, inferred, partial, or missing. A different DXIL digest with valid structure still needs execution evidence for semantic parity.

PR mode selects suites from changed runtime paths when `--suite` is omitted. For paths without a workload mapping, supply `--suite` explicitly. Documentation-only PRs resolve revisions and produce a coverage report without compiling historical workloads. CPU revision comparisons keep a content-addressed source cache under `target/bench-snapshots` so Cargo can reuse builds across attempts.

Use `--time-limit <seconds>` to bound comparison builds and benchmark subprocesses. Every completed run is written atomically below the comparison output's `checkpoints/` directory. Interrupted and failed attempts retain their completed reports without assigning confidence to incomplete blocks.

Comparison exit codes are `0` for success, `1` for execution errors, `2` for correctness failures, `3` for incompatible measurements, `4` for a significant regression beyond `--max-regression-pct` with `--strict` (default 5%), and `5` when `--require-coverage` or `--require-gpu` cannot be satisfied.

## Methodology & Metrics

- **Deterministic inputs:** All synthetic scenes, textures, shaders, and access patterns are derived from fixed seeds (`--seed`).
- **Warm-up & phase separation:** Initialization (`init_ms`), shader/pipeline compilation (`compile_ms`), and measured execution samples are reported separately.
- **No fabricated GPU results:** When compatible GPU hardware or D3D12/vkd3d-proton/RADV support is absent (or `--cpu-only` is passed), GPU benchmarks are explicitly reported as `unsupported`, never passed or silently dropped.
- **Correctness before performance:** Every benchmark verifies checksums, bit-exact round-trips, deterministic shader digests, or brute-force ray hit parity before accepting timing numbers.
- **Interleaved comparisons:** Both revisions are built with the same harness in isolated snapshots with per-revision Cargo target caches. The default standard and full profiles use four A/B/B/A blocks. Use `--blocks` to increase replication.
- **Statistical classification:** Each complete block contributes one paired log duration ratio. Reports include a 95% confidence interval, an approximate minimum detectable effect at 80% power, and drift diagnostics. The 2% practical threshold applies after testing. Quick's single block and standalone JSON comparisons give descriptive timing; use `--profile quick` for smoke/correctness validation and `--profile standard` (four A/B/B/A blocks) or higher for timing conclusions. Run `verify-sensitivity` to check A/A, 2–20% changes in tile/detile work, and strong positive and negative controls.
- **Synthetic FPS definition:**
  - `Synthetic average FPS = 1000.0 / avg_frame_ms`
  - `1% low = 1000.0 / P99 frame time`
  - `0.1% low = 1000.0 / P99.9 frame time`
  - **Synthetic FPS measures the synthetic engine workload and is strictly distinct from actual gameplay FPS.** Microbenchmarks report operations/sec, latency in microseconds, and throughput (MB/s) without inventing FPS.

## Generated Artifacts

By default, runs write all five artifacts to `local/benchmarks/<timestamp>-<mode>/` (override with `--out <dir>`):

- `summary.md` — concise GitHub-ready Markdown tables
- `results.json` — versioned machine-readable report for automated inspection
- `frametimes.csv` — per-frame measurements (`frame_ms`, `cpu_ms`, `gpu_ms`, `sync_ms`, `rss_bytes`, `vram_bytes`)
- `analysis.md` — stability checks, bottlenecks, regressions/improvements, and explicit unsupported reasons
- `report.html` — lightweight standalone HTML comparison view

## Native Windows

From the repository root in PowerShell or Command Prompt with Rust and MSVC
installed, run the CPU suite directly through Cargo:

```powershell
cargo run --locked --release -p victory-benchmark-suite -- --repo-root . --quick --cpu-only --out local/benchmarks/windows-cpu
cargo run --locked --release -p victory-benchmark-suite -- --repo-root . compare main HEAD --cpu-only --time-limit 600
```

For GPU runs, build the revision-bound test executable from a clean production
checkout using PowerShell. Use `hardware` for the preferred native adapter or
`software` for WARP. The runner probes the requested device before running GPU
workloads. Set `BENCH_DXC` if DXC is installed outside the paths the suite checks.

```powershell
.\tools\benchmark-suite\build-gpu.ps1
$env:BENCH_GPU_MODE = 'hardware'
cargo run --locked --release -p victory-benchmark-suite -- --repo-root . env
cargo run --locked --release -p victory-benchmark-suite -- --repo-root . --suite memory --quick --require-gpu
```

The Windows binary links `victory-gpu`, whose global allocator attempts to
reserve an 8 GiB virtual address arena on the first allocation, including when
running `--list`. This reservation consumes address space. Resident memory grows
as pages are committed and touched. Compare timing and resident-memory results
within the same OS, allocator, toolchain and workload configuration. Treat
Windows and macOS results as separate environments.

## Linux and Bazzite GPU runs

Use the project's Linux build environment with a provisioned Wine/Proton prefix, DXC, MSVC SDK, and working Vulkan/D3D12 drivers. The existing `./setup.sh sdk dlls mesa vkd3d prefix` steps prepare the project stack when those components are missing. Run from a native development shell or a Bazzite container with access to Vulkan devices and the configured Wine prefix.

```sh
./tools/benchmark-suite/build-gpu.sh
export BENCH_GPU_RUNNER="$PWD/tools/benchmark-suite/wine-runner.sh"
export BENCH_WINE_PREFIX="$PWD/local/prefix"
./tools/benchmark-suite/run --suite memory --quick --require-gpu
```

The probe builds once per revision, independently of timing runs. Use `BENCH_RTBENCH_EXE` to point to a revision-bound executable elsewhere and `BENCH_DXC` for the host path to an alternate DXC. A Wine runner accepts a Windows executable path followed by its arguments. The bundled runner honors `run.conf` and supports a caller-selected Vulkan ICD through `VK_DRIVER_FILES`. For GPU comparisons, provide each side's exact executable with `--base-env BENCH_RTBENCH_EXE=...` and `--cand-env BENCH_RTBENCH_EXE=...`. Use the same backend, adapter and runtime settings on both sides.

For Lavapipe, set `BENCH_GPU_MODE=software` and `BENCH_LAVAPIPE_ICD` to the Mesa software ICD JSON when using the bundled Wine runner. Software mode uses a smaller workload and comparisons require matching backend and workload identity.

The eight memory cases report D3D12 queue timestamp intervals around dispatch and verify eight shader output lanes against a CPU reference. The RDNA node probe in the ray tracing suite is a separate correctness check. Its process wall time is diagnostic metadata. Live RADV memory migration/aliasing, general translated-shader execution, texture upload and GPU barrier timing remain unsupported by this harness.

## Cross-Fork Portability (`BenchmarkAdapter`)

Benchmark orchestration, synthetic fixtures, metrics, and reporting live outside fork-specific bindings behind [`BenchmarkAdapter`](src/adapter.rs).
Currently, the **`xmem`** adapter ([`src/adapters/xmem.rs`](src/adapters/xmem.rs)) is implemented.

Other forks (such as ReVIctory, MiniVI, Mandy, or Foxhound) can participate in `compare-forks` by:

1. Implementing `BenchmarkAdapter` in `src/adapters/<fork>.rs` against their own production crates.
2. Keeping `PROTOCOL_VERSION` and `WORKLOAD_VERSIONS` aligned (`protocol.rs`).
3. Returning `AdapterOutcome::Unsupported(...)` for any subsystem not yet exposed in that fork.
4. Exporting identical `results.json` schema via `--emit-json` / `./tools/benchmark-suite/run`.

Use `capabilities` to discover the adapter, supported primitives, workload versions, and compatibility fingerprints without running a benchmark. Protocol, common workload, measurement method, Rust toolchain, and target must match. Adapter, production revision, and resolved dependencies are recorded as provenance and may differ. The compare path still checks each workload's shape and outputs.
