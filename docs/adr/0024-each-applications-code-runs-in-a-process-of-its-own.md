---
status: proposed
---

# Each Application's code runs in a process of its own

The product owner decided on 2026-11-27 (the issue "One Application can end the whole program by running out of memory: one process, or a process for each Application?") that isolation is at the level of the Application: each runs in a process of its own. This ADR says where the boundary is, what crosses it and how. It succeeds the parts of ADR 0002 and ADR 0015 named under "What it changes in earlier decisions". The ticket is "Each Application's code runs in a process of its own"; `blackbox/CONTRACT.md` has the interface under the same title.

Status `proposed`: written on 2026-11-28, before the build. Every choice below is technical and marked "chosen by the agent"; the numbers under "Measured" are filled in by the build, and a choice the measurements speak against is changed here before the ticket is closed.

## Why

One program ran every Application's code in V8 isolates inside itself. V8 has no way to refuse an allocation on its heap: when one does not fit after collecting garbage it ends the process (read in V8 152's sources: `src/heap/heap-allocator.cc`, `RetryCustomAllocateOrFail`; `src/api/api.cc`), and an embedder is only told that the limit is near. So one request of one Application (`new Array(2**27).fill(0)`) ended the program for everyone (run for the ticket "No argument and no native of the runtime lets an Application stop the program", 2026-11-24). Only a process boundary keeps a fault of the engine to the Application that caused it.

## What is decided

**The engine process.** The program starts a child of itself for an Application (the same binary, in a mode of its own that no person starts by hand) when the Application is first asked for, and stops it when it has had no request in flight for 2 minutes. One engine process serves every Version of its Application that has a request in flight; it is given a Version's code once and keeps it. It is still one binary and one image: ADR 0015's measure, "close to run it", stands.

**Where the boundary is.** The engine process holds the engine (V8, the vendored runtime, the engine threads, each request's isolate) and nothing else of the platform. Everything else stays in the program: ingress, sign-in, sharing, authorization, the Operation log and the Change history, the credentials of every Resource, the connections to the databases, Storage, outbound calls, the transactions and the bounds a request is held to. The engine process is started with an empty environment and no file of the program's open but its two channels and standard error; it holds no credential, no connection and no key, and asks the program for every operation.

**What crosses it.** Two channels, made by the program before the engine process starts and inherited by it as its standard input and standard output (on Linux and macOS each is one end of a socket pair; Windows comes with the ticket "The tool on Linux, macOS and Windows, installed as an npm package", where the same two channels are named pipes). Each carries HTTP/2 (the `h2` implementation `hyper` already brings), chosen for what it already has and what we would otherwise write and get wrong: many exchanges on one channel, a window per exchange so that neither side buffers what the other does not read, an exchange ended from either side, and a parser written to face a hostile peer.

- **Requests**, the program asking: a Version's code, once; then each request (its head, the User's id and Groups as the code may read them, the body when the code asks for it) and back what the code printed, what it did not catch, and its answer.
- **Operations**, the engine process asking: each host call and each outbound `fetch` with the id of the request that made it, answered with one value; a body the program feeds (a Storage file's, an outbound answer's, the request's own), pulled piece by piece; a body the code feeds (a put's, an outbound request's), pushed piece by piece.

The program decides everything it decided before, in the same place: the Gateway is unchanged and still sees the request's own record (who, which Application, which Version, its transactions, its open bodies, its counts). The program knows which Application an operation is for by the channel it came on, never by what the message says; the request's id in it only chooses among that Application's requests in flight.

**A body never crosses whole, and one the code does not read does not cross at all.** The program keeps the streams it feeds; the engine process has a stand-in for each, filled only once the code reads it. A Storage file answered unread, or the request's own body given back or put into Storage unread, is sent or written by the program from its own stream, as before, and no byte of it enters the engine process. A body the code feeds crosses in the 64 KiB pieces it already had, held to the channel's window.

**A fault.** When an engine process ends that was not asked to (the engine's out of memory, any fault of the engine, the operating system's or the program's memory limit), every request in flight in it is answered with the fixed `500`, its log entry says why, the program's log has one record naming the Application, the reason and the number of requests lost, and the next request starts a fresh process. Requests of every other Application notice nothing.

**The memory limit.** An engine process may hold 1 GiB (resident memory and swap together; a fixed number of the program until the ticket "Limits per request"). The program watches each engine process and ends one past the limit; where the operating system has a limit of its own that fits a V8 process, the engine process sets it on itself before it loads any code, and on Linux it also marks itself as the first to go when the machine runs out. Which limit was chosen on each system is under "Measured".

**An Application that falls again and again.** A process that ended by a fault less than 60 seconds after it started is not started again at once: the wait doubles from 250 ms to at most 30 s with each such fall, and is forgotten once a process has lived 60 seconds. Requests in the wait are answered `503` at once with `Retry-After`, without starting anything.

**The same on a Builder's machine.** `vibe dev` and `vibe request` run the project in an engine process too, so that what fails locally fails as it does deployed.

**Ending.** Stopping the program stops every engine process. An engine process whose channels close (its parent is gone, however it went) ends by itself.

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
- The vendored runtime gains one patch (a host-fed stream says when it is first read), listed in `vendor/VENDORED.md`.

## How it is built

In two stages, each of them the whole loop of `AGENTS.md`.

1. **The seam, inside one process.** The runner is split along the boundary above into the engine's side and the program's side, which speak only through the two interfaces that will cross: the stand-in streams, the operations sent by request id, the printed lines and the answer as messages. No process is started yet; every existing test holds it.
2. **The process.** The same two interfaces carried over the two channels; starting, watching, stopping and starting again; the memory limit; the local run; the out-of-memory tests of the earlier ticket no longer ignored.

## Measured

To be filled in by the build, on the development machine and by the release pipeline's trial on macOS: the time of a first request to an Application whose process is not running; the memory of one idle engine process; what the boundary adds to one request and to one host call; which memory limit holds on each system.
