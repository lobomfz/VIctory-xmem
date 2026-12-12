#!/bin/bash
# Game-session handling. On systemd hosts this only forwards to the same
# systemctl calls run.sh always made. On every other init it keeps pid files in
# local/run/sessions/ and limits memory with a cgroup v2 child (exact, kernel
# enforced) or, when none is writable, a watchdog on the sessions's PSS.
#
#   session.sh systemd                 exit 0 on a systemd host
#   session.sh list                    live um-*.scope names, one per line
#   session.sh active NAME             exit 0 when NAME (um-*.scope|service) is alive
#   session.sh stop NAME...            stop them (TERM, then KILL after 10 s)
#   session.sh run NAME MEM SWAP HIGH [--idle] [--bg LOG] [--env K=V] -- CMD...
#                                      non-systemd only; MEM/SWAP/HIGH in MiB or K/M/G, "-" = none
set -u
root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
dir=${VICTORY_STATE:-$root/local}/run/sessions

is_systemd() {
  [ -d /run/systemd/system ] && command -v systemctl >/dev/null 2>&1 &&
    systemctl --user show-environment >/dev/null 2>&1
}
valid() { [[ $1 =~ ^um-[A-Za-z0-9._-]+\.(scope|service)$ ]]; }
mib() {
  case $1 in
    -|"") echo -;;
    *[Kk]) echo $((${1%?} / 1024));;
    *[Mm]) echo "${1%?}";;
    *[Gg]) echo $((${1%?} * 1024));;
    *) echo "$1";;
  esac
}
pid_of() { cat "$dir/$1.pid" 2>/dev/null; }
alive() {
  local p; p=$(pid_of "$1")
  [[ $p =~ ^[0-9]+$ ]] && [ -d "/proc/$p" ] && ! grep -q '^State:[[:space:]]*Z' "/proc/$p/status" 2>/dev/null
}
# Every process of the session: the cgroup's, else the ones in its own session id.
members() {
  local cg; cg=$(cat "$dir/$1.cg" 2>/dev/null)
  if [ -n "$cg" ] && [ -r "$cg/cgroup.procs" ]; then cat "$cg/cgroup.procs"
  else ps -e -o pid=,sid= | awk -v s="$(pid_of "$1")" '$2==s{print $1}'; fi
}
stop_one() {
  local n=$1 m i cg
  valid "$n" || { echo "not a session name: $n" >&2; return 1; }
  if alive "$n"; then
    m=$(members "$n"); kill -TERM $m 2>/dev/null
    for i in $(seq 20); do alive "$n" || break; sleep 0.5; done
    if alive "$n"; then
      cg=$(cat "$dir/$n.cg" 2>/dev/null)
      if [ -w "${cg:-/nonexistent}/cgroup.kill" ]; then echo 1 > "$cg/cgroup.kill"
      else kill -KILL $(members "$n") 2>/dev/null; fi
    fi
  fi
  cleanup "$n"
}
cleanup() {
  local cg; cg=$(cat "$dir/$1.cg" 2>/dev/null)
  [ -z "$cg" ] || rmdir "$cg" 2>/dev/null
  rm -f "$dir/$1.pid" "$dir/$1.cg"
}
# Writable cgroup v2 directory with the memory controller, or nothing.
cgroup_parent() {
  local base
  [ -f /sys/fs/cgroup/cgroup.controllers ] || return 1
  base=/sys/fs/cgroup$(awk -F: '$1=="0"{print $3}' /proc/self/cgroup)
  [ -w "$base/cgroup.procs" ] && grep -qw memory "$base/cgroup.controllers" 2>/dev/null && echo "$base"
}
# Stop the session when its summed PSS passes the cap (RSS would double-count shared pages).
watchdog() {
  local n=$1 cap=$2 kb p
  while alive "$n"; do
    kb=0
    for p in $(members "$n"); do kb=$((kb + $(awk '/^Pss:/{s+=$2} END{print s+0}' "/proc/$p/smaps_rollup" 2>/dev/null))); done
    if (( kb / 1024 > cap )); then
      echo "session.sh: $n uses $((kb / 1024)) MiB, over its $cap MiB cap: stopping it" >&2
      stop_one "$n"; return
    fi
    sleep 2
  done
}

run() {
  local n=$1 mem swap high idle=0 log= envs=() cg= pre=() child
  mem=$(mib "$2"); swap=$(mib "$3"); high=$(mib "$4"); shift 4
  while [ "$#" -gt 0 ]; do
    case $1 in --idle) idle=1;; --bg) log=$2; shift;; --env) envs+=("$2"); shift;; --) shift; break;; *) return 2;; esac
    shift
  done
  valid "$n" && [ "$#" -gt 0 ] || { echo "session.sh run: bad name or no command" >&2; return 2; }
  mkdir -p "$dir"
  alive "$n" && { echo "$n is already running" >&2; return 1; }
  if [ "$idle" = 1 ]; then
    pre=(nice -n 19)
    chrt -i 0 true 2>/dev/null && pre+=(chrt -i 0)
    command -v ionice >/dev/null && pre+=(ionice -c 3)
  fi
  local parent
  if parent=$(cgroup_parent) && cg=$parent/$n && mkdir "$cg" 2>/dev/null; then
    echo "$cg" > "$dir/$n.cg"
    [[ $mem =~ ^[0-9]+$ ]] && echo $((mem * 1048576)) > "$cg/memory.max"
    [[ $high =~ ^[0-9]+$ ]] && echo $((high * 1048576)) > "$cg/memory.high"
    [[ $swap =~ ^[0-9]+$ ]] && echo $((swap * 1048576)) > "$cg/memory.swap.max"
  else
    cg=
    [[ $mem =~ ^[0-9]+$ ]] && echo "note: no systemd and no writable cgroup v2: the $mem MiB cap is enforced by a watchdog (swap and the soft limit are not)" >&2
  fi
  launch() {
    echo "$BASHPID" > "$dir/$n.pid"
    [ -z "$cg" ] || echo "$BASHPID" > "$cg/cgroup.procs"
    local k; for k in ${envs[@]+"${envs[@]}"}; do export "$k"; done
    exec setsid ${pre[@]+"${pre[@]}"} "$@"   # its own session id: what members() follows without a cgroup
  }
  if [ -n "$log" ]; then
    ( launch "$@" ) </dev/null >> "$log" 2>&1 &
    child=$!; disown
    for _ in $(seq 20); do alive "$n" && break; sleep 0.1; done
    ( while kill -0 "$child" 2>/dev/null; do sleep 2; done; cleanup "$n" ) </dev/null >/dev/null 2>&1 &
    disown
    [ -z "$cg" ] && [[ $mem =~ ^[0-9]+$ ]] && { watchdog "$n" "$mem" </dev/null >> "$log" 2>&1 & disown; }
    return 0
  fi
  ( launch "$@" ) &
  child=$!
  [ -z "$cg" ] && [[ $mem =~ ^[0-9]+$ ]] && { watchdog "$n" "$mem" & }
  trap 'stop_one "$n"' INT TERM HUP
  wait "$child"; local code=$?
  while kill -0 "$child" 2>/dev/null; do wait "$child"; code=$?; done   # a trapped signal ends the first wait early
  cleanup "$n"
  return "$code"
}

cmd=${1:-}; [ "$#" -gt 0 ] && shift
case $cmd in
  systemd) is_systemd;;
  list)
    if is_systemd; then
      systemctl --user list-units --state=active --no-legend --plain 'um-*.scope' 2>/dev/null | awk '{print $1}'
    else
      shopt -s nullglob
      for f in "$dir"/um-*.scope.pid; do n=$(basename "$f" .pid); if alive "$n"; then echo "$n"; else cleanup "$n"; fi; done
    fi;;
  active)
    valid "${1:-}" || exit 2
    if is_systemd; then systemctl --user is-active -q "$1" 2>/dev/null; else alive "$1"; fi;;
  stop)
    if is_systemd; then systemctl --user stop "$@"
    else rc=0; for n in "$@"; do stop_one "$n" || rc=1; done; exit $rc; fi;;
  run) run "$@";;
  *) echo "usage: session.sh systemd|list|active|stop|run (see the header)" >&2; exit 2;;
esac
