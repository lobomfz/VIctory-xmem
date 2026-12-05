# Pinned DXIL converter — first production fixture

Checked upstream xmem `setup.sh` at `0fd7614` and the vkd3d-proton tree:

- xmem pin: [vkd3d-proton 71cae091b06571e51446cf2a937f0b04c237c04d](https://github.com/HansKristian-Work/vkd3d-proton/tree/71cae091b06571e51446cf2a937f0b04c237c04d)
- `subprojects/dxil-spirv` gitlink: [b540c8a2484eecc7c2155994c806bbd8a8706f41](https://github.com/HansKristian-Work/dxil-spirv/tree/b540c8a2484eecc7c2155994c806bbd8a8706f41)
- [Pinned CLI source](https://github.com/HansKristian-Work/dxil-spirv/blob/b540c8a2484eecc7c2155994c806bbd8a8706f41/dxil_spirv.cpp): `dxil-spirv <input path> --output <path>`, `--validate`, `--ssbo-uav`, `--ssbo-srv`, `--no-bda`, `--root-constant`, `--root-constant-inline-ubo`, `--bindless` are present. CMake supports `DXIL_SPIRV_CLI=ON` and produces `dxil-spirv`. Exact platform build untested here.

Use a trusted checkout of that pinned converter, initialized submodules, native CMake build with CLI enabled. Do not replace xmem's existing pinned vkd3d-proton. On macOS ARM64 build native, not a Linux VM. Confirm the build on your platform and record executable path and SHA256.

First try conversion of a reviewed, explicit buffer-only production fixture with:

```sh
python3 bench.py convert --dxil /path/to/fixture.dxil --out /path/to/fixture.spv -- \
  /absolute/path/to/dxil-spirv '{input}' --output '{output}' --validate --ssbo-uav --ssbo-srv --no-bda
```

The CLI default direct bindings map D3D register space/index to Vulkan set/binding. The global heap path uses bindless descriptors and SRV/UAV namespaces can collide. The executing `portable-root_uav` fixture uses explicit sets 0 and 1. Its SPIR-V 1.6 requires Vulkan 1.3 and device support for the Vulkan memory model. Both shader variants must pass `spirv-val` and the byte oracle. Features needed by other guest shaders require their own checked bindings and oracle.

Export a single fixture from exact revisions (use separate absolute output directories and pass BENCH_EXPORT_DXIL_FIXTURE on both arms):

```sh
./tools/benchmark-suite/run --pr 467 --quick --cpu-only --suite shaders \
  --base-env BENCH_EXPORT_DXIL_DIR=/absolute/path/base-dxil \
  --cand-env BENCH_EXPORT_DXIL_DIR=/absolute/path/cand-dxil \
  --base-env BENCH_EXPORT_DXIL_FIXTURE=corpus-dependent_buffer_loads \
  --cand-env BENCH_EXPORT_DXIL_FIXTURE=corpus-dependent_buffer_loads
```

This produces unique export subdirectories for each invocation, with `revision.txt`, `seed.txt`, `source-evidence.txt`, `shader-switches.txt`, `index.tsv`, original guest input and production DXIL. The fixture name above is an existing corpus name, not a guarantee of simple descriptor requirements. Check repeated exports for determinism and select the correct directories.

Once an independent buffer oracle and compatible bindings exist, add `guest_sha256` (exact SHA256 of `.guest.bin`) and a nonempty `oracle_description` to the ordinary manifest, then run:

```sh
python3 tools/benchmark-suite/portable-gpu/production_pair.py \
  --base-export /absolute/path/base-dxil/dxil-XXXX \
  --candidate-export /absolute/path/cand-dxil/dxil-YYYY \
  --base-revision FULL_BASE_SHA --candidate-revision FULL_HEAD_SHA \
  --fixture corpus-dependent_buffer_loads --manifest /path/to/oracle.json \
  --converter-id b540c8a2484eecc7c2155994c806bbd8a8706f41 \
  --profile quick --out local/portable-gpu/production-pair -- \
  /absolute/path/to/dxil-spirv '{input}' --output '{output}' --validate --ssbo-uav --ssbo-srv --no-bda
```

The wrapper requires identical guest input/seed, validates exact export revision metadata, records both DXIL and SPIR-V SHA256, converter binary hash/ID/argv, flags and oracle hashes, then invokes the paired Vulkan runner. The caller must implement an independent oracle; equality between two equally wrong shaders is not proof of correctness. A successful result covers only that one production-translator fixture. It does not establish full PR coverage or AMD gameplay performance. It does not assert that exported DXIL came from trusted sources beyond the supplied export metadata; run against trusted revisions in isolated worktrees.

V4 production comparisons require the clean-source marker emitted by the new exporter and verify DXIL BLAKE3 against the export index before and after staging, using either `b3sum` or Python `blake3`. These are optional production-only dependencies. Re-export older fixtures. A clean marker is trusted harness provenance, not cryptographic proof that a malicious exporter ran the named revision. Use trusted isolated checkouts.
