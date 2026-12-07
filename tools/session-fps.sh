#!/bin/bash
# Summarise frame statistics from a VIctory run log.
# Usage: tools/session-fps.sh [LOG]
# Parses the per-frame "present timing" lines (victory_gpu::framegen, written
# when VICTORY_PRESENT_TIMING=1): interval_us is the present-to-present
# frametime. Sub-millisecond intervals are double presents and are skipped
# (counted at the end). Menus and loading screens present frames too, so the
# old min-draws filter has no per-frame equivalent and every sample counts.
# fps numbers are frametime-derived; tools/fps-stats.py adds percentiles,
# histograms and windowed fps. Needs gawk (asort).
set -euo pipefail
root=$(cd "$(dirname "$(readlink -f "$0")")/.." && pwd)
log=${1:-$root/local/run/last.log}
if [ ! -f "$log" ]; then
  echo "no log: $log" >&2
  exit 1
fi
sed -r 's/\x1B\[[0-9;]*[mK]//g' "$log" | awk '
/present timing frame=/ && /interval_us=Some/ {
  ms = 0
  for (i = 1; i <= NF; i++) {
    split($i, kv, "=")
    if (kv[1] == "interval_us") {
      us = kv[2]
      sub(/^Some\(/, "", us)
      sub(/\)$/, "", us)
      ms = us / 1000.0
    }
  }
  if (ms <= 0) next
  if (ms < 1) { skipped++; next }
  n++
  sum_ms += ms
  if (n == 1 || ms < min_ms) min_ms = ms
  if (n == 1 || ms > max_ms) max_ms = ms
  values[n] = ms
}
END {
  if (!n) {
    print "no \"present timing\" samples in the log (needs VICTORY_PRESENT_TIMING=1)" > "/dev/stderr"
    exit 1
  }
  asort(values)
  median = (n % 2) ? values[(n + 1) / 2] : (values[n / 2] + values[n / 2 + 1]) / 2
  k = int(n * 0.01 + 0.5)
  if (k < 1) k = 1
  low1 = 0
  for (i = n - k + 1; i <= n; i++) low1 += values[i]
  low1 /= k
  printf "samples=%d skipped_double_present=%d avg_frame_ms=%.2f median_frame_ms=%.2f min_frame_ms=%.2f max_frame_ms=%.2f avg_fps=%.2f median_fps=%.2f min_fps=%.2f max_fps=%.2f fps_1pct_low=%.2f\n", \
    n, skipped + 0, sum_ms / n, median, min_ms, max_ms, \
    1000.0 * n / sum_ms, 1000.0 / median, 1000.0 / max_ms, 1000.0 / min_ms, \
    1000.0 / low1
}'
