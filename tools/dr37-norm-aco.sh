#!/usr/bin/env bash
set -euo pipefail
out="$PWD/offline-export"
cc -O2 -Wall -Wextra -Werror tools/offline-aco/compile.c -lvulkan -o "$out/compile"
shim="$PWD/mesa-build/src/amd/drm-shim/libamdgpu_noop_drm_shim.so"
python3 - "$PWD/mesa-build/src/amd/vulkan/libvulkan_radeon.so" "$out/icd.json" <<'PY'
import json,sys
json.dump({"file_format_version":"1.0.0","ICD":{"library_path":sys.argv[1],"api_version":"1.3.0"}},open(sys.argv[2],"w"))
PY
# generate only matched variants from successfully verified artifact sets
python3 - <<'PY'
import json, pathlib
out = pathlib.Path("offline-export")
inputs = pathlib.Path("dr16-inputs")
manifest = json.loads((out/"dr16-inputs.json").read_text())
rows = []
for track, info in manifest.items():
    if info["status"] != "verified":
        continue
    root = inputs / track
    if track == "fixed":
        rows += [(track, f"fixed-{case}", None, root/f"fixed-handle-{case}-{m}.dxil", m) for case in (0,1) for m in (0,1)]
    elif track == "ballot":
        rows += [(track, f"ballot-{case}", None, root/f"dpp-quad-{case}-{m}.dxil", m) for case in range(13) for m in (0,1)]
with (out/"cases.tsv").open("w") as f:
    for track,case,ps,shader,mode in rows:
        assert shader.is_file(), shader
        words = "0" if ps else shader.with_suffix(".words").read_text().strip()
        assert words.isdecimal()
        if ps: assert ps.is_file()
        f.write(f"{track}\t{case}\t{mode}\t{shader}\t{ps or '-'}\t{words}\n")
PY
failed=0
while IFS=$'\t' read -r track case mode shader ps words; do
  stem="$out/$track-$case-$mode"
  cp "$shader" "$stem.dxil"
  if [[ "$ps" == "-" ]]; then
    dxil-build/dxil-spirv "$stem.dxil" --root-constant 0 0 0 "$words" --output "$stem.spv"
  else
    dxil-build/dxil-spirv "$stem.dxil" --output "$stem.spv"
  fi
  spirv-val --target-env vulkan1.3 "$stem.spv"
  spirv-dis "$stem.spv" -o "$stem.spvasm"
  if [[ "$mode" == 1 && "$case" != ballot-10 && "$case" != ballot-7 ]]; then
    grep -q 'NoContraction' "$stem.spvasm"
    grep -E 'NoContraction|OpFMul|OpFAdd' "$stem.spvasm" > "$stem.precise.txt"
  fi
  args=()
  if [[ "$ps" == "-" ]]; then
    push=$(python3 - "$stem.spvasm" "$stem.layout" <<'PY'
import runpy,sys
from pathlib import Path
found,push=runpy.run_path("tools/offline-aco/reflect-layout.py")["reflect"](sys.argv[1],32)
Path(sys.argv[2]).write_text("".join(f"{s} {b} {t} {n} {f}\n" for (s,b),(t,n,f) in sorted(found.items())))
print((push+3)//4*4)
PY
)
  else
    p="$stem-pixel"
    cp "$ps" "$p.dxil"
    dxil-build/dxil-spirv "$p.dxil" --output "$p.spv"
    spirv-val --target-env vulkan1.3 "$p.spv"
    spirv-dis "$p.spv" -o "$p.spvasm"
    push=$(python3 tools/offline-aco/reflect-layout.py "$stem.spvasm" "$p.spvasm" "$stem.layout")
    spirv-as --target-env vulkan1.3 "$p.spvasm.mapped" -o "$p.mapped.spv"
    spirv-val --target-env vulkan1.3 "$p.mapped.spv"
    args=("$p.mapped.spv")
  fi
  spirv-as --target-env vulkan1.3 "$stem.spvasm.mapped" -o "$stem.mapped.spv"
  spirv-val --target-env vulkan1.3 "$stem.mapped.spv"
  for target in navi31 gfx1201 gfx1200; do
    waves=(32 64)
    for wave in "${waves[@]}"; do
      log="$stem-$target-$wave.log"
      if ! env ACO_LAYOUT="$stem.layout" ACO_PUSH_BYTES="$push" LD_PRELOAD="$shim" AMDGPU_GPU_ID="$target" VK_DRIVER_FILES="$out/icd.json" MESA_SHADER_CACHE_DISABLE=true RADV_DEBUG=shaders,shaderstats timeout 90 "$out/compile" "$stem.mapped.spv" "$words" "$wave" "${target^^}" "${args[@]}" 2>&1 | tee "$log"; then
        failed=1
      elif ! grep -qx ACO_COMPILE_ONLY_OK "$log"; then
        failed=1
      fi
    done
  done
done < "$out/cases.tsv"
sha256sum "$out"/*.dxil "$out"/*.spv > "$out/dr16-input-sha256.txt"
python3 - "$out" <<'PY'
from pathlib import Path
import re,sys,json
out=Path(sys.argv[1]); rows=[]; expected=0
for line in (out/"cases.tsv").read_text().splitlines():
    track,case,mode,*_=line.split("\t"); expected+=6
    stage="0x20"
    for target in ("navi31","gfx1201","gfx1200"):
        for wave in (32,64):
            p=out/f"{track}-{case}-{mode}-{target}-{wave}.log"
            if not p.exists(): continue
            txt=p.read_text(errors="replace")
            if "ACO_COMPILE_ONLY_OK" not in txt: continue
            parts=re.split(r"^ACO_EXECUTABLE (.+)$",txt,flags=re.M)
            for i in range(1,len(parts),2):
                if f"stages={stage}" not in parts[i]: continue
                stats=dict(re.findall(r"^ACO_STAT (.+?) = (.+)$",parts[i+1],re.M))
                if not stats or f"wave={wave} " not in parts[i]: continue
                row=dict(track=track,case=case,mode=mode,target=target,wave=wave,stats=stats)
                rows.append(row); print("DR16_ACO "+json.dumps(row,separators=(",",":")))
(out/"dr16-stats.json").write_text(json.dumps(rows,indent=2))
print(f"DR16_ACO_COMPILE_ONLY rows={len(rows)} expected={expected}")
assert len(rows)==expected
pairs = {}
for r in rows:
    pairs.setdefault((r["track"],r["case"],r["target"],r["wave"]),{})[r["mode"]]=r["stats"]
regressions=[]
for key,p in pairs.items():
    assert set(p)=={"0","1"}
    for metric in ("Instructions","Code size","Latency","Inverse Throughput","SGPRs","VGPRs","Spilled SGPRs","Spilled VGPRs","Scratch size","Subgroups per SIMD"):
        b,c=map(int,(p["0"][metric],p["1"][metric]))
        if (c>b and metric!="Subgroups per SIMD") or (c<b and metric=="Subgroups per SIMD"):
            regressions.append((key,metric,b,c))
    print("DR37_NORM_ISA_PAIR",key,p["0"]["Instructions"],p["1"]["Instructions"],p["0"]["Inverse Throughput"],p["1"]["Inverse Throughput"])
print("DR37_NORM_ISA_REGRESSIONS",json.dumps(regressions))
assert not regressions, regressions
PY
test "$failed" = 0
