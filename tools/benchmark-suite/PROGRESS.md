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

- **Starting state:** The benchmark worktree at Antigravity’s handoff (`3258860`) had no staged, unstaged, or untracked changes.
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

### Milestone 3 — Revision Resolution and Isolation

- Online PR mode checks GitHub metadata against the matching repository’s fetched base and head. Offline mode uses the exact verified object IDs cached by a previous online run. Reports retain the merge base used for timing and identify cached metadata.
- Comparison children inherit no Victory feature overrides. They receive only the explicit baseline/candidate overrides and recognized opt-ins, with explicit candidate values taking precedence. Revision comparisons overlay one harness onto both snapshots and compare the build-time fingerprint, profile, and exact 64-bit seed.
- Strict comparison exit codes distinguish correctness failure (2), incompatibility (3), a regression beyond the requested threshold (4), and incomplete coverage (5).
- Validation on macOS ARM64: eight library tests passed, including remote mapping and changed opt-in defaults. Live GitHub PR comparison is tracked in the validation matrix below.

### Milestone 4 — Statistical Reliability and Sensitivity

- Comparison measurements retain run medians and aggregate secondary time and peak-memory metrics across runs. Reject mismatched harnesses, profiles, seeds, workloads, and iteration counts.
- Each complete A/B/B/A block contributes one paired log duration ratio. Comparison artifacts include the estimate, two-sided 95% confidence interval, approximate 80% minimum detectable effect, and drift/outlier diagnostics. Quick's single block and standalone JSON comparisons give descriptive results.
- Sensitivity runs A/A, 2%, 5%, 10%, and 20% changes in production tile/detile work, plus strong controls in both directions. Small effects can be inconclusive on a noisy host. The release sensitivity test passed on macOS ARM64.

### Milestone 5 — Large-Scale CPU Workloads, 8-PR CPU-Only Validation, Docs & Final PR #322 Delivery
1. **Portable production CPU coverage:** The layout workload now processes 4,096 / 16,384 / 50,000 real descriptors by profile. Decoration range and source selection and staging admission use the same Rust module as the Windows renderer. The bake test checks randomized inputs, range boundaries, deduplication, order, and the candidate cap. These microbenchmarks cover the policies in isolation from descriptor reads, synchronization, and uploads. Revision snapshots without the portable implementation report those workloads unsupported.
   The production unified-memory worker also shares its weighted migration planner and adaptive page-count controller with a portable benchmark. It verifies the complete selected page set, run ordering, coalescing, and budget boundaries without moving any GPU memory.
2. **Update docs:** `AGENTS.md`, `CLAUDE.md`, `GEMINI.md`, `README.md`, `tools/benchmark-suite/README.md` (document strict mode, exit codes, `--offline`, verified coverage vs inferred/missing, MDE).
3. **Run CPU-only PR matrix (`#305`, `#302` Standard profile; `#303`, `#313`, `#310`, `#248`, `#304`, `#308` `--quick --cpu-only --offline` if offline) and record all 8 required fields (Baseline, Candidate, Activation, Coverage, Performance, Correctness, Confidence, Limitations) in `PROGRESS.md` and PR #322.**
4. **Update PR #322 (`gh pr edit 322 --repo lobomfz/VIctory-xmem --body-file ...`) — do NOT create a duplicate PR.**

### Linux, Bazzite and software GPU integration

- The Windows `host::rtbench` test now emits eight D3D12 dispatch timestamp series, verifies eight output lanes per dispatch against a CPU reference, identifies the active DXGI device, and embeds its source revision. `build-gpu.sh` builds it before measurement. The suite validates the result stream and records the backend, adapter, shape, and digest; launches are bounded and `--require-gpu` fails if no timestamped workload completed.
- The Linux wrapper supports Wine/Proton with the configured ICD and a caller-selected prefix. Lavapipe and native WARP use a separate smaller shape and are excluded from hardware comparisons. The hardware node probe remains a correctness check, with startup wall time stored as diagnostics.
- Automated macOS ARM64 validation exercised the parser, incomplete/stale/mismatched report rejection, CPU smoke, and correctness cases. Windows cross-check was blocked by the missing MSVC headers and assembler. Actual Windows/WARP and Linux/Bazzite hardware/Lavapipe probe execution was **NOT RUN**.
- Remaining coverage work includes measuring live RADV migration and aliasing, general translated-shader execution, texture upload, GPU barriers, and policies confined to historical PR branches such as residency ranking, queue scheduling, by-address indexing, and closed-list summaries. The suite returns explicit unsupported or missing coverage for these paths.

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
