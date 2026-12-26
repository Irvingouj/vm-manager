# Vendored crates

Only crates we change are copied here (ADR 0002). Everything else is a git or crates.io dependency at a pinned tag; see `../Cargo.lock`. In particular `openworkers-core` is the unmodified upstream tag `v0.18.1` (commit `0bdc4e4e`).

## openworkers-runtime-v8

- Upstream: https://github.com/openworkers/openworkers-runtime-v8
- Commit: `4ea28c1c26ea10920ad71b8e7bec264f735f7e6e` (tag `v0.18.7`, 2026-11-01)
- Licence: MIT, `LICENSE` kept.
- Copied: `Cargo.toml`, `build.rs`, `LICENSE`, `README.md`, `clippy.toml`, `src/`, `gc-derive/` (via `git archive`). Not copied: `tests/`, `examples/`, `docs/`, `.github/`, `Cargo.lock`, `CLAUDE.md`, `.cargo/`.
- Wired in by `[patch."https://github.com/openworkers/openworkers-runtime-v8"]` in `../Cargo.toml`, so our manifests still name the upstream tag. The crate is excluded from our workspace and is not held to our lint settings.
- The unmodified copy is its own commit ("Vendor openworkers-runtime-v8 v0.18.7 unmodified"), so `git diff <that commit> -- vendor/openworkers-runtime-v8` shows exactly our changes.
- Taken from the throwaway spike branches `spike/execution-core-cross-platform` and `spike/identity-pass-through`, where the patches were written and tested (`docs/research/execution-core-on-three-platforms.md`, `docs/research/identity-pass-through.md`).
- Used by `vibe-engine` (`crates/engine`) alone, with `openworkers-core`: the program (`crates/vibe`) names no crate of the runtime (`blackbox/tests/structure_crates.rs`). Where a patch below speaks of the program-side `StreamManager` (the bodies of host calls and the request's own body on the program's side, in the patches of ADR 0024's seam, 40 and after) or of the request Ingress hands the runner, the program has its own since: `body_streams::BodyStreams` and `runner::Incoming`. The runtime's `StreamManager` keeps the code's streams in the engine process, and the engine crate converts between the protocol's messages and the runtime's.


## openworkers-serde-v8

- Upstream: https://github.com/openworkers/serde-v8, published as `openworkers-serde-v8` 152.2.2 on crates.io (a fork of Deno's `serde_v8`; MIT, Deno authors 2018-2025).
- Licence: MIT by the crate's manifest (`license = "MIT"`). Neither the published package nor the upstream repository has a licence file (looked at on 2026-11-24), so `LICENSE` here is the MIT text written by us, with the copyright lines the sources themselves carry ("Copyright 2018-2025 the Deno authors") and the publisher's name.
- Copied: `Cargo.toml` (the published manifest, with the crate's own tests, examples and dev-dependencies left out), `lib.rs`, `de.rs`, `ser.rs`, `error.rs`, `keys.rs`, `payload.rs`, `magic/`, `README.md`.
- Wired in by `[patch.crates-io]` in `../Cargo.toml`, so the runtime's manifest still names the published version. The crate is excluded from our workspace and is not held to our lint settings.

## openworkers-glue-v8

- Upstream: https://github.com/openworkers/glue-v8, published as `openworkers-glue-v8` 152.2.0 on crates.io.
- Licence: MIT by the crate's manifest (`license = "MIT"`). Neither the published package nor the upstream repository has a licence file, and no source file names a copyright holder (looked at on 2026-11-24), so `LICENSE` here is the MIT text written by us with the publisher's name.
- Copied: `Cargo.toml` (the published manifest, with the tests and dev-dependencies left out), `src/`, `README.md`.
- Wired in by the same `[patch.crates-io]`. It is a proc-macro crate: the change is in the code it generates.

## openworkers-wintertc

- Upstream: https://github.com/openworkers/openworkers-wintertc
- Commit: `51df92ac086fb00e3a259255d216f078e26adbc4` (tag `v0.1.11`, 2026-10-13)
- Licence: MIT, `LICENSE` kept.
- Copied: `Cargo.toml`, `LICENSE`, `README.md`, `src/`, `js/`. Not copied: `test/` (the Bun corpus, which the crate's own `include` leaves out of the package too).
- Wired in by `[patch."https://github.com/openworkers/openworkers-wintertc"]` in `../Cargo.toml`, so the runtime's manifest still names the upstream tag. Excluded from our workspace and not held to our lint settings.

Every upstream upgrade must re-apply every patch below.

### Patch 1: a CPU-time limit on Windows

| File | Change |
|---|---|
| `src/security/cpu_enforcer.rs` | The macOS CPU watchdog becomes `watchdog`, shared by macOS and Windows; only reading a thread's CPU time is per OS (`sys`). Windows `sys` holds an `OpenThread` handle per turn-running thread and reads it with `GetThreadTimes`. Linux untouched. |
| `src/security/cpu_timer.rs` | `get_thread_cpu_time` on Windows via `GetThreadTimes(GetCurrentThread())` instead of `None`. |
| `Cargo.toml` | `windows-sys` 0.61 (`Win32_Foundation`, `Win32_System_Threading`) for `cfg(windows)`. |
| `build.rs` | Failing to create the empty snapshot file at `RUNTIME_SNAPSHOT_PATH` is a cargo warning, not a panic. |
| `src/platform.rs` | New `platform::set_snapshot(&'static [u8]) -> bool`: the host can supply the snapshot at run time instead of the compile-time path. |

### Patch 2: the host is entered inside the Application's call

Upstream sent an `invoke` call past the inline budget (16 per turn), and every outbound `fetch`, unpolled to the scheduler, whose task entered the host later, possibly while the next request was in flight. The host reads the request in flight when it is entered, so it could attach one User's operation to another User's request.

| File | Change |
|---|---|
| `src/runtime/bindings/fetch.rs` (`setup_invoke`) | An invoke call is always polled once inside the guest's JS call, also past the inline budget, so the host's `handle_binding_invoke` is entered while the request that made the call is in flight. Past the budget the (ready) result still goes through the scheduler, so the turn still ends. |
| `src/runtime/bindings/fetch.rs` (`__nativeFetchStreaming`), `src/runtime/bindings/state.rs`, `src/runtime/scheduler.rs` | Outbound `fetch` likewise enters the host (`ops.handle(Operation::Fetch)`) inside the guest's call and polls it once; `SchedulerMessage::FetchStreaming` carries that future instead of the request. `FetchState::ops` is no longer behind the `invoke` feature. |

Only these two operation kinds (host functions through `invoke`, and outbound `fetch`) are patched. Every other operation kind of the runtime (binding fetch, storage, KV, database, D1, worker, Durable Objects, WebSocket connect) still enters the host from a scheduler task, so the host must not expose them to Applications.

### Patch 3: `console.log` reaches the host as `Log`

Upstream sent `console.log` and `console.info` to the host with the same level (`Info`), so a host could not report which one the Application called. `openworkers-core`'s `LogLevel` already has a `Log` variant that nothing produced.

| File | Change |
|---|---|
| `src/runtime/bindings/console.rs` | `console.log` passes level code 5, and the native side maps 5 to `LogLevel::Log`. The other methods are unchanged. |

### Patch 4: a script that throws while loading reports its stack

Upstream reported an error thrown by a script's top level as the error's text alone (`Error: message`), so a host could not say where the script failed.

| File | Change |
|---|---|
| `src/execution_context.rs` (`evaluate_script`, both the source and the code-cache branch) | `TerminationReason::Exception` carries the error's stack (`TryCatch::stack_trace`) when it has one, and its text otherwise, as before. |

### Patch 5: arguments of a host call that throw while read do not abort the process

Upstream read the arguments of `__nativeBindingInvoke` with `serde_v8`, which unwraps every property read. A property read that throws (a getter, a Proxy trap) panicked inside the V8 callback, and a panic there cannot unwind, so the whole process aborted: one Application could stop every other one. Found by the hostile fixture's "an argument whose getter throws".

| File | Change |
|---|---|
| `src/runtime/bindings/fetch.rs` (`setup_invoke`) | The arguments are read with `v8::json::stringify` and parsed with `serde_json`. What the guest's code throws while they are read goes back to the guest as the call's exception; `undefined` and what JSON cannot hold become `null`. |

The runtime's other natives (`__nativeBindingFetch`, the KV, storage and database ones) still read their arguments with `serde_v8`. This program serves no binding of those kinds, and the hostile fixture calls them with plain values only, so they were not changed here; they are worth the same patch before any of them is served.

### Patch 6: the host learns which host-fed stream became the response's body

The platform sends a body the host itself feeds and the code did not read (today the request's own body given back, `new Response(request.body)`) from the connection itself, so that it goes out after the code has ended and never passes through JavaScript or is collected (ADR 0019, "Bodies: a handle and a stream"). A native stream given as a `Response`'s body already arrives at the host as a `ResponseBody::Stream` without passing through JavaScript (`js/stream_body.js`, `read_response_object`); what the host could not tell was whether that stream was one the host fed (and not some `ReadableStream` of the code's own) and whether the code had read from it. Only both together make it the host's to send: a body the code began to read is no longer one the host can vouch for.

| File | Change |
|---|---|
| `src/runtime/stream_manager.rs` | `StreamManager` keeps the host-fed streams and whether the guest has read from each (`mark_host_fed`, set by `pump_request_body`; `read_chunk` notes a read; `host_fed_read`), and the response's host-fed body (`note_host_response`, `host_response`, a `HostResponse { read }`). All of it is cleared by `clear()` with the rest of a context's streams. |
| `src/execution_context.rs` (`trigger_fetch_event`, phase 3) | Before the response is sent to the host, the response's `_responseStreamId` (the existing `get_response_stream_id`) is looked up in the manager; when it is a host-fed stream the manager notes it and whether it was read. |

The host reads `host_response()` through `Worker::stream_manager()` (no new API on `Worker`) after `exec`, before the context is dropped: a host-fed body the code did not read is sent by the host as it is; every other body is collected as before. The response's bytes are unchanged.

`pump_request_body` has two callers, and the marking reaches both: `src/execution_context.rs` (`trigger_fetch_event`, an HTTP fetch — the path this program serves) and `src/execution_context/durable_object.rs` (a Durable Object's fetch, which this host does not expose).

### Patch 7: a chunk the code writes to the host is at most 64 KiB

| File | Change |
|---|---|
| `src/runtime/bindings/streams.rs` (`response_stream_write`) | A chunk larger than `stream_manager::MAX_CHUNK_BYTES` (65,536) is refused with an `Err`, which the `glue_v8` method wrapper throws into the guest. |
| `src/js/stream_body.js` (`streamBody`) | The platform's own response pump cuts a larger chunk into pieces of at most 64 KiB before writing each, so code that answers a body of its own is not refused for its chunk sizes. |

### Patch 8: at most 16 streams of the code's own towards the host for one request

| File | Change |
|---|---|
| `src/runtime/stream_manager.rs` | `MAX_GUEST_STREAMS` (16) and the set of the streams of the guest's own made in the context (`check_guest_stream`, `mark_guest_stream`; cleared by `clear()` with the rest). The set is also what patch 12 refuses every other stream id against. |
| `src/runtime/bindings/streams.rs` (`response_stream_create`) | The 17th `__responseStreamCreate` is an `Err`, which the `glue_v8` method wrapper throws into the guest. Called from the guest's handler, the throw is the handler's and the request is the fixed `500` (measured). Called from the platform's response pump (`js/stream_body.js`), after the guest made 16 streams itself, the throw ends the pump without an answer: the event then fails with `No response set` and the request is the fixed `500` too (measured, about 9 s after the request began). |

The set is per context. This program makes one context per request (the runner has no pool), so the bound is one request's, as the contract has it; under the runtime's own pooled path `clear()` resets it between requests.

### Patch 9: the request's body is read only when it is asked for

CONTRACT.md, "What an Application is handed": "The request's body is not read before the code asks for it or hands it on ... A body nobody has asked for yet is not read and not timed ... A client that sent `Expect: 100-continue` is told `100 Continue` only when the body is asked for". Hyper sends `100 Continue` when the body is first polled, so the host's pump must not poll it before the guest asks. The runtime already knows the two moments: a guest read of a host-fed stream (`read_chunk`) and the response taking a host-fed stream as its body (`take_receiver`).

| File | Change |
|---|---|
| `src/runtime/stream_manager.rs` | `StreamManager` keeps an `asked` sender (`watch_asked`, `mark_asked`); `read_chunk` marks it for a host-fed stream, and `take_receiver` marks it when the stream taken is host-fed. `clear()` leaves it (the host attaches one per request; a reset must not tell the host's pump that nobody asked). |
| `src/execution_context.rs` (`Worker::stream_manager` users) | No change here: the host attaches the sender (`watch_asked`) before the event, and reads the channel in its own pump task. |

The host's pump (`crates/vibe/src/ingress.rs`, `read_body`) waits on the channel before its first `frame()`; the wait ends with the request because the sender is dropped when the request is never given to the code (the runner answers `Busy`, or the Application is disabled while the request waits). Marking affects `pump_request_body`'s two callers alike: `src/execution_context.rs` (an HTTP fetch, this program's path) and `src/execution_context/durable_object.rs` (a Durable Object's fetch, not exposed by this host).

### Patch 10: an answer with no body on the wire does not take a stream

CONTRACT.md, "What an Application is handed": "An answer that has no body on the wire has none whatever the code answered: the answer to a `HEAD`, and one whose status is `204` or `304` ... a body given back is not asked for".

| File | Change |
|---|---|
| `src/execution_helpers.rs` (`read_response_object`) | Takes whether the request was a `HEAD`; for a `HEAD`, `204` or `304` answer it closes the answer's stream (`close_stream`) instead of taking its receiver, and answers `ResponseBody::None`. A host-fed body given back is therefore never marked asked and never read from the client. |
| `src/execution_context.rs` (`trigger_fetch_event`, phase 3) | Passes `req.method == HttpMethod::Head`. |
| `src/execution_context/durable_object.rs` | `FetchInFlight` keeps whether the request was a `HEAD`, passed the same way. |

### Patch 11: what a request's body held is given back when the request ends

CONTRACT.md, "What an Application is handed": "What the program held for a request's body is given back when the request ends". `pump_request_body` spawns a task that forwards the host's channel into the StreamManager's stream. When the guest does not read the stream to its end, and the response does not take it, the stream's receiver stays in the manager's own map, so the task blocks writing into a channel nobody reads — and it holds the manager, so both stay for the life of the process (measured: twenty requests whose body was never read and whose code ran two seconds each left twenty tasks and about 18 MiB resident). The body's bytes are not lost or duplicated by ending it: the request is over.

| File | Change |
|---|---|
| `src/runtime/stream_manager.rs` | `close_unread_host_fed()` closes every host-fed stream **the response did not take** (`taken`, set by `take_receiver`), whatever the receivers map says: `read_chunk` takes the receiver out for the whole `recv()` and puts it back afterwards, so a read the guest started and did not wait for is out of the map when the request ends. The put-back checks for a sender and inserts the receiver **under the one `senders` lock**, and `close_stream` removes the sender and then the receiver **under that same lock**, so no interleaving of the two leaves a receiver in the map for a stream with no sender. `close_stream` and `close_unread_host_fed` take every lock with `unwrap_or_else(PoisonError::into_inner)`: both are reached from `RequestContext::drop` (Rust rule 4: no panic there). |
| `src/request_context.rs` | `Drop for RequestContext` calls it: the context is dropped when the request's worker is dropped (after the event, or when a disable ends the request), so the task ends then — or, for a body being sent, when the host's receiver goes (the forwarder closes the stream). Measured after the patch: every body ending tried (never read, read in part, read whole, given back and sent, given back after a cancel, cancelled then a made body, disabled, client gone, a read started and not awaited) ends the task; a count of live pump tasks and live managers read 0 after 200 requests of each shape. |

### Patch 12: only a stream the guest made itself may be written, ended, failed or waited on

CONTRACT.md, "Storage: Bounds", "Streams of its own": "`__responseStreamWrite(id, chunk)` with an `id` that is not a stream the code itself made with `__responseStreamCreate()` in this request (the request's body, a file's body, a number it made up): nothing is written. So has `__responseStreamWrite(id, chunk)`, and every other call of the runtime's own that acts on a stream towards the host (`__responseStreamEnd`, `__responseStreamError`, `__nativeScheduleWritable`), with an `id` that is not a stream the code itself made …: nothing is written, ended or closed." Before this patch `__responseStreamWrite` took any id: with `request.body._nativeStreamId` a guest could write bytes into the request's own body stream and the host would send a body length that disagreed with the `content-length` it stated — the lying length the framing rule exists to prevent. `__nativeScheduleWritable` took any id too, and the scheduler's wait closes the stream it was given when the request is cancelled: with the request body's id the guest could have the host's body cut.

| File | Change |
|---|---|
| `src/runtime/stream_manager.rs` | `is_guest_stream`, `is_host_fed`; `guest_streams` is the set patch 8 keeps. `cancel_stream`: a host-fed stream **the response has not taken** is closed for good, marked used (`host_fed[id] = true`, so patch 6 says it was read and the host never sends it back), and **not asked for** (nothing is read from the client for it, no `100 Continue`); a host-fed stream the response **took** belongs to the host and the cancel is ignored; any other stream closes as before. Ignoring every cancel was wrong: the code could cancel the request's body and then give it back and the host would stream the client's bytes to it. `read_chunk` takes the receiver **before** it notes the stream read and asks for it, so a read that finds nothing (after a cancel, or a second reader) neither asks the client for the body nor marks it read. |
| `src/runtime/bindings/streams.rs` (`response_stream_write`, `response_stream_end`, `response_stream_error`) | Each takes the id and refuses it with an `Err` (thrown into the guest) unless `StreamManager::is_guest_stream(id)` — an id `__responseStreamCreate` made in this context. Nothing is written, ended or failed on refusal. `__responseStreamIsClosed` is unchanged: it only reads whether the host still holds a sender for the id (a host-fed stream reads as open while the host has it), and closing it is not something the guest can do through it. |
| `src/runtime/bindings/streams.rs` (`native_stream_cancel`, `setup_stream_ops`) | `__nativeStreamCancel` calls `StreamManager::cancel_stream` **synchronously, inside the guest's call**, and still sends the scheduler's `StreamCancel` message: the guest may cancel its body and give it back in the same handler, and the response takes its stream before the scheduler would get to a message. `setup_stream_ops` takes the manager and keeps it in `StreamState`. |
| `src/runtime/bindings/state.rs` (`StreamState`) | `StreamState.manager`: the streams, so a cancel can act on them inside the call. `TimerState.manager` likewise, for the wait. |
| `src/runtime/scheduler.rs` (`SchedulerMessage::StreamCancel`) | The arm calls `StreamManager::cancel_stream` (the native has already done so; the message is a second, idempotent path). |
| `src/runtime/bindings/timers.rs` (`native_schedule_writable`, `setup_timers`) | `__nativeScheduleWritable(id, stream_id)` refuses a `stream_id` that is not a stream the guest made, with an `Err` thrown into the guest; nothing is scheduled and nothing is closed. It is no longer a `fast` call (a fast call cannot throw): the arguments are the timer id and the stream id, as `js/stream_body.js` calls them. `setup_timers` takes the manager for the check. |
| `src/execution_context.rs` (the two setup calls) | Passes `stream_manager.clone()` into `setup_stream_ops` and `setup_timers`. |

Measured with the fixtures: calling `__responseStreamWrite`, `__responseStreamEnd` or `__responseStreamError` on `request.body._nativeStreamId` and then giving the body back throws (the message names the id and `__responseStreamCreate`) and the answer is exactly the client's bytes with the stated length; a cancel followed by a made answer gives the made answer, with no `100 Continue` and no byte taken from the client, and a cancel followed by giving the body back gives `200` with an empty body and `content-length: 0`; `__nativeScheduleWritable(timer, request.body._nativeStreamId)` throws and nothing is closed; `__responseStreamIsClosed` answers `false` for a host-fed stream the host still holds.

### Patch 13: a body whose source ends without its end is failed, not ended

The forwarder between the StreamManager and the host (`read_response_object`) turned the end of a stream's *sender* (`recv()` answering `None`, with no `Done` on the channel) into a clean end of the response body. For a body the host sends that is a lie: with a stated `content-length` hyper sees a short body and closes the connection, but with a chunked answer it would write the terminating chunk and claim whole a body that is short — the same "clean end short of what was sent" a cancelled body must never produce. The request's body given back after a cancel is answered by the runtime closing the stream (`patch 12`), so this arm is about a taken body whose source goes away.

| File | Change |
|---|---|
| `src/execution_helpers.rs` (`read_response_object`, the forwarder's `chunks.recv()` arm) | `None` without a `Done` now sends `Err("the body's source ended without its end")` on the channel instead of breaking silently: the sending ends early and the connection is closed without a clean end. `Some(Done)` is still a clean end and `Some(Error)` still forwards its error. |

Measured with the cancel tests: a cancelled body given back is `200` with an empty body and `content-length: 0` (or the fixed `500`), never the client's bytes, and never a clean end short of a stated length.

### Patch 14: the response's host-fed stream is named, not only described

A Storage file's body is a host-fed stream like the request's own body, given back unread as `new Response(file.body)` and sent by the host itself. The file is read by a pump the *request* owns (blackbox/CONTRACT.md, "Storage: Bounds": the request's 16 open bodies); for a body being sent the pump must go on past the request's code and end with the *sending*, so the runner takes the pump over — for which it must know which stream the response's body is, not only that it is a host-fed one nobody read (patch 6).

| File | Change |
|---|---|
| `src/runtime/stream_manager.rs` (`HostResponse`, `note_host_response`) | `HostResponse` gains `id: StreamId`, set from the stream `note_host_response` was called for. The runner reads it after the event and takes that stream's pump over from the request's open bodies (`crates/vibe/src/runner/mod.rs`, `collect`), so a file's body being sent is fed to the connection's end however long the client takes, and the place it holds among the open bodies is given back when the sending ends. |

### Patch 15: only the request's own body is "asked for" when read or taken

`read_chunk` and `take_receiver` marked `asked` (patch 9) for *any* host-fed stream, and the host now feeds a second kind: a Storage file's body. Reading a file, or giving one back as the response's body, must not make the platform read the request's unread body from the client — "a body nobody has asked for yet is not read and not timed, however long the code runs" (CONTRACT.md, "What an Application is handed"); only the request's own body, read by the code or taken by a put or the response, is asking for it. The manager now knows which stream that is, and the host asks it (a put of the request's own body checks the file bound against the request's stated `content-length` before a byte is read, which needs to know the named stream is that body).

| File | Change |
|---|---|
| `src/runtime/stream_manager.rs` | A `request_body: Mutex<Option<StreamId>>` slot, set by `pump_request_body` (the one stream the host feeds as the request's body) and cleared by `clear()` with the rest; `pub fn request_body() -> Option<StreamId>` for the host to ask. `read_chunk` marks a read (patch 6) for any host-fed stream but marks `asked` only when the stream is the request's body; `take_receiver` marks `asked` only for the request's body as well (patch 9's "a host-fed stream taken for the response's body is one the host is about to send" keeps its meaning, and a *put* taking the request's body is the code asking for it in the same way). |

Measured with the stream fixtures: `put(key, request.body)` sends `100 Continue` and reads the client's bytes; getting a file and reading its body, or serving it as a response, reads nothing of an unread request body and sends no `100 Continue`.

### Patch 16: a stream closed for good is forgotten by the manager

CONTRACT.md, "Storage: Bounds": "What the program held for a body (its descriptor, its buffers, its place in every list the program keeps) is given back when the body stops counting, not only when the request ends: a request that gets a small file and reads it to its end many thousand times holds no more for it at its end than at its start." A get's body is a host-fed stream; when it was read to its end, cancelled, failed or sent to its end, the manager kept its `host_fed` mark and its `taken` mark (and, until the pump's own close, its sender, receiver and metadata) until the context dropped — a few hundred bytes and a channel an id, for every get of a request. `close_stream` now removes the `host_fed` and `taken` marks too: the caller that knows the stream is over (the host's pump for a get, `read_response_object` when a sending ends or an answer has no body, patch 12's cancel, `close_unread_host_fed` at the request's end) closes it for good, and the manager keeps nothing for its id. The id counter still advances; nothing else does.

| File | Change |
|---|---|
| `src/runtime/stream_manager.rs` (`close_stream`) | Removes the id from `host_fed` and `taken` with its sender, its receiver and its metadata. Every existing caller is a stream that is over (a cancel, a sending's end, an answer with no body, the request's end, or the host's pump once its body was read to its end and the guest took every chunk), so no later read, cancel or response depends on the marks being there. |

Measured with the host's own counters (temporary, since removed): after 20 requests of 5,000 gets-and-reads of a 100-byte file (100,000 gets), each request's end held 0 pumps in the request's registry and 0 live stream managers, and the program's resident memory was 11 MiB above its baseline and flat from 30,000 gets on.

### Patch 17: a host call's arguments are bounded before they are copied

CONTRACT.md, "A host call's arguments are bounded": the host takes a copy of a call's arguments and keeps it until the call is answered, and before this patch nothing bounded that copy — one string in the Application's memory, given to a thousand calls that wait, was a thousand copies in the program. The native read the arguments with `JSON.stringify` (patch 5) and parsed them whole whatever they were: 24 requests of large calls took 870 MB before any operation ran.

| File | Change |
|---|---|
| `src/runtime/call_args.rs` (new) | The bound and how the host learns of it. `TEXT_BYTES` (8,388,608) is the most bytes of JSON text one call's arguments may be; `BYTES_A_VALUE` (32) what each value counts for, `VALUES` (262,144) the most values. `count_values(text)` scans the JSON text for its values — each string, number, boolean, `null`, array and object, and each key of an object — as a scan that knows a string and its escapes, iterative, never recursive (this runs inside a V8 callback, where a stack overflow cannot unwind); a string holding `[`, `{`, `,` or an escaped quote is one value, and a string's contents are stepped with `memchr` (`memchr2` for the quote and the backslash), so the scan costs what the structure costs, not what the strings hold. `Call` is what one call decided: `Refused` (past its own bound), `WouldRefuse(word)` (an engine-side check or reservation says its bounds would refuse it, by the engine's word) or `Size(n)` (within every bound, of n bytes — the text's UTF-8 length, or 32 a value when that is more). `Precheck` checks the request's count and text-byte bounds before the V8 string is copied; `Reservation` reserves the exact scanned size before a `serde_json::Value` is parsed. `set`/`take`/`clear` keep what was decided in a thread-local for the duration of one call. |
| `src/runtime/mod.rs` | `pub mod call_args;`: the host reads the decision and the bounds from it. |
| `Cargo.toml` | `memchr` 2.8, already in the host's tree, for the scan's string skipping: a request giving one string of 1 MiB to four hundred calls that wait is close to its CPU limit already, and the scan of a call's text is on that budget. |
| `src/runtime/stream_manager.rs` | A `call_precheck` slot, which the engine fills per request before the script is evaluated, and a `call_reservation` slot, which reserves the exact size after scanning. Both are per context, not per thread: many requests interleave on one engine thread, and each call must be checked by its own request. `clear()` leaves both, as it leaves `asked`. |
| `src/runtime/bindings/fetch.rs` (`setup_invoke`) | A call's bounds are decided before its `serde_json::Value` is built: the call's own UTF-8 text bound is checked without copying; then the request precheck sees that text length and may refuse it before the copy; otherwise the text is copied once and scanned, and too many values are refused without being built; finally the exact size (text length or 32 per value, whichever is larger) is reserved, so a call past the request's count or byte bound is not parsed and the host is told `WouldRefuse` with its word. Only then is the text parsed as before. The resolve/reject callbacks are checked before reserving a request place, so an invalid native call cannot leak a reservation. What was decided is `set` just before the call's future is first polled and `clear`ed after that poll, whatever came of it: the host is entered inside the call (patch 2), so it reads the decision on the same thread, and by nothing else. The platform binding's own calls are bounded by the call's own bound, but the engine precheck and reservation say nothing of them (the engine decides which calls are its own), so an `uncaught` report reaches the host unbounded by its request as ever. |
| `src/runtime/stream_manager.rs` (`check_guest_stream`) | A stream of the guest's own counts against the 16 while it is open: its sender is in the manager's map and its receiver has not been dropped. One closed (the platform's glue closes the stream of a put when the put is answered, whether or not the host took it) or whose reader has gone stops counting, though its id stays the guest's own for the rest of the request (patch 12's refusals are unchanged). Before, every stream the guest made counted until the request ended, so twenty puts refused before their body was taken left no stream for the next. One the guest ended that nobody read still counts: what was written to it is held. The open ones are kept in a list of their own (`guest_open`, at most 16, pruned at each check), so a check does not walk every stream the request made. And since closed streams no longer hold a place, the set of ids (kept for the request, patch 12) is bounded by `MAX_GUEST_STREAMS_MADE` (16,384): the stream past it is refused as the 17th open one is, with an error thrown to the guest. |
| `src/js/env.js` (`invoke`) | Arguments not given are passed as they are (`undefined`), no longer turned into `null` before the native: the host counts them as size 0 (blackbox/CONTRACT.md, "A host call's arguments are bounded"), and the native makes them `null` on the host's side, exactly as the rewrite did. |

The host answers a refused call `{ error: { kind: "limit", limit: "arguments" } }` and writes its `host-call` record (`crates/vibe/src/runner/host.rs`). The engine holds each request's call count and exact argument bytes until its answer; the program holds only its own and each Application's bytes (`crates/engine/src/local.rs`, `crates/vibe/src/gateway/calls.rs`). Measured with `blackbox/tests/host_call_memory.rs`: before the patch, one request giving one string of 1 MiB to 400 calls that wait rose the program's resident memory by 418 MiB, and 4 requests of calls of 20 MiB by 1052 MiB; after it, the same shapes rise by no more than the tests' own bounds (a call past the per-call text or value bound is refused before a `Value` is built; a call past a held bound is refused before it is parsed). The scan is pinned by unit tests against a walk of the parsed `Value` (`crates/engine/src/host.rs`, beside the engine's reading of a call's decision), which run with the engine crate's own tests: the vendored crate is excluded from the workspace, and its own test target cannot be built on a machine without the network.

### Patch 18: the natives of the kinds the platform does not serve are never put into a context

CONTRACT.md, "What Application code can reach": "The runtime the platform builds on has natives for kinds of operation the platform does not serve: its own key-value, storage, database and SQL bindings, bindings to other workers and to durable objects, WebSockets, and a `fetch` of its own. **They are not there.**" Upstream installs every native unconditionally and leaves the choice of what a host answers to the embedder's operations handler, so code could call a native whose operation the host never serves (the trait's default answers it), and each of them read arguments with the reading that could end the program (patch 19). A host that serves one kind of event (an HTTP fetch with host calls through the `invoke` binding) now says so, and the others are absent from the start: not registered and then deleted by the platform's glue, which code could race or undo.

| File | Change |
|---|---|
| `src/runtime/bindings/mod.rs` | `Natives { All, Served }`, the switch the embedder sets, with `all()`. `Served` is every native whose operation kind the platform serves: the console, the timers, the streams, the `__ow` namespace, crypto, text encoding and compression, and the `invoke` binding. |
| `src/lib.rs` | `pub use runtime::bindings::Natives;` |
| `src/runtime/bindings/fetch.rs` (`setup_fetch`) | Takes the switch. Under `Served` it stores `FetchState` (invoke and the streams read it), installs `__encodeFetchBody`/`__serializeFormData` (`setup_served_js_helpers`; the platform's own `fetch` calls the first), installs `setup_invoke`, and returns before any other native: `__nativeFetchStreaming`, `__nativeBindingFetch`, `__nativeBindingStorage`, `__nativeBindingKv`, `__nativeBindingDatabase`, `__nativeBindingD1`, `__nativeBindingWorker` and `__nativeBindingDurableObject` are not created. The runtime's own `globalThis.fetch` (which called two of them) is not installed either. |
| `src/execution_context.rs` (`new_with_pooled_isolate`) | Takes the switch; `setup_websocket` and `setup_durable_object_ids` are called only under `All`. Under `Served`, `WebSocket`, `WebSocketPair`, `DurableObject` and the `__nativeWebSocket*`, `__nativeObject*`, `__nativeDurableObject*` and `__nativeDurableObjectId` natives are therefore never created, and nothing the code does brings one back. |
| `src/worker.rs` | `Worker::new_with_served_natives(script, limits, ops)`: the same worker with `Natives::Served`. `new_with_ops` keeps `All`, as upstream. |
| `src/pool.rs`, `src/execution_context/durable_object.rs`, `src/security/cpu_enforcer.rs` (tests) | Pass `Natives::All`: the pooled path is upstream's, and a Durable Object's own context runs the object's glue, which uses the sockets and storage natives. The platform's runner does not use either. |
| `crates/vibe/src/runner/mod.rs` | The runner builds its worker with `new_with_served_natives`. |

What the platform serves did not depend on what went: the platform's `fetch` (`crates/vibe/src/runner/prelude.js`) goes through `__nativeBindingInvoke` to the host's `__vm_fetch`, which uses `__normalizeFetchInput` (from `setup_fetch_helpers`, untouched) and `__encodeFetchBody` (kept above); the runtime's `fetch` was already replaced by the glue's before the Application's script ran. The shared surface (`openworkers-wintertc`) reads only `globalThis.__ow`, and the runtime's `js/env.js` builds `env.<name>` only for the bindings the host lists (this platform lists one, `invoke`). Held by `blackbox/tests/natives_absent.rs` (six tests: `typeof` each of the 24 names at load and in a request, no own property of `globalThis` with a removed prefix, nothing reachable through own properties, every attempt to bring one back, and what the platform serves still working).

### Patch 19: a value the guest's code throws while an argument is read is an error, not a panic

CONTRACT.md, "Arguments": "the program goes on serving ... The call itself may return, throw (a getter's own error is thrown as it is, or a `TypeError` takes its place)". `openworkers-serde-v8` 152.2.2 is the runtime's argument reader (a dependency of the runtime, `vendor/openworkers-serde-v8`, replaced through `[patch.crates-io]`), and its deserializer unwrapped every property read, conversion and index: `String` object's `toString`, `Object::get` for a struct field, a map value or an enum tag, `get_index` for a sequence or a Map's pairs, `get_own_property_names` for a Proxy's `ownKeys`, and `ValueType::from_v8` panicked on a symbol. A getter or a Proxy trap that throws, or a symbol passed where a value is read, panicked inside a V8 callback — and a panic there cannot unwind, so the whole program aborted: `new URLPattern(Symbol())` at `payload.rs:41`, a `String` object whose `toString` throws at `de.rs:260`, and five places in all (`de.rs:260`, `556`, `635`, `692`, `payload.rs:41`), reached through `__ow.urlPatternParse`, `__ow.urlPatternProcessInput`, `URLPattern`, `__ow.urlParse`, `__ow.urlUpdate`, `__nativeBindingInvoke` and the natives of the kinds patch 18 removes.

| File | Change |
|---|---|
| `error.rs` | `Error::PendingException`: the value's own code threw while it was read, its exception is pending in the isolate and is the answer. |
| `payload.rs` | `ValueType::from_v8` returns `Option<ValueType>`; a value it has no type for (a symbol) is `Error::UnsupportedType`, which the caller throws as a `TypeError`. |
| `de.rs` (`deserialize_string`) | `to_string` answering `None` (a `String` object's `toString`/`valueOf`/`Symbol.toPrimitive` threw) is `Error::PendingException`. |
| `de.rs` (`deserialize_enum`) | `get_own_property_names`, `get_index` and the tag's `get` answering `None` (a Proxy's `ownKeys`/`get` trap threw, or a getter did) are `Error::PendingException`. |
| `de.rs` (`MapObjectAccess::new`, `next_key_seed`, `MapPairsAccess`, `StructAccess`, `SeqAccess`) | The same for `get_own_property_names`, every `Object::get` and every `get_index`. `MapObjectAccess::new` now returns a `Result`, so a Proxy whose `ownKeys` threw is an error instead of an empty map. |
| `v8_helpers.rs` (`throw_argument`) | What each native of the runtime does with such an error: the pending exception is left as it is, and anything else becomes the `TypeError` the op names. |
| `src/runtime/bindings/fetch.rs`, `durable_object.rs`, `websocket.rs` | Every `serde_v8::from_v8_any` site reads a `Result` and answers through `throw_argument`; `parse_http_request` and its three callers carry `NotARequest::{Threw, Message}` so a throw while the options are read is the call's exception and not a second, `TypeError` throw. |
| Not reachable from JavaScript, read and left: `de.rs:572`, `654` (`.expect("Call next_key_seed before next_value_seed")`: serde's own contract, not a value), `keys.rs:22` (`v8_struct_key` on a `&'static str` field name), `magic/v8slice.rs` (clamps every range to the backing store; a detached view is a zero-length slice), `magic/bigint.rs`, `magic/buffer.rs`, `magic/value.rs` (have no unwrap on reading). `ser.rs` and the `ToV8` impls are the way out, not in. |

Patch 18 makes the natives the exploration found unreachable in a served context, but the reader is shared: this patch is what makes any of them, and the ones still installed, safe. Held by `blackbox/tests/natives_arguments.rs` (the walk's four slices call 1,222 functions with the contract's battery; before, 94 pairs ended the program) and by `natives_absent.rs`.

### Patch 20: the glue's generated readers leave a pending exception pending

The macro that generates the runtime's natives (`openworkers-glue-v8` 152.2.0, `vendor/openworkers-glue-v8`, replaced through `[patch.crates-io]`) turns a failed `serde_v8::from_v8_any` into a thrown `TypeError`. With patch 19 that failure can be the guest's own exception, already pending, and a second throw over a pending one is not allowed in every state of V8: the getter's error must be the answer.

| File | Change |
|---|---|
| `src/codegen.rs` (`generate_arg_extractions`, both the `Option<T>` arm and the plain arm) | `Err(serde_v8::Error::PendingException) => return`: the native returns, and the exception the guest's code threw is the one V8 sees. Every other error still becomes the `TypeError` naming the argument. |

The generated code's other `unwrap`s are on values it made: `External::try_from(data)` on the template's own data, `v8::String::new` of its own messages, and the type-checked `try_into` in `v8_local_extraction` (checked with `is_function`/`is_uint8_array`/... just before). Held by the same tests as patch 19.

### Patch 21: a compression stream whose codec refuses a chunk fails its readable side too

CONTRACT.md, "Bounds decided before the allocation": "A chunk whose output would pass it errors the stream (its `readable` fails and its `writable` rejects ...)". `openworkers-wintertc` 0.1.11 (`vendor/openworkers-wintertc`, replaced through `[patch."https://github.com/openworkers/openworkers-wintertc"]`) is the shared web surface. Its `CompressionStream` transform threw out of `transform()`, which fails the writable side only: the readable never errored and a reader waited for the request's time limit.

| File | Change |
|---|---|
| `js/compression.js` (`transform`, `flush`) | A `compressionPush`/`compressionFinish` that throws errors the readable controller with the same error before rethrowing it, so both sides fail with the codec's error, whose message names the bound (patch 23). |

Held by `blackbox/tests/natives_bounds.rs` (`a_decompression_that_would_pass_16_mib_for_one_chunk_errors_the_stream_and_holds_nothing`: both sides carry the error and its message names 16 MiB).

### Patch 22: PBKDF2's length and work are bounded before anything is allocated or derived

CONTRACT.md, "Bounds decided before the allocation": "`crypto.subtle.deriveBits` with PBKDF2: `length` at most 4,096 bits (a multiple of 8, as the standard asks), and `iterations` times the number of hash blocks derived ... at most 2,000,000. Past either, the promise rejects with an `OperationError` and nothing is allocated or derived. ... The native of the same name on `crypto.subtle`, called directly, has the same bounds." Before, the length was cast to `usize` and `vec![0u8; length_bytes]` ran first (an allocation of a size the code chose, or an abort when it failed), and the iteration count was any `u32` (up to 4.29 billion HMAC iterations in one native call, which no CPU limit can interrupt).

| File | Change |
|---|---|
| `src/runtime/crypto/pbkdf2.rs` (`derivation`) | `MAX_LENGTH_BITS` (4,096) and `MAX_WORK` (2,000,000); `Refusal::{Operation, Argument}`. The hash's output length is known from its name, so the blocks a length derives are `ceil(length_bytes / hash_bytes)`; `iterations x blocks`, computed from the number the guest gave, is checked before the output is allocated. A length that is not finite, negative, past 4,096 bits, not an integer or not a multiple of 8 is an `OperationError`; an iteration count that is not a finite number at least 1 is a `TypeError`; work past the bound is an `OperationError`. `length_bytes` is at most 512, and the comment on the `vec![0u8; ...]` says so. |
| `src/runtime/crypto/pbkdf2.rs` (the native) | Throws `throw_dom_exception(scope, "OperationError", ...)` for a bound and `throw_type_error` for an argument. The JS wrapper's `resolve(crypto.subtle.__nativePbkdf2DeriveBits(...))` rejects with that `DOMException` unchanged, and the direct native throws it too. |
| `src/v8_helpers.rs` | `throw_dom_exception`, moved here from `src/runtime/crypto/random.rs` so both use one. |
| `src/runtime/crypto/random.rs` | Uses the shared helper; behaviour unchanged. |

Held by `natives_bounds.rs`: the four known answers within the bounds (1, 2, 4,096 and 600,000 iterations of SHA-256 for 256 bits, and one of SHA-512), lengths 4104, 4097, 2\*\*31, 2\*\*40, 2\*\*60, `NaN` and -8 rejected quickly with an `OperationError` and the program still serving, and iteration counts past the work bound rejected in under two seconds (including the direct native with five argument shapes). Measured by the test: `pbkdf2_with_a_length_past_4096_bits_rejects_and_the_program_goes_on` and `pbkdf2_with_iterations_times_blocks_past_2_000_000_rejects_quickly` were red before.

### Patch 23: a compression chunk's output and the number of open codecs are bounded

CONTRACT.md, "Bounds decided before the allocation": "**what one chunk becomes is at most 16 MiB** (16,777,216 bytes; chosen by the agent). A chunk whose output would pass it errors the stream ...; the host has not built more than the bound. ... **At most 16 codecs open at once for one request** ...; a 17th throws; a codec ended, errored or whose stream was cancelled is given back." Before, a decoder wrote whatever one input chunk decoded to into a `Vec` that grew without a bound (a ~1 MB bomb became ~1 GB in one `compressionPush`), and the codec table was unbounded.

| File | Change |
|---|---|
| `src/runtime/bindings/compression.rs` (`Bounded`, `Codec`) | The codecs write into `Bounded { bytes, limit }`, a `Write` that refuses a write which would pass `MAX_CHUNK_OUTPUT` (16 MiB) and answers an `io::Error` naming the bound; the codec stops at it, so the host never builds more than the bound, and the error reaches the guest as `compression failed: a compression stream's chunk is at most 16 MiB (16,777,216 bytes); this one's output would pass it`. `finish` takes the bytes out of the same writer. |
| `src/runtime/bindings/compression.rs` (`compression_start`) | `MAX_CODECS` (16): a 17th open is a `TypeError` thrown into the guest ("at most 16 compression streams may be open at once for one request"), and nothing is inserted. A codec ended (`compressionFinish`) or dropped (a cancel, `compressionDrop`) is removed as before, which gives its place back. |

Held by `natives_bounds.rs`: `a_decompression_that_would_pass_16_mib_for_one_chunk_errors_the_stream_and_holds_nothing` (20 MiB of zeros decompressed in one chunk: both sides error with a message naming 16 MiB, the program's memory rises by no more than the test's 128 MiB, and it serves on), `at_most_16_codecs_are_open_at_once_and_one_ended_or_cancelled_gives_its_place_back`, `a_codec_that_ended_or_was_cancelled_gives_its_place_back` and `a_chunk_of_64_kib_of_text_round_trips_through_the_codecs`.

### Patch 24: a buffer the host makes for the code counts against the request's buffer bound

CONTRACT.md, "Bounds decided before the allocation": "**A buffer the host makes for the code counts as one the code makes.** ... from this ticket on that includes the ones a native returns (a `TextEncoder`'s bytes, a codec's output, a digest, a signature, random bytes): the call that would pass the bound throws a `RangeError` and makes nothing ... and are given back to the count when the buffer is collected." The code's own ArrayBuffers are capped by the isolate's allocator (`security/array_buffer_allocator.rs`), but `create_array_buffer_from_vec` wrapped a Rust `Vec` in a backing store outside it, so nothing counted what a native returned.

| File | Change |
|---|---|
| `src/security/array_buffer_allocator.rs` | `would_fit(n)` and `max_bytes()`; `BufferBudget(Arc<CustomAllocator>)`, what a context reads the isolate's allocator as. |
| `src/security/mod.rs` | Re-exports `BufferBudget`. |
| `src/locker_managed_isolate.rs` | Creates the allocator and keeps it (`buffer_allocator`), so the context can reach it; `worker_create_params` takes it instead of making it. |
| `src/execution_context.rs` (`new_with_pooled_isolate`) | Stores `BufferBudget` in the context's slots, so a native's buffer counts in the same counter as the code's own. |
| `src/v8_helpers.rs` | `create_array_buffer_from_vec` returns `Option`: past the bound it returns `None` with nothing made; otherwise it allocates through the isolate's allocator (`v8::ArrayBuffer::new`), copies the host's bytes in, and V8 gives the bytes back to the counter when the buffer is collected. `array_buffer_or_range_error` wraps it with the `RangeError` (whose message names the bound as `max_bytes()` has it) and `buffer_bound_message`; `throw_range_error` is the exception both use. The sandbox build (not this platform's) keeps V8's own allocation; there the buffer is counted by V8. |
| All its callers: `src/runtime/text_encoding.rs`, `src/runtime/bindings/compression.rs`, `src/runtime/crypto/{digest,hmac,ecdsa,rsa,aes,pbkdf2}.rs`, `src/runtime/callback_handlers.rs` (a storage body's bytes, a stream's chunk), `src/runtime/mod.rs` (a socket's message), `src/execution_helpers.rs` (the request's buffered body) | Answer the refusal: a native's call throws the `RangeError` and makes nothing; a callback that cannot (a storage body, a chunk) throws it and does not place the buffer; the request's buffered body is refused as an error of the event (this host hands every body to the code as a stream, `crates/vibe/src/ingress.rs`, so that path is not reached here; it is patched for the same class, since the runtime serves other embedders too). `src/execution_context/durable_object.rs` (a socket's message, not served) throws the `RangeError` and hands the handler an empty buffer instead of a message whose bytes were not read. |

Held by `natives_bounds.rs`: `keeping_ten_results_of_text_encoder_encode_of_8_mib_is_refused_before_the_ten_are_held` (a `RangeError` after 8 results, memory under 128 MiB), `keeping_ten_outputs_of_a_decompression_of_15_mib_is_refused_before_the_ten_are_held` (an error before 10, memory under 128 MiB) and `keeping_ten_digests_of_8_mib_buffers_ends_in_a_refusal_and_holds_nothing_past_the_bound`; `cargo test -p blackbox --test body_response`, `body_ends`, `storage_stream_get` and `outbound_streams` still pass, so what a request's body and a file's body cost did not change their answers.

### Patch 25: a native that copies a guest's view copies at most the request's buffer bound

CONTRACT.md, "Bounds decided before the allocation": "**A native that copies what it is given** (the bytes of a digest, a signature, a key, a codec's chunk, a `TextDecoder`'s input) copies at most the request's 64 MiB of buffers: an argument larger than that, which a view on a `WebAssembly.Memory` can be (its memory is not one of the request's buffers, 'What this does not close'), is refused with a `RangeError` (thrown, or the promise's rejection) before a byte is copied." Before, every copy was sized by the guest: a 1.9 GiB view on a Wasm memory was copied whole by `uint8_array_arg`, by the inline copies of `digest`/`hmac`/`ecdsa`/`rsa`, by `TextDecoder.decode` and by a codec's chunk.

| File | Change |
|---|---|
| `src/v8_helpers.rs` (`copy_bound`, `copy_room`, `CopyRefusal`, `uint8_array_bytes`, `buffer_source_bytes`) | The one helper every copy of a guest's view goes through. It reads the view's `byte_length()` and compares it to the request's buffer bound (`BufferBudget`, patch 24; 64 MiB when the context has none) **before** the `Vec` is made; past it, the `RangeError` names both sizes and nothing is copied (`CopyRefusal::Threw`). `NotBytes` is the value not being a view, which each op answers as it always did. |
| `src/runtime/crypto/mod.rs` (`uint8_array_arg`, `setup_copy_bytes`), `src/runtime/crypto/{digest,hmac,ecdsa,rsa,aes,pbkdf2}.rs` | Every `Uint8Array` argument goes through `uint8_array_bytes`; a refusal already has its `RangeError` thrown and the native returns without answering or throwing again (`Unreadable::Threw`, `Failure::Threw`, `Refusal::Threw`). `crypto.subtle.__nativeCopyBytes` copies a value into a host-made buffer through `copy_into_array_buffer` (patch 36), for the keys `importKey` takes a copy of (below). |
| `src/runtime/bindings/compression.rs` (`bytes_of`, `compression_push`) | A chunk is copied through `buffer_source_bytes`; a refusal is not replaced by the "takes a BufferSource" `TypeError`. |
| `src/runtime/text_encoding.rs` (`text_decode`) | The input goes through `buffer_source_bytes`, and the decoded text is made with `v8::String::new` answering `None` (longer than the engine's longest string) as a `RangeError` instead of an `unwrap` panic. |
| `src/runtime/crypto/{hmac,ecdsa,rsa,pbkdf2}.rs` (`importKey` wrappers) | The key is copied by `__nativeCopyBytes` instead of kept as the guest's view, as Web Crypto's import takes a copy: a key past the bound rejects the import with the `RangeError`. |

Held by `blackbox/tests/natives_bounds.rs`: `a_view_just_past_64_mib_given_to_the_interfaces_that_copy_is_refused_with_a_range_error` (digest, sign, verify, verify's signature, `importKey`, `TextDecoder.decode`, a compression and a decompression write, each a `RangeError`, memory within 128 MiB, the program serving on), `a_view_of_1_mib_on_a_wasm_memory_is_digested_like_the_same_bytes_in_an_ordinary_array`, and the same file's earlier `TextEncoder`/`digest` bound tests.

### Patch 26: `TextDecoder.decode` does not copy its whole input twice

CONTRACT.md, "Bounds decided before the allocation", "A native that copies what it is given": the surface `openworkers-wintertc` copied the input into a `joined` buffer and then sliced the whole of it again for the host, so a view past the request's buffer bound was refused by the *engine's* allocator before any native saw it (and the request ended with the fixed `500` instead of the `RangeError` the contract asks for). With nothing pending and nothing kept, the input now goes to the host as it is; only a streaming decode merges the kept tail, and only a partial decode slices.

| File | Change |
|---|---|
| `js/text-encoding.js` (`TextDecoder.decode`) | `joined` is the input itself when `#pending` is empty; `whole` is `joined` itself when the whole of it is decoded. |

Held by `natives_bounds.rs` (`/copy?case=decode` in `a_view_just_past_64_mib_given_to_the_interfaces_that_copy_is_refused_with_a_range_error`), and by the file's `a_chunk_of_64_kib_of_text_round_trips_through_the_codecs` and the wintertc surface's own text tests as the black-box suite runs them.

### Patch 27: the answer is read with a bound, and every read of it is fallible

CONTRACT.md, "Bounds decided before the allocation": "**The answer is read with a bound too.** ... An answer has **at most 100 headers and 64 KiB of them together** (names and values, those the code set, before the platform drops or adds any; a name set twice counts as it is sent ...); one past either, and one the host cannot read as an answer, fails the request as code that throws does: the fixed `500`, the reason in the program's log, nothing else." Before, `extract_headers_from_response` read `headers._map` and walked whatever was there: an array of length `2**32 - 1` as a value looped four thousand million times, a million entries were all copied, and a `to_string` that threw was swallowed and left an exception pending.

| File | Change |
|---|---|
| `src/execution_helpers.rs` (`HeaderBudget`, `extract_headers`; `MAX_ANSWER_HEADERS`, `MAX_ANSWER_HEADER_BYTES`) | The headers are counted as they are read — 100 headers, 65,536 bytes of names and values, each occurrence of a name counting — and reading stops at the first one past either. The size is decided **before anything is copied to the host**: `HeaderBudget::push` asks both V8 strings for their `utf8_length` and compares before `to_rust_string_lossy`, and a refusal names the lengths, never the value. Every read is fallible: a `get`, a `get_own_property_names`, a `get_index`, a `to_string` that throws is the answer's refusal, never a value swallowed. |
| `src/execution_helpers.rs` (`INFERRED_HEADER`, `inferred_header`) | The answer's `_inferredHeaders` is the code's to write, so it is read with the same discipline: at most **one** name, a string (never a view's numbers), at most `MAX_NAME_BYTES`, and only `content-type` — the one name the surface adds (patch 27's surface half). Any other shape is the answer's refusal. A value may go uncounted only when it is the inferred name's **one short string**, and only **once** per answer, and only when the map's key **is a string**: a key that merely stringifies to the name (an object with a `toString`) counts, so 200,000 such keys are 200,000 counted headers and the 101st is the refusal (`content-type-many` in the test). An array value's elements are always counted (`inferred-sparse-map`, `inferred-strings-map`). |
| `src/execution_helpers.rs` (`read_response_object`, `read_answer`) | The answer's reads run under one `v8::TryCatch`: `status` (a number in 100..=599, or absent), `_responseStreamId` (a uint32 or absent), the headers, and `_getRawBody` (a function, its call, and a `Uint8Array` whose length is checked against the copy bound before it is copied) are each fallible. A throw or a value the host cannot read ends the answer with `Err(reason)`, which the product turns into the fixed `500` and one `uncaught` record (`crates/vibe/src/runner/mod.rs`, `describe`). The note that a host-fed body became the response's body moved here from phase 3 (patch 6's call, same place in the order), so the stream id is read once. |
| `src/execution_helpers.rs` (`get_response_stream_id`, `response_stream_id`) | The event loop's own peek at the stream id (client-disconnect detection) runs under a `TryCatch` too: a throw is cleared, and a termination is rethrown. Both reads keep one rule: a stream id is a `is_uint32` value, so no `valueOf` runs. |
| `src/execution_helpers.rs` (`read_answer`) | `note_host_response` is said **last**, once the headers and the body have been read: an answer refused after its stream id is not noted as a host-fed body. |
| `vendor/openworkers-wintertc/js/response.js` | A `Response` that infers its content type records it in `_inferredHeaders`, so that the host sends it without counting it as one of the code's. |

Held by `blackbox/tests/natives_answer.rs`: `more_than_100_headers_or_more_than_64_kib_of_them_is_the_fixed_500_and_just_inside_arrives` (100 and 65,536 bytes arrive; 101 and 65,537 are the fixed `500`), `a_header_map_the_code_replaced_with_hostile_contents_is_the_fixed_500_not_the_end_of_the_program` (`map-array`, `map-million`: a replaced `_map`), and the cases of `an_answer_the_host_cannot_read_is_the_fixed_500_whatever_the_code_made_it_of` that end in the fixed `500` (status and headers proxies, throwing conversions, symbols). Two cases of that file are not held by it yet: `plain-million` builds a million-property object in the code's own heap, which is the out-of-memory failure of "A failure the code cannot catch" (today that ends the program), and `getter-second-read` expects a second read of `headers`, which the host no longer makes (one read is the answer).

### Patch 28: a chunk the host cannot hand over fails its stream

CONTRACT.md, "Bounds decided before the allocation": "**A chunk the host cannot hand over** because the request's buffers are full (of the request's body, a stored file's, an outbound answer's) **fails the stream it belongs to**: the read rejects; a body is never shorter than it was with no error to say so." Before, `populate_stream_chunk_result` threw a `RangeError` with no guest frame on the stack and returned; the result object had no `value`, the guest callback was called anyway, `controller.enqueue(undefined)` threw, the stream's `catch (_) {}` swallowed it and the pull went on: the body was shorter with nothing to say so.

| File | Change |
|---|---|
| `src/runtime/callback_handlers.rs` (`populate_stream_chunk_result`) | Answers `Result<(), String>`: a chunk the buffers cannot hold is `Err(reason)` and no throw. A refused storage body is answered with `success: false` and the reason, as a storage error is. |
| `src/runtime/scheduler.rs` (`CallbackMessage::StreamChunk`) | Carries the stream id, so the refusal can act on the stream. |
| `src/runtime/dispatch.rs` (the `StreamChunk` arm) | On `Err`, the stream is cancelled (`StreamManager::cancel_stream`: it stops being fed) and the result object carries `error`, which the guest's `__createNativeStream` turns into `controller.error` — the read rejects. |

Held by `natives_bounds.rs` (`a_body_read_while_the_buffers_are_full_arrives_whole_or_the_read_rejects_never_short_with_no_error`: the body arrives whole or a read rejects, never short with no error), and by the storage-stream and body files of the black-box suite.

### Patch 29: a `TransformStream` whose transform throws fails its readable side too

CONTRACT.md, "Bounds decided before the allocation": "The failure is the standard's for any `TransformStream` whose `transform` throws or rejects: the error fails its `readable` and rejects the write, for a stream the code made itself as for a codec's (a read on it does not wait for ever)." `openworkers-wintertc`'s `TransformStream` let a throwing transform fail the writable side only: a reader waited for the request's time limit.

| File | Change |
|---|---|
| `js/streams.js` (`TransformStream`: `write`, `close`, `fail`) | A transform (or a flush) that throws or rejects errors the readable controller with the same error (`fail`) and rethrows it, so the write rejects with it too; the readable is ended so no later pull waits. |

Held by `natives_bounds.rs`: `a_transform_that_throws_rejects_the_write_and_the_read_with_its_error_within_a_second`, `a_transform_that_returns_a_rejected_promise_rejects_the_write_and_the_read_with_its_error`, and `a_transform_that_works_still_passes_its_chunks`. Patch 21's workaround in `js/compression.js` is now only the codec bookkeeping (the id is dropped when the codec is gone); the readable is failed by the `TransformStream` itself.

### Patch 30: a native never goes on after a conversion threw

CONTRACT.md, "Arguments": "a getter's own error is thrown as it is" — which holds only if the native stops when a V8 call answered `None` because an exception is pending, and never throws a second one over it (V8 does not allow that in every state). These sites went on: `TextEncoder.encode` made an empty string's buffer after the input's `toString` threw; `TextDecoder.decode` fell back to `utf-8` after the label's `toString` threw; `compressionStart` fell back to an empty format and threw over the pending exception; PBKDF2's hash name became an argument error and was thrown over it; `throw_dom_exception` threw a plain `Error` when the code's own `DOMException` constructor threw; the crypto natives set a return value after the name's `toString` threw.

| File | Change |
|---|---|
| `src/runtime/text_encoding.rs` (`text_encode`, `text_decode`) | A `to_string` that answers `None` returns at once: nothing is made, nothing is thrown. |
| `src/runtime/bindings/compression.rs` (`compression_start`) | The same for the format. |
| `src/runtime/crypto/pbkdf2.rs` (`derivation`) | The hash name that threw is `Refusal::Threw`: the native returns. |
| `src/v8_helpers.rs` (`throw_dom_exception`) | A `DOMException` constructor that throws is the answer: the exception stays pending and no plain `Error` replaces it. |
| `src/runtime/crypto/{digest,hmac,rsa}.rs` | A hash name whose `toString` threw returns at once instead of setting a return value. |

Held by `natives_arguments.rs` (the walk casts the contract's battery at every reachable function, a `String` object whose `toString` throws included) and by `natives_bounds.rs`'s codec and PBKDF2 tests.

### Patch 31: one conversion reads at most 65,536 values

CONTRACT.md, "Bounds decided before the allocation": "**A value the host reads whole** ... is read to at most 65,536 values in all, elements, properties and what is nested in them counted together (chosen by the agent); past that the call throws a `TypeError` or `RangeError` and the host keeps nothing of it." `serde_v8` bounded depth (128) but not breadth: `__ow.urlPatternParse(new Array(2**32 - 1))`, or an object with a million properties, built a host value as large as the guest liked. And `Array::length` answers 0 when the read throws, so a `Proxy` of an array whose `length` trap throws went on with an empty array and left an exception pending.

| File | Change |
|---|---|
| `de.rs` (`MAX_VALUES`, `Values`, `Error::ValueLimit`) | One counter for the whole conversion, shared by every container; each element, property, field and pair takes one before it is read, and the root value is one. Past 65,536 the conversion is `Error::ValueLimit`, which the natives throw (a `TypeError`) and nothing of the value is kept. |
| `de.rs` (`deserialize_map`, `MapObjectAccess::new`) | The breadth is compared with what is left of the 65,536 **before** it is copied: a `Map`'s `size` (a cheap read) is checked before `Map::as_array` copies the whole Map, and an object's own key list (V8 has no cheaper count for an object; the fetch itself is one heap-sized array) is checked before the first value is read. |
| `de.rs` (`array_length`, `deserialize_seq`, `deserialize_tuple`) | An array's `length` is read as the property it is: a `Proxy` trap or a getter that throws is `Error::PendingException`. |

Host calls' arguments do not go through this reader (they are JSON text, `runtime::call_args`, patch 17); the served paths that do are the ones whose natives take a value whole: `console.log`'s message (a `String`, so one value), the timers' numbers, the stream ops' numbers, and `__ow`'s `urlPatternParse`/`urlPatternProcessInput` (the object forms) and `textEncode`/`textDecode` (a string or bytes, one value). None of them needs more than a handful of values for honest code.

Held by `natives_bounds.rs`: `an_object_with_100_000_properties_given_to_url_pattern_and_the_natives_under_it_is_bounded`, `an_array_of_length_2_pow_32_minus_1_given_to_url_pattern_and_the_natives_under_it_is_bounded`, `an_array_of_100_000_numbers_given_to_url_pattern_and_the_natives_under_it_is_bounded`, `an_object_nested_1_000_deep_with_100_properties_a_level_given_to_url_pattern_is_bounded` (each throws and the program serves on), and `a_url_pattern_made_from_an_ordinary_init_still_matches`.

### Patch 32: a codec is opened by the first chunk written, and a codec's buffer does not double

CONTRACT.md, "Bounds decided before the allocation": "A codec is opened by the first chunk written to its stream; the write that would open a 17th rejects and fails its stream ... and **a stream nothing was written to holds none** (the format is still checked when the stream is made: an unknown one throws there), so code that makes a hundred streams and uses one is served." `compressionStart` ran in the `CompressionStream` constructor and opened the codec there, so a stream made and dropped kept its place until the request ended. And `Bounded`'s `Vec` grew by doubling: a 16 MiB output could hold 32 MiB of capacity.

| File | Change |
|---|---|
| `src/runtime/bindings/compression.rs` (`Stream`, `MAX_STREAMS`, `CompressionState::open`) | The table keeps a stream's format and direction, and the codec only once a chunk is written. The table is bounded (1,024 streams, opened or not — Rust rule 3); past it a stream's creation throws. |
| `src/runtime/bindings/compression.rs` (`compression_start`) | Validates the format (an unknown one throws, and no stream is made) and stores the format; no codec, no place. |
| `src/runtime/bindings/compression.rs` (`compression_push`) | The first chunk opens the codec and takes a place (the 17th is a `TypeError` naming the bound); a codec that fails is removed. |
| `src/runtime/bindings/compression.rs` (`compression_finish`, `compression_drop`) | A stream nothing was written to ends as an empty one does: its codec is opened and finished (and released) in the same call. |
| `src/runtime/bindings/compression.rs` (`Bounded::write`) | `reserve_exact` for what the write needs, and a capacity past the bound is refused too: the host never builds twice the bound. |
| `src/runtime/bindings/compression.rs` (`compression_start`, `compression_push`) | The id is `checked_add`ed (a wrap would hand out an id still in use, and panics in a debug build); a table at `MAX_STREAMS` refuses. A codec whose `push` fails is removed from the table with its stream, not left as an entry a later write would find. |

Held by `natives_bounds.rs`: `at_most_16_codecs_are_open_at_once_and_the_17th_first_write_rejects`, `a_hundred_streams_never_written_to_hold_no_codec_and_a_used_one_still_round_trips`, `the_17th_codec_first_write_rejects_its_read_rejects_too_and_the_sixteen_go_on_to_their_ends`, `a_codec_that_ended_or_was_cancelled_gives_its_place_back`, and `a_decompression_that_would_pass_16_mib_for_one_chunk_errors_the_stream_and_holds_nothing`.

### Patch 33: the natives the embedding serves are what a caller gets by default

CONTRACT.md, "What Application code can reach": the natives of the kinds the platform does not serve "are not there". Patch 18 made them removable; the default was still `Natives::All`, so a call site written later got every native back without anyone noticing.

| File | Change |
|---|---|
| `src/runtime/bindings/mod.rs` (`Natives`) | `#[default]` is `Served`. `All` is asked for by name. |
| `src/worker.rs` | `new_with_ops` and `new_with_served_natives` get `Served`; `new_with_all_natives` is the way to `All`. |
| `src/pool.rs` (`execute_pinned`'s cold path) | `Served`: the pool serves HTTP events too. |
| `src/execution_context/durable_object.rs` | `All`, by name: a Durable Object's glue uses the sockets and storage natives. |
| `src/security/cpu_enforcer.rs` (tests) | `Served`. |

Held by `natives_absent.rs` (all six tests) and by the files of the black-box suite that serve HTTP.

### Patch 34: a host-made buffer is refused only after a collection

CONTRACT.md, "Bounds decided before the allocation": "**Only what the code still holds counts**: a buffer nothing refers to any more is given back before a call is refused, as it is for a buffer the code makes itself, so a loop that encodes 1 MiB a hundred times and keeps none is served." Patch 24 refused at once, so such a loop was refused after about 64 MiB of garbage.

| File | Change |
|---|---|
| `src/v8_helpers.rs` (`create_array_buffer_from_vec`, `would_fit_now`) | When `would_fit` answers no, the engine is asked for one collection and the count is asked again; only then is the buffer refused. The collection is asked for **every time** the bound says no: a reference the code let go moves no counter (round three's guard, `CustomAllocator::moved`, read only allocations, so `let a = new Uint8Array(40 MiB)` freed by `a = null` was not seen and the next call was refused without a collection). What bounds the collections is the request's CPU limit: a collection runs on the turn's thread, and the enforcer reads that thread's CPU clock (`CLOCK_THREAD_CPUTIME_ID`) at the turn's ends and arms a POSIX timer on the same clock, so a code that forces one collection after another ends at its limit. |
| `src/security/array_buffer_allocator.rs` | `BufferBudget` (the allocator, `BufferBudget::new`) lives here; it no longer keeps a last-collection count. |
| `src/execution_context.rs` (`new_with_pooled_isolate`) | Stores `BufferBudget::new(Arc::clone(&pooled.buffer_allocator))` in the context's slots: the allocator is the bound the host-made buffers are counted in. |
| `src/v8_helpers.rs` (`IsolateForCollection`, `collect_now`) | Holds the context's isolate pointer (a handle, not an owner) and calls `low_memory_notification` once. The pointer is stored by the context. This is the round's one `unsafe` block — the rebuild of a handle from a pointer the runtime already keeps for exactly this (`ExecutionContext::isolate`) — and it carries its SAFETY comment. |
| `src/execution_context.rs` (`new_with_pooled_isolate`) | Stores `IsolateForCollection(isolate_ptr)` in the context's slots; `isolate_ptr` is computed once, before the context's setup. |

The `v8::ArrayBuffer::new` that follows the second `would_fit` cannot abort: the allocator refuses only when its count would pass its maximum; nothing allocates on the isolate between the two calls (no JavaScript runs), and a collection can only lower the count; so with `would_fit` true the allocator answers memory and V8 never sees a null. Held by `natives_bounds.rs`: `a_loop_that_encodes_1_mib_a_hundred_times_and_keeps_none_is_served`, `a_hundred_chunks_of_1_mib_written_through_a_compression_stream_and_dropped_are_served`, `a_hundred_results_of_get_random_values_dropped_are_served`.

### Patch 35: a string a native reads is bounded as the bytes it copies are

CONTRACT.md, "Bounds decided before the allocation": "**A string a native reads is bounded the same way**: a text it is to encode or hash is at most the same 64 MiB, and a name (an algorithm, a format, an encoding's label, a key's use) at most 1 KiB (chosen by the agent), whatever value the code put where the name belongs (a 65 MiB typed array there is not turned into a string of its numbers); past it the call throws a `TypeError` or `RangeError` and nothing is copied." Before, `to_string` + `to_rust_string_lossy` of a name converted whatever sat there: a 65 MiB view where an algorithm belongs became a string of its numbers (about 200 MB), and only then was the name refused.

| File | Change |
|---|---|
| `src/v8_helpers.rs` (`MAX_NAME_BYTES`, `name_arg`, `text_arg`) | The two readers. `name_arg` requires the value to **be a string** (the glue or the shared surface above the native has made the standard's conversion), refuses a longer one with its length and a `TypeError`, and never copies more than 1,024 bytes; a view where a name belongs is a `TypeError`, never stringified. `text_arg` makes the standard's conversion (`toString`, and that throw is the code's), checks the UTF-8 length against the request's buffer bound (64 MiB) before the copy to the host, and past it throws a `RangeError` with the length. |
| `src/runtime/text_encoding.rs` (`text_encode`, `text_decode`) | The input is read with `text_arg`; a `TextDecoder`'s label with `name_arg`. |
| `src/runtime/bindings/compression.rs` (`compression_start`) | The format with `name_arg`. |
| `src/runtime/crypto/pbkdf2.rs` (`derivation`), `src/runtime/crypto/{digest,hmac,rsa}.rs` | The algorithm's name with `name_arg` (`None` is the thrown `TypeError`, and the native returns). |
| `src/runtime/crypto/{hmac,ecdsa,rsa,pbkdf2}.rs` (`importKey` wrappers) | The algorithm must be a string or an object whose `name` is one; anything else (a view included) is `reject(new TypeError(...))` before any native is called. |
| `vendor/openworkers-wintertc/js/text-encoding.js` (`TextDecoder`'s constructor), `js/compression.js` (`transformFor`) | A label or a format that is not a string, number or boolean is a `TypeError` before `String(...)`: a 65 MiB view is never turned into a string of its numbers. |
| `vendor/openworkers-wintertc/js/text-encoding.js` (`stringValueOf`, `labelOf`), `js/compression.js` (`stringValueOf`, `formatOf`), `src/runtime/crypto/mod.rs` (`__stringValueOf`, `__stringValue`, `__algorithmName`, `__hashName`) | A `String` **object** is a name too: its primitive is read with `String.prototype.valueOf.call(object)`, which reads the object's own value and runs none of the code's conversions (and throws its `TypeError` for anything that is not a String object, which is caught). **`String.prototype.valueOf` and `Function.prototype.call` are taken when the file's JavaScript is loaded** (the surface's IIFE, the runtime's setup), before any Application code, with `Function.prototype.call.bind(String.prototype.valueOf)`, and the captured pair is called: a code that replaces either before it calls a name-taking function changes nothing. `algorithm.name` is read **once** into a local, so a getter cannot answer two reads differently. A `name` member that is a String object (`{ name: new String("HMAC") }`) and a `hash` member that is one (`{ hash: new String("SHA-256") }`) are taken through the same helper (`__algorithmName`/`__hashName`), and work as the plain string in every `crypto.subtle` entry (digest, importKey, sign, verify, generateKey, deriveBits, encrypt/decrypt); a hash given but not readable is left `undefined`, and the native's `TypeError` is the answer. Everything else that is not a string stays refused, and a view is still never stringified. The runtime's wrapper scripts take `__algorithmName` and `__hashName` into locals when they load, so a code that replaces the globals afterwards changes nothing either. |
| `vendor/openworkers-wintertc/js/text-encoding.js` (`TextDecoder`'s constructor) | `undefined` is the default `utf-8` (the parameter's default); `null` is the label `"null"` (the standard's `String(null)`), which the host refuses with a `RangeError`; a number or a boolean is its text, as the standard has it. |

Held by `natives_bounds.rs`: `a_view_just_past_64_mib_put_where_a_name_belongs_is_refused_and_nothing_is_copied` (14 places: `__nativeDigest`/`__nativeHmacSign`/`__nativeHmacVerify`/`__nativePbkdf2DeriveBits` names, `compressionStart`'s format, `textDecode`'s label, `crypto.subtle.digest`'s and `importKey`'s algorithm, `TextDecoder`, `CompressionStream`, `DecompressionStream`; each a `TypeError` or `RangeError`, memory within 128 MiB, the program serving on).

### Patch 36: a copy that becomes a buffer is checked against the room that is left, before the copy

CONTRACT.md, "Bounds decided before the allocation": "Only what the code still holds counts ... the call that would pass the bound throws a `RangeError` and makes nothing". A copy whose result is an `ArrayBuffer` of the request's (`importKey`'s key copy, `TextEncoder.encode`'s bytes) was made into a `Vec` first and only then refused for the room it needed: with buffers held, a large copy was built (and, for a key, held beside its buffer) before the answer was "no".

| File | Change |
|---|---|
| `src/v8_helpers.rs` (`copy_into_array_buffer`) | The size is read from the view, checked against the copy bound and against `would_fit_now` **before** the `Vec`; either refusal is the `RangeError`, and no copy is made. The host's own bytes then go through `array_buffer_or_range_error`. |
| `src/runtime/crypto/mod.rs` (`setup_copy_bytes`) | `__nativeCopyBytes` uses it. |
| `src/runtime/text_encoding.rs` (`text_encode`) | The UTF-8 length is checked with `would_fit_now` before `into_bytes`. |

A copy the host only reads (a digest's, a signature's, a codec's chunk's, `TextDecoder`'s input) keeps the bound alone: its bytes are dropped when the call answers, and it never becomes a buffer of the request's. Those are `uint8_array_bytes`/`buffer_source_bytes`' callers in `crypto/{digest,hmac,ecdsa,rsa,aes,pbkdf2}.rs`, `compression.rs` and `text_encoding.rs`'s `text_decode`.

Held by `natives_bounds.rs`: `a_copy_counts_against_the_room_that_is_left_and_a_digest_that_fits_still_succeeds` (32 MiB of the code's own and 24 MiB of host-made buffers held, `importKey` on a 32 MiB view either succeeds or rejects with a `RangeError`, the digest of the same view still succeeds with the same value), and `a_loop_that_encodes_1_mib_a_hundred_times_and_keeps_none_is_served`.

### Patch 37: a decode is bounded before it allocates, and looks at the request's termination as it works

CONTRACT.md, "Bounds decided before the allocation": "a native decides the bound before it allocates"; "A failure the code cannot catch": "The request is ended within its time limit." `/oom-text-decode` (`new TextDecoder().decode(new Uint8Array(32 * MiB).fill(255))`) got **no answer for 30 seconds**: `encoding_rs`'s replacement decoder runs at about 2 µs a byte for bytes it refuses (measured: 32 MiB of `0xff` = 67.7 s), and the request's limits cannot cut a native that is running — the request was never terminated-and-unanswered, the native was simply still decoding.

| File | Change |
|---|---|
| `src/v8_helpers.rs` (`TEXT_ROOM`, `text_room_for`) | The bound, decided before the decode: a text of at most `chars` characters (never more than the input's bytes) needs its UTF-8 buffer and the engine's string together — a byte and a byte when every character is Latin-1, three and two otherwise — within `TEXT_ROOM` (96 MiB, half of the 128 MiB one request may grow the program by, less a margin), and the engine's string within its heap's own room (`get_heap_statistics`: `heap_size_limit` less `used_heap_size`). Past either: a `RangeError`, and nothing decoded. |
| `src/runtime/text_encoding.rs` (`text_decode`, `DECODE_CHUNK`) | The bytes are decoded a piece at a time (64 KiB) through `encoding_rs`'s streaming decoder — the same replacement and fatal behaviour — and between pieces the native looks at `is_execution_terminating()` and returns when the request's CPU limit has fired, so a long decode is cut at the limit instead of running to its own end. The up-front `text_room_for` check refuses the case whose text could not fit at all. Each piece's spare capacity is sized with the decoder's `max_utf8_buffer_length`, and its `OutputFull` is given the rest of the piece again until `InputEmpty`: `encoding_rs` never grows the string, so the round-four version, which reserved only the input's length and ignored the result, cut every text longer in UTF-8 than its input (`Uint8Array.of(255,255,255,255)` gave one U+FFFD instead of four; the last four bytes of a Windows-1252 text were lost on disk, which `storage_stream_put` saw). |

Held by `blackbox/tests/natives_uncatchable.rs`: `memory_filled_in_one_piece_ends_the_request_with_the_fixed_500` (`/oom-text-decode` is the fixed `500` within its limits; before, no answer for 30 s). The chunked cut is not held by a test (no fixture decodes a text that fits the room and still runs long); read, not run, that the CPU enforcer's termination (`cpu_enforcer.rs`, the SIGALRM thread) is what `is_execution_terminating` reports.

### Patch 38: a string read through `serde_v8` is bounded before it is copied

CONTRACT.md, "Bounds decided before the allocation": "a text it is to encode or hash is at most the same 64 MiB ... past it the call throws a `TypeError` or `RangeError` and nothing is copied." The runtime's declarations of what a native takes (`serde_v8`) copied any string whole: a 64 MiB string given as an invoke command, a console message, a URL, a `URLPattern` input or a stream's error message was copied to the host before any bound was asked for.

| File | Change |
|---|---|
| `vendor/openworkers-serde-v8/de.rs` (`MAX_STRING_BYTES`, `deserialize_string`), `error.rs` (`StringLimit`) | The V8 string's UTF-8 length is asked before `to_utf8` copies it; past `MAX_STRING_BYTES` (64 MiB) the conversion is `Error::StringLimit`, which the natives throw and nothing of the string is kept. |

The served natives that read a string this way: `__nativeBindingInvoke` (the binding name and the command), the glue-generated `__console_log` (its message), `__responseStreamError` (its message), `__ow.urlParse` (the input and the base), `__ow.urlUpdate` (the href, the part and the value), and `__ow.urlPatternParse`/`urlPatternProcessInput` (a string input and the base). The not-served binding natives, `__nativeDurableObjectId` and the WebSocket headers are read the same way and are covered by the same bound. Held by `natives_arguments` (the walk gives every reachable function a 16 MiB string and a 1 MiB typed array; the 64 MiB case is the bound's own, not a test) and by the existing text and URL tests of the black-box suite.

### Patch 39: a native that runs sees the request's CPU limit

CONTRACT.md, "A failure the code cannot catch": "Code that never yields ... is ended at its CPU limit." Patch 37's decode asked `v8::Isolate::is_execution_terminating()` between pieces, and round four said that reports the enforcer's termination. It does not inside a native: V8's `IsExecutionTerminating` reports a termination only once the isolate has *scheduled* it, which happens at a JavaScript boundary, and a C++ native makes none until it returns. The new test `/decode-long` (16 MiB of bytes UTF-8 refuses, about 34 s in `encoding_rs`) showed it: the flag stayed false for 32 s while the request's CPU limit had fired at 2 s, and the request got no answer for its 30.

| File | Change |
|---|---|
| `src/security/cpu_enforcer.rs` (`limit_flag`) | The request's `terminated` flag, cloned by the turn. |
| `src/security/turn.rs` (`TURN_LIMIT`, `turn_limit_reached`, `TurnGuard::begin`/`Drop`) | The turn's limit on the **thread that runs the turn**, in a thread-local: `TurnGuard::begin` stores the enforcer's flag, or `None` when the turn has no enforcer, and its `Drop` clears it. Every turn goes through the guard, so no site can forget it and no earlier turn's flag survives: a turn without an enforcer leaves a flag that is never set. |
| `src/runtime/text_encoding.rs` (`text_decode`) | The decode's piece loop returns when the thread's turn limit is set (or V8 is terminating): the native stops at the request's CPU limit, and the pending termination then ends the request with the fixed `500`. |

What each turn site does now (all of them only `TurnGuard::begin`, which is the one place the flag is set): `src/execution_context.rs` `:280` a script's load, `:1108` the event loop's turn (the callbacks and microtasks it runs included, `process_single_callback` and `pump_and_checkpoint` on the same thread), `:1237` a fetch's phase 1, `:1296` a fetch's phase 3, `:1408` a task's phase 1, `:1463` a task's phase 3, `:1558` `run_clear_guest_state`; `src/execution_context/durable_object.rs` `:325` and `:440`; and `drain_waituntil`'s fresh enforcer (about `:956`) is used by the event loop's turn at `:1108`. A turn whose enforcer is `None` (no CPU limit configured, or no thread CPU clock) sets `None`, so nothing earlier is read.

Held by `natives_uncatchable.rs`: `a_native_that_runs_long_is_ended_at_the_request_s_limit_and_nothing_else` (`/decode-long` in the first turn, after a resolved promise's `await`, after a 10 ms timer, and in the `pull` of the answer's body: each is ended at the limit, its request has a record, other Users are served).

### Patch 40: the engine can wait for a host-fed stream's first read

ADR 0024, "The seam": a program-fed body belongs to the program side, while
the engine's context has a stand-in. The engine must not pull the program's
body just because it was handed to the context: returning an unread request
body as the answer must leave the program-side stream available for the
connection to send. The manager knew whether a host-fed body had been read
only after the event, which was too late to start a lazy byte bridge while
the event ran.

| File | Change |
|---|---|
| `src/runtime/stream_manager.rs` (`first_reads`, `watch_host_fed_read`, `read_chunk`, `cancel_stream`, `close_stream`, `clear`) | A host-fed stream can be watched before or after its first guest read. `read_chunk` signals once; `take_receiver` does not, so an unread body taken for the response or a host call remains on the program side. Canceling a non-request host-fed stand-in also wakes its watcher, allowing the engine to release the matching program-side body; canceling the request body still does not ask for its bytes. Closed and cleared streams release their watcher. |

Held by `blackbox/tests/body_request.rs` (the request body is still lazy and
its first read reaches the connection), `body_response.rs` (an unread body
returned as the answer still streams), `body_ends.rs` (ending a request does
not leave a filler waiting for its body), `storage_stream_get.rs` (a
program-fed file is pulled on its first read and every chunk arrives), and
`share_storage_bodies.rs` (canceling a program-fed file gives its body place
back at once).

### Patch 41: the engine can wait for the request-body stream to exist

ADR 0024, "The seam": the engine makes a request-body stand-in in its own
stream manager, but the runtime creates that stream only when it starts the
fetch event. The filler must learn its local stream id without polling, then
wait for the first read before it pulls the program-side request body.

| File | Change |
|---|---|
| `src/runtime/stream_manager.rs` (`request_body_changed`, `watch_request_body`, `pump_request_body`, `clear`) | A watch channel publishes the request-body stream id when the runtime creates it and publishes `None` when the manager is cleared. A subscriber receives the current value, so the filler can wait without polling and cannot miss creation before it subscribes. |

Held by `blackbox/tests/body_request.rs` (the request body is not pulled
before the Application reads it) and `body_ends.rs` (a request that never
creates or reads the body leaves no polling task behind).

### Patch 42: a Worker can receive a stream manager before guest code loads

ADR 0024, "The seam": request call bounds belong to the engine's per-request
state and must apply to top-level Application code as well as event handlers.
`ExecutionContext` evaluates that code during construction, before the
ordinary `Worker::new_*` call returns its stream manager.

| File | Change |
|---|---|
| `src/worker.rs` (`new_with_served_natives_and_stream_manager`) | Adds a served-natives constructor that accepts the host's already-configured `StreamManager`; the original constructors remain unchanged. |
| `src/execution_context.rs` (`new_with_pooled_isolate_and_stream_manager`) | Adds the matching constructor and installs the supplied manager before setup and top-level script evaluation. The original constructor still creates its own manager. |

Held by `blackbox/tests/host_call_bounds.rs` and
`blackbox/tests/host_call_held.rs` (top-level calls remain within the engine's
request bounds).

### Patch 43: a request ends every stream except its response body

ADR 0024, "The seam": the program-side stream manager now outlives the
Application context long enough to send an unread response body. Ending the
request must close every other stream and discard the request's guest-stream
indexes, while leaving that one response sender open until its pump finishes.

| File | Change |
|---|---|
| `src/runtime/stream_manager.rs` (`end_except`) | Retains only the optional response stream in the channel/metadata tables, clears request-only guest indexes and response/request markers, and wakes readers. The response pump later calls `close_stream` as usual. |

Held by `blackbox/tests/body_response.rs` (an unread response continues
streaming after the request ends) and `body_ends.rs` (other request streams
stop at request end).

### Patch 44: a call holds only the reservation it made

`__nativeBindingInvoke` reserves a call's exact size before parsing the
arguments, then enters the host inline. Associating a reservation by its size
lets an unclaimed reservation be mistaken for another call of the same size.
The native now carries an identity for each reservation to the host alongside
the measured size.

| File | Change |
|---|---|
| `src/runtime/call_args.rs` (`Call::Size`, `Reservation`) | The reservation callback returns either a refusal word, no reservation for this binding, or a unique token; `Call::Size` carries that token with the exact size until the inline host reads it. |
| `src/runtime/stream_manager.rs` (`call_reservation`) | Returns the callback's token or refusal without collapsing a missing callback into a refusal. |
| `src/runtime/bindings/fetch.rs` (`native_binding_invoke`) | Carries the token from the exact-size reservation into `call_args::Call::Size`; the host can release only that call's hold, never another equal-sized call's. |

Held by `host_call_bounds.rs` and `host_call_held.rs` (the request's call and
byte bounds remain enforced while answers are pending). The reservation
identity also keeps an unclaimed reservation from being transferred to a
later equal-sized call.

### Patch 45: a body keeps its kind across the engine boundary

ADR 0024, "The seam": the Gateway must see the same body marker kinds it
would have seen before the runner was split. A host-fed stream read by the
engine is still `$native` to the Gateway; its unread remainder is carried
beside the call and installed under the original program-side stream number.
Taking a body for the engine is not the same as giving it to a Gateway call.
The stream number reserved for "no such stream" must not be allocated.

| File | Change |
|---|---|
| `src/runtime/stream_manager.rs` (`create_stream`, `read_chunk`, `take_receiver`, `take_receiver_for_engine`, `replace_host_fed_receiver`, `finish_host_fed_source`, `finish_engine_host_fed_source`, `close_stream`, `clear`, `end_except`, `pump_request_body`) | Stream allocation refuses the terminal integer by requiring a representable next id. Taking a host-fed receiver for the engine marks a handoff; source completion cannot erase it between the guest removing a receiver and registering its read, or before its unread remainder reaches a Gateway call. Once a terminal chunk is consumed, the bounded channel and metadata are released while compact ended/taken marks remain for duplicate-use answers; request cleanup clears those marks. |
| `src/execution_context.rs`, `src/execution_context/durable_object.rs` (`pump_request_body`) | Return a request failure if the manager cannot allocate a body stream. |
| `src/runtime/bindings/streams.rs` (`response_stream_create`) | Refuses stream creation to the guest when no id remains. |
| `src/runtime/scheduler.rs` (`answer_binding_request`, `convert_fetch_result_to_stream`) | Fails the binding fetch instead of returning an unallocated stream number. |
| `src/runtime/callback_handlers.rs` (Storage response-body handling) | Returns a failed result rather than a stream marker when allocation is exhausted. |

Held by `blackbox/tests/storage_stream_put.rs` (native bodies keep their
validation, length and already-given answers), `blackbox/tests/storage_stream_ends.rs`
(completed bodies release their channel memory), and
`blackbox/tests/outbound_streams.rs` (native bodies keep their type and
already-given answers). The stream-number exhaustion branch is not reachable
in a black-box request; the allocator's checked advance is the construction
that reserves it.

### Patch 46: an unclaimed call reservation is released

Patch 44 carries an exact-size reservation into the inline host handler. The
native clears the thread-local decision after its first poll; if a panic or
an early return kept that poll from reaching the handler, the reservation
must be canceled rather than held until request end.

| File | Change |
|---|---|
| `src/runtime/call_args.rs` (`clear`) | Returns the decision the handler did not take. |
| `src/runtime/stream_manager.rs` (`set_call_reservation_cancel`, `cancel_call_reservation`) | Routes an unclaimed reservation token back to the request's bound counter. |
| `src/runtime/bindings/fetch.rs` (`native_binding_invoke`) | Cancels the returned token after the inline poll when the handler did not consume it. |

`host_call_bounds.rs` and `host_call_held.rs` hold the normal reservation and
release behavior; no black-box fixture can force the engine's handler to be
skipped after a reservation.

### Patch 47: a refused Gateway call leaves its body stream alone

ADR 0024, "The seam": the engine must not take a stand-in receiver or close
an unread stand-in until the program-side Gateway has actually taken the
corresponding body. A Gateway refusal can happen before it takes the body,
and the Application must still be able to read that stream or give it to a
later call.

| File | Change |
|---|---|
| `src/runtime/stream_manager.rs` (`has_receiver`) | Lets the engine distinguish an available remainder from a receiver currently held by a guest read without taking either. |
| `src/runtime/stream_manager.rs` (`remove_deferred_host_fed_receiver`) | Removes only a temporary host-fed receiver after the Gateway refuses; keeps the stream's sender, metadata and engine-handoff mark so its existing engine-side read can continue. |

Held by `blackbox/tests/storage_stream_put.rs`
(`a_refused_put_leaves_the_body_it_was_given_as_it_was`) and
`blackbox/tests/outbound_streams.rs`
(`a_refused_call_leaves_the_body_it_was_given_as_it_was`): each source is
read or given to a second call after refusal, unread and begun.

### Patch 48: a call claim keeps reads from racing a body handoff

ADR 0024, "What crosses it": a read started after a body is given to a call
must not take a chunk before the program says whether the Gateway took that
body. A refusal releases the read unchanged; a take makes it fail as it did
when the Gateway took the stream synchronously.

| File | Change |
|---|---|
| `src/runtime/stream_manager.rs` (`call_claims`, `claim_host_fed_for_call`, `read_chunk`, `close_stream_contents`, `clear`, `end_except`) | A synchronous per-stream claim makes later reads wait on a bounded watch. `Taken` marks the stream unavailable to reads, `Released` retries the read, and stream/request cleanup wakes it as closed. `StreamClaim` releases an unsettled claim on drop. |

Held by `blackbox/tests/storage_stream_put.rs`
(`a_body_given_to_a_put_and_read_at_once_is_written_whole_and_the_read_gets_nothing`)
and `blackbox/tests/outbound_streams.rs`
(`a_body_given_to_a_call_and_read_at_once_is_sent_whole_or_rejected_and_the_read_gets_nothing`).

The outbound test's expectation for a body begun before the call is disputed:
the pre-split Gateway takes and uploads that stream's remaining receiver.

### Patch 49: Linux CPU limits need no signal pipe

ADR 0024, "Where the boundary is": the hidden engine child inherits only its
two channels and standard error. The Linux CPU enforcer's signal-hook Tokio
stream opened a self-pipe (and its Tokio I/O driver); use `sigwaitinfo` for
the watchdog instead, so timer delivery needs no signal-pipe descriptors. The
standalone runtime keeps the signal-hook path unless its host opts in.

| File | Change |
|---|---|
| `src/security/cpu_enforcer.rs` (`prepare_cpu_signal_handling`, `sigwait_signal_thread`) | A host may block `SIGALRM` before making threads and select a blocking `sigwaitinfo` watchdog. Worker threads inherit the mask; the existing timer payload still identifies the request to terminate. Without the opt-in, the original signal-hook Tokio stream is used. |
| `src/security/mod.rs` | Re-exports the opt-in for the embedding host. |
| `Cargo.toml` | Requests only the Tokio features this crate uses instead of `full`. |

The hidden child calls `prepare_cpu_signal_handling` before creating its
runtime or engine threads. This avoids the signal stream's extra descriptors
without changing CPU-limit behavior.

### Patch 50: an externally sent SIGSEGV still ends the process

V8 installs a SIGSEGV handler to report synchronous faults. It resets SIGSEGV
to its default disposition and returns; a synchronous fault then repeats and
ends the process, but a SIGSEGV sent by another process has no faulting
instruction to retry and is consumed.

| File | Change |
|---|---|
| `src/security/external_segv.rs` | After V8 initializes, a siginfo wrapper forwards synchronous faults to V8's original handler. For a software-generated SIGSEGV, it restores the default disposition and sends the signal again, so the operating system reports the actual signal to the parent. |
| `src/security/mod.rs`, `src/platform.rs` | Exposes and installs the wrapper immediately after V8 initialization. |

Held by `blackbox/tests/process_fault.rs`
(`a_segmentation_fault_sent_from_outside_ends_the_applications_requests_in_flight_and_nobodys_else`).

### Patch 51: every out-of-memory end of V8 leaves the process with one exit code

ADR 0024, "The memory limit": whether the program records `memory` or `fault` is decided by what happened, never by what the process wrote to standard error. V8 ends the process by `abort` (a signal) when an allocation cannot be made, so the host had to read the text on standard error.

| File | Change |
|---|---|
| `src/security/heap_limit.rs` | `OUT_OF_MEMORY_EXIT_CODE` (120), the one home of the number. The isolate's OOM error handler (`oom_error_handler`) ends the process with `_exit(OUT_OF_MEMORY_EXIT_CODE)` instead of returning to V8's `abort`. A process-wide fatal error handler (`fatal_error_handler`, installed once by `install_heap_limit_callback`) does the same for V8's fatal messages that are an allocation V8 cannot make (`out of memory`, `invalid size error`, `allocation failed`); every other fatal error returns to V8, which aborts as before. |
| `src/security/mod.rs` | Exports `OUT_OF_MEMORY_EXIT_CODE`. |

The program reads its own copy, `vibe_protocol::boundary::OUT_OF_MEMORY_EXIT_CODE` (`crates/vibe/src/engine_processes/mod.rs`), which the engine crate holds equal to this one when it is built (`const _: () = assert!(..)` in `crates/engine/src/lib.rs`).

### Patch 52: the build script watches the bindings folder

`src/runtime/bindings.rs` became the folder `src/runtime/bindings/`. The build
script still named the file, which does not exist, and Cargo runs a build
script again on every build when a path it watches is missing: every
`cargo build` compiled the runtime and `vibe` again.

| File | Change |
|---|---|
| `build.rs` | `cargo:rerun-if-changed=src/runtime/bindings` (the folder) instead of `src/runtime/bindings.rs`. |

### Patch 51, amended: which texts the fatal handler reads, and why

`src/security/heap_limit.rs`: the process-wide fatal handler now also ends the
process with `OUT_OF_MEMORY_EXIT_CODE` for `FATAL("Invalid size")`
(`runtime/runtime-internal.cc`), which the text `invalid size error` did not
cover. Its comment lists the places in V8 that end there and the ones that do
not (read in `openworkers-v8` 152.2.0): V8 offers no fact apart from the text
for these, so the text match stays; the fact without a text (the isolate's OOM
callback) is what [`oom_error_handler`] already uses.

### Patch 53: a call made while the script loads lives into the first request

A context's script is evaluated before the first request begins. A call the
script made then (an invoke binding's call at the top level) that was not
answered at once was cancelled by the scheduler when `exec` began the first
request (`SchedulerMessage::BeginRequest` cancels the scope of the request
before, for contexts that are reused), and `Worker::exec` first ran `reset()`,
which drains the callbacks that had arrived and forgets the ones registered
(for the same reason); its promise was never settled for the code, and the
request never answered. With the engine in a process of its own
no call is answered at once (it crosses a channel), so every host call made at
the top level was lost (`hostile-at-load`, `calls-at-load`, `host-call-at-load`
of the black-box tests). Stage 1 had them answered inline, in the same
process.

| File | Change |
|---|---|
| `src/runtime/scheduler.rs` | `run_event_loop` keeps `first_request`; the first `BeginRequest` of a context does not cancel the scope or clear the sockets, so what the script started while loading belongs to the first request. Every later `BeginRequest` cancels as before. |
| `src/execution_context.rs` | `ExecutionContext` keeps `fresh` (true from `new`, false from `from_cached`); the first `reset()` of a context does not drain `callback_rx` or clear the callback tables (steps 4 and 6), so the answers to calls made while loading, and the functions that settle them, are there when the first event runs. Every later `reset()` clears as before. |

Held by `blackbox/tests/no_request_in_flight.rs`
(`a_host_call_at_the_top_level_while_loading_is_refused_with_no_request`),
`blackbox/tests/hostile.rs`
(`overwriting_globals_and_built_ins_before_the_handler_changes_nothing`) and
`blackbox/tests/host_call_held.rs`
(`a_call_made_with_no_request_in_flight_past_a_bound_is_limit_not_no_request`).

### Patch 54: a stream given to a call is not the code's to cancel

CONTRACT.md, "Storage", the stream a put or a `fetch` takes: once a call has
been given a stream as its body, the code cannot end it from the side. The
raw `__nativeStreamCancel` reached `StreamManager::cancel_stream` for any id
the code knew, its own pumped stream included, after a put or a `fetch` had
taken it: the call's source went away and the call was given up, or went on
with a body cut short (`storage_stream_taken.rs`). Every way to a cancel (the
binding, the scheduler's `StreamCancel`, the glue's own captured copy of the
function) goes through `cancel_stream`, so the rule is there.

| File | Change |
|---|---|
| `src/runtime/stream_manager.rs` (`call_held`, `is_given_to_call`, `hold_for_call`, `release_call_hold`) | `cancel_stream` does nothing for a stream a call has taken (`taken`), claims (a host-fed one, `call_claims`) or holds while the host decides (a guest's own, `call_held`, counted: two calls may name one stream). `close_stream_contents`, `clear` and `end_except` forget the hold with the stream. |

The hold is taken by `crates/engine/src/host.rs` (`CallHold`) when the call is
made and let go when the host has decided (the call took the stream, which
marks it `taken`, or let it go). A write, an end or an error of the code's own
stream given to a call is how the code feeds that body, and stays allowed; an
id that is not the code's own is refused as before (patch 12); a second take
finds no receiver. Held by `blackbox/tests/storage_stream_taken.rs`.

### Patch 55: a script that does not compile says where the compiler stopped

CONTRACT.md, "A Version is made only of a bundle that loads: The refusal": `load-syntax-error` has the `line` and `column` where the compiler stopped, and is told apart from a top level that threw. `evaluate_script` answered a compile failure with `TerminationReason::Exception("SyntaxError: <message>")` and nothing of where, and in the same variant as an error thrown while the script ran (`TerminationReason` is `openworkers-core`'s, not vendored, so no variant of its own is added).

| File | Change |
|---|---|
| `src/execution_context.rs` (`evaluate_script`, `WorkerCode::JavaScript`) | On a compile failure the text is the exception's own (`SyntaxError: ...`, not prefixed twice), then the place of the `TryCatch`'s message as a frame of a stack, `\n    at <anonymous>:<line>:<column> (compiling)` (the column from 1), or ` (compiling)` alone when V8 gives no message. The engine (`crates/engine/src/load.rs`) reads the place, and reads ` (compiling)` at the end as "the script did not compile". A script that throws an object whose own `stack` ends so is taken for one that did not compile: it can only refuse its own bundle. |

Held by `blackbox/tests/load_refused.rs` (`each_reason_is_422_with_its_members_and_nothing_changes`: text that is not JavaScript and an `export` statement are `load-syntax-error`) and the engine's unit tests of `load.rs`.

### Patch 56: a response with too many headers says so

CONTRACT.md, "Limits per request: A request ended at a limit": a request whose answer has more than 100 headers or more than 64 KiB of them is answered with `x-vm-limit: response-headers`, told apart from an answer that is not a `Response`. `extract_headers` refused both with one `String`, so the engine could not tell the bound from an unreadable answer without reading the text.

| File | Change |
|---|---|
| `src/execution_helpers.rs` (`AnswerHeaders`, `HeaderBudget::push`, `extract_headers`, `read_answer`) | `extract_headers` refuses with `AnswerHeaders::Past` when the count or the bytes pass the budget and `AnswerHeaders::Unreadable` for any other fault (a `From<String>` keeps the other refusals as they were); on `Past`, `read_answer` marks the request's `StreamManager` before it refuses the answer as before. |
| `src/runtime/stream_manager.rs` (`answer_headers_past`, `note_answer_headers_past`) | One flag a request, set by the mark and read by the engine after the request's code ended. |

The engine (`crates/engine/src/local.rs`) reads the flag when the answer failed and ends the request with `EngineEnd::Limit(EndLimit::ResponseHeaders)`; the runtime's bound itself and the words of the refusal are unchanged. Held by `blackbox/tests/limits_answer.rs` (`each_limit_s_end_says_its_word_and_the_request_record_has_it`).

### Patch 57: the top level of a script runs under the request's CPU limit

CONTRACT.md, "Limits per request: The limits": a load at a deploy runs under `request-cpu` as it is set at that moment. The top level of a script ran under the larger of the request's CPU limit and a floor of 400 ms (`LOAD_CPU_TIME_MS`), so a lowered `request-cpu` (from 50 ms) did not bound a load, nor the top level each request's isolate runs.

| File | Change |
|---|---|
| `src/execution_context.rs` (`ExecutionContext::new`, `LOAD_CPU_TIME_MS` removed) | The top level's `CpuEnforcer` takes `limits.max_cpu_time_ms` as it is (0 is still no limit). |

At the default `request-cpu` (2,000 ms) nothing changes; the floor mattered only below 400 ms, which no installation could set before. Held by `blackbox/tests/limits_change.rs` (`a_load_at_a_deploy_runs_under_the_limits_as_set`).

### Patch 58: a heap filled in small pieces ends the request, not its engine process

CONTRACT.md, "Limits per request": a heap filled in small pieces ends that request alone at `memory`, and the next request is served as before. A heap filled with arrays of 64 KB ended the whole engine process (`FatalProcessOutOfMemory`, `CALL_AND_RETRY_LAST`, after two last-resort collections), and the next request to the Application was `503` while the process was started again. The program did the same before #47 (measured with the binary of `cca94f9`).

| File | Change |
|---|---|
| `src/security/heap_limit.rs` (`TERMINATION_HEADROOM`, `LATER_HEADROOM`, `MOST_HEADROOM`, `near_heap_limit_callback`) | The first raise the near-heap-limit callback hands back after asking for termination is to the initial limit and 16 MB, not the current one and 2 MB: on the last-resort path V8 retries the allocation once against the raised limit, and 2 MB was not enough room for it. Each later call adds 2 MB, as every call did before, up to 32 MB past the initial limit; past that the limit is not raised and V8 ends the process. Unbounded raises let code that goes on allocating in a `catch` while it unwinds (`natives_uncatchable`'s `/oom-in-catch`) take the program past the rig's 768 MiB; before this patch that case ended its engine process at the first last-resort collection, and it still does, now at 32 MB past the limit. |

An isolate may now pass its heap limit by up to 32 MB while it unwinds a request that was ended for memory. Held by `blackbox/tests/limits_memory_hostile.rs` (`a_heap_filled_in_small_pieces_is_memory_with_the_default`).

### Patch 59: a long printed line and a body past `response-size` are not copied whole

CONTRACT.md, "Limits per request: One line of the program's log is bounded" (the text is cut before it leaves the Application's engine process: a line of 32 MiB costs the program a record of 64 KiB) and "A response's body is refused before it is copied" (answering a body made whole past `response-size` costs the engine process no memory beyond what the code made). The console handed the host every line whole, copied out of the isolate into a Rust `String`; `read_answer` copied a body made whole (up to the request's buffer bound, `request-memory`) before the engine found it past `response-size`.

| File | Change |
|---|---|
| `src/runtime/bindings/console.rs` | *Replaced by patch 63.* This patch had each console method hand `__console_log` at most 65,537 UTF-16 units of its line (`__bounded`, a `slice` in the console's JavaScript). That bounded `console` only: the code's own call of the native, past the glue, still handed it a line of any length (up to `serde_v8`'s 64 MiB), copied whole out of the isolate. Patch 63 reads the line to its bound in the native itself, and `__bounded` is gone. The host (`crates/engine/src/host.rs`, `handle_log`) still cuts the line at 65,536 bytes at a character's boundary (`vibe_protocol::boundary::cut_line`, `PRINTED_BYTES`) and says it was cut. |
| `src/runtime/stream_manager.rs` (`answer_body_bound`, `set_answer_body_bound`, `answer_body_past`, `note_answer_body_past`) | The request's bound on a body made whole, set by the host (none until then), and one flag a request, set when a body passed it. |
| `src/execution_helpers.rs` (`read_answer`) | A buffered body longer than the bound marks the request's `StreamManager` and refuses the answer before the copy (`vec![0u8; len]`, `copy_contents`); a streamed body is as it was. |

The engine (`crates/engine/src/local.rs`) sets the bound to the request's `response-size` and, when the answer failed with the mark set, ends the request with `EngineEnd::Limit(EndLimit::ResponseSize)` as it did for a body it found too large after the copy. The engine's bound is `boundary::PRINTED_BYTES` (the console's own number, 65,537 units, went with patch 63). Held by `blackbox/tests/limits_log_line.rs` (a line of 32 MiB, a hundred times) and `blackbox/tests/limits_body_copy_hostile.rs`.

### Patch 60: what waits for the host is bounded, and a request's timers are one table

CONTRACT.md, "Limits per request: What the engine process holds for a request beside its memory is bounded": "A request has at most 10,000 timers pending at once"; "A timer cleared is given back where it is cleared"; "Clearing what is no timer ... does nothing and keeps nothing"; "Whatever the code asks of the host in one turn, what waits for the host is bounded: every queue between the code and the host has a number, and the call that would pass it throws a `RangeError`". Before, every `setTimeout`, `setInterval` and `clearTimeout` was a message on the scheduler's unbounded channel, which nothing drains while the code runs without yielding: a million timers set, or set and cleared, or a million clears of ids that are no timers, in one turn, were a million messages, then a million sleeping timers (a cleared one stayed until its time came) and a set of cancelled ids that grew with every clear of any id. Measured by the stage's red run: the engine process from 47 to 436 MiB for a million set and cleared through the glue, and it stayed there.

| File | Change |
|---|---|
| `src/runtime/timer_table.rs` (new: `TimerTable`, `MAX_TIMERS`, `FULL_MESSAGE`) | The request's timers, one table: a map of the pending timers by id and their order by time (then by the order they were set). `set` refuses a new id when 10,000 are pending and changes nothing; an id that is pending is replaced (its old entry and time go), so an id names one timer. `clear` takes the timer out where it is called; an id that is not pending finds nothing. A timer leaves the table when it is cleared, or (a timeout) when the dispatch runs its callback, before the callback: the callback and what it resolves find its place free. `take_due` takes each due timer out of the order, marks it `queued` and sends one message for it with its generation: a queued timer is not in the order, so the order holds only timers waiting for their time. `run` answers whether a message still names the timer (same generation, queued); a timeout leaves the table there, and an interval goes back into the order at the later of its next tick (a period after the tick it was due at, so its cadence does not drift) and now, waking the scheduler when that is the earliest. An interval of 0 is then one message, one callback and one round of the scheduler each time it fires, about once a millisecond (the timer's resolution); never cleared, it ends with the request's `request-time` (its callbacks use little CPU). A timer cleared, or set again under its id, while its message waits gives its place back where it is cleared; its message stays on the channel, stale, until the dispatch reaches it and runs nothing. The table counts the messages it sent that the dispatch has not reached (`out`, stale ones included) and sends none while 10,000 are out (`MAX_MESSAGES`): what is due then stays in the order, and the scheduler, told no time (`next_due` is none), waits for `changed`, which `run` wakes when the count goes below the bound. So the timers' messages on the callbacks' channel, stale ones included, are at most 10,000. Without it, each turn could clear its queued timers and set as many again behind messages not yet run, and the stale messages had no bound (a turn for each of 10,000 fresh messages, each adding up to 10,000: tens of millions). A `Notify` (`changed`) wakes the scheduler when a set makes a time earlier than every other; its one stored permit coalesces any number of changes. |
| `src/runtime/bindings/timers.rs` (`set_timer`, `native_schedule_timeout`, `native_schedule_interval`, `native_clear_timer`, `native_schedule_writable`) | A set or a clear changes the table inside the code's call and sends nothing. A set past the bound throws a `RangeError` whose message names 10,000; the two natives that set are no longer `fast` (a fast call cannot throw). A wait for room in a stream (`__nativeScheduleWritable`) is one at a time for each stream: a second while one is under way throws a `RangeError` and sends nothing. |
| `src/runtime/bindings/state.rs` (`TimerState::timers`), `src/request_context.rs` (`RequestContext::timers`), `src/execution_context.rs` (made with the context; given to the natives, the scheduler and the dispatch; reset with the context's callbacks for a reused context) | The table's one home for a context. |
| `src/runtime/scheduler.rs` (`run_event_loop`, `SchedulerMessage`, `CallbackMessage`) | The `FuturesUnordered` of sleeping timers and the set of cancelled ids are gone. The loop sleeps until the table's earliest time (one `Sleep`, reset when the earliest changes) and is woken by the table's `Notify`; when it wakes it sends `ExecuteTimeout(id, generation)` or `ExecuteInterval(id, generation)` for each due timer, in the order of their times. `ScheduleTimeout`, `ScheduleInterval`, `ClearTimer` and `StreamCancel` are no longer messages. A wait for room ends with `ExecuteWritable(id, stream)`. |
| `src/runtime/dispatch.rs` (`ExecuteTimeout`, `ExecuteInterval`, `ExecuteWritable`, `execute_timer`) | A timer's message runs `__executeTimer(id)` only when `TimerTable::run` says it still names the timer: a timer cleared, or set again under its id, after its message was sent is not run by it. A wait's message ends the stream's wait, then runs the callback. |
| `src/runtime/bindings/streams.rs` (`native_stream_cancel`) | The cancel acts on the stream in the code's call (patch 12) and sends no message: the scheduler's `StreamCancel` did the same `cancel_stream` again, which a cancel already done makes nothing of. |
| `src/runtime/bindings/fetch.rs` (`setup_invoke`, `MAX_UNANSWERED_CALLS`) | At most 16,384 calls of the host made and not answered (chosen by the agent; above the 1,024 calls the host holds under way, `calls`, and the 10,000 a request makes in all by default, `request-operations`): past it `__nativeBindingInvoke` throws a `RangeError` and keeps nothing. Each call not answered holds a callback and, unless settled inline, one message for the scheduler; the calls of the platform's own binding and the calls the host answers at once with a refusal (`operations`, `calls`) were bounded by nothing else. |

What waits between the code and the host, and what holds each number (a served context: the natives of WebSockets, Durable Objects, KV, D1, databases and outbound fetch are not in it, patch 33):

| Queue | What feeds it | Its number | What holds the number |
|---|---|---|---|
| The scheduler's channel (`scheduler_tx`, unbounded constructor) | `ScheduleWritable` | one for each stream the request made: 16,384 | `__nativeScheduleWritable` refuses a second wait for a stream while one is under way (this patch); a request makes at most 16,384 streams of its own (patch 8) |
| | `StreamRead` | one per stream, 64 total including cancelled streams | `__nativeStreamRead` checks the callback count and the stream before enqueueing (patch 61) |
| | `BindingInvoke` | 16,384 | `MAX_UNANSWERED_CALLS` (this patch) |
| | `BeginRequest`, `Shutdown`, `WebSocketClose` | one each a request | sent by the host, not by the code |
| | a timer set or cleared, a stream cancelled | none | no message (this patch) |
| The callbacks' channel (`callback_tx`, unbounded constructor) and `pending_callbacks` (the `Vec` a round of the event loop drains it into) | `ExecuteTimeout`, `ExecuteInterval` | 10,000 | at most 10,000 sent and not yet reached by the dispatch, the stale messages of timers cleared or set again included (`TimerTable`, `MAX_MESSAGES`) |
| | `ExecuteWritable` | 16,384 | one for each wait (above) |
| | `StreamChunk` | one per pending read, at most 64 | patch 61 |
| | `InvokeResult` | 16,384 | one for each call not answered (above) |
| The request's timers | `setTimeout`, `setInterval`, the natives | 10,000 | `TimerTable::set` (`MAX_TIMERS`) |
| The read callbacks (`stream_callbacks`) and the tasks of reads | `__nativeStreamRead` | at most 64 | patch 61 |
| The call callbacks (`fetch_callbacks`, `fetch_error_callbacks`) | `__nativeBindingInvoke` | 16,384 | `MAX_UNANSWERED_CALLS` |
| A stream's channel | `__responseStreamWrite`, `End`, `Error`, and the host's pumps | 16 chunks of at most 64 KiB and one terminal chunk (an error at most 16,384 bytes) | the high water mark (patch 7), a stream ends once and its error's text is read to its bound (patch 62) |

The two channels keep their unbounded constructors: each kind of message on them has its own bound above, decided where the code's call is made, so a bounded channel would add a second number and a full channel no case. The glue's own waits: `prelude.js`'s and `stream_body.js`'s waits for room are `__nativeScheduleWritable`, not timers, and do not count among the 10,000 (each stream has one writer, which waits, then writes: honest code never has two on one stream); `AbortSignal.timeout` and every `setTimeout` of the glue are timers of the request and count, as they are timers the code asked for. A timer id is the code's to choose (`__nextTimerId` is writable, and the natives take any id): it reaches only the request's own table, where it replaces the timer of that id, the glue's included; it reaches no wait for room and no other request.

Held by `blackbox/tests/limits_timers_hostile.rs`, `limits_timers_memory_hostile.rs`, `limits_calls_waiting_hostile.rs`, `limits_beside_hostile.rs`, and the existing tests of timers and streams (`natives_*`, `body_*`, `storage_stream_*`).

The JavaScript timer wrappers register callbacks only after the native
accepts the timer. Binding invocation checks the callback count again after
JSON serialization: a getter or `toJSON` can make another call while the
outer call is preparing its arguments.

### Patch 61: a read of a stream is refused where it is asked

CONTRACT.md, "Limits per request: What the engine process holds ...": "A read of a stream that is not one of the request's open streams, or of one that has a read under way, is refused where it is asked and the host keeps nothing for it". Before, `__nativeStreamRead` kept the callback, sent a message and the scheduler spawned a task for every read, of any id, the stream there or not; reads of a stream being read waited in turn behind the first.

| File | Change |
|---|---|
| `src/runtime/stream_manager.rs` (`guest_reads`, `begin_guest_read`, `end_guest_read`, `clear`) | The streams with a read of the code's under way. `begin_guest_read` decides synchronously: refused while a read of the stream is under way, and for a stream that is not open as `read_chunk` reads it (its receiver in the manager and not taken by the response, or a call's claim on it, which the read waits for). |
| `src/runtime/bindings/streams.rs` (`native_stream_read`) | A missing stream or overlapping read raises `TypeError`. Cancellation can free an open stream before its read callback runs. `MAX_PENDING_READS` therefore also limits pending callbacks to 64 (chosen by the agent, at most 4 MiB of chunks); excess reads raise `RangeError`. No refusal keeps a callback, message or task. |
| `src/runtime/dispatch.rs` (`StreamChunk`) | The read is ended before its callback runs, so the callback may ask the next. |

A stream its producer ended keeps its receiver in the manager with the end in it, so the glue's read of a stream that has just ended gets that end, as before; only a stream the code cancelled (or the response took, or the request ended) is not open, and the glue does not read those. A read that the glue's `ReadableStream` asks of one of them now rejects its pull where before its callback was given an error: the stream errors either way. Held by `blackbox/tests/limits_streams_hostile.rs` and the existing body and Storage stream tests.

### Patch 62: a stream ends once

CONTRACT.md, "Limits per request: ...": "A stream ends once. After its end or its error, a further chunk, end or error given to it is refused ... and kept nowhere. The text of a stream's error is read to at most 16,384 bytes". `try_write_chunk` skipped the room check for a terminal chunk, so each `__responseStreamError` of a stream no one read queued one more message, its text copied whole (up to `serde_v8`'s 64 MiB): sixteen streams given an error of 32 MiB seventeen times took the engine process to its 2 GiB.

| File | Change |
|---|---|
| `src/runtime/stream_manager.rs` (`ended`, `has_ended`, `try_write_chunk`, `close_stream_contents`, `clear`) | A terminal chunk taken marks the stream ended; every later chunk, end or error is refused there and queued nowhere. The mark goes with the stream. |
| `src/runtime/bindings/streams.rs` (`response_stream_write`, `response_stream_end`, `response_stream_error`, `STREAM_ERROR_BYTES`) | A chunk after the end is not taken (`false`) and not copied; an end or an error after it answers `false` (they answered nothing before; the glue reads neither answer). The error's text is read only when it is taken, with patch 63's reader, to 16,384 bytes cut at a character's boundary. |

Held by `blackbox/tests/limits_streams_hostile.rs` and `limits_streams_memory_hostile.rs`. The closed check also reports a terminal chunk, so a writer stops retrying when the stream has ended.

### Patch 63: a text of the code's is read out of the engine to its bound, by one reader

CONTRACT.md, "Limits per request: ...": "A text is read out of the engine to its bound, never whole to be cut afterwards"; "A name the host reads ... is at most 1 KiB". Each place that turned a text of the code's into a Rust `String` copied it whole and cut it afterwards, or not at all: the console's native (a line of 32 MiB through the native itself, past `console`), an exception's message or stack (at load, at compile, in a microtask, in the reset function, in `worker.rs`, a callback's and an answer's exception), a stream's error, a binding's name and command (to `serde_v8`'s 64 MiB).

| File | Change |
|---|---|
| `src/v8_helpers.rs` (`read_to`, `read_value_to`, `read_tail`, `BoundedText`, `PRINTED_TEXT_BYTES`, `ERROR_TEXT_BYTES`, `FRAMES_PAST_BOUND`, `name_arg`) | The one reader: V8's `String::Write` (`write_v2`) of the text's first `bound + 2` UTF-16 units (each unit is at least a byte of UTF-8), encoded to UTF-8 here, lone surrogates as U+FFFD, so no more than the bound and the next character is ever kept, whatever the text's length. `String::Write` copies the range out of a string kept as a rope (a concatenation) from its parts as they are (`WriteToFlat`), where `WriteUtf8V2` flattens the whole string first (`i::String::WriteUtf8` calls `Flatten`): a rope of 512 MiB made of a few cells of the heap would have been copied whole into the request's heap to read 16 KiB of it. It says whether the text was longer (`past`), and keeps that one character more so that a caller that cuts at the bound itself sees that there was more. `BoundedText::within` cuts at the bound. `name_arg` (patch 35) reads with it: a name past 1 KiB is refused having copied 1 KiB and a character. The two bounds are the engine's `boundary::PRINTED_BYTES` and `UNCAUGHT_BYTES`, held equal at compile time in `crates/engine/src/lib.rs`. |
| `src/runtime/bindings/console.rs` (`console_log`) | The line is read with it to 65,536 bytes and a character: `console` and a direct call alike. The console's JavaScript no longer cuts (patch 59's `__bounded` is gone). A line that is not a string is a `TypeError`, as `serde_v8` refused one. |
| `src/execution_context.rs` (`error_text`, `load_error`; `evaluate_script`, `pump_and_checkpoint`, `run_clear_guest_state`), `src/worker.rs` (`evaluate_in_context`), `src/runtime/dispatch.rs` (`call_guest`), `src/execution_helpers.rs` (the answer's exception) | Every exception's text the runtime reads is read with it to 16,384 bytes and a character. A load's error is the one whose place the host needs (blackbox/CONTRACT.md: `line` and `column`, "the first frame of its stack that is in the bundle"): a stack's frames follow its message, so a message past the bound puts them past what was read. `load_error` then puts after the text the mark `FRAMES_PAST_BOUND`, the lines that are frames among the stack's last 16,384 UTF-16 units (`read_tail`, `String::Write` from an offset, which flattens nothing), and a frame of the place V8's message object gives (a line and a column); a text past the bound with no stack gets the mark alone, so the last mark is always the runtime's. |
| `src/runtime/bindings/fetch.rs` (`setup_invoke`) | The binding's name and the command are read with `name_arg`, before the arguments: past 1 KiB, or not a string, the call throws a `TypeError` and nothing more of it is copied. |
| `src/runtime/bindings/streams.rs` (`response_stream_error`) | Patch 62. |

The platform's glue does its half outside the runtime: `crates/engine/src/prelude.js` (`describe`) hands the host an uncaught error's text cut to 16,385 UTF-16 units, at least one byte past the 16,384 of the record, so that an error past the 8 MiB of a call's arguments still reaches the host and has its record, cut and `truncated`; before, such a call was refused for its size and the record said "a thrown value that cannot be shown". `crates/engine/src/load.rs` (`shown`) leaves the last line of a text that long as it was written, since a frame cut short names no place; `read_back` takes the runtime's mark and what follows it off a text past 16,384 bytes, and `thrown` finds the place in those frames, so a load's error of any length says where in the bundle it was thrown as it did when its text was read whole (a bundle throwing an error of 20,000 bytes, at the top level, in a function, made in one function and thrown at another line: the same `line` and `column` and the same `error` from the program before this stage and after). Held by `blackbox/tests/limits_texts_hostile.rs`, `limits_binding_names_hostile.rs`, `limits_log_line.rs` and `logs_api.rs`.

### Patch 64: freed memory is given back to the system

CONTRACT.md, "Limits per request: ...": "The engine process gives back what its requests freed ... within 10 seconds". glibc's `malloc` gives each thread that allocates an arena of its own and gives freed memory back only from the top of an arena's heap. An engine process's eight engine threads each kept what their largest request had freed: about 80 MiB a thread after a request of 16,000 host calls, 669 MiB after eight such requests and 678 after fourteen (measured; the same in the program from before stage D), held against the engine process's 2 GiB for as long as it lived. `malloc_trim(0)` gave it back (the process from 438 to 39 MiB in a run that called it after each request).

| File | Change |
|---|---|
| `src/memory.rs` (new: `give_back_freed_memory`, `GaveBack`), `src/lib.rs` (`pub mod memory`) | glibc's `malloc_trim(0)`, the one `unsafe` call, behind a safe function that says what it did (`Some`, `Nothing`); on anything that is not Linux with glibc it does nothing and says `NotSupported`. It blocks while it walks the arenas and takes each arena's lock in turn: a thread that allocates in the arena being walked waits for it. |

`GiveBack` in `crates/engine/src/local.rs` owns one task. A `Notify` coalesces
request completions from all engine threads. The task resets its five-second
interval (`GIVE_BACK_EVERY`, chosen by the agent) at each dispatch. Its
`JoinSet` owns a single blocking allocator call. If that call is still
running when another trim is due, the task retries at the next tick.
`blackbox/tests/limits_calls_waiting_hostile.rs` checks resident memory after
repeated bursts of calls.

### Patch 65: a CPU limit whose guard cannot be set up refuses before code runs

CONTRACT.md, "Initial CPU guard setup failures (chosen by the agent)": a
configured nonzero CPU limit requires the runtime to establish its CPU guard
before evaluating Application code, and an unreadable initial thread CPU clock
(on any platform) or a Linux `timer_create` failure refuses the attempt as
`CpuTimeLimit` before any Application code runs. Before, `CpuEnforcer::new`
answered `None` when `get_thread_cpu_time()` returned `None` or Linux
`timer_create` failed, the same as a zero budget, so the request ran with no
CPU limit. An unavailable watchdog on macOS and Windows already started
terminated.

| File | Change |
|---|---|
| `src/security/cpu_enforcer.rs` (`CpuEnforcer::new`, `begin_turn`, `end_turn`, fields `timer` and `target`) | Only `timeout_ms == 0` returns `None`; it still returns before any clock or timer setup, so a zero budget remains disabled and is never turned into `CpuTimeLimit`. With a nonzero budget, the initial thread CPU clock is read first: if it cannot be read, the enforcer starts terminated, creates no timer or watchdog target, and logs the failure. Linux also sets it terminated when `timer_create` fails (logging there). On macOS and Windows, watchdog target creation may set it terminated when the watchdog is unavailable. When setup succeeds, normal CPU accounting is unchanged, including end-of-turn accounting on other Unix platforms. Consumers handle a terminated guard before evaluating Application code: Version load and ordinary request refuse as `TerminationReason::CpuTimeLimit`; `run_clear_guest_state` returns its reset CPU-limit text, and `drain_waituntil` observes termination through its event loop. Mid-turn sampling and read failures are out of scope and unchanged. |

Held by `blackbox/tests/cpu_guard_setup.rs`, which exercises Linux
`timer_create` failure by starting the child with no pending-signal allowance
(`RLIMIT_SIGPENDING=0`); initial CPU clock-read failure is not exercised by
that test.
