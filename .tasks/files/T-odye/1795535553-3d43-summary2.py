#!/usr/bin/env python3
"""Pool repeated v2 runs per model: pass rate per question and timings."""
import glob, json, re, statistics
from collections import defaultdict
from summary import ok, KEYS  # noqa: the checks

runs = defaultdict(list)
for path in glob.glob("/tmp/local-llm/*-v2-r*.json"):
    model = path.split("/")[-1].split("-v2-r")[0].replace("_", ":")
    runs[model].append(json.load(open(path)))

print(f"{'model':18}" + "".join(f"{k:>12}" for k in KEYS) + f"{'total':>8}{'median s':>10}{'p90 s':>8}")
for model in sorted(runs):
    rs = runs[model]
    row, total = [], 0
    for k in KEYS:
        n = sum(ok(k, r[k]) for r in rs)
        total += n
        row.append(f"{n}/{len(rs)}")
    walls = sorted(r[k]["wall"] for r in rs for k in KEYS)
    p90 = walls[int(len(walls) * 0.9) - 1]
    print(f"{model:18}" + "".join(f"{c:>12}" for c in row)
          + f"{total:>4}/{len(rs)*len(KEYS):<3}{statistics.median(walls):>10.1f}{p90:>8.1f}")
