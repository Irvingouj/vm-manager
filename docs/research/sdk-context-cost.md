# Fresh request contexts with the SDK

2026-12-24 · [Review findings: the SDK's values, cost and dependence on Drizzle](https://github.com/Irvingouj/vm-manager/issues/60)

**Verified in one local run.** The median paired increase in elapsed time for a
GET was **2.852 ms**. The [product decision](https://github.com/Irvingouj/vm-manager/issues/196)
is open.

| Measurement | Script bytes | Median (ms) | p95 (ms) |
|---|---:|---:|---:|
| Plain handler | 64 | 12.530 | 14.525 |
| SDK handler | 259,559 | 14.537 | 22.006 |
| SDK minus plain, within each pair | — | 2.852 | 9.624 |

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
