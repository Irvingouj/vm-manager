"""Summarize eight serial trials, excluding the separate pilot and warm-ups."""

import csv
import sys
from itertools import permutations
from pathlib import Path
from statistics import median


def trial(path):
    apps = ("raw-cost", "sdk-cost", "candidate-cost")
    with path.open() as source:
        rows = iter(csv.DictReader(source))
        sizes = {}
        samples = []
        for phase, cycles in (("warmup", 1), ("measured", 4)):
            for group, order in enumerate(list(permutations(apps)) * cycles):
                times = {}
                for position, app in enumerate(order):
                    row = next(rows)
                    assert (row["phase"], row["triplet"], row["position"], row["app"]) == (
                        phase, str(group), str(position), app
                    ), row
                    assert sizes.setdefault(app, row["bytes"]) == row["bytes"]
                    times[app] = int(row["ns"])
                if phase == "measured":
                    raw, sdk, candidate = (times[name] for name in apps)
                    samples.append((raw, sdk, candidate, sdk-raw, candidate-raw, candidate-sdk))
        assert next(rows, None) is None
    return sizes, [median(series) / 1e6 for series in zip(*samples)]


directory = Path(sys.argv[1]) if len(sys.argv) > 1 else Path(__file__).parent
print("run raw sdk candidate sdk-raw candidate-raw candidate-sdk (ms)")
results = []
for run in range(1, 9):
    sizes, values = trial(directory / f"sdk60-run{run}.csv")
    if run == 1:
        expected = sizes
    assert sizes == expected
    results.append(values)
    print(run, *(f"{value:.3f}" for value in values))
print("bytes", expected)
print("median", *(f"{median(series):.3f}" for series in zip(*results)))
print("ordered run differences (ms)", sorted(row[-1] for row in results))
