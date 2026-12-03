# Benchmark Suite Progress & Handoff

- **PR:** https://github.com/lobomfz/VIctory-xmem/pull/322 (`tommiehansen:tools/benchmark-suite` -> `lobomfz:main`)
- **Worktree:** `/Users/tommiehansen/dev/VIctory-xmem/target/perf-worktrees/benchmark-suite` (branch `tools/benchmark-suite`)
- **Main working tree:** `/Users/tommiehansen/dev/VIctory-xmem` (DO NOT TOUCH — preserves user's 22 uncommitted local edits)
- **Last updated:** 2026-12-03

---

## 1. Completed Milestones & Verified Results

### Phase 1 (`07f88bb`) & Phase 2 (`27b01c4`)
- Initialized standalone crate `tools/benchmark-suite/` (`victory-benchmark-suite` / `./tools/benchmark-suite/run`), `BenchmarkAdapter` + `XmemAdapter` using real `victory-shader`, `victory-formats`, and `victory-pipeline` production paths (and Windows-gated `victory-gpu`/`victory-hle`), interleaved A/B/B/A execution, `--pr <N>`, `compare-flags`, `verify-sensitivity`, and CI smoke workflow (`.github/workflows/benchmark-smoke.yml`).
- Removed earlier simulated CPU residency/mapping helpers so `residency/um_page_migration` and `mapping/radv_um_alias` report `Unsupported` without real RADV unified memory hardware.

### Milestone 1 (`ccd211e`) — Verified Execution Coverage, LLVM/DXIL Inspector & Real PR #305/#302 Fixtures
- Added zero-dep LLVM 3.7 bitcode parser in `tools/benchmark-suite/src/dxil_inspect.rs` (`inspect_dxil`) decoding `MODULE_BLOCK`, `TYPE_BLOCK`, `CONSTANTS_BLOCK`, `VALUE_SYMTAB_BLOCK`, and `FUNCTION_BLOCK` to extract:
  - `structural_valid`, `dxil_bytes`, `bitcode_bytes`, `total_instructions`, `basic_blocks`
  - `handle_from_heap_total`, `handle_from_heap_uniform`, `handle_from_heap_nonuniform` (`dx.op.createHandleFromHeap`, opcode 218)
  - `directory_loads` (`dx.op.rawBufferLoad.*` bound via `dx.op.createHandleFromBinding`) vs `guest_raw_buffer_loads` (bound via `dx.op.createHandleFromHeap`), plus `cbuffer_loads`
- Added raw DXIL inspection hook `BenchmarkAdapter::translate_shader_dxil` (used strictly in an un-timed post-measurement verification pass so timing loops remain unaffected).
- Fixed PR #305 fixtures (`guest_load_cluster_qualifying_containers` using `v_and_b32` with proven alignment masks + `guest_load_cluster_rejected_containers` for page cross, overlap dst, out-of-order, >256B span) and added PR #302 fixtures (`uniform_guest_load_qualifying_containers` using root constants in `s[2:3]` + `uniform_guest_load_rejected_containers` using `v_readfirstlane_b32`) in `src/fixtures.rs` & `src/suites/shaders.rs`.
- Upgraded `CoverageStatus` (`Verified`, `Inferred`, `Partial`, `Missing`), added `ActivationSummary` & `FileCoverage.verification` (`"verified"`, `"inferred"`, `"uncovered"`) in `src/protocol.rs`, `src/pr.rs`, `src/compare.rs`, and `src/report.rs`.
- **Observed Milestone 1 validation results (macOS arm64 CPU-only, `--quick --suite shaders`):**
  - **PR #305** (`842767a8e4a5` -> `44f5b82d2dff`, auto-activated PR #305 clustering switch):
    - `Activation: verified=true | eligible_cases=4 | rejected_cases=5 (rejected_unchanged=true)`
    - `shaders/guest_load_clusters`: `heap_handles 18 -> 6 (-12)`, `nonuniform_handles 15 -> 3 (-12)`, `dir_loads 15 -> 3 (-12)`, `guest_raw_loads 15 -> 6 (-9)`, `dxil_insts 510 -> 180 (-330)`, `dxil_bytes 10868 -> 8756 (-2112)`
    - CPU timing: `2.262 ms -> 1.994 ms` (`-11.84%`, `Improvement`)
  - **PR #302** (`842767a8e4a5` -> `1fc613876a77`, auto-activated PR #302 uniform guest-load switch):
    - `Activation: verified=true | eligible_cases=4 | rejected_cases=5 (rejected_unchanged=true)`
    - `shaders/uniform_guest_loads`: `uniform_handles 1 -> 3 (+2)`, `nonuniform_handles 2 -> 0 (-2)`

### Milestone 2 (`021765c`) — Correctness, Semantic Equivalence Hardening & Frame Labeling
- Removed automatic `EquivalentValidOutput` acceptance for differing digests. Replaced `OutputEquivalence` variants in `src/protocol.rs` with:
  - `DeterministicIdentical` (`"identical"`)
  - `SemanticallyVerified` (`"semantic_ok"`)
  - `StructurallyValidUnverified` (`"struct_valid_unverified"`)
  - `Diverged` (`"diverged"`)
  - `NotApplicable` (`"n/a"`)
- Differing DXIL digests are NEVER labeled semantically verified without GPU/interpreter execution: `check_equivalence` in `src/compare.rs` emits `StructurallyValidUnverified` only when `structural_valid == "true"`, `rejected_digest` is unchanged, and (for `frame/synthetic_workload`) `non_shader_digest` is identical; otherwise it classifies `Diverged` -> `FailedCorrectnessValidation`.
- Made `compare::merge_rounds` & `compare::check_equivalence` `pub`; updated `merge_rounds` to verify `correctness_ok`, `status`, `correctness_digest`, and `extra["rejected_digest"]` across **every** A/B/B/A round.
- Replaced silent `if let Ok(...) = traverse_scene(...)` in `src/suites/frame.rs` with explicit `AdapterOutcome<Result<..., String>>` from `src/suites/raytracing.rs::traverse_scene` (validating node bounds and failing validation on `Ok(Err(...))`).
- Updated `FrameMetrics` (`src/protocol.rs`, `src/stats.rs`, `src/json.rs`, `src/report.rs`, `src/compare.rs`) to label CPU-only frame runs as `CPU synthetic FPS eq`, keep GPU rendering `unsupported`, compute explicit `low_1pct_avg_fps` (slowest-1% frames mean) distinct from `low_1pct_fps` (`1000 / p99_frame_ms`), and record `active_stages` / `unsupported_stages`.
- Added regression suite `tools/benchmark-suite/tests/correctness.rs` (5 tests).
- **Observed Milestone 2 validation results:**
  - `cargo clippy --manifest-path Cargo.toml -p victory-benchmark-suite --all-targets --no-deps -- -D warnings`: **exit 0**
  - `cargo test --manifest-path Cargo.toml -p victory-benchmark-suite --release -- --nocapture`: **13 passed, 0 failed** (6 lib unit tests, 5 `tests/correctness.rs`, 1 `tests/sensitivity.rs`, 1 `tests/smoke.rs`)
  - `cargo test --manifest-path Cargo.toml -p xtask -- switches`: **3 passed, 0 failed**
  - `cargo xtask policy --staged`: **10 files ok**

---

## 2. Current State & Repository Notes

- **Clean working tree:** Worktree `W` is clean after `021765c` (plus this `PROGRESS.md` update once committed). No partial changes exist for Milestones 3–5.
- **Asset policy & switch test pitfalls (IMPORTANT for next agent):**
  - `xtask/src/switches.rs` scans ALL `.md` files in the repo (including `PROGRESS.md`) and FAILS `cargo test -p xtask -- switches` if ANY `VICTORY_*` token in any `.md` file does not appear quoted (`"VICTORY_..."`) in a non-`xtask` `.rs` file in `W`. Avoid writing PR-only `VICTORY_*` env names into `.md` files unless they also appear quoted in `.rs`.
  - Git index/commit/push commands (`git add`, `git commit`, `git push`, `gh`) touching `/Users/tommiehansen/dev/VIctory-xmem/.git/worktrees/...` need unsandboxed execution (`BypassSandbox: true`); keep `cargo xtask`, `cargo clippy`, `cargo test`, and `./tools/benchmark-suite/run` sandboxed cleanly.
  - Platform gating: `victory-gpu` and `victory-hle` only compile for `x86_64-pc-windows-msvc` (`cfg(windows)`). On macOS/Linux hosts, GPU/COM benchmarks report `Unsupported`.

### Key Modified / Created Files on Branch `tools/benchmark-suite`
- `tools/benchmark-suite/src/dxil_inspect.rs` (new, M1)
- `tools/benchmark-suite/tests/correctness.rs` (new, M2)
- `tools/benchmark-suite/PROGRESS.md` (new, M1/handoff)
- `tools/benchmark-suite/src/{adapter.rs,adapters/xmem.rs,compare.rs,fixtures.rs,json.rs,lib.rs,main.rs,pr.rs,protocol.rs,report.rs,sensitivity.rs,stats.rs}`
- `tools/benchmark-suite/src/suites/{frame.rs,mapping.rs,raytracing.rs,residency.rs,shaders.rs}`
- `tools/benchmark-suite/tests/{sensitivity.rs,smoke.rs}`
- `tools/benchmark-suite/README.md`, `README.md`, `AGENTS.md`, `CLAUDE.md`, `GEMINI.md`, `.github/workflows/benchmark-smoke.yml`

---

## 3. Outstanding Issues & Exact Remaining Implementation Steps

### Milestone 3 — Git PR Revision Resolution, Flag Isolation, Harness Hash & Strict Mode
1. **Build-time harness source hash (`tools/benchmark-suite/build.rs`, `src/protocol.rs`, `src/json.rs`, `src/report.rs`):**
   - Walk `tools/benchmark-suite/src/` in `build.rs` and compute a deterministic FNV/SHA hash emitted via `cargo:rustc-env=BENCH_HARNESS_HASH=...`. Store `harness_hash` on `RunReport` and check it in `compare_reports`.
2. **Fix PR resolution & remote mapping (`tools/benchmark-suite/src/pr.rs`, `src/main.rs`):**
   - Add `--offline` CLI flag (`offline_cached: bool` on `PrSummary`, surfaced in `report.rs`).
   - Map `pr_repo` (e.g., `lobomfz/VIctory-xmem`) to the matching git remote URL from `git remote -v` so identically numbered PRs from different remotes/forks are never confused.
   - When `!offline`: fetch `pull/<N>/head` + base branch from the matching remote (or `https://github.com/<pr_repo>.git`) BEFORE reading `refs/remotes/...`; query `gh pr view --json title,url,baseRefName,baseRefOid,headRefOid` and verify resolved head SHA matches GitHub metadata; error out explicitly if `merge-base` cannot be resolved rather than falling back to `rev_sha(base)`.
   - Extend `parse_opt_in_flags_from_diff` to detect non-`"1"` opt-in switches (`Ok("1")`, `Ok("shadow")`, `switch::on`, modified defaults on existing switches).
3. **Environment isolation (`tools/benchmark-suite/src/compare.rs::exec_round`):**
   - Strip all inherited `VICTORY_*` env vars from child `Command`s (`cmd.env_remove(k)`) before applying explicit `--base-env` / `--cand-env` / auto-detected PR flags. Record effective switches on both sides.
4. **Strict mode & documented exit codes (`tools/benchmark-suite/src/main.rs`):**
   - Add `--strict`, `--require-coverage`, `--max-regression-pct <PCT>` (default `5.0`).
   - Return documented exit codes (`0` = ok, `2` = correctness/divergence failure, `3` = incompatible comparison, `4` = regression exceeding threshold in `--strict`, `5` = `Missing` coverage when `--require-coverage` is active).
   - Add unit tests for env removal, non-`"1"` diff flag parsing, remote URL matching, and strict exit-code classifier.

### Milestone 4 — Statistical Reliability & Expanded Sensitivity
1. **Preserve per-run medians & aggregate secondary metrics (`src/protocol.rs`, `src/compare.rs`, `src/json.rs`):**
   - Record `run_medians_ms: Vec<f64>` (1 median per round) inside `BenchmarkResult` during `merge_rounds`.
   - Aggregate secondary `MicroMetrics` fields across ALL rounds (`mean` for `cpu_time_ms`/`gpu_time_ms`/`sync_time_ms`, `max` for `ram_peak_bytes`/`vram_peak_bytes`) instead of keeping round 0's values.
2. **Paired A/B/B/A block inference & MDE (`src/stats.rs`, `src/compare.rs`, `src/report.rs`):**
   - Implement `classify_paired_blocks`: when >= 2 A/B/B/A blocks exist (each block having `[A1, B1, B2, A2]`), treat block means `(A1+A2)/2` vs `(B1+B2)/2` as paired observations (fallback to per-run Welch/confidence if < 2 blocks). Compute paired % delta, 95% confidence interval (`ci_low_pct`, `ci_high_pct`), paired `p_value`, linear thermal drift warning, IQR outlier count, and **minimum detectable effect (`mde_pct` at 80% power)**.
   - Classify underpowered insignificant comparisons (`mde_pct > practical_threshold` with `p >= alpha`) as `Inconclusive` with explicit MDE rather than `NoSignificantDifference`.
   - Enforce strict compatibility checks in `compare_reports` (`protocol_version`, `workload_version`, `seed`, `profile`, `harness_hash`, `measured_iters`).
3. **Expand sensitivity (`src/sensitivity.rs`, `tests/sensitivity.rs`):**
   - Measure controlled ~2%, ~5%, ~10%, ~20% real `Layout::tile` -> `detile` changes plus A/A null; report measured MDE explicitly if ~2% is below host noise floor.

### Milestone 5 — Large-Scale CPU Workloads, 8-PR CPU-Only Validation, Docs & Final PR #322 Delivery
1. **Scale CPU workloads:** Increase `textures/layout_thousands` (`4096` Quick / `16384` Standard / `50000` Full `victory_formats::texture::Texture::for_gpu` descriptors, reporting allocation & throughput).
2. **Update docs:** `AGENTS.md`, `CLAUDE.md`, `GEMINI.md`, `README.md`, `tools/benchmark-suite/README.md` (document strict mode, exit codes, `--offline`, verified coverage vs inferred/missing, MDE).
3. **Run CPU-only PR matrix (`#305`, `#302` Standard profile; `#303`, `#313`, `#310`, `#248`, `#304`, `#308` `--quick --cpu-only --offline` if offline) and record all 8 required fields (Baseline, Candidate, Activation, Coverage, Performance, Correctness, Confidence, Limitations) in `PROGRESS.md` and PR #322.**
4. **Update PR #322 (`gh pr edit 322 --repo lobomfz/VIctory-xmem --body-file ...`) — do NOT create a duplicate PR.**

### Deferred Items (Post-Milestone 5 / Requires Windows/Linux GPU Stack)
- Extracting pure-Rust policy algorithms out of Windows-gated `crates/victory-gpu/` (`PR #303` residency ranking, `Fork #3` adaptive budget controller, `PR #313` texture queue scheduling, `PR #310` bake candidate prep, `PR #248` GPU-written skip heuristics, `PR #304` `SpanIndex`, `PR #308` closed-list refresh summary, `PR #220` by-address refresh prefix, `PR #221` migration cadence) with differential verification against `./build.sh` Windows target.
- `tools/benchmark-suite/src/gpu_bridge.rs` & `env.rs`: Linux/Bazzite Wine + vkd3d-proton + RADV execution, integrating `host::rtbench` under Wine, per-revision Windows binary + Mesa/vkd3d build checks, Lavapipe/WARP software rendering detection (explicitly separated from physical GPU performance), GPU timestamp queries, and standalone GPU workloads (`shaders/gpu_execute` running real guest shaders + output validation, `residency/um_page_migration`, `mapping/radv_um_alias`, `textures/gpu_upload`, `sync/gpu_barrier_and_fence`).

---

## 4. Exact Commands to Resume & Test

Run all Cargo / suite commands from the isolated worktree:

```sh
cd /Users/tommiehansen/dev/VIctory-xmem/target/perf-worktrees/benchmark-suite

# Verify branch, lints, policy, switches, and all 13 release tests
git status --short
cargo clippy -p victory-benchmark-suite --all-targets --no-deps -- -D warnings
cargo test -p victory-benchmark-suite --release -- --nocapture
cargo test -p xtask -- switches
cargo xtask policy --staged

# Live verification runs
./tools/benchmark-suite/run verify-sensitivity
./tools/benchmark-suite/run --pr 305 --cpu-only --quick --suite shaders
./tools/benchmark-suite/run --pr 302 --cpu-only --quick --suite shaders

# After each milestone: stage + policy + commit + push to fork/tools/benchmark-suite
git add <files>
cargo xtask policy --staged
cargo test -p xtask -- switches
git commit -m "benchmark-suite: <summary>"
git push fork tools/benchmark-suite
```
