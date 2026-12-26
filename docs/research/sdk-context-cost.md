# Fresh request contexts with the SDK

2026-12-24 · [Review findings: the SDK's values, cost and dependence on Drizzle](https://github.com/Irvingouj/vm-manager/issues/60)

**Verified locally.** The median paired increase in elapsed time for a
GET was **2.852 ms** in the first run and **3.781 ms** in an independent
repeat. The [product owner accepted this baseline for Milestone 1](https://github.com/Irvingouj/vm-manager/issues/196#issuecomment-8079908416).
Keep fresh request contexts. These local debug measurements establish no
production latency guarantee.

| Measurement | Script bytes | First median (ms) | First p95 (ms) | Repeat median (ms) | Repeat p95 (ms) |
|---|---:|---:|---:|---:|---:|
| Plain handler | 64 | 12.530 | 14.525 | 8.466 | 10.746 |
| SDK handler | 259,559 | 14.537 | 22.006 | 11.942 | 13.780 |
| SDK minus plain, within each pair | — | 2.852 | 9.624 | 3.781 | 5.335 |

**Independent repeat (reported by the coordinator).** The coordinator ran
the command below at `f5aecf4c` with the same build profile and script sizes.
Each run has its own 21 measured pairs. The table keeps the two runs separate.

**Verified setup.** Linux, Intel Core Ultra 9 285HX, Node 26.15.1, Drizzle
0.45.4, Cargo test profile (unoptimized with debug information), `target/debug/vibe`.
The checkout was based on `82fff280` with the SDK value fixes in this change.
With the repository's build and black-box prerequisites installed, run from
the root:

```sh
npm ci --no-audit --no-fund
CARGO_BUILD_JOBS=2 VIBE_TEST_THREADS=2 nice -n 15 scripts/test-scope.sh \
  cargo test -p blackbox --test sdk_context_cost -- --ignored --nocapture --test-threads=2
```

**Read from the [probe](../../blackbox/tests/sdk_context_cost.rs).** One
running program serves two Applications to the same stand-in User. Each
handler returns `new Response("ok")` without a database call. One is written
directly in JavaScript. The other uses `defineApp`, an empty schema and
the [SDK bundle command](../../sdk/src/tooling/bundle.ts). Building and
installing the Applications happen before timing. The probe alternates which
Application goes first, discards three warm-up pairs and records 21 pairs.
Each timer covers sending the request through receiving the response. The
probe checks every status and body. It sorts each series separately, including
the 21 paired differences. The median is observation 11 and p95 is observation
20 in each sorted series.

**Limitations / not verified.** Each request gets a fresh context under the
[serving contract](../../blackbox/CONTRACT.md). HTTP, scheduling and host work
also contribute to the elapsed time. This sample cannot isolate engine CPU
time, establish tail latency under load or predict release-build performance.
The [earlier prototype](drizzle-in-the-guest.md) used a different harness and
bundle. These results do not establish a speedup over that measurement.

## Whitespace experiment, 2026-12-24

**Verified locally at `3b18aab572f00ba9dc3bd9579c5cc3cfcc83e1aa`.** Enabling
esbuild 0.28.2 `minifyWhitespace` reduced the SDK script from 259,830 to
148,764 bytes (42.7%). The candidate was faster in four runs and slower
in four. The median of the eight run differences was **−0.159 ms**.
There is no reliable latency reduction here. The SDK stays unchanged.
The previous measurements above used a different checkout and script size;
they are excluded from this comparison.

| Run | SDK − plain (ms) | Candidate − plain (ms) | Candidate − SDK (ms) |
|---:|---:|---:|---:|
| 1 | 4.618 | 3.170 | −1.288 |
| 2 | 4.584 | 3.331 | −0.614 |
| 3 | 2.404 | 3.207 | +0.315 |
| 4 | 4.006 | 2.945 | −2.003 |
| 5 | 2.933 | 3.298 | +0.886 |
| 6 | 3.049 | 2.402 | +0.111 |
| 7 | 3.431 | 2.785 | −0.429 |
| 8 | 3.715 | 3.330 | +0.256 |
| Median | 3.573 | 3.188 | −0.159 |

**Read from the [experiment patch](sdk-context-cost/experiment.patch).**
Each run starts one program, installs all three Applications and sends
serial GETs as Ann. Both SDK builds use the same temporary project from
the original probe. Only the candidate command receives the environment
switch. The plain script is 64 bytes. Each block of six triplets uses
all permutations once in a fixed sequence. One block warms up; four
are measured. Every response must be `200` with body `ok`. Each cell
above takes the median of 24 differences computed within triplets.
Subtracting two column medians would answer a different question.
The [raw CSV files](sdk-context-cost/) include warm-ups and a separate
pilot (`sdk60-pilot.csv`) excluded from the eight runs.

**Uncertainty.** The run medians span −2.003 to +0.886 ms. Under independent
runs from a common continuous distribution, this min–max interval covers
the population median with probability `1 − 2/2⁸` (99.2%). Consecutive runs
on one laptop can share load and thermal conditions; independence is
unverified. Treat the range as descriptive. Application names and install
order stayed fixed. The trial measures end-to-end elapsed time in the
debug profile on the hardware and Node/Drizzle versions above. It cannot
separate parsing, top-level execution and scheduling. Source maps, table
identity, types and other Application behavior were not tested with this
discarded candidate. No change to isolation or Drizzle initialization
was attempted.

### Independent repeat

**Verified on the same machine.** A second series used the same experiment
and a prebuilt debug `vibe` from `3b18aab5` via `VIBE_BIN`. Other local
work continued during the repeat. The candidate was faster in six of eight
runs. The median paired difference across run medians was −0.218 ms
(range −1.553 to +0.350 ms). The SDK and candidate added 3.160 and
2.514 ms respectively over plain JavaScript. Both series show substantial
variation relative to the measured difference. We kept the original bundle.

Recompute the [second series](sdk-context-cost/repeat/) separately:

```bash
python3 docs/research/sdk-context-cost/summarize.py docs/research/sdk-context-cost/repeat
```

Use a clean, disposable checkout of the commit containing this report
with the same build prerequisites as above, Python 3 and systemd user
scopes. The patch is research material only. Keep the machine otherwise
idle. Run in Bash from the root with Node 26.15.1 on `PATH`:

```bash
set -e
study=docs/research/sdk-context-cost
out=$(mktemp -d)
echo "$out"
unset VM_COST_WHITESPACE
nice -n 19 npm ci --no-audit --no-fund
git apply --check "$study/experiment.patch"
git apply "$study/experiment.patch"
trap 'git apply -R "$study/experiment.patch"' EXIT
for i in {1..8}; do
  VM_COST_CSV="$out/sdk60-run$i.csv" CARGO_BUILD_JOBS=2 VIBE_TEST_THREADS=1 \
    nice -n 19 scripts/test-capped.sh sdk_context_cost
done
python3 "$study/summarize.py" "$out"
python3 "$study/summarize.py"  # recorded trials
git apply -R "$study/experiment.patch"
trap - EXIT
```

On the original machine the build also used `LIBCLANG_PATH=$HOME/vm-manager/.tools/libclang`
and `BINDGEN_EXTRA_CLANG_ARGS="-isystem $(gcc -print-file-name=include)"`.
Export these before the loop if needed. Check the three byte counts and
compare the signed `candidate-sdk` results across runs. Keep independent
repeats separate.
