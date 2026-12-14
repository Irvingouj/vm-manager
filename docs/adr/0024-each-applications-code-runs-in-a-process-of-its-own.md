---
status: proposed
---

# Each Application's code runs in a process of its own

The product owner decided on 2026-11-27 (the issue "One Application can end the whole program by running out of memory: one process, or a process for each Application?") that isolation is at the level of the Application: each runs in a process of its own. This ADR says where the boundary is, what crosses it and how. It succeeds the parts of ADR 0002 and ADR 0015 named under "What it changes in earlier decisions". The ticket is "Each Application's code runs in a process of its own"; `blackbox/CONTRACT.md` has the interface under the same title.

Status `proposed`: written on 2026-11-28, before the build. Every choice below is technical and marked "chosen by the agent"; the numbers under "Measured" are filled in by the build, and a choice the measurements speak against is changed here before the ticket is closed.

## Why

One program ran every Application's code in V8 isolates inside itself. V8 has no way to refuse an allocation on its heap: when one does not fit after collecting garbage it ends the process (read in V8 152's sources: `src/heap/heap-allocator.cc`, `RetryCustomAllocateOrFail`; `src/api/api.cc`), and an embedder is only told that the limit is near. So one request of one Application (`new Array(2**27).fill(0)`) ended the program for everyone (run for the ticket "No argument and no native of the runtime lets an Application stop the program", 2026-11-24). Only a process boundary keeps a fault of the engine to the Application that caused it.

## What is decided

**The engine process.** The program starts a child of itself for an Application (the same binary, in a mode of its own that no person starts by hand) when the Application is first asked for, and stops it when it has had no request in flight for 2 minutes. One engine process serves every Version of its Application that has a request in flight; it is given a Version's code once and keeps it. There are at most 64 engine processes at once (chosen by the agent): a request that needs one more ends the one idle for longest, and is answered `503` when none is idle. It is still one binary and one image: ADR 0015's measure, "close to run it", stands.

**Where the boundary is.** The engine process holds the engine (V8, the vendored runtime, the engine threads, each request's isolate) and nothing else of the platform. Everything else stays in the program: ingress, sign-in, sharing, authorization, the Operation log and the Change history, the credentials of every Resource, the connections to the databases, Storage, outbound calls, the transactions and the bounds a request is held to. The engine process is started with an empty environment and no file of the program's open but its two channels and standard error; it holds no credential, no connection and no key, and asks the program for every operation. What it writes to standard error the program reads and keeps the last 4 KiB of, for the record of its end; nothing of it reaches the program's own output.

**What crosses it.** Two channels, made by the program before the engine process starts and inherited by it as its standard input and standard output (on Linux and macOS each is one end of a socket pair; Windows comes with the ticket "The tool on Linux, macOS and Windows, installed as an npm package", where the same two channels are named pipes). Each carries HTTP/2 (the `h2` implementation `hyper` already brings), chosen for what it already has and what we would otherwise write and get wrong: many exchanges on one channel, a window per exchange so that neither side buffers what the other does not read, an exchange ended from either side, and a parser written to face a hostile peer.

- **Requests**, the program asking: a Version's code, once; then each request (its head, the User's id and Groups as the code may read them, the body when the code asks for it) and back what the code printed, what it did not catch, and its answer.
- **Operations**, the engine process asking: each host call and each outbound `fetch` with the id of the request that made it, answered with one value; a body the program feeds (a Storage file's, an outbound answer's, the request's own), pulled piece by piece; a body the code feeds (a put's, an outbound request's), pushed piece by piece.

The program decides everything it decided before, in the same place: the Gateway is unchanged and still sees the request's own record (who, which Application, which Version, its transactions, its open bodies, its counts). The program knows which Application an operation is for by the channel it came on, never by what the message says; the request's id in it only chooses among that Application's requests in flight.

**What the program trusts** (the product owner's decision of 2026-11-29). An engine process is a small part of the platform's own code around V8, with the Application's code inside V8. The program trusts what that part says: the size it counted for a call, the time it says a request has left, which request a call belongs to. An Application's code cannot make it say anything else, for it reaches the channels only through the functions that part gives it. What this does not hold is a fault of V8 itself that lets the code run as the whole process: such code could say anything on the channels, and it would also have the program's rights in the operating system, so that making the channels hold alone would close little ("Consequences"). Both are for the day the platform runs code of people it does not trust, together: the engine process confined (system calls, network, file system), V8 kept current, and the program's side of the channels made to hold against any peer. A review and a specification for that last part were written during this ticket and are kept in `docs/research/the-engine-process-as-a-hostile-peer.md`. Until then the release notes' sentence stands: not for untrusted Applications.

What the program does hold, because it needs no hostile code to happen: an engine process that ends in the middle of a message, one that no longer answers (ended as a fault after 10 seconds without a sign of life), one that cannot be started, and a start that says nothing.

**A body never crosses whole, and one the code does not read does not cross at all.** The program keeps the streams it feeds; the engine process has a stand-in for each, filled only once the code reads it. A Storage file answered unread, or the request's own body given back or put into Storage unread, is sent or written by the program from its own stream, as before, and no byte of it enters the engine process. A body the code feeds crosses in the 64 KiB pieces it already had, held to the channel's window. Bytes cross as bytes: a body's piece, a Version's code and an answer's body are never written as JSON text, which is for the small typed messages only.

**A fault.** When an engine process ends that was not asked to (the engine's out of memory, any fault of the engine, the operating system's or the program's memory limit), every request in flight in it is answered with the fixed `500`, its log entry says why, the program's log has one record naming the Application, the reason and the number of requests lost, and the next request starts a fresh process. Requests of every other Application notice nothing.

**The memory limit.** An engine process may hold 2 GiB (resident memory and swap together; a fixed number of the program until the ticket "Limits per request"). The program watches each engine process and ends one past the limit, and on Linux the engine process also marks itself as the first to go when the machine runs out. One owner reads the memory of every engine process (not a thread for each), as often as holds the contract's bound; what it costs with 64 idle processes is under "Measured". On macOS, where only the local run exists, the limit is not held in this version (chosen by the agent; the contract says so). Whether `memory` or `fault` is recorded is decided by what happened (the program ended the process at the limit, or the engine ended it with the exit code it keeps for out of memory), never by what the process wrote to standard error.

**An Application that falls again and again.** A process that ended by a fault less than 60 seconds after it started is not started again at once: the wait doubles from 250 ms to at most 30 s with each such fall, and is forgotten once a process has lived 60 seconds. Requests in the wait are answered `503` at once with `Retry-After`, without starting anything.

**The same on a Builder's machine.** `vibe dev` and `vibe request` run the project in an engine process too, so that what fails locally fails as it does deployed.

**Ending.** Stopping the program stops every engine process. An engine process whose channels close (its parent is gone, however it went) ends by itself. Each engine process is a process group of its own, so a terminal's Ctrl-C reaches the program and not it, and the program ends the group. The program's side is built on `tokio::process` (chosen by the agent: the known library for a child's end, its standard error and its stop, rule 13), with one owner for each process and no thread of its own for any.

## What it changes in earlier decisions

- ADR 0002, "The host process holds the credentials of every registered Resource and can reach Postgres, so a V8 escape exposes them": the process that runs the code no longer holds them. Code that escapes V8 is in a process with no credential and no connection; through the channels it can only ask operations as the Users whose requests are in flight in that process, of that one Application. "Splitting the credential-holding broker into its own process is roadmap work" is done by this. What is not done: that process still runs with the program's rights in the operating system, so escaped code can ask the system for what those rights reach (the Storage directory, another process of the same user). Confining the engine process is the step that closes it ("Consequences").
- ADR 0002, "A context serves one request at a time, so the host keeps a pool of contexts": each request has an isolate of its own, made for it and dropped after it, now inside its Application's engine process.
- ADR 0015, "It contains the host that runs Applications": the program still contains it, and runs it as children of itself.
- `blackbox/CONTRACT.md`, "A failure the code cannot catch", promised that requests in flight on the same Application are answered normally whatever one of them does. For a fault of the engine that is no longer promised: they are lost with it. For a stack overflow and for a request ended at a limit it still is.

## Considered options

- **One process, the engine asked to stop when its heap is nearly full**: what was there. It cannot hold, for the reason under "Why".
- **A process for each request**: the strongest boundary (no User's request shares a process with another's) at the cost of a process start for every request. Not chosen; the measurements say what it would cost.
- **A protocol of our own on one channel**: fewer dependencies, and the multiplexing, the windows and the hostile-peer parsing to write and test ourselves.
- **Connections to a socket the engine process dials** (a loopback port, a socket file): works on every system the same way, and something else on the machine can dial it too. Inherited channels have no name.
- **The Gateway's streams kept in the engine process and fed from the program**: simpler to build, and every file answered unread would cross the boundary twice.

## Consequences

- An Application's first request after 2 idle minutes pays for a process start. Each request and each operation pays for a crossing. Both are measured below.
- The engine threads are per Application now (as many as the program had in all), so one Application's busy code no longer takes engine threads from another's.
- The engine process needs nothing of the system but its two channels, memory and CPU. Taking the rest away from it (system calls, the network, the file system, the sight of other processes) is roadmap work this makes possible; nothing here does it, and until it is done ADR 0002's container (a read-only root, the network limited to the ingress port and Postgres) remains what bounds code that escapes V8.
- Within one Application, a V8 escape still reaches the requests of other Users in flight in that process. A process for each request would close that.
- The vendored runtime gains patches (a host-fed stream and the request's body say when they are first read; the request's streams are set up before the code loads and taken down at its end), listed in `vendor/VENDORED.md`.
- **The order of two kinds of record.** What the code prints reaches the program's log through the engine's messages, and a `host-call` record is written when the Gateway decides the call. Each kind keeps its own order, as the contract promises; a printed line and a host call made right after it may stand in the log in the other order than the code made them. Known and accepted: nothing promised more, and a reader who needs the order of the two has the times in the records.
- **Where a call's bounds are decided.** The request's own bounds on its calls (1,024 calls, 16 MiB, "A host call's arguments are bounded") are kept by the engine, which asks them before it copies a call's arguments; the Application's share and the program's 256 MiB are the program's, decided when the call reaches it. A call counts against its request from when it is made to its answer, as the contract says; before the split a stored file's body still being fed held its call's place after the answer too (at most the 16 files a request may have open). Known and accepted. The engine process says a call's size before it sends the arguments, and the program refuses on the size, so that it holds nothing of a call it does not take.
- **How a body ends is said in one of three words.** A body that crosses the channels ends with its end, with a failure said in words by the side that saw it (the code's stream errored, the request's body failed under its reader, a bound was passed), or with `Gone`: its source went away without either, because its request ended, its engine process ended, or the channel broke. An operation reading a body that is gone is given up as one whose request ended is (`request-ended`), never failed `body-failed`; a channel that closes with no word reads as `Gone`. Before this, what an Operation log entry said of a put lost with its request depended on whether the program saw the request's end or the body's first (found by `process_fault_operations` and `storage_stream_bounds`; chosen by the agent).
- **What a call says with its answer, and how long its exchange lives.** The program's answer to a call carries, for each body of the code's own the call named, whether it was handed back (the call was answered with no work done: found malformed, past a bound) or is the call's (it took the body, or went on to work: an operation, a refusal that writes its entry). The program decides that from the kind of its decision alone, and the engine process gives the code's stream back or leaves it locked from that member and nothing else; before, both sides inferred it from what had arrived so far, and a refused put left its stream locked or not by chance. A call's exchange lives until its answer is written and every body due on it has ended, so that an answer that comes before the call's own body is sent whole does not cut the sending; a body piece its consumer does not take within the request's time ends that body for good, and nothing after the missing piece is delivered. A stream a call names is held from the call on: no function the code can reach cancels it (a patch of the vendored runtime, `vendor/VENDORED.md`, patch 54). A call that is refused leaves nothing of its body in the program. Found by a review after the split and held by `storage_stream_taken`, `outbound_early_answer`, `host_call_refused_bodies` and unit tests (chosen by the agent).
- **The end of a request's body is said, never inferred.** Ingress writes the body's end (`BodyMessage::End`) when the body arrived whole, and for a stated length only when that many bytes were read; every reader of its channel (the table's feeder of the request's body, the body the connection sends back) takes a channel that closes with no word as a body that failed, in Ingress's own words, so a put it was given to answers `body-failed` and a call `body-failed`. Before, a closed channel read as a clean end, and the platform closing a connection at its 60-second limit under a request still receiving its body (the handler's future is dropped and its reading task with it, with no word) made the code read the part that had arrived as the whole body, a put land it as a whole file with an entry `allowed`, and a `fetch` send it with a clean end. The same was on `main` (issue #109; seen 12 of 12 on both builds). It is a failure and not `Gone`, because the request runs on, and an entry says `request-ended` only of a request that ended; at a request's own end the table's entries are dropped before Ingress drops its reader, so no failure is written for a body cut by its request's end. Held by `body_passed_on_request_ends` and unit tests (chosen by the agent); until the ticket "Limits per request" also by `body_connection_limit`, whose case no longer happens: from that ticket the limit on a connection's life does not run while an Application's code is answering a request on it (blackbox/CONTRACT.md, "Limits per request: When a request ends, what it left under way is ended"), and the test, now `body_served_across_connection_limit_timing`, holds that such a request is served whole.
- **The memory limit is the process's.** Requests in flight on one Application share its 2 GiB: sixteen requests each at its own bounds (a heap of 64 MiB, buffers of 64 MiB) reach it, and all of them are then lost. A bound for one request, and setting the limit, are the ticket "Limits per request".

## Three crates

The product owner's decision of 2026-11-30: what runs in another process is a crate of its own, so that the compiler holds the boundary and not only a test that reads files; and the split leaves room for the platform to run on two or three hosts later.

- **`vibe-protocol`** (`crates/protocol`) is what the program and an engine process say to each other and nothing else: the request boundary (the traits `Engine` and `Program` and their messages), its wire over the two channels (frames, exchanges, windows, the protocol's version), and the few values those name (a JSON value of no fixed shape, a closed set of words, an Application's name, a User's id, a task with an owner). It depends on no other crate of ours and on nothing of the vendored runtime.
- **`vibe-engine`** (`crates/engine`) is everything that runs inside an engine process: the vendored runtime and its worker threads, the host side of the natives, the glue, the engine process's side of the protocol. It depends on `vibe-protocol` and never on the program, so code in an engine process cannot name the platform database, a credential or the Gateway. Its public items are three: the entry `run`, the error that entry answers, and `has_startup_snapshot` for `vibe --version`.
- **`vibe`** (`crates/vibe`) is the program: everything else, with the part that starts, watches and ends engine processes (`engine_processes/`). It depends on `vibe-protocol`, names `vibe-engine` in `main.rs` alone, and depends on nothing of the vendored runtime: its table of body streams is its own (`body_streams.rs`), where before the split it was the runtime's.
- **One executable still** (chosen by the agent): the program starts itself again with the engine flag, and `main.rs` hands over to `vibe_engine::run`. The install, the image and `vibe dev` are as they were, and two executables remain possible without moving code between crates.
- `blackbox/tests/structure_crates.rs` holds the directions (the protocol on neither, the engine not on the program, the program on the engine in `main.rs` only and not on the runtime) and the engine's public items; the other structure tests read all three crates.

**Room for more hosts** is three things kept, and nothing built (chosen by the agent):

- No message of the protocol carries something that means something on one machine only: no process id, no local path, no file descriptor, no shared memory; a Version's code and every body cross the channel as bytes; an execution deadline crosses the wire as a length of time remaining. A Job event carries its scheduled instant as Application data (addendum below).
- The protocol's functions take any byte stream. The socket pairs, the process ids, the signals, the exit codes and the reading of a process's memory stay behind the program's one seam for starting a process (`engine_processes/spawn.rs`) and beside it (`memory.rs`): running an engine process on another host replaces that seam.
- The protocol's version is said in the engine process's first word, and a version the program does not speak is refused.

Not built: a transport between hosts, the authentication of a channel (today a channel is trusted because the program made it and handed it down), and the choice of a host for a process. Not solved either, and a matter of its own: what one program holds in its memory alone (the bounds on calls and bodies, an Application's share, the table of engine processes) is per program when several programs serve side by side.

A bound that came with the program's own table of body streams (chosen by the agent): a request holds at most 16,384 streams in it, far past what the contract's bounds on open bodies let a request reach, and one more is refused `unavailable`.

## How it is built

In two stages, each of them the whole loop of `AGENTS.md`.

1. **The seam, inside one process.** The runner is split along the boundary above into the engine's side and the program's side, which speak only through the two interfaces that will cross: the stand-in streams, the operations sent by request id, the printed lines and the answer as messages. No process is started yet; every existing test holds it.
2. **The process.** The same two interfaces carried over the two channels; starting, watching, stopping and starting again; the memory limit; the local run; the out-of-memory tests of the earlier ticket no longer ignored.

**Tests below the black-box seam.** Almost everything here is seen from outside: the black-box tests start the real program, look at its processes and send them signals. What no test from outside can make happen with the program's own executable as the engine is a start that fails (no process at all; a process that says nothing; one that ends before its first word). Those are held by tests in the `vibe` crate of the part that keeps the processes, given a stand-in for "start a process" by the test (the one seam: a trait with one method), written first by the test agent (chosen by the agent). A hostile peer on the channels is not tested, by "What the program trusts".

## Measured

**Before the split, for the size of the memory limit** (2026-11-28, the development machine, a debug build of `main` at `c3decc7`, one program running the code itself; a one-off test in a capped scope, resident memory and swap of the program sampled every 50 ms; the numbers are in megabytes):

| Requests in flight at once, each waiting 3 s on a timer | before | peak | after |
| --- | --- | --- | --- |
| 1 | 50 | 53 | 52 |
| 32 | 52 | 117 | 100 |
| 64 | 100 | 182 | 148 |
| 128 | 148 | 312 | 242 |
| 256 | 242 | 570 | 432 |

The rows were run one after another on one program, so each starts from what the one before left. A request in flight that does nothing holds about 2 MB, and 256 of them (what 8 engine threads run at once) about 520 MB over the idle program. The limit was first written as 1 GiB; that leaves a request about 2 MB of its own before a full engine process is ended for all of them, so it is 2 GiB (chosen by the agent).

**After the split** (2026-11-30, the development machine: 12 cores, Linux 6.8, 23 GiB; "now" is this branch at `2af31fb`, "before" is `main` at `39736f5`, where the code runs in the program; each program in a capped scope, driven by the black-box rig's client over the stand-in sign-in, one request at a time; neither build has a V8 startup snapshot, as `vibe --version` says; measured by an agent with a one-off driver, the logs read by the driving session).

What the boundary adds, the median of 500 requests in microseconds, two runs each (95th percentile in brackets):

| Build | `/plain`, no host call | `/call`, one host call (`whoami`) |
| --- | --- | --- |
| before, release | 4,577 (4,853) and 4,564 (4,770) | 4,716 (4,930) and 4,698 (4,950) |
| now, release | 4,731 (4,898) and 4,803 (5,004) | 5,047 (5,251) and 5,079 (5,412) |
| before, debug | 5,345 (5,550) and 5,381 (6,044) | 5,543 (5,910) and 5,549 (5,805) |
| now, debug | 6,126 (6,472) and 6,011 (6,312) | 7,101 (7,488) and 6,980 (7,473) |

On a release build the crossing adds about 0.15 to 0.25 ms to a request and about 0.15 ms more for a host call (0.33 to 0.38 ms for the request with one call). Most of the 4.6 ms that both builds share is the rig's client and the sign-in, which was not taken apart.

| | release | debug |
| --- | --- | --- |
| The first request to an Application whose process is not running (10 fresh Applications): median, largest | 10.0 ms, 24.7 ms | 14.4 ms, 52.1 ms |
| One engine process that answered one request and has none in flight, resident memory and swap (three runs) | 28.3 to 28.5 MB | 45.7 to 46.2 MB |
| The program's CPU with 1 idle engine process, and with 64 (CPU seconds a second, over 30 s) | 0.001, 0.031 | 0.002, 0.051 |
| Code that allocates WebAssembly memory without bound (10 Applications): the largest the engine processes held, sampled every 50 ms; the program's own peak | 2,145 MB, 26 MB | 2,103 MB, 45 MB |

So a first request pays about 5 ms for the start of its process on a release build (10.0 ms against the 4.7 ms of a request to a running one). Sixty-four idle engine processes cost the program about 3% of one core (the memory reader and the signs of life together; they were not told apart) and hold about 1.8 GB between them. All 20 runs of the unbounded code ended with `reason` `memory`; none was seen over the 2 GiB limit (2,147 MB), as sampled, and the program's own memory did not grow with the engine process's.

**Which limit holds on which system.** Linux: the program's reader ends the process at 2 GiB, as measured above. macOS: the limit is not held in this version ("The memory limit", above). The release pipeline's trial on macOS (a rehearsal on this branch, run 46555053777) builds the tool there and sends one request with `vibe request`, which runs the project's code in an engine process as the local run does on Linux; it was answered. That is all that was tried on macOS: no number above was measured there.

## Job event time, 2026-12-13

Chosen by the agent for [Parse Job intervals and occurrence timestamps at the boundary](https://github.com/Irvingouj/vm-manager/issues/144). A process measures an execution deadline on its own clock. Only the remaining duration can travel between processes. This rule applies to time limits and waits.

A Job's `scheduledAt` tells Application code when an occurrence was due, including when execution is late. Postgres supplies that instant (ADR 0039). The Request runner takes the existing `JobEvent` message with `scheduled` in UTC text. The engine passes the text to the handler unchanged and never uses it to set a timeout or to decide whether work is due. Neither the wire version nor the engine's clock dependencies change.

## Ownership during cancellation, 2026-12-13

Chosen by the agent for [Own engine invocation, cancellation and recovery](https://github.com/Irvingouj/vm-manager/issues/160).

A process owns one table of up to 1,024 requests. Registration reserves room for the terminal events before submission. Dropping an unanswered submission removes that exact registration and asks its process to end the request. At most 1,024 such best-effort messages can be in flight per process. At capacity the program drops further notifications. Acceptance transfers the registration and process claim to the receiver. A broken exchange with a process that has served work leaves the watcher to deliver the cause and end together. Shutdown drains the same table. A process claim kept across a Version load can be taken only by its request in the same Application before expiry.

Starting a child occupies one of 64 blocking tasks until the fork finishes. The program waits up to five seconds for the fork, separately from the existing five seconds for the first word. A full set reports a resources failure. An abandoned fork drops and ends any child it creates. The manager publishes the child and watcher together under the lock that guards shutdown. The starter and watcher count an early fall once and share the same restart delay.

Both channels use `wire::Handlers`. A reset can free an HTTP/2 stream while the handler still has work. Each channel counts these handlers against its existing stream limit, reaps finished tasks and answers 503 when full. Admission never waits for a place because active work may need the same connection to make progress. An admitted call releases its turn after the first poll of the program's decision. A refusal takes no body. A call or body transfer may shorten the registered request's deadline.

An argument over 64 KiB moves to a blocking parser together with its admission. The parser keeps the bytes charged through its last read even if the request ends or its process is replaced. One set of up to 4,096 parsers covers the program. Large arguments under the existing 256 MiB budget fit within this count. Excess input is refused without queuing more work. Body transfer retains at most one pending message outside the bounded channels and reserves room by borrowing the sender. Handoffs precede the reply. The reply keeps its reservation through the write or abandonment. An early reply can leave a body consumer running. A disconnected peer closes the feeds and the operation has until the request deadline plus the existing 15 seconds of grace to finish.

## A reader offered after a partial read, 2026-12-13

Chosen by the agent for [Passing a partially read body to another call](https://github.com/Irvingouj/vm-manager/issues/108). The program can know a source's original size even after the engine has read some bytes. The engine may have buffered more bytes than the Application consumed. Counting deliveries to the engine cannot tell the program the remaining length.

The request's `BodyStreams` table records who owns the reader. An untouched stream stays whole until taken. Once the engine takes a program-fed stream, it can offer only the unread remainder to another call. The call takes a reader and its applicable length together under the table lock. Withdrawing an unused offer returns ownership to the engine. The existing refusal decides what Application code can read afterwards.

For a remainder, `fetch` uses chunked transfer and the existing rule against replaying streamed bodies (ADR 0020). A Storage put applies its byte bound as it reads (ADR 0019). An untouched request with a declared length still gets the early size check. No extra bytes cross the process boundary to determine a length, and the program keeps no second copy of lengths for readers held by the engine.

## The length belongs to the returned reader, 2026-12-13

Chosen by the agent for [Transfer response stream ownership beyond Application execution](https://github.com/Irvingouj/vm-manager/issues/161). Before forwarding any bytes, the Request runner takes the source pump and its declared length for the stream the Application returned. Only an unread request body can use the length declared on the incoming request. A returned outbound answer with no known length stays chunked, including when the Application wraps its body in a new response. Ingress receives no separate request length to use as a fallback.

Only one unread, program-fed reader can leave a request for its response. `BodyStreams` removes that reader from the table under its lock. The table retains the registration until the response drops it, so a later call cannot take or cancel that stream. A guest stream or a reader already taken by the engine is ineligible, even when the engine offers a remainder to a call.

The Request runner returns one `sent::ResponseStream`. It owns the reader and either the request's own bridge from Ingress or a pump taken from the registry of open bodies. Every program pump owns its sole sender. Cleanup uses weak references so a slow client keeps only that source and its places. The runner's guard ends all remaining operations and bodies on every exit. An early outbound answer leaves the upload subject to the end of its request. Ingress transfers its input task only when the response returns the request's own body.

The connection reads the original queue of at most 17 messages. This removes one forwarding task and a second queue of up to 16 chunks of 64 KiB per streamed Application response. The only clean end is an explicit end message. A failure after data waits one poll for the connection to flush, then fails even if the sender has gone away. Application and static streams share the existing disable and 30-second idle watchdog. A bodiless answer drops an offered reader immediately.
