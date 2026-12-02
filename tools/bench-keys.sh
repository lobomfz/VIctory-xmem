#!/bin/bash
# Run one automated benchmark with the diagnostic build and VICTORY_KEYS.
#
#   tools/bench-keys.sh BASE
#   tools/bench-keys.sh POOL VICTORY_POOL_MOVE=1
#   BENCH_SECONDS=300 tools/bench-keys.sh PAGE VICTORY_PAGE_PASS_MS=300 VICTORY_PAGE_MOVE_MB=64
#
# The log is local/bench-<label>.log. The script stops the systemd scope when
# the timeout is reached; it never asks for input. A diagnostic build is
# required because VICTORY_KEYS is compiled into it only:
#
#   PROFILE=diag ./build.sh build
#
# Compare the last ten "stats: frame times" lines of two logs, not the first
# ones: the world-entry frame is a one-time load spike.
set -u
root=$(cd "$(dirname "$(readlink -f "$0")")/.." && pwd)
cd "$root" || exit 1

label=${1:-}
if [ -z "$label" ]; then
  echo "usage: $0 <label> [VAR=value...]" >&2
  echo "  BENCH_SECONDS=300 to change the 240 s default" >&2
  exit 1
fi
shift

if [ -n "${EXE:-}" ]; then
  exe=$EXE
elif [ -x "$root/target/x86_64-pc-windows-msvc/diag/victory.exe" ]; then
  exe=$root/target/x86_64-pc-windows-msvc/diag/victory.exe
elif [ -x "$root/target-branch/x86_64-pc-windows-msvc/diag/victory.exe" ]; then
  exe=$root/target-branch/x86_64-pc-windows-msvc/diag/victory.exe
else
  echo "no diagnostic victory.exe; run: PROFILE=diag ./build.sh build" >&2
  exit 1
fi

mkdir -p "$root/local"
log=$root/local/bench-$label.log
rm -f "$log"
echo "benchmark $label: $log"
timeout -k 10 "${BENCH_SECONDS:-240}" env EXE="$exe" "$root/run.sh" play "$@" > "$log" 2>&1
code=$?
echo "EXIT=$code" >> "$log"
for unit in $(systemctl --user list-units --no-legend 'um-play-*' 2>/dev/null | awk '{print $1}'); do
  systemctl --user stop "$unit" 2>/dev/null || true
done
echo "benchmark $label done (exit $code): $log"
