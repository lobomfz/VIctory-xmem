#!/bin/bash
# Copies your learned read map (~/.cache/victory/read-map.txt) to
# config/read-map.txt, the map shipped to players who have none yet.
# It holds only the game's file paths and 1 MiB piece numbers, no game data.
set -euo pipefail
root=$(dirname "$(dirname "$(readlink -f "$0")")")
from=${1:-$HOME/.cache/victory/read-map.txt}
[ -s "$from" ] || { echo "no map at $from: play a while first"; exit 1; }
if grep -v '^[FC] ' "$from" | grep -q .; then echo "$from has unexpected lines; not copied"; exit 1; fi
if grep '^F ' "$from" | grep -qv '^F [0-9]* G:\\'; then echo "$from names files outside the game drive; not copied"; exit 1; fi
cp "$from" "$root/config/read-map.txt"
echo "config/read-map.txt: $(grep -c '^F ' "$from") files, $(grep -c '^C ' "$from") pieces of 1 MiB"
