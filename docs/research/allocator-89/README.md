# Storage throughput and idle memory after large puts

Research for [After a burst of large puts the program keeps about 1.4 GiB](https://github.com/Irvingouj/vm-manager/issues/89), 2026-12-24, revision `4dbe9305a0578756ed760420880c1b1133f81b1a`.

**Recommendation (technical choice by the agent).** Keep the
[issue decision](https://github.com/Irvingouj/vm-manager/issues/89#issuecomment-7113242504)
to tune glibc in the runtime image and document the equivalent for a manual
launch. Start with **`MALLOC_MMAP_THRESHOLD_=32768` alone**. That is the
setting with evidence from both the earlier release burst and today's
serial runs. Leave the trim threshold and arena count alone. Check the
image's startup environment in a future install test; keep noisy RSS and
timing observations out of pass/fail assertions. Removing the variable
and restarting restores the default. This study changes no deployment.

## Verified here

The [raw trials](trials.csv) are in execution order. Each row is a fresh
`vibe serve`. A forward pass and a reverse pass give two observations per
case. Rates pool bytes or requests over total elapsed seconds. CPU is the
mean program CPU seconds per 1 GiB transfer. Memory columns show both
passes in MiB, forward then reverse. Growth is idle RSS minus warm RSS
within the same process.

| Case | Put MiB/s | Get MiB/s | Small requests/s | Put / get CPU s | Peak RSS | RSS after 30 s | Growth |
|---|---:|---:|---:|---:|---:|---:|---:|
| default | 238 | 682 | 63.2 | 2.21 / 1.31 | 59.4, 59.1 | 59.4, 59.1 | 5.1, 4.8 |
| mmap | 486 | 941 | 69.3 | 2.04 / 1.51 | 58.9, 57.0 | 57.0, 55.1 | 2.4, 1.8 |
| pair | 361 | 773 | 58.6 | 2.22 / 1.74 | 57.8, 57.9 | 55.6, 55.7 | 1.8, 1.9 |
| arenas | 449 | 873 | 50.1 | 2.16 / 1.73 | 57.6, 57.6 | 55.3, 55.5 | 1.4, 1.2 |
| jemalloc | 367 | 894 | 63.2 | 1.75 / 1.33 | 74.4, 75.5 | 71.7, 71.6 | 9.3, 8.5 |

**Verified settings and trade-offs.** `default` clears allocator overrides;
`mmap` sets the recommended variable; `pair` adds `MALLOC_TRIM_THRESHOLD_=131072`;
`arenas` adds `MALLOC_ARENA_MAX=4` to the pair. The trim value and arena
count were chosen by the agent to compare a fixed initial trim threshold
and a small arena limit. `jemalloc` preloads the installed library into
the program alone; the client checks its mapping. No new dependency was needed.

* With `mmap`, pooled elapsed throughput changed by +104% for puts, +38%
  for gets and +10% for small requests against default. Get CPU increased
  by 15% (1.305 to 1.505 s); put CPU fell by 8%. Small requests used
  2.21 vs 2.23 CPU seconds across 600 requests. The four string puts
  took 0.52 and 0.48 s with `mmap`, 0.52 and 0.34 s by default.
* Timing varied substantially. In the earlier [pilot](pilot.csv), the same
  forward workload without CPU collection, `mmap` served **51** small
  requests/s against **60** by default. The sign reversed. Even within
  the main trials `mmap` gets ranged from 789 to 1,166 MiB/s. Treat the
  rates as observations on a shared machine. A reliable speedup or a
  throughput guarantee remains **unverified**.
* The pair's idle growth overlapped `mmap`'s. Four arenas saved less than
  1 MiB more on average and served 21% fewer small requests than default.
  jemalloc had the lowest put CPU and the highest warm and idle RSS.
  These samples give little reason to add a native dependency. Leaving
  defaults and documenting capacity alone would preserve the earlier
  burst risk if it still applies.

## Read from source

* [The original measurements](https://github.com/Irvingouj/vm-manager/issues/89)
  at `e8e0793` report 1,762 MiB peak and 1,444 MiB after 30 s, versus
  1,057 and 59 MiB with `mmap`. The workload used 24 concurrent requests,
  each making 17 large string puts. Those numbers are historical evidence;
  the original logs and attribution to specific allocations were **not
  verified** here.
* [Storage](../../../crates/vibe/src/storage/mod.rs) accepts 5 GiB files.
  The [directory backend](../../../crates/vibe/src/storage/directory.rs#L1150)
  may join ready pieces for a write; its [read job](../../../crates/vibe/src/storage/directory.rs#L1601)
  allocates a vector of up to 64 KiB. [Protocol pieces](../../../crates/protocol/src/wire.rs#L936)
  can share bytes. A 64 KiB piece need not cause a fresh allocation.
  [Open body limits](../../../crates/vibe/src/storage/bodies.rs) and
  [Gateway argument accounting](../../../crates/vibe/src/gateway/calls.rs)
  constrain live work. They cannot force libc to release freed pages.
* The [Dockerfile](../../../Dockerfile#L75) uses distroless cc Debian 13.
  No allocator override was found in the Dockerfile, Compose files or
  product crates. [Engine startup](../../../crates/vibe/src/engine_processes/spawn.rs#L143)
  clears the environment. Image settings therefore do not propagate to
  engine processes. A linked global allocator could affect both.
* The [glibc manual](https://sourceware.org/glibc/manual/latest/html_node/Memory-Allocation-Tunables.html)
  describes a dynamic mmap threshold starting at 128 KiB. Fixing it
  lower makes more allocations eligible for separate mappings that can
  be returned on free. Trimming depends on a releasable top chunk;
  limiting arenas changes sharing. **Unverified:** syscall counts, exact
  allocator share of peak RSS, and whether any live objects leaked.

## Reproduction and limits

**Verified environment.** Linux 7.3.10-5-omarchy x86-64, 24 available
logical CPUs, glibc 2.44, jemalloc 5.4.0, Python 3.14.10, Rust 1.99.1
dev profile without debug info or incremental compilation. Binary SHA-256:
`91fa4e3eb58e90fe483764f2022f606b9461c34fbd6a3da9c69fb3414305f686`.
Use a prepared Linux checkout with cached build inputs, libclang, the
rig's cached PostgreSQL 18.6.0 (`VIBE_TEST_PG_BIN` can point to its bin
directory), `/usr/lib/libjemalloc.so.2`, user systemd and cgroup v2.
The build used temporary local symlinks `.tools/libclang/libclang.so`
to an already cached libclang 18.1.1 and `.tools/libclang/system-cc`
to `/usr/bin/cc`. Storage used `/tmp` on tmpfs. Run from the repository root:

```sh
bash docs/research/allocator-89/run.sh both > /tmp/allocator89-results.csv
```

[run.sh](run.sh) uses [test-scope.sh](../../../scripts/test-scope.sh),
checks 6 GiB maximum and zero swap, nice 19, two Cargo build jobs and one
test thread. The main run's scope peaked at 2,371,608,576 bytes including
tmpfs, cache, build and all processes (pilot: 3,090,239,488). The
[driver](serve.rs) uses the real [Storage rig](../../../blackbox/src/storage.rs)
and its 768 MiB program watchdog. [client.py](client.py) has a 150 s
deadline per case and sends one request at a time over loopback HTTP
with a new connection each time:

1. Warm a 64 KiB put and get and a 1 KiB string put. Record warm RSS.
2. Time three batches of 100 gets of that 64 KiB file.
3. Stream one 1 GiB [put](../../../blackbox/fixtures/storage-stream-put.js)
   and one 1 GiB [get](../../../blackbox/fixtures/storage-stream-read.js).
   Check acknowledged size, every 64 KiB block and EOF. Record stream RSS.
4. Make four sequential [string puts](../../../blackbox/fixtures/host-call-puts.js)
   of 11,000,000 ASCII bytes each, replacing one key. Check each size.
   Record lifetime high-water RSS, immediate RSS and RSS after 30 s idle.

**Verified measurement boundary.** Elapsed time includes client checks.
CPU uses deltas of `utime + stime` at 100 ticks/s; RSS uses `VmRSS`
and `VmHWM` from the program PID only, excluding engines, client and
Postgres. Linux documents [RSS accounting imprecision](https://man7.org/linux/man-pages/man5/proc_pid_status.5.html).
Small differences deserve caution.

**Not verified.** No release or container run, persistent disk, proxy,
TLS, representative traffic mix, concurrent burst, refused calls, linked
jemalloc or mimalloc. The serial trial cannot establish a production
memory budget, reproduce the reported 1.4 GiB retention or rule out a
leak. Before relying on these numbers for sizing, repeat on a dedicated
release host with the deployed libc and representative traffic.
