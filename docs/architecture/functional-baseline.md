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

## Final ownership audit

2026-12-22, product sources at `af90a25a`. Compare the five review targets above with their current entry points, using the same inclusive line and direct-field counts. The paths below are under `crates/vibe/src`. These are orchestration spans, not lines eliminated: helpers, their types and their failure handling are outside each span.

| Target at v0.1.8 | Current entry | Where a change goes now |
| --- | --- | --- |
| Ingress (566 lines) | `ingress.rs:522–555`, 34 lines | `ingress/request.rs` identifies and checks HTTP input before preparing execution. `ingress/response.rs` owns framing. Job dispatch does not construct an HTTP request. |
| Migration (514 lines) | `own_db/migrate.rs:141–176`, 36 lines, and `own_db/migrate/transaction.rs:37–58`, 22 lines | Connection retries and learning surround a single transaction attempt. Statement rewriting remains in `Statements`; only the verified stage can store pending state and close the role. |
| Engine invocation (305 lines) | `engine_processes/invoke.rs:381–435`, 55 lines | Admission precedes argument parsing. `Transfer` hands off bodies and `Operation` owns completion or cancellation. |
| PlatformGateway (10 fields) | `gateway/mod.rs:518–525`, 6 fields | Shared accounting plus database, files, outbound and Job submission. A file decision belongs to the file adapter, not an engine protocol change. |
| Api (14 fields) | `api/mod.rs:142–163`, 13 fields | Still a broad adapter. Resource changes have a separate owner, and the local run no longer builds the installed API. The field count alone says little about authority. |

### Roadmap cross-check

Read alongside [the roadmap's ticket evidence](functional-rust-refactoring.md) and [ADR 0045](../adr/0045-domain-decisions-and-their-execution.md). The review follows the decision and the lifetime of the resource it uses.

| Phase | Boundary and verification target |
| --- | --- |
| 0 | Compare the same request fixtures and module orders. `structure_crates` checks manifests separately from source references. The additional `authz` crate owns `decide` and `held`; the three ordered source trees are protocol, engine and program. |
| 1 | `protocol/src/job.rs` carries Job values across the wire. `resource_name::SecretName` is distinct from a Resource name. Check compile boundaries and existing stored rows. |
| 2 | `jobs/model.rs` restores a `Workflow` and decides management, dispatch and completion from supplied timestamps. A retry rule belongs here. A persistence change still requires store and row checks, not a second scheduling decision. |
| 3 | The Scheduler rechecks the original identity and borrows the claim for dispatch. `ingress/job.rs` maps results to settlement. Lease renewal stays in the Scheduler. |
| 4 | Only `runner::admission::Prepared` crosses into execution. Rejected HTTP work ends before the body pump and execution accounting. |
| 5 | `app_logs::Observation` separates reportable facts from live permits. Check Gateway access and accounting before and after revocation. |
| 6 | `opening::Opened` supplies foreground authority. `credentials::application::Sender` checks a destination before sending. Recheck sign-in, group changes and Secret use across redirects. |
| 7 | `ReadyToCommit::finish` distinguishes rejection from an unknown result. `Settlement` reads back evidence before recovery. Migration and history tests must exercise the database, not just the decision. |
| 8 | The engine host transfers bodies across the protocol. `sent::ResponseStream` owns the reader after execution. Check early close, partial reads, process failure and restart. |
| 9 | `platform` composes installed and project services. `resource_access`, `resource_changes` and `registry::contributor` own decisions across waits. See the disconnect probe and ADR 0045 for capacity after cancellation. |

### Final paired measurements

On 2026-12-22 on Dev Station 2, compare v0.1.8 (`9a3a496`) with `af90a25a` using the same debug profile, Rust 1.99.1, no V8 snapshot, one test thread and a 6 GiB scope per file. Alternate reference/candidate, candidate/reference, reference/candidate. Set `VIBE_BIN` for each build and run `RUST_TEST_NOCAPTURE=1 VIBE_TEST_THREADS=1 scripts/test-capped.sh process_costs admin_disable_in_flight jobs_contention share_requests`. Repeat `process_costs` with the buffered `libmemusage` wrapper described below. The larger trace in each pair covers the cold and warm series. Other architecture checks overlapped this experiment.

| Observation | v0.1.8 | Refactored |
| --- | ---: | ---: |
| Cold `/plain`, median of nine (ms) | 9.087 | 8.614 |
| Warm `/plain`, median of three run medians / p95s (ms) | 6.554 / 7.114 | 6.622 / 7.164 |
| Idle engine resident plus swap, median bytes | 50,307,072 | 50,696,192 |
| Server before / at full request share (MiB) | 48 / 67 | 49 / 68 |
| Full Application refusal / other Application served, median ms | 0.500 / 11.654 | 0.515 / 11.579 |
| Disable to held response, median of twelve (ms) | 1.857 | 1.791 |
| Four Job clients, median of accepted submission medians / p95s (ms) | 1.727 / 4.668 | 2.098 / 5.027 |
| Recorded heap changes including frees, median | 67,328 | 66,048 |
| Debug executable bytes | 236,611,320 | 243,780,240 |

The Job submission medians were 1.760, 1.727 and 1.715 ms before and 2.592, 1.754 and 2.098 ms after. Each run admitted 99 submissions to the same User's queue. The owner accepted the observed 0.371 ms difference on 2026-12-22 without a further isolated run. This experiment does not establish its cause. Heap samples include setup and can omit the final partial buffer; they are not allocations per request.

The original module map allowed three backward edges. The revised scanner found none across the three ordered crates, with no exceptions. The old scanner saw only `before` in the interleaved fixture and counted `fake` instead of `real` in the literal fixture. See [the module map](module-map.md) for coverage limits. Logs on Dev Station 2: `/tmp/vm-functional/164-{red,detection,structure,pairs,summary,sizes}.log` and `164-pairs-{1,2,3}-{base,final}/{costs,heap}.log`.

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

## Request ownership and observation

Measured for [Separate request facts from the resources in flight](https://github.com/Irvingouj/vm-manager/issues/153) on the same machine and debug profile. One capped run of `process_costs`, `admin_disable_in_flight` and `share_requests` per binary, v0.1.8 first. The installation admitted 388 held requests from one Application. Two Applications filled all 776 places and a Job in a third spent a busy attempt without running code. The retry succeeded when room returned.

| Observation | v0.1.8 | Separate observations |
|---|---:|---:|
| Warm median / p95 in ms | 6.978 / 7.623 | 6.814 / 7.718 |
| Idle engine resident plus swap, bytes | 49,041,408 | 50,196,480 |
| Serving process resident before / during 388 held requests, MiB | 47 / 66 | 48 / 67 |
| Median disable reply across four held requests, ms | 1.865 | 1.802 |

For heap activity, three pairs alternated which build ran first. Each ran `process_costs` with one test thread. An executable wrapper loaded glibc's `libmemusage.so` into `vibe serve` only, using `MEMUSAGE_NO_TIMER=1`, `MEMUSAGE_BUFFER_SIZE=256` and a separate binary trace per process. Exclude the idle test and count the 24-byte samples after the two header records for the process serving three cold and 101 warm requests. Include startup and fixture installation. The initial single-record buffer triggered a profiler assertion on v0.1.8. Discard that series and use only the six successful buffered runs.

Median recorded heap changes were 66,816 (range 66,816–67,072) and 67,072 (66,560–67,072) respectively. The median difference is one buffer. The final partial buffer can be missing when the harness stops the process. These counts describe activity including frees and reallocations. They cannot establish a change in allocations per request. The request's stateless call handle now lives inline, while the collector needs shared ownership through response presentation. Local logs are `/tmp/vm-functional/153-compare.log` and `153-heap-buffered.log`.

## Gateway calls under load and after revocation

For [Share Gateway admission and accounting across typed operations](https://github.com/Irvingouj/vm-manager/issues/155), run `gateway_costs` against the same debug builds used above. Each series sends a warm-up request followed by 101 requests from the same User to the same Application. Each runs one query. Revoke the Group's Grant and repeat with the same statement. Time the HTTP exchange, including the answer. Outside the timed series, match all 204 request ids against Logs and the Operation log. Each request must have one entry in each and the correct outcome. The test separately checks the priority of `no-request` over an unknown call name.

Use six pairs, alternating which build runs first. The table gives the median across the six runs, in milliseconds, with the range in parentheses.

| Request | v0.1.8 median | Candidate median | v0.1.8 p95 | Candidate p95 |
|---|---:|---:|---:|---:|
| Query allowed | 10.226 (9.893–10.308) | 10.139 (9.778–10.475) | 11.119 (10.614–11.292) | 11.085 (10.841–11.584) |
| Query refused after revocation | 9.452 (9.151–9.785) | 9.300 (9.189–9.627) | 10.063 (9.636–10.597) | 10.084 (9.721–10.627) |

In the first three pairs the candidate took 0.20–0.48 ms longer at the median for a permitted query. Repeating with the order reversed gave medians 0.22–0.53 ms lower. These observations do not establish a consistent latency change.

The `share_operations` test keeps 64 statements of one Application running on one shared database registered as eight Resources. A permitted query and a permitted Storage call both reached the five-second wait bound in 5.013 seconds each. Another Application still got its answer in under two seconds. With the same 64 places occupied, v0.1.8 lost both entries for a pair of refused calls. The candidate recorded both. In a separate case four Applications filled the 256 program places, and a fifth reached the bound in 5.015 seconds.

In `host_call_refused_bodies`, eight requests each made 16,000 refused Storage puts. The three measured increases were 11,852, 11,224 and 12,952 KiB with strings and 5,736, 4,936 and 3,600 KiB with streams. Both the program and tests ran under the rig's caps.

Reproduce with `RUST_TEST_NOCAPTURE=1 VIBE_BIN=/absolute/path/to/vibe scripts/test-capped.sh gateway_costs`. For the candidate also run `share_operations` and `host_call_refused_bodies` through the same script. Local logs in `/tmp/vm-functional/155-{compare,repeat,final,pair-baseline}.log`.

## Foreground authority and scheduling

For [Restrict Job enqueue to fresh foreground authority](https://github.com/Irvingouj/vm-manager/issues/156), use five alternating pairs of the same debug builds. Run `VIBE_TEST_THREADS=1 RUST_TEST_NOCAPTURE=1 VIBE_BIN=/absolute/path/to/vibe scripts/test-capped.sh jobs_contention`. Keep the contention and single-client tests separate. The first repeats the earlier four-client queue comparison. The second signs in the same User through OIDC in the tool and browser. One Application declares a Job and serves ordinary requests. Submit schedules one hour in the future, then make browser requests, checking the returned identities and request ids. No provider renewals occurred during measurement.

One warmup for each OIDC path precedes 51 timed requests. The table gives the median across five runs in milliseconds, with the range in parentheses. The additional shared allocation for an HTTP request that can enqueue lets the pending submission retain its own signed-in authority and original stop signal. It can release the request's other resources when the handler ends.

| Request | v0.1.8 median | Candidate median | v0.1.8 p95 | Candidate p95 |
|---|---:|---:|---:|---:|
| Tool submission | 1.519 (1.513–1.559) | 1.544 (1.527–1.601) | 1.758 (1.732–1.947) | 1.817 (1.712–1.859) |
| Browser request | 7.986 (7.758–8.092) | 7.975 (7.767–8.346) | 8.695 (8.392–9.086) | 8.682 (8.319–9.451) |

The median submission took 0.025 ms longer. All four ranges overlap across builds. For the stand-in contention case, the median time to complete 104 submissions was 86.453 ms on v0.1.8 and 86.499 ms with the new checks. All runs admitted 99 additional Jobs after the warmup and refused the five over capacity. Local log in `/tmp/vm-functional/156-compare.log`.

## OIDC connection recovery

For [Recover sign-in authority after an interrupted connection or binding](https://github.com/Irvingouj/vm-manager/issues/168), repeat the five alternating pairs above. After each run use the same binary and one test thread for two isolated capped cases. Select `a_browser_without_a_session_goes_through_the_identity_provider_and_lands_signed_in` in `oidc_sign_in` and `post_tool_sign_ins_answers_the_credential_once_the_sign_in_is_confirmed` in `tool_browser_sign_in` using a Cargo runner that appends the case name to the test command. The test harness reports elapsed seconds including setup and teardown. These times do not isolate the cost of checking the connection generation under lock.

| Measurement | v0.1.8 median (range) | Candidate median (range) |
|---|---:|---:|
| Browser sign-in case, s | 1.70 (1.65–1.70) | 1.70 (1.65–1.70) |
| Tool sign-in case, s | 0.84 (0.84–0.89) | 0.84 (0.84–0.84) |
| Warm browser request, ms | 7.797 (7.708–8.012) | 8.057 (7.723–8.111) |
| Warm tool submission, ms | 1.521 (1.508–1.542) | 1.551 (1.520–1.565) |
| 104 concurrent submissions, ms | 87.015 (84.695–89.169) | 85.973 (83.427–107.668) |

The two sign-in medians were unchanged at this precision. Warm medians increased by 0.260 and 0.030 ms. The ranges overlap, with one slower candidate contention run. An ordinary request makes no additional query for recovery. The connection reader wakes only on loss. Local log in `/tmp/vm-functional/168-compare.log`.

### Outbound calls with a Secret

[Bind Secret use to the approved outbound destination](https://github.com/Irvingouj/vm-manager/issues/157) uses the same fixture and server with both debug binaries. Run `scripts/test-capped.sh secrets_calls` with `RUST_TEST_NOCAPTURE=1` and each `VIBE_BIN`. For timing, isolate `ordinary_fetch_never_inherits` with the Cargo test runner. The Application makes a bearer call, a plain call, an API key call and another plain call in one request. The origin checks every header. Each sample follows one warm-up and reports the median and p95 of 21 requests.

Five pairs, alternating which runs first, gave the following medians and ranges in milliseconds. Both ranges overlap for each measure.

| Build | Median | p95 |
| --- | --- | --- |
| v0.1.8 | 50.531 (50.508–50.632) | 50.966 (50.776–51.129) |
| Checked destination | 50.501 (50.480–50.571) | 50.900 (50.835–51.086) |

### Applying several migrations

For [Order migration validation, planning, application and verification](https://github.com/Irvingouj/vm-manager/issues/158) and [Reconcile unknown migration commits before settlement](https://github.com/Irvingouj/vm-manager/issues/159), use the `several_pending_migrations_are_all_applied_in_order` case of `scripts/test-capped.sh own_database_migrations`. Isolate it using the Cargo test runner. Set `RUST_TEST_NOCAPTURE=1` and alternate the two debug binaries via `VIBE_BIN`. Each run installs the first Version, times the send of the second Version and checks its effects. The measurement includes serving the deployment request and closing the migration role. It excludes installation and the later assertions.

Medians and ranges in milliseconds, with the order reversed on successive pairs within each comparison.

| Stage | Pairs | v0.1.8 | Candidate |
| --- | ---: | --- | --- |
| Checked plan and staged commit | 7 | 251.471 (245.645–256.174) | 256.341 (253.118–258.890) |
| Recovery enabled, ordinary commit | 7 | 251.082 (247.921–254.982) | 260.393 (256.740–300.591) |
| Repeat, starting with candidate | 14 | 251.372 (247.178–271.780) | 256.250 (253.817–260.162) |
| Reuse the clean platform session | 14 | 248.814 (247.678–254.784) | 212.351 (209.783–218.024) |

The repeat still showed a higher median. A private Postgres server log showed two separate platform connections for a successful comparison and the fresh read after it. The final change avoids that second connection. The same log verifies the two reads remain separate and the migration role takes its lock on a different connection. The final median was 14.7% lower than v0.1.8 in this fixture. The timing does not isolate the cause of the smaller initial difference, measure production throughput or include a lost reply.

The commit tests hold the reply in a private Postgres after a local commit. They check immediate settlement, deferred recovery when connections are refused, and a changed pending digest both with and without a reply. Each test checks the recorded migrations, serving Version and Change history through restart.

## Engine process lifetimes

For [Own engine invocation, cancellation and recovery](https://github.com/Irvingouj/vm-manager/issues/160), alternate the v0.1.8 and current debug binaries in three pairs. Run `scripts/test-capped.sh process_costs admin_disable_in_flight share_requests` with `VIBE_BIN` and `RUST_TEST_NOCAPTURE=1`. The table gives the median and the range of the three results for each build. The disable row includes all twelve held replies per build.

| Observation | v0.1.8 | With owned registrations and handlers |
| --- | --- | --- |
| Warm median, ms | 6.428 (6.355–6.590) | 6.545 (6.441–7.082) |
| Warm p95, ms | 7.119 (6.966–7.147) | 7.239 (7.077–7.865) |
| Idle engine resident plus swap, bytes | 48,889,856 (48,795,648–49,201,152) | 50,053,120 (49,872,896–50,573,312) |
| Serving process growth with 388 held requests, MiB | 19 (19–19) | 20 (19–20) |
| Refusing the next request, ms | 0.593 (0.499–0.735) | 0.607 (0.440–0.849) |
| Serving another Application, ms | 11.865 (11.010–12.467) | 11.505 (11.020–12.806) |
| Disable reply to held reply, ms | 1.926 (1.428–2.042) | 1.647 (1.266–2.465) |

Timing ranges overlap. The idle engine median is 1.11 MiB higher than v0.1.8 and close to the earlier 50,196,480 bytes measured for request ownership. This comparison includes all the changes since v0.1.8. Both builds served another Application while the first held its full share and admitted a retry after capacity returned.

Three additional pairs repeated the [buffered heap trace](#request-ownership-and-observation). Total recorded heap changes had a median of 67,328 (66,816–67,328) on v0.1.8 and 66,048 (65,792–66,048) here. The corresponding counts of positive size changes were 36,982 (36,635–36,987) and 36,211 (36,087–36,214). These partial traces include setup and reallocations. They give a proxy for allocation activity over the whole fixture. Local logs are `/tmp/vm-functional/160-compare.log` and `160-heap.log`.

## Passing on a body after a partial read

For [Passing a partially read body to another call](https://github.com/Irvingouj/vm-manager/issues/108), compare the cases that can succeed on both builds. In three pairs alternate v0.1.8 and the candidate, with one test thread and `RUST_TEST_NOCAPTURE=1`. Run `scripts/test-capped.sh outbound_streams storage_stream_put`, filtering the former to `a_stored_files_body_given_as_a_calls_body` and `request_body_of_64_mib_given_as_a_calls_body`, the latter to `a_body_given_to_a_put_and_read_at_once`. Exclude an initial run with the wrong filter, which ran the new Storage regression on v0.1.8. Medians and ranges follow.

| Observation | v0.1.8 | Reader with its applicable length |
| --- | --- | --- |
| Peak resident growth forwarding a 24 MiB file, MiB | 2.50 (2.42–2.65) | 2.46 (2.42–2.73) |
| Peak resident growth forwarding 64 MiB requests in both framings, MiB | 4.58 (3.95–5.23) | 4.61 (4.06–5.24) |
| Both outbound cases including setup, seconds | 9.06 (9.02–9.07) | 8.87 (8.81–8.92) |
| Competing reader and Storage put including setup, seconds | 3.79 (3.79–3.89) | 3.59 (3.54–3.69) |

The resident ranges overlap. The fixture times include startup, disk activity and assertions. The new partial-read tests check exact bytes and headers at the destination, which v0.1.8 could not deliver. Local logs are `/tmp/vm-functional/108-stream-compare.log` and `108-final.log`.

## Sending an unread response

For [Transfer response stream ownership beyond Application execution](https://github.com/Irvingouj/vm-manager/issues/161), repeat the engine and heap comparisons above in three alternating pairs. Also run `outbound_streams` filtered to `an_answer_of_64_mib_given_back_as_the_response` and `body_response` filtered to `a_200_mib_body_given_back_unread` with one test thread per file through `scripts/test-capped.sh`. The first test measures two responses per run, returned directly and wrapped by Application code. The second echoes a request with a stated length. The new POST regression is separate because it fails on v0.1.8.

| Median (range) | v0.1.8 | Single response owner |
| --- | --- | --- |
| Peak resident growth, 64 MiB outbound answer, MiB | 5.44 (4.16–6.09) | 3.32 (2.90–4.05) |
| Both 64 MiB responses including setup, s | 7.09 (7.04–7.14) | 6.98 (6.93–6.98) |
| 200 MiB echo including setup, s | 9.30 (9.25–9.35) | 9.20 (9.20–9.25) |
| Warm median, ms | 6.696 (6.383–6.762) | 6.828 (6.424–7.040) |
| Warm p95, ms | 7.315 (7.011–7.446) | 7.733 (7.085–7.827) |
| Idle engine resident plus swap, bytes | 48,943,104 (48,906,240–49,217,536) | 49,995,776 (49,942,528–50,167,808) |
| Serving process growth with 388 held requests, MiB | 19 (19–19) | 19 (19–19) |
| Refusing the next request, ms | 0.400 (0.399–0.668) | 0.473 (0.452–0.483) |
| Serving another Application, ms | 11.758 (11.071–11.768) | 11.447 (11.054–11.564) |
| Disable reply to held reply, ms | 2.030 (1.315–2.292) | 1.811 (1.432–2.155) |
| Recorded heap changes | 67,328 (66,816–67,328) | 66,048 (65,792–66,048) |
| Positive size changes | 36,976 (36,640–36,990) | 36,220 (36,090–36,224) |

The streamed answer no longer needs a second queue and forwarding task. Peak growth was lower on all six outbound observations. A queue held up to 1 MiB of chunks. Sampling, allocator retention and the other changes since v0.1.8 also affect the difference. The idle engine remained about 1 MiB larger. The warm latency ranges overlap. Heap counts are the same buffered whole-fixture proxy used above. Local logs are `/tmp/vm-functional/161-compare.log`, `161-heap.log` and `161-stream-compare.log`.

## Resource changes

For [Move Resource changes and cleanup behind typed commands](https://github.com/Irvingouj/vm-manager/issues/166), run three alternating pairs of capped tests on v0.1.8 and the candidate with a single test thread. Select the clean registration with all logins in `resource_register_checked`, checks of the supplied logins and a changed address in `resource_logins_replace`, and the successful move with operations on the new directory in `storage_location`.

| Whole case including setup, seconds, median (range) | v0.1.8 | Resource commands |
| --- | --- | --- |
| Registration | 2.53 (2.53–2.54) | 2.53 (2.53–2.54) |
| Login replacement | 3.15 (3.10–3.15) | 3.05 (3.05–3.10) |
| Storage move | 1.49 (1.49–1.54) | 1.39 (1.39–1.44) |

These times include Postgres and program startup. They cannot isolate the cost of the commands. The two login checks allowed at once still share one limit across registration and replacement. Only an uncertain registration requires a fresh statement under a non-waiting table lock. Ten additional runs of the definite rollback case permitted immediate reuse after cleanup. Local logs are `/tmp/vm-functional/166-adapter.log` and `166-rollback-repeat.log`.

## Pull admission

For [Separate Resource discovery, Grant decisions and pulls from HTTP](https://github.com/Irvingouj/vm-manager/issues/167), alternate v0.1.8 and the candidate in three pairs of capped `api_structure` runs. Use one test thread and select the cases for a Grant at any level and a User without a Grant. The median for both cases including startup was 2.50 s on both builds (2.50–2.50 and 2.46–2.51). These timings cannot distinguish the cost of a single Grant scan. Local log `/tmp/vm-functional/167-adapter.log`.

Separately, hold both database pulls at a catalog lock. The third authorized pull returned busy within the existing 900 ms assertion. After revocation, the next pull by that User was refused for lack of a Grant. Neither sent a statement to the shared database. The two admitted pulls finished with their own original Grant levels and Operation log holders.

### Disconnect while the catalog is locked

On 2026-12-22, run the same `api_structure` with `VIBE_TEST_THREADS=1 RUST_TEST_NOCAPTURE=1 scripts/test-capped.sh api_structure` on Dev Station 2. Compare the preserved `1d30c45` binary (its pull, structure and Operation log sources match `bab4f12c`) and the #171 candidate. Keep the exclusive catalog lock while resetting both clients. Before the change both sessions still waited after 5.006 s. After the change the first observation of zero waiting sessions and both original entries completed as failed came at 24.24 ms (20 ms polling). Two fresh requests occupied the places before unlocking and both succeeded after release.

In the separate saturation case the third pull returned HTTP 503 in 2.36 ms and 2.02 ms respectively, under the 900 ms bound. These are single observations under concurrent test load, not a throughput comparison. Logs: `/tmp/vm-functional/171-lock-{before,after}.log`.

## Contributor decisions after a wait

For [Check current Contributor standing under the Application write lock](https://github.com/Irvingouj/vm-manager/issues/172), run `RUST_TEST_NOCAPTURE=1 VIBE_TEST_THREADS=1 scripts/test-capped.sh contributor_costs` with `VIBE_BIN` alternating between v0.1.8 and the candidate in three pairs. Each run warms up once, then measures eight rounds of accepted API requests on the same installation. Each round changes sharing, sends a Version and goes back to Version 1. Times cover individual HTTP round trips. The ranges below cover all 24 samples per build.

| Median of run medians (sample range), ms | v0.1.8 | Checked writer |
| --- | --- | --- |
| Change sharing | 2.613 (2.203–4.121) | 2.471 (2.251–3.128) |
| Send a Version | 95.308 (93.836–98.759) | 53.165 (52.196–55.481) |
| Go back | 1.615 (1.364–2.482) | 1.786 (1.598–2.138) |

The median go-back took about 0.17 ms longer. Each run's median was higher. The successful path now locks the Application and checks current standing in a fresh statement before switching. Keeping the early check preserves refusal order. Reading the Contributors in the lock statement itself can miss changes committed during the wait. A conflict uses the serving Version already read under the lock. The comparison includes the earlier changes to Version loading and own database preparation. Local log `/tmp/vm-functional/172-compare.log`.

For [Share domain commands and outcomes across API and tool](https://github.com/Irvingouj/vm-manager/issues/162), repeat the same three pairs after moving decisions and records into the registry. The medians in ms for v0.1.8 and the candidate were 2.505 and 2.514 for sharing, 95.153 and 53.063 for sending a Version, and 1.579 and 1.770 for going back. The earlier go-back cost remains visible. The shared command introduces no additional query. Local log `/tmp/vm-functional/162-compare.log`.

## Checking and deploying the same project

For [Run the project checks once through a common preparation path](https://github.com/Irvingouj/vm-manager/issues/173), alternate v0.1.8 and the candidate in three pairs. Run the named files through `scripts/test-capped.sh` with one test thread, selecting one test from each. Times are for the entire case including setup and external tools.

| Case | v0.1.8 median (range), s | Shared preparation median (range), s |
| --- | --- | --- |
| `project_check` clean project | 2.09 (2.09–2.14) | 2.09 (2.09–2.09) |
| `deploy_checks` type error in both commands | 5.90 (5.90–5.90) | 5.90 (5.90–5.96) |
| `deploy_application` later change of description | 4.61 (4.56–4.61) | 4.46 (4.46–4.51) |

The last case includes earlier improvements to deployment on the server. The times cannot isolate the cost of preparation. The separate `project_preparation` cases count one call each to read the Manifest, generate migrations, check types and bundle the project per command. The deployed bundle digest matches the one produced for the load check. Local log in `/tmp/vm-functional/173-adapter.log`.

## Tool dispatch

For [Give tool commands one declaration and one dispatch path](https://github.com/Irvingouj/vm-manager/issues/169), walk the visible command tree in v0.1.8 long help, including the root and omitting clap's generated `help` from recursion. Compare stdout and stderr byte for byte and compare the exit code in fresh processes under a 2 GiB scope. At each of 79 paths run long help, short help and an unknown flag. The first comparison found an extra introductory sentence in both root help forms. The corrected build matched all 237. Also compare `help` followed by each path and, at parents, an unknown command, `--json --help`, help for an unknown command and a bad flag on the final child. All 135 comparisons matched, as did the seven Job and Secret examples from the domain type work.

For each help path discard two pairs to warm the filesystem. Alternate the two binaries for 30 more pairs and measure from starting each process until its output and status are read.

| Help path | v0.1.8 median (range), ms | Shared dispatch median (range), ms |
| --- | --- | --- |
| Root | 5.55 (4.94–7.65) | 5.42 (4.94–6.30) |
| `admin secret set` | 4.63 (4.13–5.58) | 4.60 (4.07–5.09) |
| `go-back` | 4.55 (4.04–6.09) | 4.45 (3.99–4.97) |

The ranges overlap. These commands measure startup and clap, including display, before any network or runtime work. The debug executable grew from 238,122,400 bytes just before this ticket to 240,945,208 bytes (1.19%). The reference measured 236,615,424 bytes. Each operation now passes its concrete future to the runtime, allowing separate monomorphizations and avoiding an additional boxed future at dispatch. File size includes debug information and says little about release size or resident memory. Local logs in `/tmp/vm-functional/169-{before-cli,cli,further,seven}.log`.
