"""Collect a fresh ABBA run or reproduce the summary from measured rows."""

import argparse
import csv
import math
from pathlib import Path
import re
from statistics import median, quantiles
import sys

ARMS = {"A1": "2d13e262", "B1": "542a9861", "B2": "542a9861", "A2": "2d13e262"}
SHAPES = ("narrow", "wide", "composite")
TIMES = ("capture", "update", "pair", "attached", "lookup_proxy", "request")
HEADER = ["arm", "revision", "shape", "turn", *TIMES]


def collect(directory):
    clusters = set()
    for arm, revision in ARMS.items():
        text = (directory / f"{arm}.log").read_text()
        meta = re.search(rf"META {arm} {revision} pg=(.+?) cluster=(\d+)", text)
        if not meta or f"DONE {arm} {revision} changes=285" not in text:
            raise ValueError(f"incomplete run: {arm}")
        clusters.add(meta[2])
        print(arm, revision, "Postgres", meta[1], file=sys.stderr)
        for line in text.splitlines():
            if line.startswith("ROW,"):
                row = line.split(",")[1:]
                if row[:2] != [arm, revision]:
                    raise ValueError(f"unexpected sample in {arm}")
                if int(row[3]) >= 0:
                    yield row
    if len(clusters) != 4:
        raise ValueError("expected four independent clusters")


def validate(rows):
    samples = {}
    for arm, revision, shape, turn, *values in rows:
        key = arm, shape, int(turn)
        times = list(map(float, values))
        if (ARMS.get(arm) != revision or shape not in SHAPES or key in samples
                or int(turn) not in range(15) or len(times) != len(TIMES)
                or not all(math.isfinite(t) and t > 0 for t in times)):
            raise ValueError(f"invalid sample: {key}")
        samples[key] = times
    if len(samples) != len(ARMS) * len(SHAPES) * 15:
        raise ValueError("incomplete sample grid")
    return samples


def interval(values):
    low, mid, high = quantiles(values, n=4, method="inclusive")
    return f"{mid:.2f}[{low:.2f},{high:.2f}]"


def summarize(data):
    print("µs: median[P25,P75] A1 B1 B2 A2 A B B-A (%) B1-A1 B2-A2")
    for shape in SHAPES:
        print(shape)
        for i, metric in enumerate(TIMES):
            blocks = [[data[arm, shape, j][i] for j in range(15)] for arm in ARMS]
            a1, b1, b2, a2 = blocks
            a, b = a1 + a2, b1 + b2
            delta = median(b) - median(a)
            print(metric, *(interval(v) for v in (*blocks, a, b)),
                  f"{delta:+.2f} ({100 * delta / median(a):+.1f}%)",
                  f"{median(b1) - median(a1):+.2f}",
                  f"{median(b2) - median(a2):+.2f}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--collect", type=Path, help="write only measured CSV rows")
    parser.add_argument("csv", nargs="?", type=Path, default=Path(__file__).with_suffix(".csv"))
    args = parser.parse_args()
    if args.collect:
        rows = list(collect(args.collect))
        validate(rows)
        csv.writer(sys.stdout, lineterminator="\n").writerows([HEADER, *rows])
    else:
        with args.csv.open(newline="") as source:
            reader = csv.reader(source)
            if next(reader) != HEADER:
                raise ValueError("unexpected CSV header")
            summarize(validate(reader))
