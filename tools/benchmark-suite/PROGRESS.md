# Benchmark Suite Progress & Handoff

- **PR:** https://github.com/lobomfz/VIctory-xmem/pull/322 (`tommiehansen:tools/benchmark-suite` -> `lobomfz:main`)
- **Worktree:** `/Users/tommiehansen/dev/VIctory-xmem/target/perf-worktrees/benchmark-suite` (branch `tools/benchmark-suite`)
- **Main working tree:** `/Users/tommiehansen/dev/VIctory-xmem` holds unrelated local work. Benchmark development uses the linked worktree above.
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

## 3. Handoff Implementation and Validation

### Milestone 3 — Revision Resolution and Isolation

- Online PR mode checks GitHub metadata against the matching repository’s fetched base and head. Historical PRs can pin commits that differ from current branch tips, so the suite can fetch the exact reported object IDs from the same remote. Offline mode uses the verified object IDs cached by a previous online run. Reports retain the actual merge base and identify cached metadata.
- Comparison children inherit no Victory feature overrides. They receive only the explicit baseline/candidate overrides and recognized opt-ins, with explicit candidate values taking precedence. Revision comparisons overlay one harness onto both snapshots and compare the build-time fingerprint, profile, and exact 64-bit seed.
- Strict comparison exit codes distinguish correctness failure (2), incompatibility (3), a regression beyond the requested threshold (4), and incomplete coverage (5).
- Validation on macOS ARM64: eight library tests passed, including remote mapping and changed opt-in defaults. Live GitHub PR comparison is tracked in the validation matrix below.

### Milestone 4 — Statistical Reliability and Sensitivity

- Comparison measurements retain run medians and aggregate secondary time and peak-memory metrics across runs. Reject mismatched harnesses, profiles, seeds, workloads, and iteration counts.
- Each complete A/B/B/A block contributes one paired log duration ratio. Comparison artifacts include the estimate, two-sided 95% confidence interval, approximate 80% minimum detectable effect, and drift/outlier diagnostics. Quick's single block and standalone JSON comparisons give descriptive results.
- Sensitivity runs A/A, 2%, 5%, 10%, and 20% changes in production tile/detile work, plus strong controls in both directions. Small effects can be inconclusive on a noisy host. The release sensitivity test passed on macOS ARM64.

### Milestone 5 — Production CPU Workloads and PR Validation
1. **Portable production CPU coverage:** The layout workload now processes 4,096 / 16,384 / 50,000 real descriptors by profile. Decoration range and source selection and staging admission use the same Rust module as the Windows renderer. The bake test checks randomized inputs, range boundaries, deduplication, order, and the candidate cap. These microbenchmarks cover the policies in isolation from descriptor reads, synchronization, and uploads. Revision snapshots without the portable implementation report those workloads unsupported.
   The production unified-memory worker also shares its weighted migration planner and adaptive page-count controller with a portable benchmark. It verifies the complete selected page set, run ordering, coalescing, and budget boundaries without moving any GPU memory.
2. **Documentation and publication:** The suite README and project guidance document comparison confidence, coverage, offline mode, exit codes and GPU setup. Incremental commits and evidence are published on the existing PR #322.

#### CPU-only PR matrix

These are synthetic macOS ARM64 measurements. The two shader comparisons use Standard with four A/B/B/A blocks. The other comparisons use Quick, with one descriptive block. Artifacts remain under the local `local/benchmarks/handoff-pr-305` and `local/benchmarks/handoff-matrix` directories.

| PR | Baseline | Candidate | Activation | Coverage | Performance in affected path | Correctness evidence | Confidence and limits |
|---|---|---|---|---|---|---|---|
| #305 | `842767a8e4a5` | `44f5b82d2dff` | Verified, 4 eligible and 5 rejected | Partial, 3/4 code files | Guest-load fixture used 19.31% less CPU translation time. Directory loads 15 → 3 and guest raw loads 15 → 6. | Rejected fallback bytes unchanged. Changed DXIL structurally valid. | 95% CI −20.01% to −18.60%, approximate 80% MDE 1.10%. Shader-cache and GPU execution uncovered. |
| #302 | `842767a8e4a5` | `1fc613876a77` | Verified, 4 eligible and 5 rejected | Partial, 3/4 code files | −1.39% CPU translation time estimate. Uniform handles 1 → 3 and nonuniform handles 2 → 0. | Rejected fallback bytes unchanged. Changed DXIL structurally valid. | Inconclusive, 95% CI −3.06% to +0.31%, approximate 80% MDE 2.18%. Shader-cache and GPU execution uncovered. |
| #303 | `842767a8e4a5` | `21ab7edda315` | Flags supplied, activation unverified | Missing | Unmeasured | Changed path unexercised | Ranking and pull logic require coverage in those revisions. |
| #313 | `842767a8e4a5` | `542090ff99a2` | Flag supplied, activation unverified | Missing | Unmeasured | Unrelated texture fixtures matched | Layout and tile/detile do not drive the streaming queue or real present. |
| #310 | `842767a8e4a5` | `83cfa8a30916` | Flag supplied, activation unverified | Missing | Unmeasured | Unrelated texture fixtures matched | Neither historical snapshot exposes the portable bake policy. |
| #248 | `8585cd42a6f1` | `a7a2884ff54f` | Unverified | Missing | Unmeasured | Unrelated texture fixtures matched | Historical exact fetch and offline replay passed. GPU-written texture readiness and host paths were unexercised. |
| #304 | `842767a8e4a5` | `3c3c20ed485e` | Flag supplied, activation unverified | Missing | Unmeasured | Unrelated CPU memory fixtures matched | The draw span index was unexercised. |
| #308 | `842767a8e4a5` | `2e0d1d76657b` | Flag supplied, activation unverified | Missing | Unmeasured | Unrelated CPU sync fixture matched | Closed-list refresh behavior requires a host submission fixture. |

### Linux, Bazzite and software GPU integration

- The Windows `host::rtbench` test now emits eight D3D12 dispatch timestamp series, verifies eight output lanes per dispatch against a CPU reference, identifies the active DXGI device, and embeds its source revision. `build-gpu.sh` builds it before measurement. The suite validates the result stream and records the backend, adapter, shape, and digest; launches are bounded and `--require-gpu` fails if no timestamped workload completed.
- The Linux wrapper supports Wine/Proton with the configured ICD and a caller-selected prefix. Lavapipe and native WARP use a separate smaller shape and are excluded from hardware comparisons. The hardware node probe remains a correctness check, with startup wall time stored as diagnostics.
- Automated macOS ARM64 validation exercised the parser, incomplete/stale/mismatched report rejection, CPU smoke, and correctness cases. Windows cross-check was blocked by the missing MSVC headers and assembler. Actual Windows/WARP and Linux/Bazzite hardware/Lavapipe probe execution was **NOT RUN**.
- Remaining coverage work includes measuring live RADV migration and aliasing, general translated-shader execution, texture upload, GPU barriers, and policies confined to historical PR branches such as residency ranking, queue scheduling, by-address indexing, and closed-list summaries. The suite returns explicit unsupported or missing coverage for these paths.

---

## 4. Exact Commands to Resume & Test

### Reliability pass

- Historical residency snapshots now compile the revision's own `Move`, `RUN`, `runs`, and `next_budget` items. The extraction adjusts visibility and adds fixture-only traits to `Move`. It keeps both algorithm bodies byte-for-byte. The existing capped workload and a new all-candidates-fit workload validate the selected pages and bounded runs independently.
- #221 compared `e2ba62e95573` to `0b3d41517d7e` with four Quick A/B/B/A blocks on macOS ARM64. Both planner digests matched. The all-fit estimate was −6.28% (95% CI −36.49% to +38.30%). The capped estimate was +13.38% (95% CI −18.10% to +56.97%). Both are inconclusive. The comparison covers sort/coalescing; live candidate construction remains uncovered. Artifacts are in `local/benchmarks/reliability-pr-221`.
- Synthetic frame v2 records fixture hashes, explicit operation counts, and the active stage plan. It distinguishes worker fallback from production XTaskQueue/fences and rejects a different workload before showing aggregate timing or FPS-equivalent metrics. Ordered BLAKE3 hashes cover subsystem results and all 32 DXIL digest bytes. Untimed DXIL inspection checks the same bytes observed during measurement and must succeed. Cargo check, seven correctness tests and CPU smoke passed.
- Coverage now distinguishes matched execution of specifically changed functions, inferred mapping, and absence of evidence. A reported function requires a correct matching workload on both sides. Unmapped changes prevent full verification. The strict gate rejects all unverified runtime changes and permits documentation-only PRs. DXIL activation requires matching rejected cases and the expected instruction signature for the specific optimization. Regression tests cover candidate-only evidence, unmatched functions, documentation-only changes, and unrelated DXIL changes.
- Added exact historical extraction for #310's decoration range and candidate collector. The pinned `842767a8e4a5` → `83cfa8a30916` run verified the changed collector on both sides, identical ordered candidates, and the candidate's overflow status. Four Quick blocks gave an inconclusive +7.52% collector-time estimate. Host binding discovery, memory reads and preparation remain uncovered. Artifacts are in `local/benchmarks/reliability-pr-310`.
- Run reports and the JSON `capabilities` command now publish separate fingerprints for shared protocol, workloads, methodology, adapter, production revision, toolchain, target, and dependencies. Different adapters can compare when the shared contract and outputs agree. Cargo check, compatibility/roundtrip tests, and CPU smoke passed.
- PR mode selects suites from changed runtime paths and reports documentation-only changes without benchmark builds. CPU comparisons reuse archived snapshots keyed by full revision and harness source content, with separate Cargo artifacts per snapshot and feature set. Explicit suite selection still takes precedence.
- Comparisons support `--time-limit` for builds and execution and keep each completed raw run under `checkpoints/`, even if a later round fails. Incomplete blocks produce no comparison. Tests exercise deadline termination and checkpoint recovery after a failed subprocess.
- #248's historical workload runs the real GPU-written tracker and the candidate's staging precheck. Its Quick fixture rejected 2,048 of 4,096 redundant refreshes while respecting recorded-only writes, partial coverage and array bounds. This is a validated count of avoided requests. Host submission, detiling, and GPU times remain outside the workload.
- #303's portable ranking fixture verified the candidate's weight calculation and migration planner, including 3,060 changed weights and 1,024 unchanged fallback cases. Both independent plan checks passed. The new comparer correctly labels different selections as unverified runtime parity. The live replay is in `local/benchmarks/reliability-policy-recheck/303-live`. Production access tracking and alias handling still need a separate workload.
- #304's portable descriptor workload compiles the original full fold and the candidate's span index with the same production address hasher. It verifies incremental additions, rewrites and removals against a full independent reference up to 50,000 slots. Snapshot glue substitutes only CPU-side token identities for COM shadow objects. The 4,096-slot replay verified identical spans with the index active and 111 edits per pass. The one-block slowdown was descriptive. Artifacts are in `local/benchmarks/reliability-matrix/304`.
- #313's queue fixture compiles the original scan/order and the candidate's cursor and budget functions. It verifies selection eligibility, duplicate rejection, pressure thresholds, and that exhausted passes inspect zero slots. The fixture injects prior budget spend; real present intervals, upload costs and end-to-end starvation remain unverified.
- #313's pinned Quick replay inspected 13,998 slots on the candidate and 28,672 on the baseline across seven measured passes, with three exhausted candidate passes. Coverage was partial. Individual exhausted passes fell below the timer's precision, so the workload now totals four pressure scenarios per sample. A short cache retry exposed a Cargo rebuild triggered by missing optional source paths; Cargo now watches their containing directory. The batched historical replay and a post-fix warm-cache gate are still pending.
- Upstream Benchmark Smoke run [47150356188](https://github.com/lobomfz/VIctory-xmem/actions/runs/47150356188) returned `action_required` with zero jobs. The fork [completed a push run](https://github.com/tommiehansen/VIctory-xmem/actions/runs/47152062394) successfully. This points to an upstream pre-execution approval requirement. Repository approval settings were left in place.

#### Resume from here

- The offline rerun is recorded in `local/benchmarks/reliability-matrix/`. Use the corrected #303 replay in `local/benchmarks/reliability-policy-recheck/303-live/`. The initial matrix launcher predates the policy-oracle classification, so it reported exit 2 despite both reference checks passing. The newer runner reports intentional ranking differences as unverified runtime parity.
- The final #313 probe and strict/cache replay use `local/benchmarks/reliability-policy-recheck/313*`. Compare `slots_inspected`, `spent_budget_passes` and the per-file proof. A successful strict rejection should return 5 with both snapshot cache hits.
- Remaining production fixtures: #308 needs the closed-list prepare/cache/invalidate lifecycle and timed reuse on real submission shapes. #312 needs its original write-watch range path and platform reference. #220 needs the deferred refresh sequence across same-copy aliases and resets. Fork PR #3 needs its pinned adaptive VRAM controller and pressure trace. The portable fixtures above do not drive the real residency tick, texture upload, bake binding discovery, or game present.
- Advanced GPU revision automation and new GPU workloads remain open. No Windows, Bazzite, Lavapipe or WARP execution was available on the current Mac. Retain the optional GPU protocol tests and schedule actual backend validation on the supported runners.
- Resolved the upstream `rtbench.rs` conflict by keeping upstream's expanded diagnostic unchanged and moving the revision-bound Benchmark Suite probe to `host::benchmark_rtbench`. The bridge selects that exact test and retains software/hardware isolation. Upstream main was merged into the benchmark branch only.
- Merged upstream's newer bake-source implementation (#310) without modifying its draw code. The benchmark build now prefers the exact bake functions extracted from the tested revision's `draw.rs`, even when the separate portable staging admission module is present. Older snapshots with only the portable bake implementation retain their existing adapter. Post-merge compilation and benchmark validation are pending.
- Merged newer upstream residency changes: the portable migration planner now retains upstream's zero-budget early return and skips priority sorting when all candidates fit. The residency worker keeps upstream's direct pool indexing, migration cadence and regression test. The shader translator version and other upstream changes are preserved. Fresh CI and runtime validation are pending.
- Current upstream also uses a newer queue index. The historical queue fixture reports that shape unsupported until it has a provider for the index and its counters. Pinned #313 snapshots continue to use their original queue algorithms.
- Post-merge Cargo check, Clippy and 28 targeted tests passed. The staged policy scan relative to the old first parent flagged two unchanged upstream files. The policy was also run on the net PR changes relative to the merged upstream parent.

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

## 5. Antigravity Pass 2B continuation

- Recovered at Benchmark Suite commit `030d1a8`. Completed Antigravity artifacts for #351, #352 and #356 are in the main checkout's ignored `local/benchmarks/pass2b-*` directories. No active benchmark process was found. The uncommitted #308 fixture edit in `src/suites/front_plan_bench.rs` and both main-checkout stashes were preserved.
- #351 finalized at `c15e194d41a2e72ead5188e59c8fa57476a62c35`. The matched-switch replay against `45591b0f6daf6f5d2a738307d72713428c958633` measured 5.451 → 4.211 ms, a paired −24.31% (95% CI −29.38% to −18.87%). The extended fixture's directory and guest raw loads each fell 12 → 3, with both rejected DXIL digests unchanged. GPU semantic parity is unverified. Results and the reproduction command are published in upstream #351. The artifacts are in this worktree under `local/benchmarks/pass2b-351-matched`.

- [#352](https://github.com/lobomfz/VIctory-xmem/pull/352), `45591b0` → `b188fd0`, both uniform and clustered guest loads enabled. The matched four-block CPU run measured 4.403 → 3.994 ms (−9.12%, 95% CI −10.30% to −7.93%; MDE 1.66%). The shifted/wide SMEM fixture emitted 7 → 3 directory loads and 249 → 159 DXIL instructions. Two rejected cases kept their digest. Independent review found no actionable correctness issue. GPU equivalence and frame-time impact remain unverified. Report: `local/benchmarks/pass2b-352-matched/results.json`.

- [#356](https://github.com/lobomfz/VIctory-xmem/pull/356), `45591b0` → `52eba55`, fixed versus opt-in adaptive policy. The 8,192-sample controller trace measured 0.002084 → 0.033458 ms (+0.031374 ms per trace, +1530.62% paired; 95% CI +1418.72% to +1650.76%). Migration planning timing was inconclusive and real page migration was unsupported. The PR now separates controller cost from synthetic policy outcomes. Follow-up `8204449` resets stale state on physical telemetry dropout. Five pure-Rust tests passed. Windows Cargo check for the follow-up was blocked by the local native toolchain. Original timings remain valid for the unchanged pure controller. Report: `local/benchmarks/pass2b-356/results.json` in the main checkout.

- [#308](https://github.com/lobomfz/VIctory-xmem/pull/308), production commit `6959e16`, restores upstream's per-list empty-span filter in the wide path and preserves the inline fold in narrow cached submissions. Four portable production tests passed, including 256 differential streams for both modes. Windows Cargo check hit the existing local SDK blocker. Repaired the inherited uncommitted fixture so recording is timed, a wide miss rebuilds correctly, and the benchmark passes refresh length to production. Standard 16 × 512 same-head cache-toggle comparison: 100.416 → 31.250 µs per recording plus four submissions (−69.00%, 95% CI −69.15% to −68.85%). List scans fell from 64 to 18 per scenario and output digests matched. Real submission scheduling and GPU work are excluded. Report: `local/benchmarks/pass2b-308-wide-cache-toggle/results.json`.

- [#303](https://github.com/lobomfz/VIctory-xmem/pull/303), same production revision `719a6e1`, ranking off versus on. Fixed the inherited benchmark's swapped/kept contract and false attribution to shadow outcome tracking. Its independent sort oracle verifies the actual selected page sets. CPU timing was 10.875 → 18.646 µs per 8,192 candidates (+67.14%, 95% CI +53.37% to +82.16%, baseline drift −16.2%). Both selected the same 2,048 pages despite changes to 5,462 weights. Seven portable production tests and benchmark Cargo check passed. The PR links the distinct earlier histogram speedup and the RX 6700 XT results. Lucalocastro's `c20157c` is already integrated. Title-cap eviction remains a separate experiment. Report: `local/benchmarks/pass2b-303-ranking-verified/results.json`.

- [#313](https://github.com/lobomfz/VIctory-xmem/pull/313), production commit `17af52e`, gives recent writes a bounded turn on alternating admitted background frames. It maintains exact maximum overdue age from effective readiness and labels oldest-write age as a bounded sample. Nine portable policy tests passed. Windows Cargo check hit the existing SDK blocker. Fixed the historical adapter's generated module path and validated against upstream `45591b0` with its existing #295 indexed scan. The mixed four-scenario, 16,384-slot planning fixture measured 1.791875 → 0.012584 ms (−99.31%, 95% CI −99.33% to −99.28%, baseline drift +7.6%). The candidate defers the spent-budget case, so these are queue-planning timings. Extra index updates, later uploads and hardware effects were excluded. Report: `local/benchmarks/pass2b-313-indexed-verified/results.json`.

- [#312](https://github.com/lobomfz/VIctory-xmem/pull/312), `c105943`, reused published Vec-to-sorted-table microbenchmarks (151.6 → 72.2 ns single disjoint hold/drop; 3,038.4 → 668.2 ns scoped batch hold/drop). Raw timing driver and samples were unavailable. Four production range tests passed locally. The independent native Windows review at the same head verified scoped GetWriteWatch, 400,000 randomized hold operations and 100,000 run-builder cases, with the same five full-suite failures as main under the stated setup. No new correctness change was indicated. Wine timing and frame times remain unverified.

- [#217](https://github.com/lobomfz/VIctory-xmem/pull/217), `45591b0` → `8754a4b`. The two Standard mapping model runs selected `orig` and `cursor_match_reuse`; 22,080 → 11,520 tree lookups, with identical alias-state and rejection digests. The standalone C model and the earlier sanitizer harness are separately attributed in the PR. Git diff and patch parsing checks passed. Production Mesa build and real RADV execution remain unavailable. Reports: `local/benchmarks/pass2b-217-model-{base,candidate}/results.json`.

- [#222](https://github.com/lobomfz/VIctory-xmem/pull/222), `45591b0` → `d20f287`. The two Standard mapping model runs selected `orig_qsort` and `dirty_unsorted_skip`; 60 → 15 sorts, with identical merged intervals and rejection digests. The separate 10,000-round standalone C model is linked in the PR. A simulated merge with #217 found six nested hunk-header conflicts. Recalculated the combined offsets in a temporary patch, parsed it and verified both mapping models matched their independent digests. Either PR can land independently. Refresh the other's patch offsets after one lands. Real RADV remained unsupported. Reports: `local/benchmarks/pass2b-217-model-base/results.json`, `local/benchmarks/pass2b-222-model-candidate/results.json`, and `local/benchmarks/pass2b-217-222-combined-model/` (includes the local combined patch).

## 6. Native Windows review follow-up

[Kal0s-design’s Windows 11 / MSVC review](https://github.com/lobomfz/VIctory-xmem/pull/322#issuecomment-7392607705) found a private Windows adapter import, a Windows-only Clippy warning, missing native CI, assumed GPU capability, incomplete timeout cleanup and shell dependencies in the native build path.

- `eebe810`: local D3D12.X COM pointer alias. `03201e9`: Windows Clippy return cleanup. `ccd03bf`: native MSVC check, Clippy, tests and release CPU smoke in Actions.
- `d588cdb`: real native hardware/WARP device checks. CPU-only runs bypass the probe.
- `af7f67c`: suspended spawn into a Windows Job Object, with a native grandchild timeout test.
- `0d992f3`: PowerShell GPU builder and native capability report artifacts. README documents Cargo invocation, WARP and the allocator's 8 GiB virtual reservation.
- `4495c7b`: replaced the descriptor fixture's invalid resource pointers with supported null SRVs after the first native smoke run exposed an access violation.
- [Actions at `4495c7b`](https://github.com/tommiehansen/VIctory-xmem/actions/runs/47207892157) passed Linux and native Windows jobs. Windows check, Clippy, tests, release CPU smoke, capability probes and the PowerShell GPU builder all passed. The Windows timeout test terminated the grandchild. The CPU artifact contains 31 passing workloads, including native D3D12.X descriptors and XTaskQueue/fence sync, and 14 GPU workloads marked unsupported in CPU-only mode. The hosted runner verified WARP device creation and reported hardware mode unavailable. GPU workloads and gameplay timing were outside this run.
- The [PR follow-up to Kal0s-design](https://github.com/lobomfz/VIctory-xmem/pull/322#issuecomment-7393233796) links each fix and the native Windows commands.
- [Independent Windows 11 / MSVC rerun at `4495c7b`](https://github.com/lobomfz/VIctory-xmem/pull/322#issuecomment-7393446352) passed 31 CPU workloads twice with identical correctness digests and 14 GPU workloads marked unsupported in CPU-only mode. On one physical NVIDIA desktop GPU, all eight timestamped memory workloads passed both hardware runs. These are independent workload checks. The reviewer observed about 11% median run-to-run timing deviation in the quick CPU profile and recommends it for smoke testing.
- The same review reproduced MSVC `LNK1181` when `--repo-root .` introduced a verbatim path during canonicalization. The Windows CLI now resolves explicit paths without adding that prefix and still checks that the path exists. Unix keeps canonicalization. The native job runs a one-block `--repo-root . compare HEAD HEAD` smoke comparison, and the missing GPU probe message names the PowerShell builder.
- The [first native comparison run](https://github.com/tommiehansen/VIctory-xmem/actions/runs/47212361964) progressed to BLAKE3 assembly and hit MASM `A1009` on a long object-file path. Windows now uses a compact digest of the harness and revision as the snapshot key to shorten both source and Cargo output paths.
- At `e3c74d3`, [fork Windows CI](https://github.com/tommiehansen/VIctory-xmem/actions/runs/47214845550) passed in 19m58s (under the 20-minute timeout) while upstream hit the 20-minute cancellation 25s before finishing step 11. Commit `0669618` raised `windows-cpu-smoke` `timeout-minutes` to `40` and passed [upstream PR #322 Actions run 47220897854](https://github.com/lobomfz/VIctory-xmem/actions/runs/47220897854) (`CPU Benchmark Smoke & Policy` in 3m30s; `Windows Native Benchmark Smoke` in 19m16s including `--repo-root . compare HEAD HEAD` and `build-gpu.ps1`). Follow-up on top of `0669618` removes the redundant Windows `cargo check` before `cargo clippy --all-targets`, replaces fixed-sleep child synchronization in Unix/Windows timeout tests with atomic PID readiness files, and aligns `README.md` (`sync` clean-bitmap rows, `radv_um_alias` name, and `--quick` smoke-only variance note).

## 7. Phase 7 performance iterations

- [#381](https://github.com/lobomfz/VIctory-xmem/pull/381), `45591b0` → `19f71f9`, removes per-set-bit enumeration from the clean guard fast path. The masked word scan keeps sequentially consistent loads, the existing lock and the separate neighboring-writer check. Production source differential boundary tests passed for both variants. On Apple M5, 64 clean range predicates measured 64.833 → 3.000 µs per sample (−94.89% paired, 95% CI −96.44% to −92.66%). The mixed case measured 64.251 → 2.375 µs (−95.94%, 95% CI −97.45% to −93.53%). Digests matched. The latest upstream `1152b9c` still has the benchmarked baseline `watch.rs`, and GitHub reports the PR mergeable. Timings exclude kernel and lock contention. Report: `local/benchmarks/phase7-watch-clean-bitmap/results.json`.

## 8. Post-handoff fairness & lifecycle continuation

- Commit `2ef6806` passed [upstream PR #322 Actions run 47228505885](https://github.com/lobomfz/VIctory-xmem/actions/runs/47228505885) (`CPU Benchmark Smoke & Policy` in 3m38s; `Windows Native Benchmark Smoke` in 19m19s).
- Added `textures/stream_queue_lifecycle` in `src/suites/texture_queue.rs` (wired through `src/suites/textures.rs`, `src/compare.rs`, `src/pr.rs`, `tests/smoke.rs`, and `historical_queue_fixture.rs`) to exercise multi-frame `ReadyIndex::update` mutations, `sample_due`, `next_recent`, `next_due`, a 3-frame skipped background pass (`skipped_pass_fresh_delay`), and a 10-slot fresh arrival burst under continuous 4/frame inflows (`fresh_burst_within_2_frames`).
- Verified PR #313 (`dd1d75f` + `a68af21`, Windows `victory-gpu` check clean, 13/13 debug and release `stream_policy.rs` tests including the 200-seed oracle):
  - vs `origin/main` (`45591b0`, report `local/benchmarks/pr313-vs-main-v3/results.json`): `textures/stream_queue_lifecycle` measured 5.183 → 0.863 ms (−83.35%, 95% CI −83.64% to −83.07%; `slots_inspected` 1,675,620 → 5,940); `textures/stream_queue_policy` measured 1.803 → 0.015 ms (−99.18%, 95% CI −99.21% to −99.14%; `slots_inspected` 495,906 → 3,733).
  - vs prior PR head `17af52e` (report `local/benchmarks/pr313-vs-17af52e-v3/results.json`): `textures/stream_queue_lifecycle` measured 0.875 → 0.870 ms (−0.41%, Inconclusive), eliminating the 3-frame skipped-pass delay (`skipped_pass_fresh_delay` 32 → 0), raising burst admission (`fresh_burst_within_2_frames` 0 → 7), and reducing `slots_inspected` 9,240 → 5,940 (−35.7%). On static `textures/stream_queue_policy`, 1:1 per-pick interleaving added ~2 µs (0.013 → 0.015 ms, +19.78%; `slots_inspected` 2,201 → 3,733) relative to `17af52e`'s 1/frame scout while staying −99.18% below `origin/main`.
- [#399](https://github.com/lobomfz/VIctory-xmem/pull/399), `1152b9c` → `454f72e`, eliminates per-instruction `Key` clones, SipHash lookups, and per-block trail/vector allocations in `victory_shader::emit::bitcode::opt::merge` via zero-clone open-addressed `ExprTable<TRACK_USED>`, a flat `Facts::bits` table with `bits_active` fast path, `FxMap` (`Facts::compares`, `joins`), flat LIFO trail stacks, in-place `Block::body` compaction, and reused `MergeScratch` buffers across fixed-point rounds. `cargo test --offline -p victory-shader --lib` passed 295/295 (including `expr_table_handles_collisions_lifo_removal_and_fast_clear`), `rustfmt --edition 2024 --check` passed, and Windows `x86_64-pc-windows-msvc` `--lib --tests --examples` cross-check passed. Paired A/B/B/A (`1152b9c` vs `454f72e`, `--profile standard --blocks 4 --suite shaders`, Apple M5 CPU) measured `shaders/guest_load_clusters` 6.894 → 4.968 ms (−27.91%, 95% CI −28.25% to −27.56%), `shaders/guest_load_clusters_extended` 5.104 → 3.620 ms (−29.09%, 95% CI −29.83% to −28.34%), `shaders/uniform_smem_and_wide_loads` 4.119 → 3.093 ms (−24.88%, 95% CI −25.01% to −24.75%), `shaders/translate_corpus` 2.603 → 1.961 ms (−24.50%, 95% CI −26.46% to −22.49%), `shaders/uniform_guest_loads` 1.438 → 1.126 ms (−21.50%, 95% CI −22.24% to −20.74%), and `shaders/node_probe_emit` 1.081 → 0.944 ms (−12.62%, 95% CI −13.07% to −12.16%), all with `identical` DXIL digests (`structurise_guard_runs` 9.566 → 9.409 ms, −1.66%, Inconclusive; `gpu_execute` unsupported in CPU-only mode). Report: `local/benchmarks/phase7-bitcode-opt/results.json`.
- [#402](https://github.com/lobomfz/VIctory-xmem/pull/402), `1152b9c` → `b988f16` (follow-up from `@Kal0s-design`'s differential review on `80a1d6c`), eliminates duplicate `compute_idoms` work, hash lookups (`DefLoc` dense array), SipHash sets (`Set<T>` + `wide_flags`/`helped_flags`), consecutive `EXEC` re-lookups (while restoring `inst.read(Reg::S(EXEC)).is_some()` for wave64 partial `exec_lo` reads and fresh `Lanes::new(program)` BDD state after WQM discovery), and per-call BDD `HashMap` scratch allocations (`BddWork` + `given_if_not_implied`) in `victory_shader::structure` while keeping byte-for-byte `identical` BDD tables, `Bool` IDs, structured output, and DXIL. `cargo test --offline -p victory-shader` passed 299/299 (with 2 Windows-only ignored; adds `bdd_work_reuse_and_given_if_not_implied_match_reference`, `wave64_partial_exec_read_after_non_true_mask_tracks_active`, `wave32_and_full_wave64_exec_reads_track_masks_and_guards`, `kept_wqm_with_empty_helped_uses_fresh_bdd_state`, `kept_wqm_with_nonempty_helped_marks_whole_and_helped`), and canonical dump comparison against `1152b9c` showed zero differences. Paired A/B/B/A (`1152b9c` vs `b988f16`, `--profile standard --blocks 4 --suite shaders,descriptors`, Apple M5 CPU) measured `descriptors/shader_resource_tracking` 1.137 → 1.079 ms (−5.19%, 95% CI −6.42% to −3.95%) and `shaders/structurise_guard_runs` 9.496 → 9.223 ms (−3.06%, 95% CI −5.04% to −1.05%), with zero regressions and `identical` digests across all 9 comparable workloads (`d3d12x_heap_and_copy` and `gpu_execute` unsupported in CPU-only mode). Report: `local/benchmarks/pr402-fix-standard/results.json`.
- [#404](https://github.com/lobomfz/VIctory-xmem/pull/404), `45591b0` → `3b07683` (follow-up from `@Kal0s-design`'s review on `3f52e6b`), eliminates per-instruction read/write/seen `Vec` allocations via reused scratch buffers and O(1) `RegSet` dedup (`effects_into`), replaces `next_offsets` and `binary_search` in `ir::build` with a monotonic block cursor and `peekable` iteration, adds unreachable-block pruning (`prune_unreachable` via `reverse_postorder`) before `split_irreducible` and `rename` (intentionally removing dead unreachable blocks containing stale SSA values after CFG rewrites while keeping the no-phi fast exit safe), restricts the `unspill` fast exit when unspill diagnostics are disabled, and replaces SipHash `HashMap`/`HashSet` tables in `without_skips` / `copy_through_phis` with flat `Value`-indexed `Vec` tables. `cargo test --offline -p victory-shader` passed 299/299 (with 2 Windows-only ignored; adds 4 unreachable-block/CFG-rewrite regression tests covering `without_skips`, `without_early_outs`, `thread_edges`, and stale SSA values). Paired A/B/B/A (`45591b0` vs `3b07683`, `--profile standard --blocks 4 --suite shaders,descriptors`, Apple M5 CPU) measured `shaders/structurise_guard_runs` 9.659 → 6.073 ms (−37.36%, 95% CI −38.78% to −35.91%), `descriptors/shader_resource_tracking` 1.128 → 0.790 ms (−29.76%, 95% CI −30.68% to −28.82%), and `shaders/uniform_smem_and_wide_loads` 4.180 → 4.075 ms (−2.81%, 95% CI −3.55% to −2.06%), with zero regressions and `identical` digests across all 9 comparable workloads (`gpu_execute` and `d3d12x_heap_and_copy` unsupported in CPU-only mode). Report: `local/benchmarks/pr404-fix-standard/results.json`.
- [#313](https://github.com/lobomfz/VIctory-xmem/pull/313) review follow-up (`a68af21` → `500acac`, addressing `@Kal0s-design`'s report): `ReadyIndex::next_recent` now bounds probes by `max_probe` (`STREAM_STEP_MAX - 1`, capped by `RECENT_PROBE_MAX = 8`) instead of deducting rejected probes from `remaining` (`due_selection` budget), while still charging all `recent_visits` against `STREAM_STEP_MAX` per lock acquisition and 1 unit against `remaining` on an accepted recent pick. Fixed 3 `manual_is_multiple_of` Clippy warnings in the randomized test and added `rejected_recent_probes_do_not_exhaust_due_selection_budget` plus `light_workload_leaves_no_eligible_due_slots_behind_across_frames`. Verified `stream_policy.rs` 15/15 passing in debug (`0.26s`) and release (`0.03s`), Windows `victory-gpu --all-targets` `cargo clippy` clean in modified code, `pr313-vs-main-v4` (`45591b0` switch off vs `500acac` switch on: `textures/stream_queue_lifecycle` 5.141 → 0.865 ms / −83.21%, `textures/stream_queue_policy` 1.805 → 0.015 ms / −99.18%, `slots_inspected` 495,906 → 2,028), and `pr313-vs-a68af21-v4` (`a68af21` vs `500acac`, both switch on: `textures/stream_queue_lifecycle` 0.870 → 0.859 ms / −0.77%, `textures/stream_queue_policy` 0.015 → 0.015 ms / −0.53%, `identical`, `skipped_pass_fresh_delay` = 0, `fresh_burst_within_2_frames` = 7, `slots_inspected` 3,733 → 2,028). Reports: `local/benchmarks/pr313-vs-main-v4/results.json` and `local/benchmarks/pr313-vs-a68af21-v4/results.json`.
- [#408](https://github.com/lobomfz/VIctory-xmem/pull/408), `1152b9c` → `7383d45`, adds opt-in resource-scoped texture barrier forwarding behind the texture-barrier feature switch (`waits.rs`, `resource.rs`, `host.rs`, `list.rs`, `list/thin.rs`): preserves non-noop `D3D12_TEXTURE_BARRIER` identity (`Plan` / `TextureWait`, 32 bytes) across direct and thin command recording, resolves guest textures/aliases/depth colour twins to legacy-compatible `D3D12_RESOURCE_BARRIER_TYPE_TRANSITION` / `_UAV` barriers while updating `HostList::states` via `barrier_move`, and keeps buffer and global barriers on global sync. Standalone `waits.rs` tests pass 4/4 in debug and release (`Plan::of(1000 texture groups)` measured 7.416 µs in `-O`), `rustfmt --edition 2024 --check` clean on `waits.rs` and `list/thin.rs`, and Windows `x86_64-pc-windows-msvc` `victory-gpu --all-targets` passes cleanly both with `diagnostics` (Clippy zero new warnings in modified files) and without `diagnostics` (zero warnings), including compile-time Win32 ABI layout/enum assertions. Hardware GPU timing and debug-layer/VKD3D-Proton validation on RDNA 3/4 remain pending.




## #408 correctness follow-up and production-planner comparison

[PR #408](https://github.com/lobomfz/VIctory-xmem/pull/408) at `a56159f` supersedes the earlier permissive implementation noted above. It narrows only supported whole-texture dependency groups after successful host copy and tracked-state validation. Mixed dependencies, aliases, twins, unavailable copies, illegal or mismatched state, and malformed thin records fall back globally. Thin translation retains guest objects and checks that decoded references are present before using them. Six portable tests passed with one optional microbenchmark ignored. Targeted formatting and Windows-target Cargo check and diagnostics Clippy passed with the existing check-only allocator shim. The separate local shim lockfile edit stayed outside the commit.

Apple M5 CPU-only Standard, four paired A/B/B/A blocks, upstream `dc9b7b5` with the switch off versus `a56159f` with `VICTORY_TEXTURE_BARRIERS=1`. Production parser, scope preflight, host-state predicate and thin decoder were compiled from the compared revisions. The fixture supplies synthetic resource availability and tracked states. It predicted 16 → 13 global barriers per 16 calls (3 narrowed, 18.75%), with two resource transitions and two resource UAV barriers on the candidate. Direct and thin plans matched on global masks and scoped counts. Rejected calls retained the original global masks. Median CPU planning was 4.980 → 37.959 µs per 1,024 calls (+676.38% paired, 95% CI +505.69% to +895.19%, baseline drift −9.3%). These costs exclude live host lookup, native state locks and GPU execution. Report: `local/benchmarks/pr408-barrier-planning/results.json`.

Runtime work remains to measure global and resource barrier frequency with RT on and verify guest/host synchronization and image parity under the Windows D3D12 debug layer and Linux/vkd3d-proton on RDNA 3/4. The CPU fixture cannot establish an in-game narrowing rate or an FPS gain.

## #429 batched hardware RT invalidation

[PR #429](https://github.com/lobomfz/VIctory-xmem/pull/429), commit `7de401d`, adds opt-in RT invalidation batching on top of #342. The new `raytracing/rt_freed_invalidation` workload compiles the production collector and hash-table eviction loop from each revision. Older revisions without the module report Unsupported. Each sample checks the surviving entries against an independent range-union fixture.

Standard CPU-only on Apple M5, four A/B/B/A blocks, switch off versus on at the same `7de401d` revision. Each batch exercises 64 mapped-page notices over four tables of 12,288 entries apiece. Median invalidation time was 2.052 → 0.228 ms per batch (−89.31% paired, 95% CI −90.03% to −88.54%, baseline drift −6.8%). Registry traversals were 256 → 4, with identical correctness digests. Native smoke passed on the harness branch. Windows MSVC-target Cargo check passed on #429 and on a separate local integration with #374 using the check-only allocator shim.

From the Benchmark Suite worktree, rerun with:

```sh
rev=7de401d15520a0094dcd2bd3fcd7d94e92624061
./tools/benchmark-suite/run compare "$rev" "$rev" --cpu-only --suite raytracing \
  --profile standard --blocks 4 --base-env VICTORY_HW_RT_FREED_GATHERED=0 \
  --cand-env VICTORY_HW_RT_FREED_GATHERED=1 --out local/benchmarks/rt-freed-gathered
```

The fixture times CPU collection and eviction. Real submission order, lock contention, resource retirement, rendering parity, and frame times still need hardware RT validation on Windows and Linux.

### #429 address index follow-up

The new `VICTORY_HW_RT_FREED_INDEX=1` switch is independent of batching and off by default. It preserves hash lookups and adds an ordered index for range eviction and build overlap lookups. Sparse removals only visit matching keys. The dense fallback bounds tree probes, sweeps the hash table, and trims the index. New and removed keys maintain the index under the tables' existing locks.

Standard CPU-only on Apple M5, four A/B/B/A blocks at `76ebe49`. Batching was enabled on both sides. Timings are fixture medians, with paired percent changes. All correctness digests matched.

| Case per sample | Index off | Index on | Paired change |
| --- | ---: | ---: | ---: |
| Sparse frees, 192 keys out of 12,288 | 81.833 µs | 7.167 µs | −91.21% |
| 32 build-overlap queries without hits | 302.000 µs | 0.542 µs | −99.78% |
| Dense free, first half of the keys | 63.208 µs | 77.333 µs | +22.23% |
| Dense free, middle half of the keys | 64.938 µs | 144.792 µs | +123.57% |
| 256 lookup-and-replace pairs plus 192 new keys | 7.125 µs | 14.042 µs | +95.33% |

Five portable tests passed, including 4,000 deterministic mixed mutations and dense-to-sparse transitions. Windows-target all-target checks compile the RT integration and test targets using the existing check-only allocator shim. The synthetic fixture uses game-independent keys. The break-even point depends on the in-game balance of sparse frees, dense frees, overlap queries and new keys. Native hardware RT correctness, frame times and memory overhead remain to be measured.

Reuse the preceding compare command with revision `76ebe4980e047fdfef8ae9dd047529d816c5ad34`, `VICTORY_HW_RT_FREED_GATHERED=1` on both sides, `--base-env VICTORY_HW_RT_FREED_INDEX=0`, `--cand-env VICTORY_HW_RT_FREED_INDEX=1`, and output `local/benchmarks/rt-freed-index`. Fetch PR #429's head first if the revision is absent locally.

### #429 review follow-up

[Kal0s-design's review](https://github.com/lobomfz/VIctory-xmem/pull/429#issuecomment-7399091729) identified the always-acquired free-queue mutex and the merged interval used in TLAS logs. The new gate uses one atomic word for registered RT operations and the pending bit. The empty path avoids the queue mutex. A waiter observing the bit still waits for the queue flush. TLAS diagnostics use the first original notice covering the address. The index now stores ordered keys in 1 MiB address blocks and can trim fully covered blocks without individual tree deletions. The local #374 integration keeps `reuse_step` as a flush boundary.

Standard CPU-only on Apple M5, four A/B/B/A blocks, `76ebe49` versus `f7da811` with both switches enabled. All ten CPU workloads passed with identical correctness digests. The two GPU workloads were unsupported in CPU-only mode.

| Case per sample | Previous | Updated | Paired change |
| --- | ---: | ---: | ---: |
| Empty queue, 8,192 operations | 57.500 µs | 27.125 µs | −52.35% |
| Empty queue, two threads, 16,384 operations | 219.813 µs | 208.500 µs | −5.51% |
| Pending queue, 1,024 groups of four adjacent notices | 35.250 µs | 24.167 µs | −31.78% |
| Four-table batch of 64 free notices | 230.230 µs | 219.333 µs | −6.30% |
| Sparse frees | 6.771 µs | 4.313 µs | −40.09% |
| Dense free covering the first half | 70.104 µs | 68.167 µs | −2.20%, inconclusive |
| Dense free covering the middle half | 133.396 µs | 69.584 µs | −47.17% |
| Empty build-overlap queries | 0.667 µs | 0.500 µs | −25.90% |
| Clustered lookup/replace and insert | 12.750 µs | 9.583 µs | −24.96% |
| Scattered lookup/replace and insert | 15.063 µs | 15.625 µs | +4.05% |

Eight portable tests passed, including concurrent flush visibility, original diagnostic notices and composite keys across address-block edges. Benchmark Suite CPU smoke and Windows-target all-target checks on #429 and the separate #374 integration passed. GPU execution, native linking and gameplay frame times remain unverified.

```sh
./tools/benchmark-suite/run compare 76ebe49 f7da811 --cpu-only --suite raytracing \
  --profile standard --blocks 4 --base-env VICTORY_HW_RT_FREED_GATHERED=1 \
  --cand-env VICTORY_HW_RT_FREED_GATHERED=1 --base-env VICTORY_HW_RT_FREED_INDEX=1 \
  --cand-env VICTORY_HW_RT_FREED_INDEX=1 --out local/benchmarks/rt-freed-review-final
```

A second Standard comparison used `f7da811` on both sides, kept batching on and toggled only the index. All ten CPU workloads again passed with identical digests. Sparse eviction was 73.396 → 4.230 µs (−94.75%), and 32 empty overlap queries were 279.625 → 0.500 µs (−99.82%). The dense prefix was 56.334 → 67.646 µs (+15.70%), dense middle 58.021 → 69.250 µs (+16.87%), clustered churn 6.625 → 9.563 µs (+42.66%), and scattered churn 6.625 → 15.500 µs (+134.56%). Percentages use paired block estimates. The remaining tradeoff supports leaving the index off by default. Reuse the command with both revisions set to `f7da811`, baseline index set to `0` and output `local/benchmarks/rt-freed-review-index`.

### #429 dense invalidation redesign

`06443ea` replaces the secondary address index with partitioned ownership of each RT hash table. The first 256 MiB address band uses direct 1 MiB partitions. Other bands have exact address keys. Small ranges probe the covered bands, while wide ranges walk the populated overflow directory. Fully covered partitions drain without a membership test per entry. Affected partial partitions still use the original half-open predicate. Hash-only mode keeps one flat table.

The first partition prototype eliminated the previous dense overhead for localized frees. Its wide alias fixture still regressed by 9.95% (`c8fc107`) and 11.35% (`f2c841c`). Assigning distinct bands eliminated this regression. The final hashed band directory also reduced scattered churn relative to the intermediate ordered directory (`691c861`).

Apple M5 Standard CPU-only, four A/B/B/A blocks, `06443ea` on both sides, with batching on and the partitioning switch off or on. The dense refill cases time the eviction callback checksum, 192 reinsertions and 256 lookups. Pure eviction cases use trivial values and empty callbacks.

| Dense workload | Flat | Partitioned | Paired change |
| --- | ---: | ---: | ---: |
| Prefix | 56.980 µs | 0.417 µs | −99.29% |
| Middle | 58.250 µs | 0.416 µs | −99.32% |
| 16 disjoint ranges | 129.729 µs | 0.666 µs | −99.50% |
| Wide address range | 58.208 µs | 10.375 µs | −82.19% |
| Dense eviction and refill | 67.875 µs | 11.313 µs | −83.33% |
| Wide eviction and refill | 67.813 µs | 27.833 µs | −58.97% |

Sparse eviction was 73.167 → 6.083 µs (−92.05%). Clustered churn was 7.125 → 12.146 µs and scattered churn was 7.083 → 29.187 µs. The partitioned layout therefore remains off by default. All fourteen CPU workloads passed with identical digests. Ten portable tests and MSVC-target all-target checks on #429 and the separate #374 integration passed. No GPU execution or gameplay timings were available.

```sh
./tools/benchmark-suite/run compare 06443ea 06443ea --cpu-only --suite raytracing \
  --profile standard --blocks 4 --base-env VICTORY_HW_RT_FREED_GATHERED=1 \
  --cand-env VICTORY_HW_RT_FREED_GATHERED=1 --base-env VICTORY_HW_RT_FREED_INDEX=0 \
  --cand-env VICTORY_HW_RT_FREED_INDEX=1 --out local/benchmarks/rt-dense-final
```

The Full profile repeated four paired blocks with 16,384 entries per table. All fourteen CPU workloads again had identical digests. The six dense workloads improved by 56.68–99.07%. The local refill case was 92.167 → 16.791 µs (−81.77%), the wide refill case 92.167 → 39.917 µs (−56.68%), and the 16 disjoint ranges 181.042 → 56.292 µs (−68.88%). Run the same command with `--profile full` and output `local/benchmarks/rt-dense-final-full`.

### #429 default-on layout and regression checks

`bb184d8` (building on `4c8fe72`) enables batching and automatic partition selection by default when hardware RT is enabled. Both values accept `0` to restore the earlier paths independently. The address map classifies a bounded startup sample using distinct address-band identities (`LAYOUT_SAMPLE`) in its original flat table. Dispersed startup retains that table, including its hashing state. Clustered keys use a two-band direct partition window (32 × 16 MiB contiguous slots, non-wrapping at the top of the 64-bit address space). Dispersed overflow stays flat, and a still-small table can return to one flat map when initial clustering gives way to scattered growth. A bulk visitor traverses the actual storage tables in the registry and ledger scan paths.

The expanded RT CPU matrix covers initially scattered churn, a transition from clustered keys to widely scattered addresses (`PhasedChurn`), and complete registry traversal (`Iteration`), alongside sparse and dense frees. Standard CPU-only on Apple M5, four A/B/B/A paired blocks, `bb184d8` against itself (`base-env VICTORY_HW_RT_FREED_INDEX=0`, batching active on both sides). Zero CPU workloads classified as Regression, and all 16 comparable CPU workloads had identical digests:

| Workload | Flat | Default | Paired change (95% CI) |
| --- | ---: | ---: | --- |
| Scattered inserts and replacements | 6.458 µs | 6.396 µs | −8.39% (−29.48% to +19.01%, Inconclusive) |
| Growth that becomes dispersed | 6.354 µs | 6.292 µs | −0.18% (−3.03% to +2.75%, Inconclusive) |
| Complete registry iteration | 15.333 µs | 15.416 µs | +0.55% (+0.15% to +0.94%, No significant difference) |
| Clustered inserts and replacements | 6.458 µs | 6.000 µs | −8.25% (−12.35% to −3.96%, Improvement) |
| Dense eviction and refill | 66.458 µs | 10.208 µs | −84.18% (−85.58% to −82.65%, Improvement) |
| Wide eviction and refill | 66.250 µs | 28.250 µs | −57.37% (−58.06% to −56.67%, Improvement) |
| Sixteen disjoint dense ranges | 129.188 µs | 126.792 µs | −1.79% (−2.31% to −1.27%, Inconclusive) |

Reproduce with: `./tools/benchmark-suite/run compare bb184d8 bb184d8 --cpu-only --suite raytracing --profile standard --blocks 4 --base-env VICTORY_HW_RT_FREED_INDEX=0 --out local/benchmarks/rt-layout-direct-standard` (`local/benchmarks/rt-layout-direct-standard/results.json`).

On Full profile (16,384 entries per table, four A/B/B/A blocks, `local/benchmarks/rt-layout-direct-full/results.json`), all 16 comparable workloads matched digests: all six dense workloads improved by 16.43–95.74% (`dense_disjoint` `180.875 → 151.042 µs` / −16.43%, `dense_refill` `91.333 → 20.083 µs` / −78.00%, `dense` `84.583 → 3.666 µs` / −95.69%), `sparse` improved `91.062 → 14.666 µs` (−84.40%), `empty_overlap` improved `444.146 → 29.083 µs` (−93.46%), `iteration` improved `31.145 → 20.750 µs` (−33.35%), `phased_churn` (`5.167 → 5.166 µs`) and `scattered_churn` (`5.209 → 5.209 µs`) showed no significant difference, and `rt_freed_index_churn` (clustered inserts/replacements at 16,384 entries) was `5.209 → 7.667 µs` (+46.22%, CI `+44.70% to +47.75%`, ~2.46 µs per sample vs flat control). Earlier on `4c8fe72` (`local/benchmarks/rt-layout-full-control`), `rt_freed_index_churn` was `5.209 → 7.063 µs` (+35.71%) with `dense_disjoint` at −9.41% and `iteration` at −24.90%.

The before/after comparison used `06443ea` against `bb184d8` with both RT free variables unset, Standard CPU-only and four A/B/B/A blocks (`local/benchmarks/rt-layout-direct-before-after/results.json`). All 21 comparable CPU workloads across `raytracing` and `sync` matched digests, with zero Regression classifications in `raytracing`: `rt_freed_invalidation` improved `1.991 → 0.216 ms` (−89.05%, CI `−90.99% to −86.68%`), `rt_freed_index_churn` `7.333 → 6.000 µs` (−17.04%, CI `−22.37% to −11.34%`), `rt_freed_index_phased_churn` `7.187 → 6.292 µs` (−11.62%, CI `−14.36% to −8.80%`), `rt_freed_index_scattered_churn` `7.333 → 6.375 µs` (−12.25%, CI `−15.85% to −8.49%`), and `rt_freed_index_iteration` `15.292 → 15.417 µs` (+0.71%, No significant difference). Across unrelated `sync` checks, `write_watch_clean_ranges` (`−0.02%`) and `write_watch_mixed_ranges` (`−0.03%`) showed no significant difference, while `write_watch_asking_ranges` reported `12.750 → 13.000 µs` (+2.21%, CI `+1.75% to +2.68%`). Use `compare 06443ea bb184d8 --cpu-only --suite raytracing,sync --profile standard --blocks 4 --out local/benchmarks/rt-layout-direct-before-after`.

The upstream comparison used `main` at `0fd7614` against `bb184d8`, with default settings and the same paired schedule (`local/benchmarks/rt-layout-direct-upstream/results.json`). All five comparable `sync` workloads matched digests and classified `Inconclusive` (with chronological baseline drift of −10.0% to −22.9%, so timing equivalence is not claimed). Upstream `main` lacks #342's hardware RT implementation, so the RT workloads report `Unsupported` on that side. Use `compare 0fd7614 bb184d8 --cpu-only --suite raytracing,sync --profile standard --blocks 4 --out local/benchmarks/rt-layout-direct-upstream`.

Sixteen portable unit tests in `crates/victory-gpu/src/hwrt/freed.rs`, the full `victory-benchmark-suite` test suite (20 unit + 9 correctness + 1 sensitivity + 1 CPU smoke), and the Windows MSVC-target `victory-gpu` all-targets check on `bb184d8` (using the check-only `libmimalloc-sys` shim) passed. Native GPU execution and total in-game FPS are unmeasured.

### Hardware RT remap snapshot reuse (`perf/rt-remap-snapshots` on #429)

`f9dc2c3` and `c49b6c8` add immutable GPU-readable BLAS remap snapshot reuse (`crates/victory-gpu/src/hwrt/remap.rs`), kept **opt-in** (`VICTORY_HW_RT_REMAP_SNAPSHOTS=1`, off by default) pending live hardware validation. Instead of a mutable GPU table with patch compute dispatches and extra barriers (reference: `Androtim/MiniVI#427`), `TableCache` caches the active `Arc<Snapshot<TablePiece, BlasRefs>>` keyed by `Ledger::version` (bounded to `REMAP_SNAPSHOT_MAX_BYTES = 16 MiB` per retained snapshot) alongside `HwRtManager::tables` (`LeasePool::new()`, 256 MiB spare limit). Unchanged `Ledger::version` across remaps reuses the same GPU table buffer with zero `memcpy`, zero pool allocations/takes, zero GPU patch dispatches/barriers, and skips indirect-argument rewrites when the same `RemapRun` re-executes the same snapshot. Superseded snapshots and `BlasRefs` retire through `host::retire` (`BURY_LAG = 128`).

Hardening and optimizations in `c49b6c8` fix indirect-argument and upload-OOM lifetime races (`RemapRun::bind` waits on prior unretired submissions via `host::wait_submission` before writing args and handles same-submission duplicate command lists safely without deadlock, incomplete `unmade > 0` builds are not cached, upload OOM preserves prior `BlasRefs`/args without reporting stale success, safe slice upload callback eliminates raw pointers), borrow `&mem.kept` during `ledger.map.visit` cloning only retained entries, reserve `named` with `live.len()`, short-circuit unchanged snapshots in `tlas_step` via `Arc::ptr_eq`, and track single-owner GPU resource bytes via `RemapBuf` (`REMAP_DIAG[0..7]`). `#374` (named-remap instrumentation from #374) compatibility was checked locally against `e95cab7` on the Windows MSVC target (exit 0) without pulling `#374` into `#452`.

`src/suites/rt_remap_bench.rs` drives production `TableCache` and `RemapRun` across six workloads including sustained streaming past `BURY_LAG = 128`, checks a `BTreeMap` oracle over live, removed, and replaced BLAS keys plus delayed indirect-arg validation, and separates simulated GPU counters (`modeled_gpu_patch_dispatches = 0`, `modeled_gpu_extra_barriers = 0`) from production code.

Apple M5 CPU-only paired comparisons (`c49b6c8` with `VICTORY_HW_RT_REMAP_SNAPSHOTS=0` vs `=1`, four A/B/B/A blocks, `raytracing/rt_remap_*`):

| Workload | Standard (4,096 scale) | Standard paired (95% CI) | Full (8,192 / 16,384 scale) | Full paired (95% CI) | Copied bytes (Full, Off → On) | Upload allocs / reuses (Off → On) | Indirect arg writes (Full, Off → On) |
| --- | --- | --- | --- | --- | ---: | ---: | ---: |
| Unchanged (`rt_remap_unchanged`, 24 remaps) | 125.417 → 15.542 µs | −87.61% (−88.32% to −86.87%, Improvement) | 245.125 → 27.625 µs | −88.97% (−89.91% to −87.95%, Improvement) | 12,582,912 → 524,288 (−95.8%) | 24 / 0 → 1 / 0 | 24 → 4 |
| Overlapping (`rt_remap_overlapping_submissions`, 32 remaps) | 193.271 → 59.563 µs | −69.05% (−69.67% to −68.42%, Improvement) | 371.625 → 109.458 µs | −70.85% (−71.80% to −69.87%, Improvement) | 16,777,216 → 2,097,152 (−87.5%) | 32 / 0 → 4 / 0 | 32 → 32 |
| Sparse changes (`rt_remap_sparse_changes`, 24 remaps) | 179.688 → 93.542 µs | −47.41% (−50.23% to −44.42%, Improvement) | 337.312 → 166.396 µs | −51.06% (−52.58% to −49.50%, Improvement) | 12,582,912 → 3,145,728 (−75.0%) | 24 / 0 → 6 / 0 | 24 → 12 |
| Growth & shrinkage (`rt_remap_growth_shrinkage`, 24 remaps) | 171.375 → 106.104 µs | −38.13% (−38.69% to −37.57%, Improvement) | 331.125 → 207.875 µs | −37.24% (−38.11% to −36.36%, Improvement) | 10,223,616 → 3,407,872 (−66.7%) | 24 / 0 → 8 / 0 | 24 → 16 |
| Streaming invalidations (`rt_remap_streaming_invalidations`, 20 remaps) | 320.438 → 320.417 µs | −0.07% (−1.59% to +1.46%, No sig diff) | 560.542 → 562.354 µs | +0.31% (−0.82% to +1.46%, No sig diff) | 10,485,760 → 10,485,760 | 20 / 0 → 20 / 0 | 20 → 20 |
| Sustained streaming (`rt_remap_sustained_streaming`, 192 remaps) | 3,357.230 → 3,391.667 µs | +1.46% (−0.82% to +3.80%, Inconclusive) | 5,876.583 → 5,838.605 µs | −1.04% (−7.66% to +6.05%, Inconclusive) | 100,663,296 → 100,663,296 | 143 / 49 → 143 / 49 | 192 → 192 |

All 22 comparable RT workloads matched `blake3` lookup digests (`identical`) with zero `Regression` classifications (`bvh_build_and_traverse` and `gpu_hw_node_probe` report `Unsupported` on CPU-only). In Full sustained streaming (`192` remaps across the `BURY_LAG = 128` boundary), `live_bytes_peak` stayed `74,973,184` bytes on both paths while `retired_bytes_peak` rose `70,778,880 → 141,557,760` bytes because superseded immutable snapshots hold their buffer until `bury` and spare reuse occurs on subsequent allocations under the 256 MiB `LeasePool` cap. Cross-revision `run compare f9dc2c3 c49b6c8` is omitted because `c49b6c8` refactored internal `hwrt/remap.rs` method signatures (`BindOutcome`, two-phase `TableCache`); `c49b6c8` reproduces the earlier `f9dc2c3` (`local/benchmarks/rt-remap-standard`, `rt-remap-full`) gains on all workloads.

Reproduce with:
```sh
./tools/benchmark-suite/run compare c49b6c8 c49b6c8 --offline --cpu-only --suite raytracing --profile standard --blocks 4 --base-env VICTORY_HW_RT_REMAP_SNAPSHOTS=0 --cand-env VICTORY_HW_RT_REMAP_SNAPSHOTS=1 --out local/benchmarks/rt-remap-v2-standard
./tools/benchmark-suite/run compare c49b6c8 c49b6c8 --offline --cpu-only --suite raytracing --profile full --blocks 4 --base-env VICTORY_HW_RT_REMAP_SNAPSHOTS=0 --cand-env VICTORY_HW_RT_REMAP_SNAPSHOTS=1 --out local/benchmarks/rt-remap-v2-full
```

Six portable unit tests in `crates/victory-gpu/src/hwrt/remap.rs`, Windows MSVC `cargo clippy -p victory-gpu --all-targets`, local `#374` MSVC compile check against `e95cab7`, and `victory-benchmark-suite` unit/correctness/smoke tests passed. Actual vs. modeled caveats: `RemapBuf`/`TableCache`/`RemapRun` execution and `blake3` digests are measured from production Rust modules on CPU, whereas `SimPool`, `modeled_gpu_patch_dispatches`, `modeled_gpu_extra_barriers`, and delayed indirect-arg validation are modeled CPU proxies. Live Windows D3D12 / RADV GPU execution, real TLAS/BLAS trace hit correctness, `REMAP_DIAG[0..7]` residency under real titles, and end-to-end gameplay frame times require external hardware validation before enabling by default.
# Portable GPU handoff — core integration

- Applied the reviewed core stage over `53cc1a6`, preserving the existing remap benchmark accounting fix.
- `--base-commit` accepts a verified full strict ancestor of the PR head. Native HWRT files select the ray-tracing suite and portable module workloads report their execution limits.
- On Apple M5, `cargo check --locked -p victory-benchmark-suite` and 31 targeted unit, correctness and smoke tests passed. Windows MSVC cross-check passed with the local check-only allocator shim and portable BLAKE3.
- A CPU Quick run on upstream #469 resolved baseline `0fd7614` and head `0ddf76c`. The seven shader CPU workload digests matched, timing was inconclusive and GPU execution reported unsupported.
