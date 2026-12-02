"""Real-time priority for the game's audio threads while it plays.

When the CPU is saturated (an 8-core CPU in an open world), the title's audio
mixer, a thread Windows calls time-critical and Wine runs at nice -11, waited
over 100 ms a second for a core: its buffer ran dry and the sound crackled
with every frame-rate dip. Nice does not bound that wait under a busy
scheduler (sched_ext schedulers included); SCHED_RR does, and it is what
PipeWire gives its own audio threads. Moved to SCHED_RR, the same thread
waited 0.1 ms a second and the crackle was gone (play-20261202-033914).

Every second this looks at the threads of the game and moves to SCHED_RR
(priority AUDIO_RT_PRIO, 10 by default: below PipeWire's own threads):
- our XMA and XApu decoders, by name;
- up to 6 other threads at Windows time-critical priority (nice -11 or below)
  that wake at least 100 times a second and use under 15% of a core: the
  title's mixer and its feeders, and Wine's audio driver timer.
A promoted thread that comes to use over 40% of a core (90% for our decoders,
which decode Opus in bursts) is put back at once and never promoted again:
where the kernel's real-time throttling is off, a spinning real-time thread
would keep its core.

Setting SCHED_RR needs a real-time limit (`ulimit -r`) of at least
AUDIO_RT_PRIO, as the `audio` or `realtime` group gives on most distributions.

Usage: python3 audio-rt.py <log dir> [<scope unit, e.g. um-play-1234.scope>]
run.sh starts it for `play` with the unit it is about to start; without one,
it waits for the next um-play-*.scope. It writes <log dir>/audio-rt-<utc>.log
and ends with the session.
"""

import datetime
import glob
import os
import sys
import time

OUT_DIR = sys.argv[1] if len(sys.argv) > 1 else "."
UNIT = sys.argv[2] if len(sys.argv) > 2 else "um-play-*.scope"
RT_PRIO = int(os.environ.get("AUDIO_RT_PRIO", "10"))
WINDOW_S = 1.0
CANDIDATE_CPU = 0.15
MIN_WAKEUPS = 100
MOST_TITLE_THREADS = 6
OURS = ("victory XMA", "victory XApu")
MAX_CPU_OURS = 0.90
MAX_CPU_OTHERS = 0.40
# A named unit is started right after us; any session at all may be hours off.
WAIT_LIMIT_S = 120 if len(sys.argv) > 2 else 4 * 3600


def read(path):
    try:
        with open(path) as f:
            return f.read()
    except OSError:
        return ""


def find_scope():
    for base in (
        "/sys/fs/cgroup/user.slice/user-*.slice/user@*.service/*/",
        "/sys/fs/cgroup/user.slice/user-*.slice/user@*.service/",
    ):
        hits = glob.glob(base + UNIT)
        if hits:
            return hits[0]
    return None


def game_pid(scope):
    """The game is the process of the scope with the most threads (Wine names it "main")."""
    best, most = None, -1
    for pid in read(scope + "/cgroup.procs").split():
        n = len(glob.glob(f"/proc/{pid}/task/*"))
        if n > most:
            best, most = pid, n
    return best, most


def snapshot(pid):
    out = {}
    for tdir in glob.glob(f"/proc/{pid}/task/*"):
        tid = int(tdir.rsplit("/", 1)[1])
        st = read(tdir + "/stat")
        sched = read(tdir + "/schedstat").split()
        status = read(tdir + "/status")
        if not st or len(sched) < 2 or not status:
            continue
        rest = st[st.rfind(")") + 2:].split()
        vcs, cpus = 0, ""
        for line in status.splitlines():
            if line.startswith("voluntary_ctxt_switches:"):
                vcs = int(line.split(":", 1)[1])
            elif line.startswith("Cpus_allowed_list:"):
                cpus = line.split(":", 1)[1].strip()
        out[tid] = {
            "comm": read(tdir + "/comm").strip() or "?",
            "nice": int(rest[16]),
            "policy": int(rest[38]),
            "cpus": cpus,
            "vcs": vcs,
            "run_ns": int(sched[0]),
            "wait_ns": int(sched[1]),
        }
    return out


def rt_limit(pid):
    for line in read(f"/proc/{pid}/limits").splitlines():
        if line.startswith("Max realtime priority"):
            return line.split()[3]
    return "?"


def now():
    return datetime.datetime.now(datetime.timezone.utc).strftime("%H:%M:%S")


def main():
    started = time.time()
    scope = find_scope()
    while scope is None:
        if time.time() - started > WAIT_LIMIT_S:
            print(f"audio-rt: no {UNIT} appeared; nothing done", flush=True)
            return
        time.sleep(1)
        scope = find_scope()
    pid = None
    for _ in range(300):
        pid, n = game_pid(scope)
        if pid and n >= 40:
            break
        if not os.path.isdir(scope):
            return
        time.sleep(1)
    stamp = datetime.datetime.now(datetime.timezone.utc).strftime("%Y%m%d-%H%M%S")
    path = os.path.join(OUT_DIR, f"audio-rt-{stamp}.log")
    print(f"audio-rt: audio threads of pid {pid} at SCHED_RR {RT_PRIO}; log {path}", flush=True)
    promoted, banned = {}, set()
    census_done, hinted = False, False
    session_start = time.time()
    prev, prev_t = snapshot(pid), time.time()
    with open(path, "w") as log:
        log.write(f"# {scope} pid {pid}; SCHED_RR {RT_PRIO}; times UTC\n")
        while os.path.isdir(scope) and os.path.isdir(f"/proc/{pid}"):
            time.sleep(WINDOW_S)
            cur, t = snapshot(pid), time.time()
            dt = t - prev_t
            rate = {}
            for tid, c in cur.items():
                p = prev.get(tid)
                if p:
                    rate[tid] = (
                        (c["run_ns"] - p["run_ns"]) / 1e9 / dt,
                        (c["vcs"] - p["vcs"]) / dt,
                        (c["wait_ns"] - p["wait_ns"]) / 1e6 / dt,
                    )
            # Put back any promoted thread that came to burn a core.
            for tid in list(promoted):
                if tid not in cur:
                    del promoted[tid]
                    continue
                ours = cur[tid]["comm"].startswith(OURS)
                cpu = rate.get(tid, (0, 0, 0))[0]
                if cpu > (MAX_CPU_OURS if ours else MAX_CPU_OTHERS):
                    try:
                        os.sched_setscheduler(tid, os.SCHED_OTHER, os.sched_param(0))
                    except OSError as e:
                        log.write(f"{now()} could not put back {tid}: {e}\n")
                    banned.add(tid)
                    del promoted[tid]
                    log.write(f"{now()} PUT BACK {tid} {cur[tid]['comm']}: {cpu:.0%} of a core\n")
            # Promote what looks like audio.
            title_threads = sum(1 for comm in promoted.values() if not comm.startswith(OURS))
            for tid, c in cur.items():
                if tid in promoted or tid in banned or tid not in rate:
                    continue
                cpu, wake, wait = rate[tid]
                ours = c["comm"].startswith(OURS)
                if ours:
                    if cpu > MAX_CPU_OURS:
                        continue
                else:
                    if title_threads >= MOST_TITLE_THREADS:
                        continue
                    if not (c["nice"] <= -11 and wake >= MIN_WAKEUPS and cpu < CANDIDATE_CPU):
                        continue
                try:
                    os.sched_setscheduler(tid, os.SCHED_RR, os.sched_param(RT_PRIO))
                except OSError as e:
                    banned.add(tid)
                    log.write(f"{now()} could not promote {tid} {c['comm']}: {e}\n")
                    if not hinted:
                        hinted = True
                        print(
                            f"audio-rt: real-time priority refused ({e.strerror}); "
                            f"a real-time limit of {RT_PRIO} or more is needed "
                            f"(the game's: {rt_limit(pid)})",
                            flush=True,
                        )
                    continue
                promoted[tid] = c["comm"]
                if not ours:
                    title_threads += 1
                log.write(
                    f"{now()} PROMOTED {tid} {c['comm']} cpus[{c['cpus']}] nice {c['nice']}: "
                    f"{cpu:.1%} of a core, {wake:.0f} wakeups/s, waited {wait:.0f} ms/s\n"
                )
            if promoted:
                parts = []
                for tid, comm in promoted.items():
                    cpu, wake, wait = rate.get(tid, (0, 0, 0))
                    parts.append(f"{comm}/{tid} {cpu:.1%} {wake:.0f}/s wait {wait:.1f}ms/s")
                busy = sum(r[0] for r in rate.values())
                log.write(f"{now()} cores={busy:.1f} | " + "; ".join(parts) + "\n")
            if not census_done and t - session_start > 90:
                census_done = True
                log.write("# census: tid comm cpus nice policy cpu wakeups/s runq_wait_ms/s\n")
                for tid, (cpu, wake, wait) in sorted(rate.items(), key=lambda kv: -kv[1][1])[:40]:
                    c = cur[tid]
                    log.write(
                        f"#   {tid} {c['comm']} [{c['cpus']}] n{c['nice']} p{c['policy']} "
                        f"{cpu:.1%} {wake:.0f} {wait:.0f}\n"
                    )
            log.flush()
            prev, prev_t = cur, t


main()
