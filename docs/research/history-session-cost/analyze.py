#!/usr/bin/env python3
"""Analyze and verify one history-session-cost probe output directory.

Usage: analyze.py <output-directory>
Reads the raw, sanitized CSV/control files emitted by the probe and writes
summary.json and summary.csv into that directory. Refuses to overwrite.
"""
import csv
import json
import math
import statistics
import sys
from collections import Counter, defaultdict
from pathlib import Path


def read_csv(path):
    with open(path, newline="") as f:
        return list(csv.DictReader(f))


def qstats(values):
    xs = sorted(float(v) for v in values)
    n = len(xs)
    if n == 0:
        return None

    def q(p):
        if n == 1:
            return xs[0]
        pos = p * (n - 1)
        lo = int(pos)
        hi = min(lo + 1, n - 1)
        return xs[lo] + (xs[hi] - xs[lo]) * (pos - lo)

    return {
        "n": n,
        "median": round(statistics.median(xs), 3),
        "q1": round(q(0.25), 3),
        "q3": round(q(0.75), 3),
        "min": round(xs[0], 3),
        "max": round(xs[-1], 3),
    }


def finite_nonnegative(value, problems, where):
    try:
        x = float(value)
    except ValueError:
        problems.append(f"non-numeric value {value!r} at {where}")
        return 0.0
    if not math.isfinite(x) or x < 0.0:
        problems.append(f"non-finite/negative value {value!r} at {where}")
    return x


def finite(value, problems, where):
    try:
        x = float(value)
    except ValueError:
        problems.append(f"non-numeric value {value!r} at {where}")
        return 0.0
    if not math.isfinite(x):
        problems.append(f"non-finite value {value!r} at {where}")
    return x


def main():
    if len(sys.argv) != 2:
        raise SystemExit("usage: analyze.py <output-directory>")
    root = Path(sys.argv[1])
    summary_json_path = root / "summary.json"
    summary_csv_path = root / "summary.csv"
    if summary_json_path.exists() or summary_csv_path.exists():
        raise SystemExit("refusing to overwrite existing summary.json or summary.csv")

    prod = read_csv(root / "product_raw.csv")
    admin = read_csv(root / "admin_raw.csv")
    schedule = read_csv(root / "schedule.csv")
    checks = read_csv(root / "checks.csv")

    product_problems = []
    admin_problems = []
    schedule_problems = []
    check_problems = []

    expected_prod_rows = 2 * (2 + 12 + 12)
    if len(prod) != expected_prod_rows:
        product_problems.append(f"product row count {len(prod)} != {expected_prod_rows}")

    product_summary = {}
    all_attached_fields = [
        "baseline_us", "repeat_us",
        "update1_us", "update2_us", "update3_us",
        "read1_us", "read2_us", "read3_us",
        "attached1_us", "attached2_us", "attached3_us",
        "key1_us", "key2_us", "key3_us",
        "attached1_minus2", "attached1_minus3", "attached2_minus3",
    ]
    for extra in ("0", "24"):
        for cond in ("warmup", "same_backend", "fresh_backend"):
            rows = [r for r in prod if r["extra"] == extra and r["condition"] == cond]
            expected = 2 if cond == "warmup" else 12
            if len(rows) != expected:
                product_problems.append(
                    f"product {cond} extra {extra} n={len(rows)} != {expected}"
                )
            for row in rows:
                where = f"product/{extra}/{cond}/round={row['round']}"
                for name in all_attached_fields:
                    if name.endswith("minus2") or name.endswith("minus3"):
                        finite(row[name], product_problems, f"{where}/{name}")
                    else:
                        finite_nonnegative(row[name], product_problems, f"{where}/{name}")
                for call in ("attached", "key", "capture"):
                    for index in ("1", "2", "3"):
                        if row[f"{call}_calls_{index}"] != "1":
                            product_problems.append(
                                f"{where}: {call}_calls_{index}={row[f'{call}_calls_{index}']}"
                            )
            if cond == "same_backend":
                if len({r["backend_pid"] for r in rows}) != 1:
                    product_problems.append(
                        f"product same_backend extra {extra} multi pid"
                    )
                if len({r["xid"] for r in rows}) != len(rows):
                    product_problems.append(
                        f"product same_backend extra {extra} repeated xid"
                    )
            if cond in ("same_backend", "fresh_backend"):
                if len({r["xid"] for r in rows}) != len(rows):
                    product_problems.append(
                        f"product {cond} extra {extra} repeated xid"
                    )
            metrics = {}
            for name in all_attached_fields:
                metrics[name] = qstats([r[name] for r in rows])
            metrics["backend_pids"] = sorted({r["backend_pid"] for r in rows})
            product_summary[f"{cond}/extra={extra}"] = metrics

    expected_admin_rows = 2 * 12 * 6 * 3
    if len(admin) != expected_admin_rows:
        admin_problems.append(f"admin row count {len(admin)} != {expected_admin_rows}")
    for extra in ("0", "24"):
        pids = {r["backend_pid"] for r in admin if r["extra"] == extra}
        if len(pids) != 1:
            admin_problems.append(f"admin extra {extra} pids {pids}")
        rows = [r for r in admin if r["extra"] == extra]
        for row in rows:
            where = (
                f"admin/{extra}/{row['target']}/{row['mode']}/"
                f"round={row['round']}/call={row['call_index']}"
            )
            if row["calls_delta"] != "1":
                admin_problems.append(f"{where}: calls_delta={row['calls_delta']}")
            finite_nonnegative(row["time_delta_ms"], admin_problems, f"{where}/delta_ms")
            finite_nonnegative(row["call_us"], admin_problems, f"{where}/call_us")
            finite_nonnegative(row["time_before_ms"], admin_problems, f"{where}/before_ms")
            finite_nonnegative(row["time_after_ms"], admin_problems, f"{where}/after_ms")

    admin_summary = {}
    for extra in ("0", "24"):
        for target in ("transaction_key", "capture_guard"):
            for mode in ("no_reset", "discard_plans", "discard_all"):
                rows = [
                    r for r in admin
                    if r["extra"] == extra and r["target"] == target and r["mode"] == mode
                ]
                if len(rows) != 12 * 3:
                    admin_problems.append(
                        f"admin {extra}/{target}/{mode} n={len(rows)} != 36"
                    )
                blocks = defaultdict(dict)
                for r in rows:
                    key = (
                        r["round"], r["order"], r["combo_index"], r["backend_pid"]
                    )
                    blocks[key][r["call_index"]] = float(r["call_us"])
                if len(blocks) != 12:
                    admin_problems.append(
                        f"admin {extra}/{target}/{mode} blocks={len(blocks)} != 12"
                    )
                for key, calls in blocks.items():
                    if set(calls) != {"1", "2", "3"}:
                        admin_problems.append(
                            f"admin {extra}/{target}/{mode} incomplete block {key}"
                        )
                metrics = {}
                for ci in ("1", "2", "3"):
                    metrics[f"call{ci}_us"] = qstats(
                        [b[ci] for b in blocks.values() if ci in b]
                    )
                for a, b, label in (
                    ("1", "2", "call1_minus2"),
                    ("1", "3", "call1_minus3"),
                    ("2", "3", "call2_minus3"),
                ):
                    metrics[label] = qstats(
                        [blk[a] - blk[b] for blk in blocks.values() if a in blk and b in blk]
                    )
                admin_summary[f"{target}/{mode}/extra={extra}"] = metrics

    # Schedule: 12 rounds x 6 combos per extra; every combo in every position twice.
    if len(schedule) != 2 * 12 * 6:
        schedule_problems.append(f"schedule rows {len(schedule)} != 144")
    schedule_summary = {}
    for extra in ("0", "24"):
        rows = [r for r in schedule if r["extra"] == extra]
        if len(rows) != 12 * 6:
            schedule_problems.append(f"schedule extra {extra} rows {len(rows)} != 72")
        seqs = [int(r["global_seq"]) for r in rows]
        if sorted(seqs) != list(range(1, 73)):
            schedule_problems.append(f"schedule extra {extra} global_seq not 1..72")
        combos = defaultdict(list)
        for r in rows:
            combos[(r["target"], r["mode"])].append(r)
        for combo, entries in combos.items():
            if len(entries) != 12:
                schedule_problems.append(
                    f"schedule extra {extra} combo {combo} n={len(entries)} != 12"
                )
            positions = [int(r["position"]) for r in entries]
            if any(positions.count(p) != 2 for p in range(6)):
                schedule_problems.append(
                    f"schedule extra {extra} combo {combo} positions {positions}"
                )
            rounds = sorted(int(r["round"]) for r in entries)
            if rounds != list(range(12)):
                schedule_problems.append(
                    f"schedule extra {extra} combo {combo} rounds {rounds}"
                )
            if any(r["setup_calls"] != "3" for r in entries):
                schedule_problems.append(
                    f"schedule extra {extra} combo {combo} setup_calls not 3"
                )
        schedule_summary[f"extra={extra}"] = {
            "rows": len(rows),
            "combos": {f"{t}/{m}": len(v) for (t, m), v in sorted(combos.items())},
        }

    expected_checks = {
        (scope, f"extra={extra}/{phase}", check)
        for scope, phases in (
            (
                "product",
                (
                    ("start", "holder_locks"),
                    ("start", "track_functions"),
                    ("start", "main_runtime_before"),
                    ("main", "same_backend"),
                    ("fresh", "fresh_runtime_before_zero"),
                    ("measurement_end", "holder_locks"),
                    ("cleanup", "holder_cleanup"),
                ),
            ),
            (
                "admin",
                (
                    ("start", "holder_locks"),
                    ("start", "track_functions"),
                    ("measurement", "admin_blocks"),
                    ("measurement", "admin_pid_and_tracking"),
                    ("measurement_end", "holder_locks"),
                    ("cleanup", "holder_cleanup"),
                ),
            ),
        )
        for extra in ("0", "24")
        for phase, check in phases
    }
    assert len(expected_checks) == 26
    check_keys = [(r.get("scope"), r.get("phase"), r.get("check")) for r in checks]
    check_counts = Counter(check_keys)
    duplicate_checks = sorted(k for k, count in check_counts.items() if count > 1)
    missing_checks = sorted(expected_checks - set(check_keys))
    unexpected_checks = sorted(set(check_keys) - expected_checks)
    if len(checks) != len(expected_checks):
        check_problems.append(
            f"check row count {len(checks)} != {len(expected_checks)}"
        )
    if duplicate_checks:
        check_problems.append(f"duplicate checks: {duplicate_checks}")
    if missing_checks:
        check_problems.append(f"missing checks: {missing_checks}")
    if unexpected_checks:
        check_problems.append(f"unexpected checks: {unexpected_checks}")
    for r in checks:
        if r.get("pass") != "true":
            check_problems.append(f"failed check row: {r}")
    all_controls_ok = not (
        product_problems or admin_problems or schedule_problems or check_problems
    )

    summary = {
        "product_rows": len(prod),
        "admin_rows": len(admin),
        "schedule_rows": len(schedule),
        "check_rows": len(checks),
        "product_summary": product_summary,
        "admin_summary": admin_summary,
        "schedule_summary": schedule_summary,
        "product_problems": product_problems,
        "admin_problems": admin_problems,
        "schedule_problems": schedule_problems,
        "check_problems": check_problems,
        "all_controls_ok": all_controls_ok,
    }
    summary_json_path.write_text(json.dumps(summary, indent=2) + "\n")

    with open(summary_csv_path, "w", newline="") as f:
        w = csv.writer(f, lineterminator="\n")
        w.writerow(["metric", "n", "median", "q1", "q3", "min", "max"])
        for key, metrics in product_summary.items():
            for name, stats in metrics.items():
                if isinstance(stats, dict):
                    w.writerow([
                        f"product/{key}/{name}",
                        stats["n"], stats["median"], stats["q1"], stats["q3"],
                        stats["min"], stats["max"],
                    ])
        for key, metrics in admin_summary.items():
            for name, stats in metrics.items():
                if isinstance(stats, dict):
                    w.writerow([
                        f"admin/{key}/{name}",
                        stats["n"], stats["median"], stats["q1"], stats["q3"],
                        stats["min"], stats["max"],
                    ])

    print(json.dumps({
        "product_rows": len(prod),
        "admin_rows": len(admin),
        "schedule_rows": len(schedule),
        "check_rows": len(checks),
        "product_problems": product_problems,
        "admin_problems": admin_problems,
        "schedule_problems": schedule_problems,
        "check_problems": check_problems,
        "all_controls_ok": all_controls_ok,
    }, indent=2))
    if any((product_problems, admin_problems, schedule_problems, check_problems)):
        raise SystemExit(1)


if __name__ == "__main__":
    main()
