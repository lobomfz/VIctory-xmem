#!/bin/bash
set -u
root=$(cd "$(dirname "$0")/.." && pwd)
# The flake's patched wineserver (VICTORY_WINESERVER), else setup.sh's in deps/.
if [ -n "${VICTORY_WINESERVER:-}" ]; then
  server=$VICTORY_WINESERVER/bin/wineserver server_version=$VICTORY_WINESERVER/version
else
  server=$root/deps/wineserver/server/wineserver server_version=$root/deps/wineserver/version
fi
wine_cmd="${WINE_BIN:-wine}"
wineserver_cmd="${WINESERVER_BIN:-wineserver}"
if [ -z "${PROTON_DIR:-}" ] && [ "${VICTORY_WINE_VIEW_TREE:-1}" != 0 ] && [ -x "$server" ]; then
  if [ "$("$wine_cmd" --version)" = "$(cat "$server_version" 2>/dev/null)" ]; then
    mount --bind "$server" "$(command -v wineserver)" || exit 1
  else
    echo "the system wine changed: run $root/setup.sh wine to get the patched wineserver back (under the flake: nix run .#victory -- dev wine)" >&2
  fi
fi
export WINESERVER="$wineserver_cmd"
trap 'timeout -k 1s 4s "$wineserver_cmd" -k >/dev/null 2>&1 || true' EXIT
"$wine_cmd" "$@"
