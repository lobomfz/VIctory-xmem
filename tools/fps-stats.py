#!/usr/bin/env python3
"""Frametime and fps statistics from a VIctory run log.

Parses the per-frame "present timing" lines (victory_gpu::framegen, written
when VICTORY_PRESENT_TIMING=1, the 2026-12-03+ log format). Prints frametime
percentiles, 1%/0.1% lows, fps over 1 s windows and the frametime-derived
fps convention, time below thresholds, and a per-segment decay table.

Usage: tools/fps-stats.py [LOG] [--window S] [--segment S] [--target MS]
LOG defaults to local/run/last.log. --target defaults to
VICTORY_FRAME_INTERVAL_MS from run.conf, else 33.333.
"""

import argparse
import datetime
import re
import statistics
import sys
from pathlib import Path

ANSI = re.compile(r"\x1B\[[0-9;]*[mK]")
LINE = re.compile(
    r"present timing frame=(\d+)\s+rendered=(\d+)\s+status=(\d+)\s+blocked_us=(\d+)"
    r"\s+interval_us=(?:Some\((\d+)\)|None)\s+generated=(\d+)\s+generation_armed=(\w+)"
    r'\s+kind="(\w+)"'
)
STAMP = re.compile(r"^(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d)")


def default_target(root):
    conf = root / "run.conf"
    if conf.is_file():
        for row in conf.read_text().splitlines():
            if row.startswith("VICTORY_FRAME_INTERVAL_MS="):
                try:
                    return float(row.split("=", 1)[1])
                except ValueError:
                    pass
    return 33.333


def parse(log):
    frames, stamps, intervals, blocked = [], [], [], []
    kinds, failed, generated, none_intervals = {}, 0, 0, 0
    with log.open(errors="replace") as handle:
        for raw in handle:
            if "present timing" not in raw:
                continue
            row = ANSI.sub("", raw)
            mark = STAMP.match(row)
            hit = LINE.search(row)
            if mark is not None:
                stamps.append(mark.group(1))
            if hit is None:
                continue
            frame, rendered, status, block = (int(hit.group(i)) for i in (1, 2, 3, 4))
            frames.append(frame)
            if status != 0:
                failed += 1
            blocked.append(block)
            kinds[hit.group(8)] = kinds.get(hit.group(8), 0) + 1
            generated += int(hit.group(6))
            if hit.group(5):
                ms = int(hit.group(5)) / 1000.0
                intervals.append((mark.group(1) if mark else None, ms))
            else:
                none_intervals += 1
    if not frames:
        raise SystemExit(
            "no 'present timing' lines in %s: the log predates the 2026-12-03"
            " format or the run had VICTORY_PRESENT_TIMING off" % log
        )
    return {
        "frames": frames,
        "stamps": stamps,
        "intervals": intervals,
        "blocked": blocked,
        "kinds": kinds,
        "failed": failed,
        "generated": generated,
        "none_intervals": none_intervals,
    }


def percentile(sorted_values, q):
    return sorted_values[min(len(sorted_values) - 1, max(0, round(q * (len(sorted_values) - 1))))]


def worst_high_mean(sorted_values, fraction):
    """Mean of the worst (largest) values: frametime lows."""
    count = max(1, int(len(sorted_values) * fraction))
    return sum(sorted_values[-count:]) / count


def worst_low_mean(sorted_values, fraction):
    """Mean of the worst (smallest) values: fps lows."""
    count = max(1, int(len(sorted_values) * fraction))
    return sum(sorted_values[:count]) / count


def main():
    root = Path(__file__).resolve().parent.parent
    parser = argparse.ArgumentParser(description="Frametime and fps statistics from a VIctory run log.")
    parser.add_argument("log", nargs="?", default=str(root / "local/run/last.log"))
    parser.add_argument("--window", type=float, default=1.0, help="fps window seconds (1)")
    parser.add_argument("--segment", type=float, default=300.0, help="decay table seconds (300)")
    parser.add_argument("--target", type=float, default=default_target(root), help="frame budget ms")
    args = parser.parse_args()

    log = Path(args.log)
    if not log.is_file():
        raise SystemExit("no log: %s" % log)
    data = parse(log)
    intervals = sorted(ms for _, ms in data["intervals"])
    count = len(intervals)
    target_fps = 1000.0 / args.target

    stamps = data["stamps"]
    first = stamps[0] if stamps else "?"
    last = stamps[-1] if stamps else "?"
    frames_max = max(data["frames"])
    print(
        "session %s -> %s: %d frames (frame# %d), %d timing samples,"
        " %d without interval, %d failed presents, kinds=%s, generated=%d"
        % (
            first,
            last,
            len(data["frames"]),
            frames_max,
            count,
            data["none_intervals"],
            data["failed"],
            data["kinds"] or "-",
            data["generated"],
        )
    )
    block = sorted(data["blocked"])
    print(
        "present block_us: avg=%.0f median=%.0f p99=%d max=%d"
        % (sum(block) / len(block), statistics.median(block), percentile(block, 0.99), block[-1])
    )

    avg = sum(intervals) / count
    median = percentile(intervals, 0.5)
    print("\nframetime ms (present-to-present):")
    print(
        "  avg=%.2f median=%.2f min=%.2f max=%.2f"
        % (avg, median, intervals[0], intervals[-1])
    )
    print(
        "  p90=%.2f p95=%.2f p99=%.2f p99.9=%.2f"
        % tuple(percentile(intervals, q) for q in (0.90, 0.95, 0.99, 0.999))
    )
    one_low = worst_high_mean(intervals, 0.01)
    tenth_low = worst_high_mean(intervals, 0.001)
    print(
        "  1%% low=%.2f ms = %.2f fps   0.1%% low=%.2f ms = %.2f fps"
        % (one_low, 1000.0 / one_low, tenth_low, 1000.0 / tenth_low)
    )
    print("  as fps: avg=%.2f median=%.2f" % (1000.0 / avg, 1000.0 / median))

    print("\nframetime histogram (target %.3f ms):" % args.target)
    edges = [0.0]
    for factor in (0.6, 0.9, 1.0, 1.02, 1.1, 1.25, 1.5, 2.0, 3.0, 6.0):
        edges.append(args.target * factor)
    edges.append(float("inf"))
    for lo, hi in zip(edges, edges[1:]):
        bucket = sum(1 for ms in intervals if lo <= ms < hi)
        if bucket:
            bar = "#" * max(1, round(60 * bucket / count))
            print("  %7.1f-%7.1f: %6d  %s" % (lo, hi, bucket, bar))
    print("\nframes over target:")
    for factor in (1.0, 1.1, 1.2, 1.5, 3.0):
        over = sum(1 for ms in intervals if ms > args.target * factor)
        print("  >%6.1f ms: %5d = %5.2f%%" % (args.target * factor, over, 100.0 * over / count))

    moments = []
    origin_text = next((stamp for stamp, _ms in data["intervals"] if stamp), None)
    if origin_text is None:
        raise SystemExit("present timing lines carry no timestamps; cannot build time series")
    origin = datetime.datetime.fromisoformat(origin_text)
    for stamp, _ms in data["intervals"]:
        moment = (datetime.datetime.fromisoformat(stamp) - origin).total_seconds() if stamp else 0.0
        moments.append(moment)
    span = max(1.0, moments[-1])
    per_window = {}
    for second, _ms in zip(moments, data["intervals"]):
        per_window[int(second // args.window)] = per_window.get(int(second // args.window), 0) + 1
    series = [per_window.get(slot, 0) / args.window for slot in range(int(span // args.window) + 1)]
    window_sorted = sorted(series)
    window_avg = sum(series) / len(series)
    print(
        "\nfps over %.1f s windows (%d windows): avg=%.2f median=%.2f min=%.2f max=%.2f"
        % (args.window, len(series), window_avg, statistics.median(series), window_sorted[0], window_sorted[-1])
    )
    print(
        "  p95=%.2f p99=%.2f  1%% low=%.2f fps  0.1%% low=%.2f fps"
        % (
            percentile(window_sorted, 0.95),
            percentile(window_sorted, 0.99),
            worst_low_mean(window_sorted, 0.01),
            worst_low_mean(window_sorted, 0.001),
        )
    )
    print("  frames/duration avg=%.2f fps; 1000/mean(worst 1%% frametimes)=%.2f fps" % (len(data["frames"]) / span, 1000.0 / one_low))
    print("\ntime below threshold (share of windows):")
    for factor in (0.5, 2 / 3, 0.85, 0.95):
        limit = target_fps * factor
        under = sum(1 for value in series if value < limit)
        print("  <%5.1f fps: %5d = %5.2f%%" % (limit, under, 100.0 * under / len(series)))

    ft_slots = {}
    for second, (_stamp, ms) in zip(moments, data["intervals"]):
        ft_slots.setdefault(int(second // args.segment), []).append(ms)
    fps_slots = {}
    for index, value in enumerate(series):
        fps_slots.setdefault(int(index * args.window // args.segment), []).append(value)
    print(
        "\nper-%d s: frametime median/max ms, windowed fps avg/min:"
        % int(args.segment)
    )
    for slot in sorted(fps_slots):
        ft = sorted(ft_slots.get(slot, []))
        windows = sorted(fps_slots[slot])
        print(
            "  +%02d-%02dm: ms median=%6.2f max=%7.2f   fps avg=%6.2f min=%5.2f  n=%d s"
            % (
                slot * args.segment / 60,
                (slot + 1) * args.segment / 60,
                percentile(ft, 0.5) if ft else 0.0,
                ft[-1] if ft else 0.0,
                sum(windows) / len(windows),
                windows[0],
                len(windows),
            )
        )
    print(
        "\nnotes: min below 1 ms is a double-present artifact; max sits at the"
        " worst stall; windowed fps min can be 0 during a stall or exit"
    )


if __name__ == "__main__":
    main()
