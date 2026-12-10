#!/bin/bash
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
# Exercise the exact route normalization and benchmark-marker block.
sed -n '/^if \[ "$mode" = play \] \&\& \[ -n "\${VICTORY_BENCH_ROUTE:-}" \]; then$/,/^# A benchmark run/p' "$root/run.sh" > "$tmp/normalize"
sed -n '/^  case "\${VICTORY_BENCH_ROUTE_START:-auto}" in$/,/^  esac$/p' "$root/run.sh" > "$tmp/marker"
test -s "$tmp/normalize"
test -s "$tmp/marker"
win() { printf '%s' "$1"; }
export VICTORY_BENCH_ROUTE_START=manual
mode=play
benchdir="$tmp/bench"
mkdir -p "$benchdir"
for name in downtown ' DOWNTOWN ' drive ' DRIVE '; do
  export VICTORY_BENCH_ROUTE="$name"
  source "$tmp/normalize"
  source "$tmp/marker"
  [[ "$VICTORY_BENCH_ROUTE" == downtown || "$VICTORY_BENCH_ROUTE" == drive ]]
  test -d "$(dirname "$VICTORY_BENCH_ROUTE_START_FILE")"
  test ! -e "$VICTORY_BENCH_ROUTE_START_FILE"
done
test "$(find "$benchdir" -mindepth 1 -maxdepth 1 -type d | wc -l)" = 4
if (export VICTORY_BENCH_ROUTE=invalid; source "$tmp/normalize"); then
  echo "invalid route was accepted" >&2
  exit 1
fi
echo "manual route normalization: 5/5 PASS"
