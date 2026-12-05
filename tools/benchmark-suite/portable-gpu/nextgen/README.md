# Next-generation benchmark helpers

Optional additions to the benchmark suite. Install the native platform's Rust, CMake, C++ compiler, Vulkan SDK/ICD, glslangValidator, spirv-val and b3sum (or Python blake3). From the repository root, build a source-bound tool cache outside the checkout:

```sh
python3 tools/benchmark-suite/portable-gpu/nextgen/setup_tools.py --repo . --cache /absolute/path/bench-tools --fetch --jobs 4
python3 tools/benchmark-suite/portable-gpu/nextgen/ci_nextgen.py --repo . --tools /absolute/path/bench-tools/tools.json --mode hardware --out /absolute/path/nextgen-validation
python3 tools/benchmark-suite/portable-gpu/nextgen/run_pr.py --repo . --pr 467 --tools /absolute/path/bench-tools/tools.json --trust-pr --out /absolute/path/pr467 --budget 600
```

Use a new output directory per run. `ci_nextgen.py` exits 5 for unsupported required controls and nonzero for execution/verification errors. Linux software controls do not establish native GPU timing. A complete control result covers only the named synthetic fixture. The separate `calibrate.py` requires a physical GPU and a fresh independent timing confirmation. `amd_isa.py`, `export_compile.py` and `mesh_compile.py` provide compiler-only evidence, never measured FPS. All raw reports and build caches remain outside the repository. See script `--help` for arguments.

The compute extension supports scoped subgroup operations and bounded, fully populated buffer descriptor arrays. Real Vulkan mesh and ray-query execution and #429/#452 GPU integration remain unimplemented. The ordinary PR CLI and Quick/Standard wrapper can now consume the verified cache without nested cache/renderer locking. Existing CPU/D3D12 paths and the separate production root-UAV validation are retained.

## Production guest paging

After provisioning, set `BENCH_VULKAN_TOOLS=/absolute/path/bench-tools/tools.json` and run `./tools/benchmark-suite/run --pr 467` (or use the native Windows benchmark executable with the same environment variable). The normal PR command verifies and locks the local cache, then routes upstream #467 to the within-page production fixture. Other PRs keep their existing sidecar selection. The cache option initiates no provisioning or downloads. CPU-only runs ignore it. The explicit two-case workflow below also checks the page crossing and records activation.

Export the same fixture from two clean shader revisions using the benchmark harness. The fixture names are `portable-guest_pages` and `portable-guest_pages_crossing`. For [#467](https://github.com/lobomfz/VIctory-xmem/pull/467), the pinned baseline is `0fd7614bf0b5507e4d0dfb98b73cf8036b3ff641` and the candidate is `fb36b971861681053c90e90ac89de65f0ce2dd73`. Enable the optimization on the candidate only with the opt-in switch documented in #467. Supply per-arm `BENCH_EXPORT_DXIL_FIXTURE` and `BENCH_EXPORT_DXIL_DIR` with `compare --base-env` and `--cand-env`. A broader CPU-suite equivalence failure remains visible independently of the portable fixture.

```sh
python3 tools/benchmark-suite/portable-gpu/nextgen/compare_guest_pages.py \
  --tools /absolute/path/bench-tools/tools.json \
  --base-export /absolute/path/base/dxil-run --base-revision "$BASE" \
  --candidate-export /absolute/path/candidate/dxil-run --candidate-revision "$HEAD" \
  --fixture guest_pages --groups 32 --mode hardware --profile standard \
  --require-directory-reuse --out /absolute/path/guest-pages-result
```

Repeat with `--fixture guest_pages_crossing` and the corresponding exports in a new directory. Each group uses a separate guest page. The oracle checks every byte of the writable copy, the null view, the directory, and the fault buffer. `activation.json` reports static directory load sites in the exact executed modules. It provides no hardware transaction or gameplay counts. Timing stays subject to the existing paired uncertainty and drift gates. The PR wrapper checks the paging oracle, checkpoint, every raw arm and actual output bytes before attaching fixture-scoped evidence. Static directory-load counts do not constitute measured hardware transactions or full PR activation. The within-page fixture is the current automatic route; the explicit crossing comparison remains a separate required check.
