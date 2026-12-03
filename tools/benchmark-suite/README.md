# VIctory Synthetic Benchmark Suite

Fast, standalone, deterministic Rust benchmark suite for **VIctory-xmem** and compatible forks.
Measures real production implementations (shader translation/structurisation, texture layout & tile/detile streaming, pipeline cache, D3D12.X descriptor heaps, `XTaskQueue` + fence sync, RDNA2 BVH traversal, residency/mapping policies, and repeated multi-subsystem synthetic frames) **without** requiring game files, game installation, or launching the game.

## Quick Start

```sh
./tools/benchmark-suite/run
./tools/benchmark-suite/run --pr 305
./tools/benchmark-suite/run compare main HEAD
./tools/benchmark-suite/run compare-flags --base-env VICTORY_SHADER_OPT=0 --cand-env VICTORY_SHADER_OPT=63 --suite shaders
./tools/benchmark-suite/run --suite shaders
./tools/benchmark-suite/run --cpu-only
./tools/benchmark-suite/run --quick
```

Additional commands:

```sh
./tools/benchmark-suite/run --list
./tools/benchmark-suite/run env
./tools/benchmark-suite/run verify-sensitivity
./tools/benchmark-suite/run compare-forks /path/to/fork-a /path/to/fork-b
./tools/benchmark-suite/run compare-json base/results.json cand/results.json
```

## Suites (Protocol v1)

| Suite | Workloads | What it exercises |
|---|---|---|
| `shaders` | `translate_corpus`, `guest_load_clusters`, `structurise_guard_runs`, `node_probe_emit`, `gpu_execute` | Real `victory_shader::emit::translate` on synthetic FSPX/DXBC shaders (ALU masks, dependent loads, guest-load clusters, waterfall descriptor selection, wave64), BDD structurisation, `node_probe` DXIL generation, and optional GPU node-probe execution |
| `memory` | `bandwidth_seq_and_strided`, `pipeline_cache_blake3`, `gpu_guest_access_rtbench` | Sequential copy + 2 MiB pointer-chase latency, real `victory_pipeline::Cache` BLAKE3 lookups, and optional `victory-gpu` `host::rtbench` |
| `residency` | `page_migration_and_eviction`, `gpu_um_migration` | 64 KiB page promotion/eviction, CPU-touch strike settling, and pass budgets (plus explicit GPU/RADV status — `Unsupported` without real RADV UM hardware) |
| `textures` | `layout_thousands`, `tile_detile_streaming`, `gpu_upload` | `victory_formats::texture::Texture::for_gpu` across thousands of descriptors, prioritized `Layout::tile` -> `Layout::detile` streaming with bit-exact round-trip verification |
| `raytracing` | `bvh_build_and_traverse`, `gpu_hw_node_probe` | Multi-level RDNA2 BVH construction + `victory_shader::bvh::intersect` traversal with brute-force triangle hit/distance parity checks, plus optional hardware `victory node-probe` |
| `sync` | `worker_pool_and_fences`, `xasync_and_d3d12x_fence`, `gpu_barrier_and_fence` | Multi-threaded work queue + atomic fence contention, plus `victory_hle` `XTaskQueue` & `victory_gpu` `CreateFence` on Windows/Wine builds |
| `descriptors` | `shader_resource_tracking`, `d3d12x_heap_and_copy` | Real `victory_shader::resource::track` descriptor/waterfall analysis (all platforms), plus `victory_gpu::device::create` COM descriptor heaps & copies on Windows/Wine builds |
| `mapping` | `fragmented_alias_coalesce`, `gpu_radv_um_alias` | Fragmented 64 KiB guest VA span replacement, dirty range coalescing, sparse directory verification (plus explicit GPU/RADV UM status) |
| `frame` | `synthetic_workload` | Repeated synthetic frames driving descriptors, textures, BVH traversal, shader cache, and `XTaskQueue`/fence sync per frame using real production paths only |

All comparisons (`--pr`, `compare`, `compare-flags`, `compare-forks`) use **A/B/B/A** interleaved blocks, output equivalence validation (`Identical`, `EquivalentValidOutput`, `Diverged`), automatic PR opt-in flag detection, and explicit **PR coverage reporting** (`Full`, `Partial`, or `Missing`) so untouched paths are never misrepresented as neutral performance. Run `verify-sensitivity` to confirm controlled real-workload changes (`1.6x`, `0.625x`, and `A/A` null) are reliably detected.

## Methodology & Metrics

- **Deterministic inputs:** All synthetic scenes, textures, shaders, and access patterns are derived from fixed seeds (`--seed`).
- **Warm-up & phase separation:** Initialization (`init_ms`), shader/pipeline compilation (`compile_ms`), and measured execution samples are reported separately.
- **No fabricated GPU results:** When compatible GPU hardware or D3D12/vkd3d-proton/RADV support is absent (or `--cpu-only` is passed), GPU benchmarks are explicitly reported as `unsupported`, never passed or silently dropped.
- **Correctness before performance:** Every benchmark verifies checksums, bit-exact round-trips, deterministic shader digests, or brute-force ray hit parity before accepting timing numbers.
- **Interleaved comparisons:** `compare` builds both revisions in isolated git worktrees (with per-revision cached `target` directories) and alternates `baseline -> candidate` and `candidate -> baseline` across rounds.
- **Statistical classification:** Comparisons use Welch's t-test (`p < 0.05`), a `2%` practical threshold, and coefficient-of-variation (`CV > 20%` -> `Inconclusive`) to classify each benchmark into `Improvement`, `Regression`, `No significant difference`, `Inconclusive`, `Unsupported`, or `Failed correctness validation`.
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

## Cross-Fork Portability (`BenchmarkAdapter`)

Benchmark orchestration, synthetic fixtures, metrics, and reporting live outside fork-specific bindings behind [`BenchmarkAdapter`](src/adapter.rs).
Currently, the **`xmem`** adapter ([`src/adapters/xmem.rs`](src/adapters/xmem.rs)) is implemented.

Other forks (such as ReVIctory, MiniVI, Mandy, or Foxhound) can participate in `compare-forks` by:

1. Implementing `BenchmarkAdapter` in `src/adapters/<fork>.rs` against their own production crates.
2. Keeping `PROTOCOL_VERSION` and `WORKLOAD_VERSIONS` aligned (`protocol.rs`).
3. Returning `AdapterOutcome::Unsupported(...)` for any subsystem not yet exposed in that fork.
4. Exporting identical `results.json` schema via `--emit-json` / `./tools/benchmark-suite/run`.

Only compatible protocol and workload versions are compared; mismatches are flagged explicitly.
