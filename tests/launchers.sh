#!/bin/bash
# Game-free launcher checks. Run with: bash tests/launchers.sh
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
temp_parent=$(cd "${TMPDIR:-/tmp}" && pwd)
tmp=$(mktemp -d "$temp_parent/victory-launchers.XXXXXX")
case "$tmp" in "$temp_parent"/victory-launchers.*) ;; *) exit 1;; esac
trap 'rm -rf -- "$tmp"' EXIT
fixture=$tmp/checkout
bin=$tmp/bin
mkdir -p "$fixture/tools" "$fixture/deps/msvc/VC" "$fixture/game folder" "$bin"
cp "$root/"{build.sh,run.sh,env.sh,run.conf.default} "$fixture/"
# Redirect only sysfs paths in the copied launcher, so GPU discovery and the
# guard use synthetic files and never touch the host's GPU power settings.
sed -i "s|/sys/class/drm|$tmp/drm|g; s|/sys/bus/pci/devices|$tmp/pci|g" "$fixture/run.sh"
# A private PATH makes the missing-systemd case independent of the host init.
for tool in bash cat chmod cp cut date dirname env grep head ln mkdir nice nproc ps readlink rm sed seq sha1sum sleep sync tail tee timeout touch; do
  printf '#!/bin/bash\nexec %q "$@"\n' "$(command -v "$tool")" > "$bin/$tool"
done
real_awk=$(command -v awk)
cat > "$bin/awk" <<EOF
#!/bin/bash
if [[ \${*: -1} = /proc/meminfo ]]; then echo 32768; else exec "$real_awk" "\$@"; fi
EOF
cat > "$bin/cargo" <<'EOF'
#!/bin/bash
printf '%s\n' cargo >> "$CALLS"
printf '%s\0' "$@" > "$ARGS"
printf '%s\n' "$TEST_MARKER" "$CARGO_BUILD_TARGET" > "$CHILD_ENV"
if [ "${TEST_STDIN:-0}" = 1 ]; then IFS= read -r input; printf '%s\n' "$input" > "$CHILD_STDIN"; fi
exit "$CHILD_EXIT"
EOF
cat > "$fixture/tools/play-wine.sh" <<'EOF'
#!/bin/bash
printf '%s\n' wine >> "$CALLS"
printf '%s\0' "$@" > "$ARGS"
printf '%s\n' "$TEST_MARKER" "$VICTORY_GAME_DIR" > "$CHILD_ENV"
if [ "${TEST_STDIN:-0}" = 1 ]; then IFS= read -r input; printf '%s\n' "$input" > "$CHILD_STDIN"; fi
if [ "${TEST_RESTART:-0}" = 1 ] && [ ! -f "$ONCE" ]; then
  touch "$ONCE"
  touch "$(dirname "$0")/../local/restart"
fi
exit "$CHILD_EXIT"
EOF
cat > "$bin/unshare" <<'EOF'
#!/bin/bash
printf '%s\n' "$*" >> "$UNSHARE_ARGS"
shift 3
exec "$@"
EOF
cat > "$tmp/systemd-run" <<'EOF'
#!/bin/bash
printf '%s\n' "$*" >> "$SCOPE_ARGS"
while [ "$1" != -- ]; do shift; done
shift
if [ "$1" = true ]; then exit "$PROBE_EXIT"; fi
if [ "${SCOPE_LAUNCH_EXIT:-0}" != 0 ]; then exit "$SCOPE_LAUNCH_EXIT"; fi
exec "$@"
EOF
cat > "$tmp/systemd-inhibit" <<'EOF'
#!/bin/bash
printf '%s\n' "$*" >> "$INHIBIT_ARGS"
shift
if [ "$1" = true ]; then exit 0; fi
shift 2
exec "$@"
EOF
cat > "$tmp/systemctl" <<'EOF'
#!/bin/bash
printf '%s\n' "$*" >> "$SYSTEMCTL_CALLS"
case "$*" in *list-units*) printf '%s\n' "${DUPLICATE_UNIT:-}";; esac
exit 1
EOF
cat > "$tmp/no-wait" <<'EOF'
#!/bin/bash
exit 0
EOF
chmod +x "$bin/"* "$tmp/"{systemd-run,systemd-inhibit,systemctl,no-wait} "$fixture/"{build.sh,run.sh} "$fixture/tools/play-wine.sh"
cp "$tmp/systemctl" "$bin/systemctl"
mkdir -p "$fixture/deps/mesa-inst/share/vulkan/icd.d" "$tmp/proton/files/bin"
touch "$fixture/deps/mesa-inst/share/vulkan/icd.d/radeon_icd.x86_64.json" "$fixture/victory app.exe"
cp "$tmp/no-wait" "$tmp/proton/files/bin/wine"
export PATH=$bin TEST_MARKER='kept value with spaces' CHILD_EXIT=37 PROBE_EXIT=0
export CALLS=$tmp/calls ARGS=$tmp/args CHILD_ENV=$tmp/child-env SCOPE_ARGS=$tmp/scope
export CHILD_STDIN=$tmp/child-stdin
export UNSHARE_ARGS=$tmp/unshare INHIBIT_ARGS=$tmp/inhibit SYSTEMCTL_CALLS=$tmp/systemctl ONCE=$tmp/once
export XDG_CACHE_HOME=$tmp/cache GAME="$fixture/game folder" EXE="$fixture/victory app.exe" USE_SYSTEM_WINE=1

check() {
  local label=$1 expected=$2
  shift 2
  : > "$CALLS"; : > "$SCOPE_ARGS"; : > "$UNSHARE_ARGS"; : > "$INHIBIT_ARGS"; : > "$SYSTEMCTL_CALLS"
  local code=0
  "$@" > "$tmp/stdout" 2> "$tmp/stderr" || code=$?
  if [ "$code" != "$expected" ]; then
    cat "$tmp/stdout" "$tmp/stderr" >&2
    echo "$label: expected exit $expected, got $code" >&2
    exit 1
  fi
  echo "ok: $label"
}
child_once() { [ "$(wc_count "$CALLS")" = 1 ]; }
wc_count() { local lines=(); mapfile -t lines < "$1"; echo "${#lines[@]}"; }
has_arg() { local args=(); mapfile -d '' args < "$ARGS"; local arg; for arg in "${args[@]}"; do [ "$arg" = "$1" ] && return 0; done; return 1; }

export TEST_STDIN=1
check 'build without systemd' 37 bash "$fixture/build.sh" test -- 'one argument' <<< 'input with spaces'
unset TEST_STDIN
child_once
has_arg 'one argument'
grep -qx 'input with spaces' "$CHILD_STDIN"
grep -qx "$TEST_MARKER" "$CHILD_ENV"
grep -qx x86_64-pc-windows-msvc "$CHILD_ENV"
grep -q 'without memory limits' "$tmp/stderr"

cp "$tmp/systemd-run" "$bin/systemd-run"
export PROBE_EXIT=1
check 'build with unusable user manager' 37 bash "$fixture/build.sh"
child_once
[ "$(wc_count "$SCOPE_ARGS")" = 1 ]
export PROBE_EXIT=0
export CHILD_EXIT=0 TEST_STDIN=1
check 'build with systemd memory limits' 0 bash "$fixture/build.sh" <<< 'scoped input'
unset TEST_STDIN
export CHILD_EXIT=37
child_once
grep -qx 'scoped input' "$CHILD_STDIN"
grep -q 'MemoryHigh=13107M.*MemoryMax=14745M.*MemorySwapMax=4G' "$SCOPE_ARGS"
export SCOPE_LAUNCH_EXIT=45
check 'scope launch failure is not retried' 45 bash "$fixture/build.sh"
[ ! -s "$CALLS" ]
unset SCOPE_LAUNCH_EXIT

export PROTON=$tmp/proton
rm "$bin/systemd-run"
export TEST_STDIN=1
check 'Proton without systemd' 37 bash "$fixture/run.sh" play <<< 'game input with spaces'
unset TEST_STDIN
child_once
grep -qx 'game input with spaces' "$CHILD_STDIN"
has_arg "$EXE"
has_arg "Z:${GAME//\//\\}\\game_scarlett_master.exe"
[ ! -s "$UNSHARE_ARGS" ]
[ ! -s "$SYSTEMCTL_CALLS" ]
grep -qx "$TEST_MARKER" "$CHILD_ENV"

cp "$tmp/systemd-run" "$bin/systemd-run"
export PROBE_EXIT=1
check 'Proton with unusable user manager' 37 bash "$fixture/run.sh" warm
child_once
has_arg --used
[ "$(wc_count "$SCOPE_ARGS")" = 1 ]

export PROBE_EXIT=0
cp "$tmp/systemd-inhibit" "$bin/systemd-inhibit"
check 'Proton with systemd scope and inhibitor' 37 bash "$fixture/run.sh" play
child_once
grep -q -- '--unit um-play-.*MemoryMax=24576M.*MemorySwapMax=2G' "$SCOPE_ARGS"
grep -q -- '--why=game running (play)' "$INHIBIT_ARGS"
export DUPLICATE_UNIT=um-existing.scope
check 'existing systemd run is still rejected' 1 bash "$fixture/run.sh" play
[ ! -s "$CALLS" ]
grep -q 'already running (um-existing.scope)' "$tmp/stdout"
unset DUPLICATE_UNIT

rm "$bin/systemd-run" "$bin/systemd-inhibit"
unset PROTON
check 'Wine retains namespace without systemd' 37 bash "$fixture/run.sh" shaders
child_once
grep -q -- '-rnm --propagation private' "$UNSHARE_ARGS"
has_arg "Z:${GAME//\//\\}\\shaders.rpf"

check 'requested guard without a GPU keeps fallback' 37 bash "$fixture/run.sh" play VICTORY_GPU_GUARD=1
child_once
gpu=$tmp/drm/card0/device
mkdir -p "$gpu"
printf '%s\n' 0x1002 > "$gpu/vendor"
printf '%s\n' 17179869184 > "$gpu/mem_info_gtt_total"
printf '%s\n' 0 > "$gpu/mem_info_gtt_used"
check 'GPU without a guard keeps fallback' 37 bash "$fixture/run.sh" play
child_once
check 'enabled GPU guard requires a scope' 1 bash "$fixture/run.sh" play VICTORY_GPU_GUARD=1
[ ! -s "$CALLS" ]
[ ! -s "$SYSTEMCTL_CALLS" ]
grep -q 'GPU memory guard needs a working systemd user scope and systemctl' "$tmp/stdout"
check 'Steam Deck guard requires a scope' 1 bash "$fixture/run.sh" play VICTORY_STEAMDECK=1
[ ! -s "$CALLS" ]
grep -q 'disable the guard' "$tmp/stdout"
check 'explicitly disabled guard keeps fallback' 37 bash "$fixture/run.sh" play VICTORY_GPU_GUARD=1 GPU_GUARD_PERCENT=0
child_once
cp "$tmp/systemd-run" "$bin/systemd-run"
export PROBE_EXIT=1
check 'guard rejects an unusable user manager' 1 bash "$fixture/run.sh" play VICTORY_GPU_GUARD=1
[ ! -s "$CALLS" ]
grep -q 'GPU memory guard needs a working systemd user scope' "$tmp/stdout"
export PROBE_EXIT=0
rm "$bin/systemctl"
check 'guard requires systemctl as well as a scope' 1 bash "$fixture/run.sh" play VICTORY_GPU_GUARD=1
[ ! -s "$CALLS" ]
grep -q 'GPU memory guard needs a working systemd user scope and systemctl' "$tmp/stdout"
cp "$tmp/systemctl" "$bin/systemctl"
check 'guard with a working systemd scope still launches' 37 bash "$fixture/run.sh" play VICTORY_GPU_GUARD=1
child_once
grep -q -- '--unit um-play-.*MemoryMax=24576M.*MemorySwapMax=2G' "$SCOPE_ARGS"
rm "$bin/systemd-run"

cp "$tmp/no-wait" "$bin/sleep"
cp "$tmp/no-wait" "$bin/sync"
export TEST_RESTART=1
check 'restart without systemd skips systemctl' 37 bash "$fixture/run.sh" play
[ "$(wc_count "$CALLS")" = 2 ]
[ ! -s "$SYSTEMCTL_CALLS" ]
echo 'All launcher checks passed.'
