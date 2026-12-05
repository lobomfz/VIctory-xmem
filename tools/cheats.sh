#!/bin/bash
# F8 cheats for xmem: Xbox Game Trainer by edupode (https://github.com/edupode/Xbox-game-trainer, GPL-3.0).
#   tools/cheats.sh          get the newest victory_cheats.dll into ./mods and turn the cheats on (run.conf)
#   tools/cheats.sh off      turn them off (the DLL stays in ./mods)
#   tools/cheats.sh FILE.dll use a DLL you already have instead of downloading one
# In the game: F8 opens the menu (its own window over the game). Its files and logs are in the prefix's
# %LOCALAPPDATA%\XboxGameTrainer. Single player only.
set -euo pipefail
root=$(cd "$(dirname "$(readlink -f "$0")")/.." && pwd)
mods=$root/mods
conf=$root/run.conf

if [ "${1:-}" = off ]; then
  if [ -f "$conf" ]; then sed -i '/^VICTORY_MODS_DIR=/d' "$conf"; fi
  echo "cheats off (the DLL stays in $mods)"
  exit 0
fi

mkdir -p "$mods"
if [ -n "${1:-}" ]; then
  cp -- "$1" "$mods/victory_cheats.dll"
else
  # The newest release, test builds included (the trainer publishes them as pre-releases).
  url=$(curl -fsSL "https://api.github.com/repos/edupode/Xbox-game-trainer/releases?per_page=5" |
    grep -o '"browser_download_url": *"[^"]*/victory_cheats\.dll"' | head -1 | sed 's/.*"\(https[^"]*\)"/\1/')
  if [ -z "$url" ]; then echo "no victory_cheats.dll found in the trainer's releases"; exit 1; fi
  echo "downloading $url"
  curl -fL --progress-bar -o "$mods/victory_cheats.dll.part" "$url"
  mv "$mods/victory_cheats.dll.part" "$mods/victory_cheats.dll"
fi

# Wine sees the Linux file system as drive Z:.
win_mods="Z:${mods//\//\\}"
touch "$conf"
sed -i '/^VICTORY_MODS_DIR=/d' "$conf"
printf "VICTORY_MODS_DIR='%s'\n" "$win_mods" >> "$conf"
echo "cheats on: $mods/victory_cheats.dll, VICTORY_MODS_DIR set in run.conf"
echo "start the game as usual (./run.sh play) and press F8"
