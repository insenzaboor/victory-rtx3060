#!/usr/bin/env python3
"""Memory trend of a run: what grows and what plateaus.

Parses the periodic memory lines of `crates/victory-gpu/src/copystat.rs`
(and the video-memory line of `host.rs`, the card-heap line of `pool.rs`,
the descriptor-heap line of `layout_probe.rs`) out of one or more `.err`
logs into a time series per bucket, and prints for each bucket its value
when the world is loaded, its last value, the least-squares slope after the
world loads and the slope of the last half (MB per minute, or items per
minute for counts), so a leak (late slope about as steep as the whole) stands
apart from a bucket that plateaus (late slope near zero).

    python tools/mem-trend.py LOG.err [LOG.err ...]
        [--load-min M]       minutes after the first memory line taken as
                             "the world is loaded" (default: auto, the first
                             sample, at least a minute in, after which
                             private bytes grow less than --load-rate
                             (default 1000) MB/min over the next minute)
        [--all]              every bucket, not only the ones that move
        [--counts]           counts (alive items) too, not only MB
        [--csv OUT.csv]      the whole series, one row per sample and log
        [--resources resources.log --tz-hours -5]
                             the system-side samples of the run's window
                             (Victory private / working set) beside them
        [--summary]          one table over all logs (median slopes)
        [--series BUCKET]    that bucket's samples (minutes:value), repeatable

Buckets marked `cumulative` count since the start (made, let go): their
slope is a rate, not a leak by itself.
"""

from __future__ import annotations

import argparse
import csv
import datetime as dt
import re
import statistics
import sys
from collections import defaultdict

TS = re.compile(r"^(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(?:\.\d+)?)Z")
N = r"(-?\d+(?:\.\d+)?)"

# (line marker, [(bucket, regex with one group, unit, cumulative)])
# unit "MB" or "n" (a count). Each regex is searched in the line's text
# after the marker.
RULES: list[tuple[str, list[tuple[str, str, str, bool]]]] = [
    (
        "copystat: memory: ",
        [
            ("private", rf"^{N} MB private", "MB", False),
            ("working set", rf"\({N} MB of it in memory", "MB", False),
            ("PC free", rf"the PC has {N} MB free", "MB", False),
            ("title-memory copies", rf"host copies of title memory: \d+ alive {N} MB", "MB", False),
            ("title-memory copies (n)", rf"host copies of title memory: {N} alive", "n", False),
            ("windows outside buffers", rf"of them \d+ windows outside buffers {N} MB", "MB", False),
            ("windows outside buffers (n)", rf"of them {N} windows outside buffers", "n", False),
            ("snapshot buffers", rf"snapshot buffers kept: \d+ reserving {N} MB", "MB", False),
            ("texture staging alive", rf"staging of textures: \d+ alive {N} MB", "MB", False),
            ("host textures", rf"host textures: \d+ alive {N} MB", "MB", False),
            ("host textures (n)", rf"host textures: {N} alive", "n", False),
            ("placed in title memory (n)", rf"MB, {N} placed in title memory", "n", True),
            ("made upload buffers", rf"made so far: \d+ upload buffers {N} MB", "MB", True),
            ("made shared buffers", rf"\d+ shared buffers {N} MB", "MB", True),
            ("made card buffers", rf"\d+ card buffers {N} MB", "MB", True),
        ],
    ),
    (
        "copystat: memory kept beside the lines below: ",
        [
            ("shader containers", rf"shader containers {N} MB", "MB", False),
            ("shader containers (n)", rf"^{N} shader containers", "n", False),
            ("translations", rf"translations {N} MB", "MB", False),
            ("translations (n)", rf"{N} translations", "n", False),
            ("pipeline library file", rf"pipeline library's file {N} MB", "MB", False),
            ("pipeline library last save", rf"last save wrote {N} MB", "MB", False),
        ],
    ),
    (
        "copystat: memory of textures: ",
        [
            ("textures without host copy (title)", rf"no host copy yet \({N} MB of title memory", "MB", False),
            ("render-target copies", rf"renders to or writes: \d+ alive {N} MB", "MB", False),
            ("render-target copies (n)", rf"renders to or writes: {N} alive", "n", False),
            ("title-fill copies", rf"the title fills: \d+ alive {N} MB", "MB", False),
            ("title-fill copies (n)", rf"the title fills: {N} alive", "n", False),
            ("title-fill let go", rf"let go {N} MB and", "MB", True),
            ("title-fill made again", rf"made again {N} MB", "MB", True),
            ("host copies made (n)", rf"{N} host copies made in all", "n", True),
            ("passes without room (n)", rf"lack of room: {N}", "n", True),
            ("card in use", rf"the card: {N} MB in use", "MB", False),
            ("card budget", rf"of a budget of {N} MB", "MB", False),
            ("card shared in use", rf"{N} MB of the PC's memory shared with it in use", "MB", False),
        ],
    ),
    (
        "copystat: memory in blocks",
        [
            ("texture pool blocks", rf"{N} MB of textures", "MB", False),
            ("texture staging blocks", rf"{N} MB of their staging", "MB", False),
        ],
    ),
    (
        "copystat: host copies the sweep never lets go: ",
        [
            ("sweep-exempt targets", rf"renders to or writes {N} MB", "MB", False),
            ("sweep-exempt unmapped", rf"not mapped now {N} MB", "MB", False),
            ("sweep-exempt unused 30 s", rf"list and no slot {N} MB", "MB", False),
            ("sweep-exempt host-copied fills", rf"copied into {N} MB", "MB", False),
        ],
    ),
    (
        "copystat: memory let go since the start: ",
        [
            ("windows let go", rf"windows outside buffers {N} MB", "MB", True),
            ("staging let go", rf"staging buffers {N} MB", "MB", True),
            ("window spans", rf"of the windows alive, {N} MB lie between", "MB", False),
        ],
    ),
    (
        "copystat: memory, what holds it: ",
        [
            ("host lists alive (n)", rf"^{N} host lists alive", "n", False),
            ("list scratch", rf"scratch memory: \d+ chunks {N} MB", "MB", False),
            ("list scratch spare", rf"them \d+ chunks {N} MB\s+spare", "MB", False),
            ("lists' other uploads", rf"upload\s+buffers: \d+ alive {N} MB", "MB", False),
            ("window pages ever copied", rf"KiB\): {N} MB of their", "MB", False),
            ("windows shown by slots", rf"\d+ shown by descriptor slots {N} MB", "MB", False),
            ("windows held by lists", rf"\d+ held by lists or the pass\s+over the heap {N} MB", "MB", False),
            ("windows without length", rf"\d+ asked for without a length {N} MB", "MB", False),
            ("distinct views", rf"kept: \d+ \(\d+ free\) {N} MB", "MB", False),
            ("distinct views (n)", rf"kept: {N} \(", "n", False),
            ("our heap", rf"our own allocations: {N} MB", "MB", False),
            ("our heap blocks (n)", rf"our own allocations: \S+ MB in {N} blocks", "n", False),
            ("our heap <4K", rf"under 4 KiB\s+{N} MB", "MB", False),
            ("our heap <64K", rf"to 64 KiB {N} MB", "MB", False),
            ("our heap <1M", rf"to 1 MiB {N} MB", "MB", False),
            ("our heap larger", rf"larger {N} MB", "MB", False),
        ],
    ),
    (
        "copystat: memory, more: ",
        [
            ("placed view shapes (n)", rf"shapes of placed views kept: {N}", "n", False),
            ("host lists made (n)", rf"host lists: {N} made", "n", True),
            ("preludes made (n)", rf"{N} preludes made for them", "n", True),
            ("private grown making lists", rf"private bytes grew {N} MB", "MB", True),
            ("depth twins", rf"twins of depth textures: {N} MB", "MB", False),
            ("placed copies over unmapped", rf"\(estimate\): {N} MB", "MB", False),
            ("pipeline library let go", rf"let go from memory so far: {N} MB", "MB", True),
        ],
    ),
    (
        "copystat: memory, windows: ",
        [
            ("windows' title memory", rf"lie over {N} MB of title memory", "MB", False),
            ("lists never reset (n)", rf"since they were made: {N}", "n", False),
        ],
    ),
    (
        "copystat: memory, ours by kind",
        [
            ("ours: copies of windows", rf"copies of windows \(CPU side\) {N}", "MB", False),
            ("ours: copies of title buffers", rf"copies of title buffers \(CPU side\) {N}", "MB", False),
            ("ours: shared heaps unused", rf"shared heaps unused {N}", "MB", False),
            ("ours: upload heaps unused", rf"upload heaps unused {N}", "MB", False),
            ("ours: texture staging blocks", rf"texture staging blocks {N}", "MB", False),
            ("ours: list scratch", rf"list scratch {N}", "MB", False),
            ("ours: lists' other uploads", rf"lists' other uploads {N}", "MB", False),
            ("ours: our heap", rf"our heap {N}", "MB", False),
            ("ours: in all", rf"in all {N} of", "MB", False),
            ("rest (title heaps, driver, runtime)", rf"the rest {N} is", "MB", False),
            ("ours: copies with a card side", rf"of the copies {N} MB have a card side", "MB", False),
            ("lists alive (n)", rf"host lists {N} alive", "n", False),
            ("lists idle (n)", rf"alive, {N} idle", "n", False),
            ("preludes spare (n)", rf"preludes made, {N} spare", "n", False),
            ("card shared not in kinds", rf"{N} MB of that not in the kinds", "MB", False),
        ],
    ),
    (
        "host: video memory as the system counts it, with the memory line",
        [
            ("VRAM local in use", rf"the card's own: budget \d+ MB, in use {N} MB", "MB", False),
            ("VRAM local budget", rf"the card's own: budget {N} MB", "MB", False),
            ("VRAM shared in use", rf"shared with the card: budget \d+ MB, in use {N} MB", "MB", False),
        ],
    ),
    (
        "pool: card buffers placed in heaps",
        [
            ("card heaps now", rf"\d+ now \({N} MB\)", "MB", False),
            ("card heap buffers", rf"buffers in them now, in {N} MB", "MB", False),
        ],
    ),
    (
        "layout probe: allocations, descriptor heap: ",
        [
            ("title descriptor heap (title)", rf"^\d+ of {N} MB", "MB", False),
        ],
    ),
]

# Lines printed when something happens, not every 30 s: their buckets are
# taken at each memory sample as the last value printed before it.
EVENT_MARKERS = {"pool: card buffers placed in heaps"}

COMPILED = [(marker, [(b, re.compile(rx), u, c) for b, rx, u, c in rules]) for marker, rules in RULES]
UNITS: dict[str, str] = {}
CUMULATIVE: dict[str, bool] = {}
ORDER: list[str] = []
EVENT_BUCKETS: set[str] = set()
for marker, rules in RULES:
    for b, _, u, c in rules:
        UNITS[b] = u
        CUMULATIVE[b] = c
        ORDER.append(b)
        if marker in EVENT_MARKERS:
            EVENT_BUCKETS.add(b)


def resample(events: list[tuple[float, float]], times: list[float]) -> list[tuple[float, float]]:
    """A step series (value of the last event at or before each time)."""
    out, i, last = [], 0, None
    for t in times:
        while i < len(events) and events[i][0] <= t:
            last = events[i][1]
            i += 1
        if last is not None:
            out.append((t, last))
    return out


def parse_time(text: str) -> dt.datetime:
    # Python's fromisoformat takes at most 6 fraction digits.
    if "." in text:
        head, frac = text.split(".")
        text = head + "." + frac[:6]
    return dt.datetime.fromisoformat(text).replace(tzinfo=dt.timezone.utc)


def parse(path: str) -> dict[str, list[tuple[float, float]]]:
    """Bucket -> [(minutes since the first memory line, value)]."""
    series: dict[str, list[tuple[float, float]]] = defaultdict(list)
    start: dt.datetime | None = None
    with open(path, encoding="utf-8", errors="replace") as f:
        for line in f:
            if "memory" not in line and "descriptor heap" not in line and "card buffers placed" not in line:
                continue
            for marker, rules in COMPILED:
                at = line.find(marker)
                if at < 0:
                    continue
                m = TS.match(line)
                if not m:
                    break
                t = parse_time(m.group(1))
                if start is None:
                    start = t
                minutes = (t - start).total_seconds() / 60.0
                rest = line[at + len(marker):]
                # "memory: " also begins "memory, ..."; the marker has the colon.
                for bucket, rx, _, _ in rules:
                    hit = rx.search(rest)
                    if hit:
                        series[bucket].append((minutes, float(hit.group(1))))
                break
    times = [t for t, _ in series.get("private", [])]
    for bucket in EVENT_BUCKETS:
        if bucket in series:
            series[bucket] = resample(series[bucket], times)
    series["_start"] = [(0.0, start.timestamp() if start else 0.0)]
    return series


def slope(points: list[tuple[float, float]]) -> float | None:
    """Least squares, value per minute."""
    if len(points) < 3:
        return None
    xs = [p[0] for p in points]
    ys = [p[1] for p in points]
    mx, my = statistics.fmean(xs), statistics.fmean(ys)
    den = sum((x - mx) ** 2 for x in xs)
    if den == 0:
        return None
    return sum((x - mx) * (y - my) for x, y in zip(xs, ys)) / den


def load_time(series, given: float | None, rate: float) -> float:
    """The first sample (at least a minute in) from which private bytes grow
    less than `rate` MB/min over the next minute. Samples jitter by some
    hundreds of MB, the load itself climbs by thousands per minute, so the
    threshold sits between the two. A run that never settles counts from
    2 minutes in."""
    if given is not None:
        return given
    private = series.get("private", [])
    if not private:
        return 0.0
    for i, (t, v) in enumerate(private):
        if t < 1.0:
            continue
        ahead = [p for p in private[i + 1:] if p[0] <= t + 1.1]
        if not ahead:
            break
        t2, v2 = ahead[-1]
        if t2 > t and (v2 - v) / (t2 - t) < rate:
            return t
    return min(2.0, private[-1][0])


def classify(after: float | None, late: float | None, unit: str, cumulative: bool) -> str:
    if after is None or late is None:
        return "-"
    if cumulative:
        return "rate"
    floor = 5.0 if unit == "MB" else 20.0
    if late > floor and late >= 0.4 * max(after, 0):
        return "GROWS"
    if after > floor and late <= floor:
        return "plateau"
    if late < -floor:
        return "falls"
    return "flat"


def table(path: str, series, args) -> list[dict]:
    t0 = load_time(series, args.load_min, args.load_rate)
    rows = []
    for bucket in ORDER:
        pts = series.get(bucket)
        if not pts:
            continue
        unit = UNITS[bucket]
        after = [p for p in pts if p[0] >= t0]
        end = pts[-1][0]
        late = [p for p in after if p[0] >= t0 + (end - t0) / 2]
        if len(late) < 3:
            late = after[-3:]
        s_after, s_late = slope(after), slope(late)
        at_load = after[0][1] if after else None
        rows.append(
            dict(
                log=path,
                bucket=bucket,
                unit=unit,
                cumulative=CUMULATIVE[bucket],
                load_min=t0,
                end_min=end,
                at_load=at_load,
                last=pts[-1][1],
                peak=max(p[1] for p in pts),
                slope_after=s_after,
                slope_late=s_late,
                verdict=classify(s_after, s_late, unit, CUMULATIVE[bucket]),
            )
        )
    return rows


def fmt(v, width=8, prec=1):
    if v is None:
        return "-".rjust(width)
    return f"{v:{width}.{prec}f}"


def show(rows: list[dict], args) -> None:
    if not rows:
        print("  (no memory lines)")
        return
    r0 = rows[0]
    print(f"  world loaded at {r0['load_min']:.1f} min, last sample at {r0['end_min']:.1f} min")
    print(f"  {'bucket':42} {'unit':>4} {'at load':>8} {'last':>8} {'peak':>8} {'/min aft':>8} {'/min late':>9}  verdict")
    for r in rows:
        if r["unit"] == "n" and not args.counts:
            continue
        moving = r["verdict"] in ("GROWS", "falls", "plateau") or (r["cumulative"] and (r["slope_after"] or 0) > 0)
        if not args.all and not moving:
            continue
        tag = " (cumulative)" if r["cumulative"] else ""
        print(
            f"  {r['bucket'][:42]:42} {r['unit']:>4} {fmt(r['at_load'], 8, 0)} {fmt(r['last'], 8, 0)} {fmt(r['peak'], 8, 0)}"
            f" {fmt(r['slope_after'])} {fmt(r['slope_late'], 9)}  {r['verdict']}{tag}"
        )


def resources(path: str, start_utc: float, end_min: float, tz_hours: float):
    """Victory private / working set (GB) from the system-side samples in
    the run's window."""
    pat = re.compile(r"^(\d{4}-\d\d-\d\d \d\d:\d\d:\d\d) .*Victory: ([\d.]+) GB WS, ([\d.]+) GB Private")
    out = []
    raw = open(path, "rb").read().replace(b"\0", b"").decode("utf-8", "replace")
    for line in raw.splitlines():
        m = pat.match(line.lstrip("\ufeff\ufffe\ufffd"))
        if not m:
            continue
        local = dt.datetime.fromisoformat(m.group(1))
        utc = (local - dt.timedelta(hours=tz_hours)).replace(tzinfo=dt.timezone.utc).timestamp()
        minutes = (utc - start_utc) / 60.0
        if 0.0 <= minutes <= end_min:
            out.append((minutes, float(m.group(2)) * 1024, float(m.group(3)) * 1024))
    return out


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("logs", nargs="+")
    ap.add_argument("--load-min", type=float)
    ap.add_argument("--load-rate", type=float, default=1000.0, help="MB/min of private growth below which the world counts as loaded")
    ap.add_argument("--all", action="store_true")
    ap.add_argument("--counts", action="store_true")
    ap.add_argument("--csv")
    ap.add_argument("--resources")
    ap.add_argument("--tz-hours", type=float, default=-5.0, help="resources.log's local time minus UTC")
    ap.add_argument("--summary", action="store_true")
    ap.add_argument("--series", action="append", default=[], help="print this bucket's samples (repeatable)")
    args = ap.parse_args()

    every: list[dict] = []
    writer = None
    if args.csv:
        out = open(args.csv, "w", newline="")
        writer = csv.writer(out)
        writer.writerow(["log", "bucket", "unit", "minutes", "value"])
    for path in args.logs:
        series = parse(path)
        start_utc = series.pop("_start")[0][1]
        print(f"== {path}")
        rows = table(path, series, args)
        show(rows, args)
        for bucket in args.series:
            pts = series.get(bucket, [])
            print(f"  {bucket}: " + " ".join(f"{t:.1f}:{v:.0f}" for t, v in pts))
        every.extend(rows)
        if writer:
            for bucket, pts in series.items():
                for t, v in pts:
                    writer.writerow([path, bucket, UNITS.get(bucket, ""), f"{t:.3f}", v])
        if args.resources and rows:
            res = resources(args.resources, start_utc, rows[0]["end_min"], args.tz_hours)
            if res:
                t0 = rows[0]["load_min"]
                after = [(t, p) for t, _, p in res if t >= t0]
                end = res[-1][0]
                late = [(t, p) for t, p in after if t >= t0 + (end - t0) / 2]
                print(
                    f"  resources.log: Victory private {res[0][2]:.0f} -> {res[-1][2]:.0f} MB (peak {max(r[2] for r in res):.0f}),"
                    f" {fmt(slope(after), 0)} MB/min after load, {fmt(slope(late), 0)} MB/min late ({len(res)} samples)"
                )
        print()
    if args.summary and len(args.logs) > 1:
        print("== summary over the logs (median of each log's slope, MB/min or n/min)")
        by: dict[str, list[dict]] = defaultdict(list)
        for r in every:
            by[r["bucket"]].append(r)
        print(f"  {'bucket':42} {'unit':>4} {'logs':>4} {'med aft':>8} {'med late':>8} {'max last':>8}  verdicts")
        for bucket in ORDER:
            rs = by.get(bucket)
            if not rs:
                continue
            if rs[0]["unit"] == "n" and not args.counts:
                continue
            aft = [r["slope_after"] for r in rs if r["slope_after"] is not None]
            lat = [r["slope_late"] for r in rs if r["slope_late"] is not None]
            verdicts = defaultdict(int)
            for r in rs:
                verdicts[r["verdict"]] += 1
            if not args.all and not any(v in verdicts for v in ("GROWS", "plateau", "falls")) and not (rs[0]["cumulative"] and aft and statistics.median(aft) > 0):
                continue
            text = " ".join(f"{k}:{v}" for k, v in sorted(verdicts.items()))
            print(
                f"  {bucket[:42]:42} {rs[0]['unit']:>4} {len(rs):>4} {fmt(statistics.median(aft) if aft else None)}"
                f" {fmt(statistics.median(lat) if lat else None)} {fmt(max(r['last'] for r in rs), 8, 0)}  {text}"
                + (" (cumulative)" if rs[0]["cumulative"] else "")
            )
    return 0


if __name__ == "__main__":
    sys.exit(main())
