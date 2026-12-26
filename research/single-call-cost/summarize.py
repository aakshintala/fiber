#!/usr/bin/env python3
"""Prints the README's tables from a results directory (default: results/)."""
import csv
import pathlib
import statistics
import sys
from collections import defaultdict

here = pathlib.Path(sys.argv[1] if len(sys.argv) > 1 else pathlib.Path(__file__).parent / "results")
LEVELS = (1, 10, 50)
WAYS = ("direct", "library", "hub")


def rows(name):
    with open(here / name, newline="") as file:
        return list(csv.DictReader(file))


def p95(values):
    values = sorted(values)
    return values[max(0, -(-len(values) * 95 // 100) - 1)]


def ms(us):
    return f"{us / 1000:.1f}"


bursts = defaultdict(list)
for path in sorted(here.glob("timing-*.csv")):
    for row in rows(path.name):
        bursts[path.name, row["round"], int(row["at_once"]), row["way"]].append(row)

direct = defaultdict(list)
for (run, _, n, way), calls in bursts.items():
    if way == "direct":
        direct[run, n] += [int(r["total"]) for r in calls]

added, totals, hub_rows, lib_rows = (defaultdict(list) for _ in range(4))
for (run, _, n, way), calls in bursts.items():
    base = statistics.median(direct[run, n])
    for row in calls:
        totals[n, way].append(int(row["total"]))
        added[n, way].append(int(row["total"]) - base)
        if way == "hub":
            hub_rows[n].append(row)
        elif way == "library":
            lib_rows[n].append(row)

print("## Time added per call, ms (less the direct calls' median in the same run at that level)\n")
print("| At once | Way | Calls | Median total | Added: median | 95th | Range |")
print("|---|---|---|---|---|---|---|")
for n in LEVELS:
    for way in WAYS:
        a = added[n, way]
        print(f"| {n} | {way} | {len(a)} | {ms(statistics.median(totals[n, way]))} | "
              f"{ms(statistics.median(a))} | {ms(p95(a))} | {ms(min(a))} to {ms(max(a))} |")

STEPS = [
    ("Client to hub", "start", "hub_got"),
    ("Start the process, to its `main`", "hub_got", "process_main"),
    ("`main` to the call (panic hook, arguments)", "process_main", "call_enter"),
    ("Log: create, with its fsyncs", "call_enter", "log_open"),
    ("Log: the request, fsynced", "log_open", "request_logged"),
    ("Call: read the audio file", "request_logged", "audio_read"),
    ("Call: build the HTTP client, load certificates", "audio_read", "agent_built"),
    ("Call: send, less the 1,000 ms wait, receive", "agent_built", "http_done"),
    ("Log: the result, fsynced", "http_done", "result_logged"),
    ("Return: process to hub", "result_logged", "hub_line"),
    ("Return: hub to client", "hub_line", "total"),
]
for title, data, steps in (
    ("hub", hub_rows, STEPS),
    ("library", lib_rows, STEPS[3:9]),
):
    print(f"\n## Where the {title} way's time goes, ms: median (95th)\n")
    print("| Step | 1 at once | 10 | 50 |\n|---|---|---|---|")
    for name, a, b in steps:
        cells = []
        for n in LEVELS:
            wait = 1_000_000 if "less the" in name else 0
            took = [int(r[b]) - int(r.get(a) or 0) - wait for r in data[n]]
            cells.append(f"{statistics.median(took) / 1000:.2f} ({p95(took) / 1000:.2f})")
        print(f"| {name} | {' | '.join(cells)} |")

print("\n## Memory while calls wait, KiB: median (range)\n")
memory = rows("memory.csv")


def spread(values):
    return f"{statistics.median(values):,.0f} ({min(values):,} to {max(values):,})"


for body in ("audio", "tiny"):
    print(f"\n{body}: one call's process\n")
    print("| At once | Processes | RssAnon | RSS | PSS | VmHWM |\n|---|---|---|---|---|---|")
    for n in LEVELS:
        calls = [r for r in memory if r["body"] == body and int(r["at_once"]) == n and r["process"] == "call"]
        cells = [spread([int(r[k]) for r in calls]) for k in ("exact_anon", "exact_rss", "exact_pss", "vm_hwm")]
        print(f"| {n} | {len(calls)} | {' | '.join(cells)} |")
    print(f"\n{body}: growth in RssAnon of the one long-lived process\n")
    print("| At once | Runs | Hub | Program, direct | Program, library |\n|---|---|---|---|---|")
    for n in LEVELS:
        cells = []
        for way in ("hub", "direct", "library"):
            own = [r for r in memory if r["body"] == body and int(r["at_once"]) == n
                   and r["way"] == way and r["process"] != "call"]
            cells.append(spread([int(r["rss_anon"]) - int(r["rss_anon_before"]) for r in own]))
        print(f"| {n} | {len(own)} | {' | '.join(cells)} |")

off = max(abs(int(r[a]) - int(r[b])) for r in memory for a, b in (("rss_anon", "exact_anon"), ("vm_rss", "exact_rss")))
print(f"\nLargest gap between status and smaps_rollup: {off} KiB")
hubs = [r for r in memory if r["process"] == "hub"]
print("Hub RssAnon before a burst:", spread([int(r["rss_anon_before"]) for r in hubs]))
print("Hub RssAnon after 50:", spread([int(r["rss_anon_after"]) for r in hubs if r["at_once"] == "50"]))
print("\n## The hub's start, ms: median, range\n")
start = rows("hub-start.csv")
for key in ("to_hello_us", "first_call_us", "second_call_us"):
    v = [int(r[key]) for r in start]
    print(f"{key}: {ms(statistics.median(v))}, {ms(min(v))} to {ms(max(v))} ({len(v)} runs)")
