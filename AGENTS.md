# AI Agent Instructions — VIctory-xmem

## Repository Rules (Non-Negotiable)

- **Asset policy (Rule #1):** Never commit game files, proprietary shaders, assets, binaries, captures, or large hex/base64 blobs (`cargo xtask policy --staged` must pass before any commit). Runtime outputs belong under git-ignored `local/`.
- **Switch sync:** Every `VICTORY_*` environment switch mentioned in any `.md` file must appear quoted in a non-`xtask` `.rs` file (`cargo xtask test` / `cargo test -p xtask -- switches`).
- **Keep production changes minimal and verified.**

## Mandatory Performance & Benchmarking Workflow

Agents working on performance, memory, shader translation, ray tracing, textures, descriptors, synchronization, or GPU runtime code **MUST use the synthetic benchmark suite in `tools/benchmark-suite/` automatically** — do not wait for the user to ask for benchmarks.

Follow these 7 steps on every performance change:

1. **Identify the relevant benchmark suite** before implementing changes (`./tools/benchmark-suite/run --list` — `shaders`, `memory`, `residency`, `textures`, `raytracing`, `sync`, `descriptors`, `mapping`, `frame`).
2. **Benchmark the baseline** before editing code (e.g., `./tools/benchmark-suite/run --suite <suite>` or save `results.json`).
3. **Implement the optimization** cleanly with minimal unrelated diffs.
4. **Benchmark the candidate with identical settings** (use `./tools/benchmark-suite/run compare <baseline-ref> <candidate-ref>` for automated isolated worktree builds and alternating interleaved rounds).
5. **Check correctness and performance regressions** in `summary.md`, `results.json`, and `analysis.md` (no `Failed correctness validation`, verify statistical uncertainty/CV%).
6. **Include measured results in the PR description** (commit SHAs, hardware/OS environment, active flags, compact comparison table, and explicit synthetic vs gameplay FPS distinction).
7. **Extend benchmark coverage** inside `tools/benchmark-suite/` whenever the affected subsystem lacks a suitable synthetic workload.

### CPU-Only Environments

If compatible GPU hardware (or the Linux RADV/vkd3d-proton/Wine stack) is unavailable:

- Run the supported CPU benchmarks (`./tools/benchmark-suite/run --cpu-only`).
- Explicitly report GPU benchmarks as **skipped / unsupported** — never omit them silently and never claim unmeasured GPU performance.
