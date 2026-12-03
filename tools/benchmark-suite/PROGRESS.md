# Benchmark Suite Progress & Handoff

Branch: `tools/benchmark-suite` | PR: https://github.com/lobomfz/VIctory-xmem/pull/322

## Completed

- **Core architecture (`tools/benchmark-suite/`):**
  - Standalone Rust benchmark crate (`victory-benchmark-suite` / `victory-bench`) with `./tools/benchmark-suite/run`, versioned `BenchmarkAdapter`, `XmemAdapter` using real `victory-shader`, `victory-formats`, and `victory-pipeline` production paths (and Windows-gated `victory-gpu` / `victory-hle` COM & fence hooks).
  - Full report suite (`summary.md`, `results.json`, `frametimes.csv`, `analysis.md`, `report.html`).
- **Milestone 1 — Verified execution coverage & real DXIL inspection (DONE & VERIFIED):**
  - Added LLVM 3.7 / DXIL bitstream parser (`src/dxil_inspect.rs`) extracting instruction counts, basic blocks, `createHandleFromHeap` uniform vs nonuniform counts, `createHandleFromBinding` directory loads, and guest `rawBufferLoad` counts outside timed loops.
  - Replaced synthetic shader fixtures for PR #305 (`guest_load_cluster_qualifying_containers`, `guest_load_cluster_rejected_containers`) and added qualifying + rejected fallback fixtures for PR #302 (`uniform_guest_load_*`) in `src/fixtures.rs` and `src/suites/shaders.rs`.
  - Upgraded `CoverageStatus` (`Verified`, `Inferred`, `Partial`, `Missing`) and `ActivationSummary` in `src/pr.rs` & `src/report.rs` to verify optimization activation and rejected-case invariance rather than trusting filename matches alone.
  - Verified on PR #305: `heap_handles 18 -> 6 (-12)`, `nonuniform_handles 15 -> 3 (-12)`, `dir_loads 15 -> 3 (-12)`, `guest_raw_loads 15 -> 6 (-9)`, `dxil_insts 510 -> 180 (-330)`, `dxil_bytes 10868 -> 8756 (-2112)`, `rejected_unchanged=true`.
  - Verified on PR #302: `uniform_handles 1 -> 3 (+2)`, `nonuniform_handles 2 -> 0 (-2)`, `rejected_unchanged=true`.

- **Milestone 2 — Correctness, semantic equivalence & frame labeling (DONE & VERIFIED):**
  - Replaced blind `EquivalentValidOutput` acceptance with `DeterministicIdentical`, `SemanticallyVerified`, `StructurallyValidUnverified`, `Diverged`, `NotApplicable` in `src/protocol.rs` & `src/compare.rs`. Differing codegen DXIL requires `structural_valid == "true"` and matching `rejected_digest` / `non_shader_digest`, and is explicitly flagged as `StructurallyValidUnverified` (`semantic equivalence UNVERIFIED on CPU`).
  - Validated correctness flags, statuses, and digests across every A/B/B/A round in `compare::merge_rounds`.
  - Fixed silent `if let Ok(...) = traverse_scene(...)` BVH error swallowing in `src/suites/frame.rs` & `src/suites/raytracing.rs`.
  - Distinguished `CPU synthetic FPS eq`, `1% low (P99 eq)`, and `1% low (slowest 1% avg)` in `src/stats.rs`, `src/compare.rs`, `src/json.rs`, and `src/report.rs`.
  - Added `tests/correctness.rs` covering equivalence, rejected fallback invariance, round-level digest validation, and non-swallowed BVH errors.

## In Progress / Remaining Milestones

1. **Milestone 3 — Git PR revision resolution, env isolation & strict mode (`src/pr.rs`, `src/compare.rs`, `src/main.rs`):**
   - Refresh remote refs when online, verify head SHA against GitHub metadata, match remote URL to `pr_repo`, require valid `merge-base`, add `--offline`.
   - Strip inherited environment switches before running baseline/candidate, embed harness source hash (`build.rs`), and add `--strict` / `--require-coverage` with documented exit codes (`0`, `2`, `3`, `4`, `5`).
3. **Milestone 4 — Statistical reliability (`src/stats.rs`, `src/sensitivity.rs`):**
   - Preserve per-run medians and aggregate secondary metrics across all runs; use paired A/B/B/A block inference, 95% confidence intervals, drift/outlier checks, and minimum detectable effect (MDE) guards.
   - Expand `verify-sensitivity` to test ~2%, ~5%, ~10%, ~20% controlled changes + A/A null.
4. **Milestone 5 — Large-scale workloads, 8-PR CPU-only validation & docs update:**
   - Scale texture/heap/fragmentation workloads to 1k–50k slots and execute available CPU-only PR comparisons (#305, #302, #303, #313, #310, #248, #304, #308).
   - Update `AGENTS.md`, `CLAUDE.md`, `GEMINI.md`, `README.md`, and `tools/benchmark-suite/README.md`.

## Deferred (Post-Core Completion)

- Extracting platform-independent policy algorithms out of Windows-gated `victory-gpu` (`residency.rs`, `draw.rs`, `host.rs`) with differential verification against Windows/Wine targets.
- Linux / Bazzite Wine + vkd3d-proton + RADV `gpu_bridge.rs` and `host::rtbench` execution, real GPU workloads (`residency/um_page_migration`, `mapping/radv_um_alias`, `textures/gpu_upload`, `sync/gpu_barrier_and_fence`, real shader dispatch in `shaders/gpu_execute` using GPU timestamp queries), and Mesa Lavapipe / Windows WARP software-rendering support.
