# Claude Code Instructions — VIctory-xmem

Follow all project rules and the mandatory automated benchmark workflow defined in [AGENTS.md](AGENTS.md).

## Quick Reference

```sh
./tools/benchmark-suite/run --list
./tools/benchmark-suite/run --cpu-only --quick
./tools/benchmark-suite/run --pr 305
./tools/benchmark-suite/run compare main HEAD
./tools/benchmark-suite/run verify-sensitivity
cargo test -p victory-benchmark-suite
cargo test -p xtask -- switches
cargo xtask policy --staged
```

Always:
1. Identify the relevant suite in `tools/benchmark-suite/` before changing performance-sensitive code.
2. Benchmark baseline, implement optimization, and benchmark candidate with identical settings (`./tools/benchmark-suite/run compare ...`) without prompting.
3. Check correctness, coverage, confidence intervals, and minimum detectable effects in the generated reports. Use multiple A/B/B/A blocks for performance claims.
4. Include measured benchmark tables and environment details in PR descriptions.
5. Extend `tools/benchmark-suite/` if an affected subsystem lacks coverage.
6. In CPU-only environments, run `--cpu-only` and explicitly report GPU benchmarks as skipped/unsupported.
