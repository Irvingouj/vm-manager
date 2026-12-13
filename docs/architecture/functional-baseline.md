# Starting measurements for the functional Rust refactoring

Measured on 2026-12-13 for [Record the Rust design, measure execution and pin existing dependency exceptions](https://github.com/Irvingouj/vm-manager/issues/142). The reference is v0.1.8 (`9a3a496`). The product sources in the measurement checkout at `33686b5` were identical (`git diff 9a3a496 33686b5 -- crates`). The test agent added the sampling and the directed dependency check in this ticket.

## Where a change reaches

The [module map](module-map.md) and `structure_modules` identify three backward dependencies. In the program, `app_logs` and `gateway` both reach `runner::InFlight`, and the Request runner uses both modules. In the engine, `host` reaches `local` for request bounds, and `local` reaches `host` to serve calls. The protocol has none. These are top-level dependencies observed by the path check in ADR 0026. The check failed on the previous blanket exceptions for the program and engine and passed with those three directions listed individually.

Read from the sources at `9a3a496`, with paths relative to `crates/vibe/src`. Commits count changes to the file on its current path, excluding merges. Spans include the signature, comments, blank lines and closing brace. These counts guide review and have no pass threshold.

| Item | File and lines | Size | Commits | What changes together |
|---|---|---:|---:|---|
| Ingress `serve` | `ingress.rs` 446–1011 | 566 lines | 46 | Identification, sharing, Job start, HTTP checks, static files, execution and response handling |
| Own database migration `run` | `own_db/migrate.rs` 220–733 | 514 lines | 17 | Planning, statements, history capture, verification, pending record, commit and settlement |
| `handle_invoke` | `engine_processes/mod.rs` 2116–2420 | 305 lines | 6 | Admission order, body handoff, operation lifetime, deadlines and reply delivery |
| `PlatformGateway` | `gateway/mod.rs` 668–688 | 10 fields | 47 | Database, registry, Resources, Storage, Operation log, outbound calls and budgets |
| `Api` | `api/mod.rs` 132–157 | 14 fields | 29 | Registry, Resources, Secrets, Limits, logs, sign-in, Groups and concurrent work |

To reproduce, run the following from the repository root. For a later comparison follow the responsibilities into their new files. Check whether a policy change still requires edits to the Scheduler, SQL and HTTP together. A smaller function that forwards all the same dependencies would leave that cost intact.

```sh
for item in ingress.rs:446 own_db/migrate.rs:220 engine_processes/mod.rs:2116 gateway/mod.rs:668 api/mod.rs:132; do
  path=crates/vibe/src/${item%:*}
  echo "$path"
  git show "9a3a496:$path" | awk -v start="${item#*:}" '
    NR == start {
      record = /^pub struct /
      match($0,/^ */)
      last = substr($0,1,RLENGTH) "}"
    }
    NR >= start && /^    [a-z_]+: / { fields++ }
    NR >= start && $0 == last {
      print "last line", NR, "size", (record ? fields : NR-start+1)
      exit
    }'
  git log --no-merges --format=%h 9a3a496 -- "$path" | wc -l
done
```

## Real requests

One debug run on Linux x86_64, AMD Ryzen 9 7900 with 12 logical CPUs available, Rust 1.99.1 and the rig's private Postgres 18. Both `process_costs` tests and all three `admin_disable_in_flight` tests passed. The local log was `/tmp/vm-functional/142-red.log`. The observations are preserved here.

| Observation | Result |
|---|---|
| First request to each of three fresh Applications, `/plain` | 9.473, 8.837, 8.979 ms |
| 101 sequential `/plain` requests to the first Application, nearest ranks 51 and 96 | median 6.737 ms, p95 7.757 ms |
| Idle engine one second after one response, resident plus swap | 50,176,000 bytes |
| Disable response to held plain and page responses | 1.572 and 1.773 ms |
| Disable response to requests holding a transaction and a running statement | 2.063 and 2.057 ms |

The wall times include client and sign-in work. Disable timing starts when the client receives the administrator's `200`, with replies already received counted as zero. It measures when a waiting caller gets a reply. The test also checks rollback and statement cancellation separately. These samples establish neither a worst case nor an allocation count.

Run the same measurement tests against each build, with the same fixture, machine, profile, scope and thread count. From a checkout with these tests, set `VIBE_BIN` to the absolute path of each debug binary in turn. Without it the rig builds the current checkout. Record run-to-run variation before attributing small differences to a change.

```sh
RUST_TEST_NOCAPTURE=1 VIBE_TEST_SCOPE_CAP=6G VIBE_TEST_THREADS=4 \
  scripts/test-capped.sh process_costs admin_disable_in_flight
```

The existing 2 s cold-start and 128 MiB idle bounds still apply. For the engine and stream comparison, run allocation and contention probes on both the preserved v0.1.8 source and the candidate under matching loads. This single-client latency series does not measure either.

## Jobs under contention

Measured on 2026-12-13 for [Decide Job transitions in one pure model and isolate the store](https://github.com/Irvingouj/vm-manager/issues/150). The capped `jobs_contention` test used the preserved v0.1.8 debug binary and the candidate on the same machine. One warm submission preceded four clients making 26 submissions each to the same Application and User. All schedules were an hour away. Each run accepted exactly 99 further Jobs, refused five with `409 too-many`, listed 100 and admitted a different User. This measures admission and its transaction under contention. Execution and engine costs are separate.

Five pairs alternated which binary went first. All times are milliseconds. The latency columns report the median across runs of each run's statistic for the 99 accepted requests.

| Build | Median | p95 | Median elapsed for all 104 | Elapsed range |
|---|---:|---:|---:|---:|
| v0.1.8 | 1.658 | 4.122 | 87.67 | 86.03–90.99 |
| Jobs model and store | 1.582 | 2.886 | 84.56 | 83.72–119.89 |

The candidate had one slower batch in pair three. These samples show no increase in the median and are too few to establish a speedup or a worst case. Repeat with `RUST_TEST_NOCAPTURE=1 VIBE_BIN=/absolute/path/to/vibe scripts/test-capped.sh jobs_contention` for each binary. Local observations are in `/tmp/vm-functional/150-compare.log`.
