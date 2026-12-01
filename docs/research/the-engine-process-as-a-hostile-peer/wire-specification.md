# The wire between the program and an engine process, and the process's life

Ticket #100 ("Each Application's code runs in a process of its own"), stage 2. Specification for (1) a test agent who writes the scripted-peer tests of the program's side without reading the implementation and (2) the implementer who rewrites the draft (`git diff c242011..da6184a` in `the worktree`).

**Marks.** `[code F:L]` read from the code at HEAD `da6184a` (paths below are relative to `crates/vibe/src/` unless they begin with `vendor/`, `blackbox/` or `docs/`). `[h2 F:L]` read in `~/.cargo/registry/src/*/h2-0.4.21/src/`. `[tokio F:L]` read in `tokio-1.54.1/src/`; `[std F:L]` in the 1.99.1 toolchain's `library/std/src/`. `[reasoned]` follows from what was read. `[assumed]` not read and not measured. `[measure]` must be measured before the ADR is accepted (section 11). Every number not from code is "chosen by the agent" unless a D-decision of the brief fixes it.

**Words.** *Program*: `vibe serve`, `vibe dev`, `vibe request`. *Engine*: the engine process, assumed hostile from its first byte. *R*: the requests channel (child's standard input; the program is the HTTP/2 client). *O*: the operations channel (child's standard output; the program is the HTTP/2 server). *Run*: one request's exchange on R. *E*: a request's end, the program's own clock (T3). *Fault*: the process is ended by the program and recorded `reason: fault`.

## 0. What of the draft stays, and what is replaced

| Draft | Verdict |
|---|---|
| Two inherited socket pairs, `env_clear`, `--vibe-engine`, h2 on both [code engine/process.rs:1075-1098] | Stays. Adds `process_group(0)`, `current_dir("/")`, `kill_on_drop(true)`, `tokio::process` (section 7). |
| Child's `StandardChannel` over fd 0/1 with `async-io`, current-thread runtime with `enable_time` only [code child.rs:63-166, 48-52] | Stays (D10). It keeps the child free of tokio's I/O driver, whose signal part dups a socket per runtime [tokio runtime/signal/mod.rs:67, runtime/driver.rs:163-170] that the test `the_engine_process_holds_no_open_file_but_its_standard_channels` would see [code blackbox/tests/process_engine.rs:397-406]. |
| Patches 49 and 50 [code vendor/VENDORED.md] | Stay. Patch 51 is added (section 10). |
| `engine/mod.rs` threads at `enable_time` | Stays. |
| One h2 stream per host call on O (`/invoke`), `/hello` on O, `/end`, `/end-puts` as exchanges | Replaced: calls, `End` and `EndPuts` ride the Run (section 1); the first word is on R. |
| `FrameReader`, 4-byte prefix + JSON for everything, bytes as JSON number arrays [code wire.rs:96-202, boundary.rs:42] | Replaced (section 2). |
| `RequestSlot.deliver` with `try_send` [code process.rs:94-110] | Replaced: no message is ever dropped (E1, E11). |
| Supervisor and stderr threads per process, 10 ms `/proc` loop, `stderr_drain.join()` [code process.rs:1106-1124, 1300-1347] | Replaced: tasks with owners and one sampler thread (sections 7, 8). |
| `is_memory_failure(said, signal)` [code process.rs:1058-1065] | Removed (D7). |
| `use crate::runner::Limits` in `engine` [code process.rs:30] | Removed: `ProcessEngine::start` takes `engine::PoolLimits` (finding 7). |
| `ServeSignals` (main.rs) and `project_tools::Signals` polling flags every 10 ms | Replaced by one home, module `signals`, on `tokio::signal::unix` (section 10). |

The review's findings used below were checked in the code: 1 (`host.rs:69,73-89,133-139`), 2 (`wire.rs:17,132`; `process.rs:1002`), 3 (`process.rs:744-765`), 4 (`process.rs:1332` before `1340`), 5 (`process.rs:1313-1318`), 7 (`process.rs:30`), 8, 9 (`process.rs:1001`), 11 (`process.rs:233-245,737-742`), 12 (`process.rs:808-868`), 13, 14 (`process.rs:623-631`), 15 (`process.rs:1204-1212`), 18, 23 (`process.rs:1093-1098`, no `current_dir`). All `[code]`.

## 1. Exchanges

All paths are `POST http://vibe<path>`; no header but HTTP/2's pseudo-headers is sent or read, except where a status is named. A *message* and a *piece* are frames (section 2). "Ends" with no qualifier means `END_STREAM` on that half. Any frame, path, status or order not listed here is a broken rule: the process is ended as a fault with the `LinkEnd` named (section 9), except where "benign" is written.

### 1.1 Channel R (the program asks; the program is the h2 client)

**R1 `/hello`: the first word.** Opened by the program immediately after both handshakes.
1. Program → `Hello { protocol: 2, config: EngineConfig }`, ends.
2. Engine → `:status 200`, then `Ready { protocol: 2 }`, ends.
- The engine starts its engine threads from `config` before it sends `Ready` (the draft's child did this after its own `/hello` on O [code child.rs:196-206]).
- Anything else, or nothing within `FIRST_WORD_WAIT` of the spawn (section 5), fails the start (`StartFailure`, section 7). `Ready.protocol` other than 2: `StartFailure::Protocol`.
- `config` is the program's; the engine returns nothing of it that the program reads (T18).

**R2 `/version`: a Version's code.** Opened by the program, at most one at a time per `VersionKey` per process (shared by every request that needs it).
1. Program → `LoadVersion { key, length }`, then `length` bytes of the code's UTF-8 as pieces, ends.
2. Engine → `:status 200`, then `VersionLoaded` or `VersionFull`, ends.
- `VersionFull` is a refusal, not a fault: the engine's table of 64 Versions stayed full for `VERSION_ROOM_WAIT` (engine side, 2 s; today it waits up to 30 s [code engine/mod.rs:175,410-438], which D4 cannot allow). The program answers the requests waiting on it `503` with the fixed `retry-after` (`SubmitError::Busy`).
- No reply within `VERSION_WAIT`: fault `LinkEnd::VersionWait`. Another reply or status: `LinkEnd::VersionReply`.
- Cancel: none by either side; the exchange belongs to the process, not to a request (a request that reaches its E stops waiting for it; the exchange goes on).

**R3 `/run`: one request.** Opened by the program for each request; the program's half stays open until the run ends.
1. Program → `Run { head: RequestHead, body: RunBody }`; for `RunBody::Inline { length }`, then `length` bytes as pieces. The program's half stays open.
2. Engine → `:status`: `200` accepted, `409` the Version is not loaded (ends), `503` busy (ends). Within `ACCEPT_WAIT` of the `Run` message being sent, else fault `LinkEnd::AcceptWait`; any other status: `LinkEnd::AcceptStatus`. The engine's `retry-after`, if any, is not read (T14).
3. After `200`, both halves carry messages, in any interleaving:
   - Engine → program: `Given`; `Printed { level, phase, length, cut }` + `length` bytes of UTF-8 as pieces; `Uncaught { length, cut }` + pieces; `Call(CallHead)` + `CallHead.length` bytes of argument JSON as pieces; `EndPuts`; and last `Ended(EndedHead)` (+ for `Whole { length }`, `length` bytes of the answer's body as pieces), then the engine's half ends. Nothing may follow `Ended` (`LinkEnd::AfterEnd`); the half may not end without it (`LinkEnd::EndMissing`).
   - Program → engine: `Handoff { call, index, handoff }`; `Answer { call, length }` + `length` bytes of the answer's JSON as pieces; `End` (the program asks the engine to end the request, at most once). The program ends its half after it has read `Ended`.
4. Cancel. The program resets the stream (`CANCEL`) when it abandons the run (the process is ending, `END_WAIT` passed). The engine resets it only by breaking a rule (`LinkEnd::RunReset`) [the engine has no cause to; reasoned].
- Order within the run is the engine's send order, kept by the stream: `EndPuts` is read, and `Program::end_puts` awaited, before `Ended` is read. This replaces `/end-puts`' acknowledgement [code child.rs:460-483] with the stream's order [reasoned].
- `Answer`s may come in any order; a `Handoff` for a call comes before that call's `Answer` (the Gateway decides handoffs synchronously before it answers [code runner/host.rs:295-332]).

### 1.2 Channel O (the engine asks; the program is the h2 server)

Every exchange begins with one message from the engine, `TakeBody`, `CancelBody` or `CallBody`, within `HEAD_WAIT` of the stream's opening (`LinkEnd::HeadWait`). Its `request` is looked up among the runs in flight in *this* process only (T2).

**O1 `/take-body`: a body the program feeds** (the request's own body, a Storage file's, an outbound answer's).
1. Engine → `TakeBody { request, stream }`, ends.
2. Program → `:status 200`, then pieces as the source gives them, then `BodyEnd` or `BodyFailure { text }`, ends. Unknown `request`: `:status 404`, ends (benign: a run that just ended). A `stream` that is not this request's or was taken: `200`, `BodyFailure { text: "the program stream is unavailable" }`, ends (benign, stage 1's answer [code runner/host.rs:398-404]).
- The program sends a piece only when h2 gives it capacity, and takes the next piece from its source only after the last was handed to h2 (back-pressure to the source).
- Cancel: the engine resets the stream; the program drops the source receiver at once. The program resets it (`CANCEL`) when the request ends.

**O2 `/cancel-body`.** Engine → `CancelBody { request, stream }`, ends; program → `:status 204`, ends, after `Program::cancel_body(stream)` (unknown request: 404, benign).

**O3 `/call-body`: a body the code feeds** (a put's, an outbound request's).
1. The engine opens it only after it read `Handoff { call, index, Taken }` for a body whose `CallBodyHead.carries_chunks` is true.
2. Engine → `CallBody { request, call, index }`, then pieces, then `BodyEnd` or `BodyFailure { text }`, ends.
3. Program → `:status 200` at once, ends after the engine's end has been handed to the consumer; or `RST_STREAM(CANCEL)` when the consumer dropped its receiver or the request ended.
- `(call, index)` must be registered and not yet attached (T8): unregistered `LinkEnd::BodyUnregistered`, a second time `LinkEnd::BodyTwice`. Unknown `request`: 404, benign.
- Each piece is handed to the consumer's channel (`CallBody.chunks`, 17 places as today [code process.rs:1616]) before its capacity is released (D3).

**Per request**, at most `BODY_EXCHANGES_PER_REQUEST` O1 and O3 exchanges are open at once; past it the stream is reset `REFUSED_STREAM` (benign: the engine's stand-in fails, as a refused stream would). Past `O_STREAMS` per process the engine's h2 client waits for a free stream itself [h2 client.rs:372-406, reasoned].

### 1.3 Liveness, both channels

The program sends an HTTP/2 `PING` every `LIVENESS_EVERY` on each channel through `ping_pong()` [h2 client.rs:1437, server.rs:558, share.rs:550] and ends the process as a fault (`LinkEnd::Liveness`) when a pong has not come `LIVENESS_WAIT` after its ping. The engine's h2 answers pings when its connection future is polled, so this finds a channel thread that no longer runs [reasoned]. The engine sends no pings of its own; pings it sends are answered by h2 (one pending pong at a time [h2 proto/ping_pong.rs:17,97-132]).

## 2. Framing

A stream carries frames: `kind: u8`, `length: u32` big-endian, `payload[length]`.

| kind | payload | length |
|---|---|---|
| `0x00` Message | JSON of the direction's message enum (section 3) | 1 to the message bound below |
| `0x01` Piece | raw bytes | 1 to 65,536 |

- **Message bounds**, engine → program: `Ended` at most 147,456 bytes (144 KiB: 100 headers of 65,536 bytes in all, each `"` or `\` doubled by JSON, and the names); every other message at most 4,096. The reader refuses a head whose `length` passes the stream's largest bound before it reads a byte of the payload (`LinkEnd::FrameTooLarge`), and a parsed message whose frame passes its own type's bound (`LinkEnd::FrameTooLarge`). Program → engine: at most 4 MiB (`Run`'s head: a head the ingress takes and 1,000 Groups; D10: the engine trusts the program).
- **A message is assembled** (at most its bound) and parsed with `serde_json::from_slice`; a parse error is `LinkEnd::Malformed`; a message not allowed at that point of its exchange is `LinkEnd::Unexpected`.
- **A piece is never assembled by the reader.** Its bytes are handed on as h2 gives them (DATA frames are at most 16,384 bytes, the `max_frame_size` the program sets [h2 server.rs:384-397, client.rs:1341-1356]); the reader holds only its count of what is left of the piece. Pieces follow a message that announced their total; more bytes than announced (`LinkEnd::PiecesOver`), a message before the total is reached (`LinkEnd::PiecesShort`), a piece where none is announced (`LinkEnd::Unexpected`), a zero-length frame or a piece over 65,536 (`LinkEnd::FrameTooLarge`), an unknown kind (`LinkEnd::FrameKind`), and a stream ending inside a frame (`LinkEnd::FrameCut`) are broken rules.
- **Capacity** (`flow_control().release_capacity`) is released for message bytes when they enter the message buffer, for piece bytes when their consumer has taken them (a body's channel accepted the part; the argument or text buffer took them; a refused call's pieces are released as they are discarded).
- **Bytes never cross as JSON** (D3): code, request and answer bodies, arguments, printed and uncaught texts are pieces. `bytes`' `serde` feature is no longer used by any wire type (it wrote a JSON array of numbers [code Cargo.toml:21, boundary.rs:42]).
- **Ours, not `LengthDelimitedCodec`** (rule 13): `tokio_util::codec::LengthDelimitedCodec` yields only whole frames and reserves the frame's length when it has read the head [tokio-util-0.7.20 src/codec/length_delimited.rs:526-559], while this protocol hands a piece's bytes on as they arrive so that no reader holds a piece. One sentence for the code beside the decoder: "A piece is handed on as its bytes arrive, which `LengthDelimitedCodec` cannot do: it yields whole frames only."
- The decoder is one type in `engine/process/wire.rs` used by both sides; its errors are a `thiserror` enum (`FrameError`) that the program maps to `LinkEnd`.

## 3. Types

All wire types live in `engine/process/wire.rs`, derive `Debug, Serialize, Deserialize` (externally tagged, serde's default), and are built and read only through serde (no `json!`, no `Value` but `Answer`'s pieces, which are `serde_json::to_vec` of the Gateway's `Value` as it is).

```rust
pub(crate) const PROTOCOL: u32 = 2;
pub(crate) struct EngineConfig { pub application: String, pub threads: u32, pub requests_per_thread: u32, pub queue_per_thread: u32 }

/// Program → engine.
pub(crate) enum ToEngine {
    Hello { protocol: u32, config: EngineConfig },
    LoadVersion { key: VersionKey, length: u64 },
    Run { head: RequestHead, body: RunBody },
    Answer { call: u32, length: u64 },
    Handoff { call: u32, index: u8, handoff: BodyHandoff },
    End,
    BodyEnd,
    BodyFailure { text: String },          // at most 1,024 bytes, cut by the sender
}
pub(crate) enum RunBody { None, Inline { length: u64 }, Stream { stream: u64 } }

/// Engine → program.
pub(crate) enum FromEngine {
    Ready { protocol: u32 },
    VersionLoaded,
    VersionFull,
    Given,
    Printed { level: PrintLevel, phase: PrintPhase, length: u32, cut: bool },
    Uncaught { length: u32, cut: bool },
    Call(CallHead),
    EndPuts,
    Ended(EndedHead),
    TakeBody { request: String, stream: u64 },
    CancelBody { request: String, stream: u64 },
    CallBody { request: String, call: u32, index: u8 },
    BodyEnd,
    BodyFailure { text: String },
}
pub(crate) struct CallHead {
    pub call: u32,                 // unique among the run's pending calls (T7)
    pub binding: String,
    pub operation: String,
    pub decision: CallDecision,    // the engine's word: Missing | Refused | WouldRefuse(String) | Size(u64)
    pub length: u64,               // bytes of argument JSON that follow as pieces
    pub active: bool,
    pub remaining_ms: u64,
    pub bodies: Vec<CallBodyHead>, // at most 2 (T8)
}
pub(crate) struct CallBodyHead {
    pub local_stream: u64, pub program_stream: Option<u64>, pub marker: BodyMarkerKind,
    pub finished: bool, pub carries_chunks: bool, pub handoff: bool,
}
pub(crate) enum EndedHead {
    Answered { status: u16, headers: Vec<(String, String)>, body: AnswerBodyHead },
    Failed,
    Stopped { given: bool },
}
pub(crate) enum AnswerBodyHead { Whole { length: u64 }, Unread { stream: u64 } }
```

The program sends `Run` through a borrowing twin, `#[derive(Serialize)] struct RunRef<'a> { head: &'a RequestHead, body: RunBody }`, serialized under the same variant name, so the head is not cloned (finding 22, `wire.rs:256`).

**`boundary.rs`.**

| Type | Verdict |
|---|---|
| `VersionKey`, `VersionCode`, `EngineLimits`, `RequestHead`, `RequestBody`, `EngineRequest`, `BodyMessage`, `BodyMarkerKind`, `BodyDescription`, `BodyHandoff`, `CallBody`, `PrintPhase`, `EngineAnswerBody`, `EngineAnswer`, `EngineEnd`, `SubmitError`, `SubmitFailure`, the constants | Stay. They no longer cross as JSON whole; drop `Serialize`/`Deserialize` from those that do not (`BodyMessage`, `EngineAnswerBody`, `EngineAnswer`, `EngineEnd`, `EngineMessage`). |
| `EngineMessage::Printed { level: String, .. }` | Changes: `level: PrintLevel` (`Error, Warn, Info, Log, Debug, Trace`, with `fn word(self) -> &'static str`), and `cut: bool`. `Uncaught { reason, cut: bool }`. `record_printed` writes `level.word()` (finding 2's raw `level`, `runner/mod.rs:571`). |
| `CallDecision` | Leaves `boundary` for `wire` (the engine's word only). |
| `BindingCall` | Changes: loses `remaining_ms` and `decision`; `active` is the effective value (T4). Built by the link, not deserialized. |
| `trait Program` | Changes (below). |
| `trait Engine` | Changes: `load_version(&self, code: VersionCode, until: Instant) -> EngineFuture<Result<(), LoadError>>`; `run(&self, request, program, ends: Instant) -> EngineFuture<Result<EngineEventReceiver, SubmitFailure>>`; `end`, `stop` stay. Implemented by `ProcessEngine` only. |
| `send_engine_event` | Moves to `engine` (used only there). |

```rust
// boundary.rs, the program's side as the link sees it (implemented by runner::host::RequestProgram).
pub struct CallCharge<'a> { pub binding: &'a str, pub operation: &'a str, pub decision: Charge, pub active: bool }
pub enum Charge { Size(u64), Refused, WouldRefuse(Refusal), Missing }   // Size: max(size, length) (T5)
pub enum Refusal { Calls, Arguments }                                   // the two words; any other word is Arguments
pub enum CallTake { Taken(CallPlace), Answered(serde_json::Value) }     // Answered: its host-call record is written
pub struct CallPlace(Box<dyn std::any::Any + Send + Sync>);             // dropping it gives back what it holds
pub trait Program: Send + Sync {
    fn take_call(&self, charge: &CallCharge<'_>) -> CallTake;           // before one byte of arguments is read
    fn invoke<'a>(&'a self, call: BindingCall, bodies: Vec<CallBody>, place: CallPlace) -> ProgramFuture<'a, Value>;
    fn take_body(&self, stream: u64) -> ProgramFuture<'_, BodyReceiver>;
    fn cancel_body(&self, stream: u64);
    fn end_puts(&self) -> ProgramFuture<'_, ()>;
    fn tighten_end(&self, at: tokio::time::Instant);                    // T3: an earlier end only
}
#[derive(Debug, thiserror::Error)] pub enum LoadError { #[error("the engine's Versions are full")] Full,
    #[error("the Application's engine process is restarting")] RetryAfter(u64), #[error("the engine process failed")] Failed }
pub fn unavailable_answer() -> Value  // serde of `{ error: { kind: "unavailable" } }`; one home, `gateway::call_unavailable` calls it
```

- The engine's own side gets an engine-internal trait `engine::Host` with today's `Program` methods (`invoke(call, bodies)`, `take_body(stream, remaining_ms)`, `cancel_body`, `end_puts`); `EngineHostOps` calls it and the child's `ProxyProgram` implements it. `LocalEngine` keeps its run/load as inherent methods. So no method exists on a side that does not use it.
- `RequestProgram::take_call` (runner): for `APPLICATION_BINDING` other than `fetch`, the request's own counts (T5) and then `in_flight.calls.take(held, application, charge)`; the guard rides in the `CallPlace`, which `invoke` unwraps (`downcast`) and moves into a new `Gateway::operate_taken(in_flight, active, operation, args, guard)`; `operate` keeps its signature for every other caller. Other bindings: `Taken` with an empty place.
- `InFlight.ends: OnceLock<Instant>` becomes `InFlight.ends: Deadline` (a `Mutex<Instant>` with `fn tighten(&self, at)` and `fn get(&self)`), set by the runner to E before `Engine::run` (T3).

**Errors** (rule 11): `LinkEnd` (section 9), `FrameError`, `StartFailure`, `SpawnError`, `LoadError`, each `#[derive(Debug, thiserror::Error)]`; every `Result<_, String>` and `Result<_, ()>` of finding 17 is replaced by one of them. `run_hidden() -> Result<(), ChildError>`.

## 4. Bounds

"Process" = what one engine process can make the program hold beyond what the program already counts (arguments: 16 MiB a request, 64 MiB an Application, 256 MiB the program) and beyond what stage 1 already held in one process (an answer body up to `max_body_bytes`, the 17-place body channels, the Gateway's answers). "Program-wide" uses: at most 776 requests in flight in the whole program (`program_slots` = 8 x (64 + 32 + 1) [code runner/mod.rs:162-169]), 64 processes. Sizes of h2's own structures are `[assumed]` (1 KiB a stream) and `[measure]`.

| # | What the engine can make the program hold or do | Bound | At the bound | Worst, one process | Worst, 64 / program-wide |
|---|---|---|---|---|---|
| B1 | Bytes received and not yet consumed, R | connection window 1 MiB (`initial_connection_window_size`); stream window 256 KiB | h2 `FLOW_CONTROL_ERROR`, channel lost: fault `Http2` [h2: reasoned] | 1 MiB | 64 MiB |
| B2 | Same, O | 1 MiB / 256 KiB | same | 1 MiB | 64 MiB |
| B3 | Message being assembled, a Run | 144 KiB (`Ended`), else 4 KiB | `FrameTooLarge` before the payload | runs x 144 KiB | 776 x 144 KiB = 109 MiB |
| B4 | Message being assembled, an O exchange | 4 KiB | same | 256 x 4 KiB = 1 MiB | 64 MiB |
| B5 | Printed or uncaught text being assembled | 16,384 bytes, valid UTF-8 | `TextTooLong`, `TextNotUtf8` | runs x 16 KiB | 12 MiB |
| B6 | Events waiting for the runner, a run | 4 queued (+2 places reserved for the terminal `Uncaught` and `Ended`) | the reader waits (back-pressure), nothing dropped | runs x 4 x 16 KiB | 48 MiB |
| B7 | Arguments of an accepted call | `length` ≤ the charge already taken; `length` ≤ 8,650,816 (8 MiB + 8 MiB/32 + 64) | `ArgumentsTooLong` | counted | counted |
| B8 | Arguments of a refused call | none held | pieces discarded as they arrive | 16 KiB (one DATA frame) | — |
| B9 | Pending calls of a run, counted | 1,024 and 16 MiB, the program's count | answered `limit` `calls` / `arguments` (T5) | counted | counted |
| B10 | Pending calls of a run, all | 2,048 | the reader stops reading the run (back-pressure) | 2,048 small entries a run | — |
| B11 | Answers waiting to be written, a run | 16 serialized answers (bounded channel to the run's writer) | Gateway tasks wait to hand theirs over | 16 x the answer's size (as stage 1 held the `Value`) | as stage 1 |
| B12 | Runs open in one process | `threads x (requests_per_thread + queue_per_thread)` from `EngineConfig` (768 at 8 threads) | not opened: `SubmitError::Busy` | 768 h2 streams | 776 program-wide |
| B13 | O streams open at once | `max_concurrent_streams(256)` | the engine's client waits [h2 reasoned] | 256 x (1 KiB + handler task) `[measure]` | 64 x ~1 MiB |
| B14 | O body exchanges of one request | 32 | `RST_STREAM(REFUSED_STREAM)`, benign | — | — |
| B15 | Program bytes queued in h2 for an engine that does not read | `max_send_buffer_size(16 KiB)` a stream, and our sends wait for capacity | the writer waits within its deadline (section 5) | (768 + 256) x 16 KiB = 16 MiB | 776 x 16 KiB + 64 x 4 MiB = 268 MiB |
| B16 | Answer body `Whole` | `length` ≤ `head.limits.max_body_bytes`; buffer grows as bytes arrive, never reserved from `length` | `AnswerTooLong` | as stage 1 | as stage 1 |
| B17 | Answer headers | 100 pairs, 65,536 bytes of names and values (vendor patch 27's numbers) | `AnswerHeaders` | in B3 | in B3 |
| B18 | Call bodies per call | 2; index < `bodies.len()` | `BodyIndex` | — | — |
| B19 | Standard error kept | last 4,096 bytes (ring), read by a task, never waited for at the end | older bytes dropped | 4 KiB | 256 KiB |
| B20 | h2 header block | `max_header_list_size(4,096)`; CONTINUATION frames counted [h2 codec/framed_read.rs:341-350, 378-379] | h2 connection error: fault `Http2` | 4 KiB | 256 KiB |
| B21 | HPACK table | `header_table_size(4,096)` (h2's default, set explicitly) | — | 4 KiB | 256 KiB |
| B22 | Pings | one pending pong; h2 stops reading until it is written [h2 proto/ping_pong.rs:97-132] | back-pressure | — | — |
| B23 | SETTINGS | one remote SETTINGS held until acknowledged [h2 proto/settings.rs:13]; reading then waits [reasoned] | back-pressure | — | — |
| B24 | Streams reset by the engine before they are accepted | `max_pending_accept_reset_streams(20)` (h2's default) | `GOAWAY(ENHANCE_YOUR_CALM)`, fault `Http2` [h2 server.rs:950-975 doc] | — | — |
| B25 | Resets the program has to make for the engine's errors | `max_local_error_reset_streams(Some(64))` (h2's default is 1,024 [h2 proto/mod.rs:35]) | same | — | — |
| B26 | Reset streams remembered | `max_concurrent_reset_streams(256)`, `reset_stream_duration(5 s)` (default `max(2 x streams, 50)` [h2 proto/connection.rs:150-157]) | oldest forgotten | 256 entries | — |
| B27 | Empty or tiny DATA frames | `data_frame_budget` left at h2's `Auto` (half the target window, at least 25,600) [h2 server.rs:1055-1073 doc] | `GOAWAY(ENHANCE_YOUR_CALM)`, fault `Http2` | — | — |
| B28 | Streams the engine opens on R | `max_concurrent_streams(0)` and `enable_push(false)` on the program's client | a `PUSH_PROMISE` is an h2 connection error: fault `Http2` [reasoned] | 0 | 0 |
| B29 | Stream ids on R | 2^31 / 2 runs and loads in a process's life | h2 refuses a new stream: fault `Http2`, the next request starts another process | — | — |
| B30 | Memory of the process | 2 GiB resident + swap, sampled (section 8); `RLIMIT_DATA` 2 GiB + 192 MiB set by the engine on itself | ended: `memory` | — | — |

**HTTP/2 settings, the whole list** (program side, both channels unless said; each set explicitly in one function `engine::process::link::h2_settings`):

| Setting | Value | Applies | h2 default |
|---|---|---|---|
| `initial_window_size` | 262,144 | after the engine acknowledges our SETTINGS; until then 65,535, which only slows the engine [h2 proto/streams/recv.rs:105,578-589] | 65,535 [h2 frame/settings.rs:44] |
| `initial_connection_window_size` | 1,048,576 | at once (a WINDOW_UPDATE) [assumed] | 65,535 |
| `max_frame_size` | 16,384 | at once [h2 server.rs:390-392, client.rs:1350-1352] | 16,384 |
| `max_header_list_size` | 4,096 | at once [h2 server.rs:395-397, client.rs:1354-1356] | 16 MiB [h2 codec/framed_read.rs:22] |
| `header_table_size` | 4,096 | after ACK | 4,096 |
| `max_concurrent_streams` | R: 0; O: 256 | at once [h2 proto/connection.rs:135-139] | unlimited |
| `max_send_buffer_size` | 16,384 | at once | 409,600 [h2 proto/mod.rs:47] |
| `max_concurrent_reset_streams` | 256 | at once | computed |
| `reset_stream_duration` | 5 s | at once | 5 s |
| `max_pending_accept_reset_streams` (O) | 20 | at once | 20 |
| `max_local_error_reset_streams` | `Some(64)` | at once | `Some(1024)` |
| `enable_push` (R) | false | at once | true |
| `data_frame_budget` | not set (`Auto`) | — | `Auto` |

The child sets the same values on its side (D10: for its own sake, not as a bound the program relies on).

## 5. Timeouts

Every wait on the engine. "Fault" ends the process (`reason: fault`, the `LinkEnd` in the record's `rule`); "request" ends that request only.

| # | Wait | Length | From | What ends when it runs out |
|---|---|---|---|---|
| W1 | First word (`Ready`) | `FIRST_WORD_WAIT` 5 s | the spawn | the start: `StartFailure::FirstWord`, an early fall |
| W2 | Version reply | `VERSION_WAIT` 10 s | `LoadVersion` sent (covers the code's 16 MiB at most [code tool/deploy.rs:121]) | fault `VersionWait` |
| W3 | Writing the code's pieces | inside W2 | same | fault `VersionWait` |
| W4 | Run accepted (`:status`) | `ACCEPT_WAIT` 5 s | `Run` sent (covers inline pieces) | fault `AcceptWait` |
| W5 | The request's end E | `handed + deadline + 1 s` (`deadline` 30 s by default [code runner/mod.rs:141]) | the runner hands the request to `Engine::run` | the request: the program sends `End`; the runner answers as stage 1's backstop did (fixed `500`, `engine.end`) [code runner/mod.rs:432-458] |
| W6 | `Ended` after `End` | `END_WAIT` = `deadline + 5 s` | `End` sent | fault `EndWait` |
| W7 | Waits of a request before acceptance (start, Version, accept) | the earlier of their own wait and E | the request's hand-over | at E: the request (fixed `500`); the start, load or accept goes on with its own wait |
| W8 | Writing an `Answer`, `Handoff` or `End`; a piece to O1 | E + `END_WAIT` | the write | the run is reset; fault `EndWait` if `Ended` has not come |
| W9 | Arguments' pieces of a call | E | the call's head | the request (its run ends at E); never a fault on its own |
| W10 | Pieces of an O3 body | E | — | the exchange is reset at the request's end |
| W11 | Head of an O exchange | `HEAD_WAIT` 5 s | the stream's acceptance | fault `HeadWait` |
| W12 | Pong | `LIVENESS_WAIT` 10 s (a ping every `LIVENESS_EVERY` 2 s) | the ping | fault `Liveness` |
| W13 | Exit after `SIGKILL` of the group | `EXIT_WAIT` 5 s | the kill | the record is written without `code`/`signal` (section 7); the reap goes on in the owner |
| W14 | Standard error's last words | `STDERR_LAST` 100 ms | the exit | the reader task is aborted (a grandchild may hold the pipe) |
| W15 | A request waiting for a process that is ending | the earlier of `EXIT_WAIT` and E | it found the process ending | at E the request; after the exit it starts another (D9) |
| W16 | The room's victim | `EXIT_WAIT` | the victim's kill | the start goes on as W13 says |
| W17 | The program's stop | the caller's limit (5 s in `vibe serve` [code main.rs:58-59]); one deadline for every step | `stop` called | returns `false`; the records are written at the deadline |
| W18 | The restart wait | 250 ms doubling to 30 s; forgotten after 60 s lived | the early fall | requests in it: `503` + `retry-after` at once |
| W19 | Idle | 120 s with no lease | the last lease released | the process: `idle` |
| W20 | Engine side: Version room | `VERSION_ROOM_WAIT` 2 s | `LoadVersion` read | the engine answers `VersionFull` |
| W21 | Engine side: channels lost | `REQUEST_END_WAIT` 5 s for its threads [code child.rs:40,216] | either connection's end | the engine exits |

No wait is on top of a request's limit (D4): W1 to W4 and W15, W16 are inside E (W7). A request at E ends that request only; only W2, W4, W6, W8 (when `Ended` is missing), W11 and W12 end a process.

## 6. What the program decides itself

- **T1. A call, a printed line, an uncaught error, `EndPuts` and the answer belong to the run they came on.** No message on a run names a request; the engine cannot make one request's call another's. (Draft: `call.request` chose the slot [code process.rs:1507].)
- **T2. An O exchange's `request` chooses only among this process's runs in flight.** Unknown or ended: `404`, benign. The program never looks it up anywhere else.
- **T3. A request's end E is the program's** (W5). The engine is sent `deadline_ms` = E − 1 s − now (at least 0) in the `Run` head, so an honest engine's own limit fires first. A call's `remaining_ms` is passed to `Program::tighten_end(now + remaining_ms)` (with `checked_add`; overflow is no tightening), which can only make E earlier. Deadline-bound Gateway work uses `InFlight.ends.get()`. (Draft: the first claim won, 10 years allowed, finding 1.)
- **T4. `active` = the engine's `active` and the run is open** (`Ended` not yet read). The engine's `false` is kept (it answers `no-request`, as an honest engine's top-level call is answered). Because calls ride the run, there is no call of a run that ended.
- **T5. A counted call** (`APPLICATION_BINDING`, not `fetch`, `decision: Size(s)`) is charged `max(s, length)`. Before one argument byte is read: the run's count (1,024 pending, 16 MiB pending, the program's own count), then the Application's 64 MiB and the program's 256 MiB (`in_flight.calls.take`). A refusal is answered as an honest engine's would have been: `{ error: { kind: "limit", limit: "calls" | "arguments" } }` with its `host-call` record `refused` `limit`; the share and the program's bound answer `unavailable` as today [code gateway/mod.rs:1151-1163]. The refused call's pieces are discarded. Its place is given back at its answer, or at the run's end.
- **T6. A decision other than `Size`** must have `length` 0 (`LinkEnd::ArgumentsWithoutSize`); it is answered as stage 1 did (`Refused` and `Missing`: `limit` `arguments`; `WouldRefuse(w)`: `calls` when `w == "calls"`, else `arguments` [code runner/host.rs:73-89]).
- **T7. Call ids** are the engine's, unique among the run's pending calls; a duplicate is `LinkEnd::CallDuplicate`; an `Answer` is the program's own, so no id from the engine is ever trusted to name an answer.
- **T8. Bodies.** `bodies.len()` ≤ 2, `index` < `bodies.len()` (`BodyIndex`). The program registers `(call, index)` for a body with `carries_chunks` when it makes the body's channel (before `invoke`, so before any `Taken`); it unregisters it on `Released`. O3 is accepted only for a registered `(call, index)`, once.
- **T9. Stream numbers** (`TakeBody.stream`, `Unread.stream`, `$stream` and `$native` markers) are looked up in the request's own `StreamManager` only; not found is the stage-1 answer (`BodyFailure`, `Outcome::Failed`) [code runner/host.rs:398-404, runner/mod.rs:617-619], never another request's stream.
- **T10. Printed lines.** `level` is a `PrintLevel` (an unknown word is `Malformed`); the record's `level` is `level.word()`. `length` ≤ 16,384 and the text valid UTF-8. `phase` is the engine's word and decides only whether the record names the request and its User (as today [code runner/mod.rs:555-579]). `cut` is written into the record as `cut: true`.
- **T11. Uncaught errors.** Same bounds; the runner writes them as today.
- **T12. `Ended`.** Exactly once (`AfterEnd`, `EndMissing`). `status` is passed as today; headers per B17; `Whole.length` ≤ `max_body_bytes` (`AnswerTooLong`); `Unread.stream` per T9. `Stopped { given }`: `given` is whether the program read `Given` on this run; the engine's flag is not read.
- **T13. A run that ends without `Ended`** (stream reset, half ended) ends the process as a fault (`EndMissing`, `RunReset`); its request is answered as every request of a fault is.
- **T14. Acceptance.** `200`, `409`, `503` only; `503` is `SubmitError::Busy` (the program's fixed `retry-after`); the engine's `retry-after` is not read (the draft's `RunFailure::RetryAfter` is removed: the engine never had one to give [code engine/mod.rs:464-540]).
- **T15. Version replies.** `VersionLoaded` or `VersionFull` only.
- **T16. `said`** is the engine's text, at most 4 KiB, lossy UTF-8; it decides nothing and goes into the record through serde.
- **T17. `memory` against `fault`** is decided by facts the program owns (section 8): its own kill at the limit, or the exit code `OUT_OF_MEMORY_EXIT` (86) of vendor patch 51. The code is the engine's word and can only change the label, both labels feed the same restart wait.
- **T18. `EngineConfig`** is the program's; nothing the engine says changes threads, queues or the Application.
- **T19. The process id** is the spawn's; the Application is the process's (which channel), never a message's word.
- **T20. The engine's own HTTP/2 settings** can only slow its own traffic: the program opens no more runs than B12 whatever `SETTINGS_MAX_CONCURRENT_STREAMS` the engine sends, and sends only what flow control and B15 allow.
- **T21. A request's in-flight count, its pending calls and their bytes, the number of body exchanges, whether `Given` came, how many requests were lost** are the program's counts.

## 7. The process's life

**Owners.**

| What | Owner | Ends it |
|---|---|---|
| `Manager` (state of every Application under one `std::sync::Mutex`, never held across an `await`) | `ProcessEngine` | `stop` |
| One *process task* per spawned process | `Manager.owners: HashMap<u64 /* generation */, OwnedTask>` | itself at the end; `stop` with the deadline |
| The OS process (a `tokio::process::Child`, `process_group(0)`, `kill_on_drop(true)`) | the process task | `kill_process_group(pid, SIGKILL)` then `wait()`; only the process task kills, and only before its reap (the zombie leader keeps the group id from reuse [reasoned]) |
| R and O connection drivers, the O accept loop, the liveness task, the stderr reader, each run's reader and writer, each O exchange | the process task's `JoinSet` | `abort_all` + `join` at the end |
| The memory sampler: one OS thread for the program, `vibe-engine-memory` | `ProcessEngine` (its `JoinHandle`, joined in `stop`) | a stop flag |
| Runner side of a request | the runner, as today | as today |

**Start.** `Command::new(executable)` with `.arg(ENGINE_ARGUMENT).env_clear().current_dir("/").process_group(0).kill_on_drop(true)`, stdin and stdout the child ends of two `std::os::unix::net::UnixStream::pair()` (`CLOEXEC` by std), stderr piped; `tokio::process::Command::spawn` [tokio process/mod.rs:664,790]. std spawns with `posix_spawn` and `POSIX_SPAWN_SETPGROUP` here (no uid, gid, closures, groups, chroot) [std sys/process/unix/unix.rs:466-475,671,730], so the spawn on an async worker costs no `fork` of the program's address space [reasoned; measure]. On Linux tokio reaps through a pidfd [tokio process/unix/mod.rs:31,128]; on macOS through `SIGCHLD`, which needs the runtime's I/O driver, on in every runtime that runs `ProcessEngine` (`vibe serve` and `vibe dev`: `enable_all` [code main.rs:436-437, 693-694]). Then the two h2 handshakes and R1, all inside W1. The engine, before its runtime: `prepare_cpu_signal_handling` (patch 49), `oom_score_adj` 1000 (Linux), `rustix::process::set_parent_process_death_signal(Some(Signal::KILL))` and then a check that its parent is still the one it had (Linux) [reasoned], `setrlimit(Resource::Data, 2 GiB + 192 MiB)` (Linux) [rustix-1.1.6 src/process/rlimit.rs:39].

**States of an Application** and what moves them (under the manager's lock; "lease" = a request holding the process from `ensure` to the end of its run):

| State | Event | Action | Record |
|---|---|---|---|
| Absent | request, not in a wait, < 64 processes | spawn; → Starting (the request waits, W7) | — |
| Absent | request, 64 processes, one Ready with no lease | that one → Ending(`room`); this → Starting after the victim's exit (W16) | the victim's `ended` `room` |
| Absent | request, 64 processes, none without a lease | `SubmitError::Busy` (`503`, fixed `retry-after`) | — |
| Absent (in a wait) | request | `SubmitError::RetryAfter(ceil seconds left, ≥ 1)` | — |
| Starting | request | waits for the same start (W7) | — |
| Starting | `Ready` | → Ready; each waiting request takes a lease | `application-process-started` |
| Starting | spawn error, W1, `exited` before `Ready`, a channel lost, `Ready` with another protocol | kill group, reap (W13); an early fall (the wait is set); waiting requests: `SubmitError::RetryAfter` | `application-process-start-failed` |
| Starting | program stop | kill group, reap; waiting requests: `SubmitError::Busy` | `application-process-start-failed` `stopping` |
| Ready | request | lease + 1 (under the lock, so the idle and room choices see it) | — |
| Ready | lease − 1 to 0 | note the time | — |
| Ready | 120 s with no lease (the sweeper, every 1 s) | → Ending(`idle`) | at the reap |
| Ready | `LinkEnd` (broken rule, channel lost, liveness), unasked exit, sampler's verdict | → Ending(`fault` / `memory`); fail every run (below) | at the reap |
| Ready | program stop | → Ending(`stopping`) | at the reap |
| Ending | request | waits for the exit (W15), then sees the new state: Absent starts another (D9), a wait answers `RetryAfter` | — |
| Ending | reaped, or W13 | → Absent (wait set or cleared: below); the owner ends its tasks | `application-process-ended`, exactly once |

- **Failing the runs.** Each run holds two `OwnedPermit`s of its event channel, reserved when it was opened; at a `memory` or `fault` end the process task sends, through them, `Uncaught { reason: "the Application's process ended: out of memory" | "...: a fault", cut: false }` and `Ended(Failed)`, so neither can be lost (finding 8) and they come at once, not at the request's limit. At `stopping`: `Ended(Failed)` only. Idle and room ends have no run by construction.
- **The wait.** At a `memory` or `fault` end of a process that lived < 60 s, and at every start failure but `stopping`, `failures += 1`, `until = now + min(250 ms x 2^(failures−1), 30 s)`; a process that lived ≥ 60 s clears it [code process.rs:443-462, same rule].
- **The program's stop** (`Engine::stop(limit)`): one deadline; set `stopping` (every `ensure` after it is `SubmitError::Busy`); every Starting and Ready → its stop; wait for every process task with the deadline; join the sampler; `true` only when every process was reaped and recorded. A task past the deadline is aborted; its record has been written by then (W13 ≤ the stop's 5 s [reasoned]).
- **The program killed** (`SIGKILL`): the engine sees both channels end (W21) and, on Linux, gets `SIGKILL` from its parent-death signal too.
- **Signals of `vibe serve` and the tool** (D6): module `signals`, one listener on `tokio::signal::unix`; the process group keeps a terminal's `SIGINT` from the engines (finding 10).

**Records** (each a `#[derive(Serialize)]` struct given to `log::record` through `serde_json::to_value`; rule 14).

| Event | Fields | When, how often |
|---|---|---|
| `application-process-started` | `application`, `process` | at `Ready`, once a process |
| `application-process-ended` | `application`, `process`, `reason` (`ProcessEnd::word()`: `idle`, `room`, `stopping`, `memory`, `fault`), `requests` (runs lost), `code` or `signal` (as the OS gave them; neither when the program's sampler ended it, nor when W13 passed), `said`, and new `rule` (a `LinkEnd::word()`) when the program ended it for a rule | at the reap or at W13, once a process that sent `Ready` |
| `application-process-start-failed` (new) | `application`, `process` (null for a spawn error), `reason` (`StartFailure::word()`: `spawn`, `first-word`, `exited`, `channel`, `protocol`, `stopping`), `error` (spawn only: `SpawnError::word()`: `not-found`, `permission`, `resources`, `other`), `said` | once a failed start |
| `printed`, `uncaught` | new `cut: true` when the engine cut the text | as today |

`ProcessEnd` (`Idle, Room, Stopping, Memory, Fault`) is the one type of the end; `word()` is matched exhaustively (rule 12), and no `&str` is compared (finding 19).

## 8. Memory

- **Linux, sampled.** The sampler thread (one for the program, D6) keeps `Mutex<HashMap<pid, Arc<Watched>>>` (registered at spawn, removed at the reap). Each round it reads `/proc/<pid>/status` (`VmRSS` + `VmSwap`, parsed by a pure function) for each due process, and, once a second, the same for its descendants found through `/proc/<pid>/task/*/children` (the rig counts them too [code blackbox/src/engine_process.rs:11-13]). A process's next sample is due after `clamp((2 GiB − held) / 8 GiB/s, 5 ms, 100 ms)` (8 GiB/s is the assumed fastest fill [assumed; measure: the `/wasm` fixture's rate]). An idle process of 50 MiB is read every 100 ms: at 64 idle processes 640 reads a second, about 1.5 KB each [measure: CPU]. Past 2 GiB, the sampler sets `Watched.over` and wakes the process task (a `Notify`), which kills the group; the sampler never kills (only the process task knows whether the pid was reaped).
- **Linux, the engine's own limit.** `RLIMIT_DATA` = 2 GiB + 192 MiB (2,348,810,240) counts private writable mappings, which is what V8's committed heap, malloc's arenas, thread stacks and committed WebAssembly memory are [reasoned; measure: the engine's `VmData` with 256 requests in flight must stay far below it]. It is beside the sampling: it bounds what a fill faster than the sampler reaches. When it is hit, V8's heap goes to its out-of-memory handler (exit 86, patch 51) and a `WebAssembly.Memory` that cannot be committed throws a `RangeError` in the code [assumed]. Set 192 MiB above the sampled limit so that the sampler ends `/wasm` first [measure: 20 runs of `process_memory.rs`].
- **`memory` or `fault`** (T17): `memory` when `Watched.over` was set before the kill, or the exit code is `OUT_OF_MEMORY_EXIT` (86). Everything else is `fault`: a signal from outside, the kernel's OOM killer (`SIGKILL`, not ours), a Rust allocation failure in the engine (`abort`, `SIGABRT`) [reasoned].
- **What `said` is for**: the operator. Never parsed.
- **macOS.** No `/proc`; `RLIMIT_DATA` and `RLIMIT_AS` do not hold `mmap` there [assumed]. Proposed: the crate `libproc` (a safe wrapper of `proc_pid_rusage`; not in `Cargo.lock`), `ri_phys_footprint` as the sampler's reading, behind `cfg(target_os = "macos")`. If that dependency is not wanted, the contract says it (section 10, C5). Only the local run exists on macOS.

## 9. The seam for the scripted-peer tests, and the tests

**Module** `crates/vibe/src/engine/process/link.rs` (the program's side of one process's two channels; no OS process, no `Command`). The process task composes it with the `Child`, the sampler and the manager.

```rust
pub(crate) struct LinkLimits { pub first_word: Duration, pub version: Duration, pub accept: Duration,
    pub end_wait_extra: Duration, pub head: Duration, pub liveness_every: Duration, pub liveness_wait: Duration,
    pub runs: usize /* B12 */, pub o_streams: u32, pub body_exchanges: usize }
impl LinkLimits { pub(crate) fn of(config: &EngineConfig) -> Self; }      // the values of sections 4 and 5

pub(crate) struct Link { /* Arc inside; cheap to share */ }
impl Link {
    pub(crate) async fn open<R, O>(requests: R, operations: O, config: EngineConfig, limits: LinkLimits)
        -> Result<(Link, Ended), StartFailure>
    where R: AsyncRead + AsyncWrite + Unpin + Send + 'static, O: AsyncRead + AsyncWrite + Unpin + Send + 'static;
    pub(crate) async fn load_version(&self, code: VersionCode, until: tokio::time::Instant) -> Result<(), LoadError>;
    pub(crate) async fn run(&self, request: EngineRequest, program: Arc<dyn Program>, ends: tokio::time::Instant)
        -> Result<EngineEventReceiver, SubmitFailure>;
    pub(crate) fn end(&self, request: &str);
    pub(crate) fn runs(&self) -> usize;
    pub(crate) async fn close(self, end: ProcessEnd);   // fails runs as section 7 says, ends every task
}
pub(crate) struct Ended(watch::Receiver<Option<LinkEnd>>);
impl Ended { pub(crate) async fn wait(&mut self) -> LinkEnd; }

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub(crate) enum LinkEnd {
    #[error("a channel closed")] ChannelClosed,             #[error("the engine stopped answering")] Liveness,
    #[error("an HTTP/2 error")] Http2,                       #[error("a frame past its bound")] FrameTooLarge,
    #[error("a frame of no known kind")] FrameKind,          #[error("a stream ended inside a frame")] FrameCut,
    #[error("a malformed message")] Malformed,               #[error("a message out of place")] Unexpected,
    #[error("more piece bytes than announced")] PiecesOver,  #[error("fewer piece bytes than announced")] PiecesShort,
    #[error("a text past its bound")] TextTooLong,           #[error("a text not UTF-8")] TextNotUtf8,
    #[error("arguments past their bound")] ArgumentsTooLong, #[error("arguments with no size")] ArgumentsWithoutSize,
    #[error("a call id twice")] CallDuplicate,               #[error("a body index out of range")] BodyIndex,
    #[error("a body not handed over")] BodyUnregistered,     #[error("a body twice")] BodyTwice,
    #[error("answer headers past their bound")] AnswerHeaders, #[error("an answer body past its bound")] AnswerTooLong,
    #[error("a run with no end")] EndMissing,                #[error("a message after the end")] AfterEnd,
    #[error("a run reset by the engine")] RunReset,          #[error("an acceptance status")] AcceptStatus,
    #[error("no acceptance in time")] AcceptWait,            #[error("a Version reply")] VersionReply,
    #[error("no Version reply in time")] VersionWait,        #[error("no end after End")] EndWait,
    #[error("no exchange head in time")] HeadWait,           #[error("an unknown path")] PathUnknown,
}
impl LinkEnd { pub(crate) fn word(self) -> &'static str; }  // "channel-closed", "liveness", ... kebab case of each name
```

`StartFailure` and `LoadError` as in sections 3 and 7. The life seam: `engine/process/mod.rs` has `Manager::new(spawner: Arc<dyn Spawner>, records: Arc<dyn Fn(&ProcessRecord) + Send + Sync>, limits: ManagerLimits)` with `trait Spawner { fn spawn(&self, application: &str) -> Result<Spawned, SpawnError>; }` and `Spawned { requests, operations: Box<dyn Io>, child: Box<dyn ChildHandle> }`, `trait ChildHandle: Send { fn pid(&self) -> u32; fn kill(&mut self); fn wait(&mut self) -> BoxFuture<'_, ExitFacts>; fn stderr(&mut self) -> Option<Box<dyn AsyncRead + Unpin + Send>>; fn over_memory(&self) -> bool; }`. Production: `OsSpawner` (section 7). `ProcessRecord` is the enum of the three records; production writes them with `log::record`.

**How the tests are written.** In `#[cfg(test)] mod tests` of `link.rs` and `mod.rs`. The hostile side is `h2` itself over `tokio::io::duplex(65_536)`: `h2::server::handshake` on the R end, `h2::client::handshake` on the O end; a raw-frame writer (a few lines of byte building) where h2 will not send the hostile thing (floods, `PUSH_PROMISE`, bad CONTINUATION). The `Program` is a test struct that records every call of its methods and answers as scripted. Time: `#[tokio::test(start_paused = true)]`, each test inside `tokio::time::timeout(Duration::from_secs(120))`. Run through `scripts/test-capped.sh`. **Worst case while red** is in each row: what the peer sends is the most the program can be made to hold; every test keeps it under 64 MiB, and states when it is less.

| Test | Peer does / must be observed | Worst red |
|---|---|---|
| **Framing (section 2)** | | |
| `f1_a_message_head_past_its_bound_ends_before_its_payload` | `Run` accepted, then a Message head of 4 GiB and 1 MiB of bytes; `Ended::wait` = `FrameTooLarge`, and the peer's stream window shows no capacity released for the 1 MiB | 1 MiB (a reservation of 4 GiB would be virtual) |
| `f2_a_piece_of_65537_bytes_ends` | announces `Printed{length: 70000}`, sends one 65,537 piece; `FrameTooLarge` | 70 KiB |
| `f3_a_frame_of_length_0_ends` | `FrameTooLarge` | — |
| `f4_an_unknown_kind_ends` | kind `0x07`; `FrameKind` | — |
| `f5_a_stream_ending_inside_a_frame_ends` | half a head, `END_STREAM`; `FrameCut` | — |
| `f6_json_that_is_not_the_enum_ends` | `Malformed` | — |
| `f7_a_message_out_of_its_place_ends` | `Ready` on a run; `VersionLoaded` on a run; `Given` after `Ended`; each `Unexpected`/`AfterEnd` | — |
| `f8_more_piece_bytes_than_announced_end` / `f9_fewer_end` | `PiecesOver` / `PiecesShort` | 64 KiB |
| `f10_a_piece_is_handed_on_before_it_ends` | O3: a 65,536 piece sent 16 KiB at a time with a pause; the consumer's channel gets bytes before the piece's last part is sent | 64 KiB |
| `f11_capacity_comes_back_only_as_the_consumer_takes` | O3 with a consumer that never reads; the peer's `poll_capacity` stalls after ≤ 256 KiB + 17 parts | 1.5 MiB |
| **HTTP/2 (section 4, settings)** | | |
| `h1_settings_are_the_table` | R peer: `max_concurrent_send_streams()` is 0; O peer: `current_max_send_streams()` is 256; a stream's capacity grows to 262,144, the connection's to 1,048,576 | 1 MiB |
| `h2_a_257th_body_exchange_waits` | 257 `TakeBody` opened; the 257th is not accepted until one ends | small |
| `h3_33_body_exchanges_of_one_request_the_33rd_is_refused_stream` | `RST_STREAM(REFUSED_STREAM)`, no `LinkEnd` | small |
| `h4_a_rapid_reset_flood_ends_the_link` | O peer opens and resets 1,000 streams; `Http2` | small |
| `h5_a_ping_flood_does_not_grow_memory` | raw: 1,000,000 PINGs not reading the socket; the link stays open and reading stops (`duplex` full) | 64 KiB |
| `h6_a_header_list_past_4_kib_ends` | raw HEADERS + CONTINUATION of 1 MiB; `Http2` | 1 MiB |
| `h7_a_settings_flood_is_back_pressured` | raw: 1,000,000 SETTINGS; as h5 | 64 KiB |
| `h8_a_push_promise_on_requests_ends` | raw `PUSH_PROMISE` on R; `Http2` | — |
| `h9_a_goaway_from_the_engine_ends` | `ChannelClosed` or `Http2` | — |
| **First word (R1, W1)** | | |
| `w1_ready_opens_the_link_with_the_programs_config` | the peer reads `Hello` with the config given; `open` returns | — |
| `w2_no_ready_in_5_s_is_first_word` | `StartFailure::FirstWord` at 5 s | — |
| `w3_ready_with_protocol_1_is_protocol` | `StartFailure::Protocol` | — |
| `w4_a_channel_closed_before_ready_is_channel` | `StartFailure::Channel` | — |
| **Version (R2, W2, W3, W20, T15)** | | |
| `v1_the_code_crosses_as_pieces_of_at_most_64_kib` | 1 MiB of code; the peer counts pieces ≤ 65,536 summing to `length` | 1 MiB |
| `v2_version_full_is_load_error_full_not_a_fault` | no `LinkEnd` | — |
| `v3_no_reply_in_10_s_is_version_wait` | | — |
| `v4_a_peer_that_does_not_read_the_code_is_version_wait` | | 1 MiB |
| `v5_another_reply_is_version_reply` | `Given` as the reply | — |
| `v6_two_requests_for_one_version_share_one_load` | one `/version` stream | — |
| **Acceptance (R3, W4, T14)** | | |
| `a1_200_gives_the_events` | | — |
| `a2_409_is_not_loaded_and_503_is_busy` | no `LinkEnd`; the peer's `retry-after: 99999` is not used | — |
| `a3_no_status_in_5_s_is_accept_wait` | | — |
| `a4_status_418_is_accept_status` | | — |
| `a5_the_heads_deadline_ms_is_e_less_1_s` | `ends` = now + 31 s → `deadline_ms` ≤ 30,000 | — |
| `a6_the_769th_run_is_busy_without_a_stream` | 768 runs accepted and held; the 769th returns `Busy` and opens no stream | small |
| **Events (T10–T13, B5, B6)** | | |
| `e1_ten_thousand_lines_arrive_in_order_none_dropped_with_a_slow_runner` | the test reads one event a 10 ms; all 10,000 in order; never more than 4 + 2 queued | 1 MiB |
| `e2_a_printed_text_of_16385_bytes_ends` | `TextTooLong` | 17 KiB |
| `e3_a_printed_text_not_utf8_ends` | `TextNotUtf8` | — |
| `e4_the_level_is_a_print_level` | `"level":"evil\n"` is `Malformed`; `Warn` arrives as `PrintLevel::Warn` | — |
| `e5_an_uncaught_of_16385_bytes_ends` | | 17 KiB |
| `e6_a_second_ended_ends` | `AfterEnd` | — |
| `e7_a_run_ending_without_ended_ends_and_its_request_gets_fault_text` | `EndMissing`; after `close(Fault)` the receiver yields `Uncaught("the Application's process ended: a fault")`, `Ended(Failed)` | — |
| `e8_the_terminal_messages_come_with_the_runners_queue_full` | the test never reads until `close(Memory)`; then both terminal messages are there | 64 KiB |
| `e9_a_whole_body_past_max_body_bytes_ends` | `max_body_bytes` 1 MiB, `length` 2 MiB; `AnswerTooLong` before a piece is read | 64 KiB |
| `e10_101_headers_or_65537_bytes_of_them_end` | `AnswerHeaders`; 100 and 65,536 pass | 150 KiB |
| `e11_stopped_given_is_whether_given_came` | `Stopped{given:true}` without `Given` → `given: false` | — |
| `e12_unread_names_only_the_requests_streams` | `Unread{stream: another run's}` → the receiver gets what `take_stream` gives for the test program (`None`) | — |
| **Calls (T1, T3–T8, B7–B11)** | | |
| `c1_a_call_is_its_runs` | calls on runs A and B; each reaches its own test `Program` only | — |
| `c2_the_charge_is_max_of_size_and_length` | `Size(0)`, `length` 1 MiB → `take_call` sees `Size(1048576)`; `Size(2 MiB)`, `length` 10 → 2 MiB | 1 MiB |
| `c3_take_call_comes_before_any_argument_byte` | the peer sends the head and waits; `take_call` is recorded before it sends a piece | — |
| `c4_a_refused_calls_arguments_are_discarded_and_never_given` | `take_call` answers; the peer sends 8 MiB of pieces; capacity keeps coming back; `invoke` is never called | 8 MiB |
| `c5_arguments_longer_than_8650816_end` | `ArgumentsTooLong` before a piece | — |
| `c6_a_refused_decision_with_arguments_ends` | `Refused`, `length` 5; `ArgumentsWithoutSize` | — |
| `c7_would_refuse_words_are_calls_or_arguments` | `WouldRefuse("calls")`, `("x")` reach `take_call` as `Refusal::Calls`, `Arguments` | — |
| `c8_a_duplicate_call_id_ends` | `CallDuplicate` | — |
| `c9_remaining_ms_only_tightens` | `remaining_ms` `u64::MAX` and 10 years: the test `Program` records the `at` given to `tighten_end` (or none, on overflow) and E stays as `ends` set it; `remaining_ms` 1 → the recorded `at` is now + 1 ms | — |
| `c10_active_false_is_kept` | `active: false` → `BindingCall.active` false | — |
| `c11_the_2049th_pending_call_is_not_read_until_one_answers` | 2,048 calls the test `Program` holds; the 2,049th head is not decoded (no `take_call`) until one is answered; none is refused | 2 MiB |
| `c12_answers_wait_for_an_engine_that_does_not_read_them` | 100 answers of 64 KiB; the peer reads none; the writer holds ≤ 16, the rest wait in their tasks; at E + `END_WAIT` the run is reset and `EndWait` | 7 MiB |
| `c13_a_handoff_comes_before_its_answer` | | — |
| `c14_body_index_2_ends` | `BodyIndex` | — |
| `c15_arguments_that_never_finish_hold_their_place_until_e_only` | half the pieces; at E the place is given back (the test `CallPlace`'s drop is recorded); no `LinkEnd` | 4 MiB |
| **Bodies (O1–O3, T2, T8, T9)** | | |
| `b1_take_body_streams_with_back_pressure` | the test `Program` gives 10 MiB; the peer reads slowly; the source is pulled one piece ahead of h2 | 10 MiB |
| `b2_take_body_for_a_request_not_in_flight_is_404` | no `LinkEnd` | — |
| `b3_take_body_of_a_stream_not_the_requests_is_body_failure` | `BodyFailure{"the program stream is unavailable"}` | — |
| `b4_call_body_before_taken_ends` | `BodyUnregistered` | — |
| `b5_call_body_twice_ends` | `BodyTwice` | 64 KiB |
| `b6_a_call_body_after_released_ends` | `BodyUnregistered` | — |
| `b7_no_head_in_5_s_ends` | `HeadWait` | — |
| `b8_a_body_exchange_is_reset_at_its_requests_end` | | — |
| `b9_cancel_body_reaches_the_program` | `cancel_body(7)` recorded; `204` | — |
| `b10_a_body_failure_text_of_1025_bytes_ends` | `FrameTooLarge` (O messages ≤ 4 KiB) for 5 KiB; ≤ 1,024 taken | — |
| `b11_an_unknown_path_ends` | `/invoke` on O; `PathUnknown` | — |
| **Ends and time (T3, W5–W8)** | | |
| `t1_at_e_the_program_sends_end_and_an_ended_stopped_is_no_fault` | | — |
| `t2_no_ended_within_end_wait_after_end_ends` | `EndWait` at E + deadline + 5 s | — |
| `t3_a_slow_acceptance_counts_against_e` | `ends` = now + 2 s; status at 4 s: the request gets `Stopped` (fixed `500` path) at 2 s; `AcceptWait` at 5 s | — |
| **Liveness (W12)** | | |
| `l1_no_pong_on_requests_ends_within_12_s` | raw R peer stops reading frames after the handshake | — |
| `l2_no_pong_on_operations_ends_within_12_s` | | — |
| `l3_a_closed_channel_ends_at_once` | drop the O end; `ChannelClosed` within 100 ms | — |
| **Life (section 7), with a test `Spawner` whose child the test controls** | | |
| `m1_a_request_that_finds_its_process_ending_for_idle_starts_another` | never `Busy`/`RetryAfter` | — |
| `m2_idle_and_an_arriving_request_never_lose_the_request` | 1,000 rounds with the clock at 120 s exactly | — |
| `m3_room_takes_the_longest_idle_without_a_lease` | | — |
| `m4_64_leased_is_busy` | | — |
| `m5_the_wait_doubles_to_30_s_and_is_forgotten_after_60_s_lived` | | — |
| `m6_a_failed_start_is_recorded_once_and_is_an_early_fall` | each `StartFailure` and `SpawnError` | — |
| `m7_requests_waiting_on_a_failed_start_get_retry_after` | | — |
| `m8_one_ended_record_for_each_end` | `idle`, `room`, `stopping`, `memory`, `fault`, W13; fields as section 7 | — |
| `m9_stop_refuses_starts_ends_starts_under_way_and_returns_in_its_limit` | a start in W1 during stop: `start-failed` `stopping`, `stop` returns within the limit | — |
| `m10_a_child_never_reaped_is_recorded_at_5_s_and_stop_says_false` | | — |
| `m11_memory_is_the_samplers_verdict_or_exit_86_never_said` | `said` "out of memory" + exit 1 → `fault`; exit 86 → `memory`; `over_memory` → `memory` without `code`/`signal` | — |
| `m12_a_stderr_that_never_ends_does_not_delay_the_record` | | — |
| `m13_a_version_full_answers_busy_and_a_load_in_the_wait_retry_after` | finding 11's second half | — |
| **Sampler (section 8), pure functions** | | |
| `s1_status_text_is_rss_plus_swap` / `s2_the_period_is_the_formula` / `s3_over_is_told_once` | | — |

Every row of section 4 is covered: B1–B2 (h1, f11), B3–B5 (f1, f2, e2, e5, b10), B6 (e1, e8), B7–B9 (c2–c5), B10 (c11), B11 (c12), B12 (a6), B13–B14 (h2, h3), B15 (c12, b1), B16–B17 (e9, e10), B18 (c14), B19 (m12), B20–B28 (h4–h8), B29 (not tested: 2^30 streams; the rule is read), B30 (m11, s1–s3). Section 5: W1 (w2), W2–W3 (v3, v4), W4 (a3), W5–W8 (t1–t3, c12), W9 (c15), W10 (b8), W11 (b7), W12 (l1, l2), W13 (m10), W14 (m12), W15–W16 (m1, m3), W17 (m9), W18 (m5), W19 (m2); W20–W21 are the engine's side (held by `blackbox/tests/process_ends.rs`).

## 10. What changes outside

**ADR 0024** (each sentence, then its new wording).
- A1. "**Operations**, the engine process asking: each host call and each outbound `fetch` with the id of the request that made it, answered with one value; ..." → "**Operations**, the engine process asking for a body: one the program feeds (a Storage file's, an outbound answer's, the request's own), pulled piece by piece, and one the code feeds (a put's, an outbound request's), pushed piece by piece, each its own exchange. A host call, an outbound `fetch`, what the code printed and its answer ride the request's own exchange on Requests: a call belongs to the request whose exchange it came on, and the engine cannot name another."
- A2. "the request's id in it only chooses among that Application's requests in flight." → "A body exchange names its request; the name only chooses among the requests in flight in that process."
- A3. Consequences, "Where a call's bounds are decided", from "The request's own bounds on its calls ... are kept by the engine" to the end of the bullet → "Every bound on a call is the program's: before it reads a byte of a call's arguments it is told the call's size and the length of its arguments, and decides the request's 1,024 calls and 16 MiB, the Application's share and the program's 256 MiB on the larger of the two. A call it refuses is answered as before and holds nothing. The engine keeps its own check before it copies the arguments, for its own memory."
- A4. "The memory limit": "where the operating system has a limit of its own that fits a V8 process, the engine process sets it on itself before it loads any code" → "on Linux the engine process also sets `RLIMIT_DATA` to 2 GiB and 192 MiB on itself before it loads any code, and the program reads each process's memory as often as the room left requires (every 5 to 100 ms); on macOS the program reads it through `proc_pid_rusage`" (or C5's sentence).
- A5. "Ending": add "The engine process is a process group of its own, so a terminal's Ctrl-C reaches the program and not it, and the program ends the whole group. On Linux it also asks to be killed when its parent is."
- A6. "How it is built", the last paragraph: "held by tests of the program's side of the two channels against a scripted peer" → add "(`engine::process::link`, wire-spec section 9)".
- A7. "Measured": add the rows of section 11's measurements.

**Contract** (from line 3933).
- C1. "Its only parent": add "The engine process is in a process group of its own; ending it ends the group."
- C2. New bullet under "The engine process": "**A start that fails** (the process cannot be started, or does not answer within 5 seconds) is in the program's log as `application-process-start-failed` with `application`, `process` (null when none was started), `reason` (`spawn`, `first-word`, `exited`, `channel`, `protocol` or `stopping`) and `said`; it counts as an early fall of "An Application that falls again and again", and the requests waiting for it are answered `503` with `retry-after`, with no log entry."
- C3. "A fault ...", the record's bullet: add "and `rule` when the program ended it because it broke a rule of the channels or stopped answering on them (a word, such as `frame-too-large` or `liveness`)".
- C4. New bullet under "What changes in earlier sections": "In the program's log, a `printed` record's `message` and an `uncaught` record's `error` are at most 16 KiB (cut at a character boundary, with `cut: true`); the log entry's bounds ("Logs") are unchanged."
- C5. Only if `libproc` is not taken: "The memory limit": "On macOS, where only the local run exists, the program does not read an engine process's memory: the 2 GiB is not held there."
- C6. "Stopped when idle" and "At most 64 at once": add "A request that finds its Application's process being ended (idle, room) waits for that end and starts another, within its own time."
- C7. "What this does not close": add "A process that the engine process starts and that leaves its process group is not ended with it." "A channel left half open" stays in the list of what the scripted-peer tests hold (e7 holds it).

**New and changed log records**: `application-process-start-failed` (new), `application-process-ended.rule` (new field), `printed.cut`, `uncaught.cut` (new fields), `printed.level` now always one of the six words (was the engine's text). `engine-failed` is no longer written for a Version that the engine reported full or a start in the wait (those are `503`).

**Code outside `engine/`**: `runner` (E, `Deadline`, `take_call`, `PrintLevel`), `gateway` (`operate_taken`, `call_unavailable` through `boundary::unavailable_answer`), `main.rs` (`signals`, `ENGINE_ARGUMENT` from `engine`, one home: no pair needed in `structure_facts.rs`), `tool/project_tools.rs` (back to `tokio::signal` through `signals`), `ingress.rs` (`theme::retry_after_in`, already in the working tree).

**Module map** (`docs/architecture/module-map.md`): add `signals` after `task` ("the signals that stop the program and the tool's runs: one listener"); "Where a thing has its one home": `signals` for stop signals, `engine::ENGINE_ARGUMENT`, `boundary::unavailable_answer`, `engine::process::wire` for the frame.

**Dependencies** (`Cargo.lock` checked): tokio feature `signal` back on (it adds no driver to a runtime without `enable_io` [tokio macros/cfg.rs:450-457, runtime/driver.rs:163-170]; `process` already compiled the same signal internals). `async-io` stays (child). `signal-hook` leaves `vibe`'s direct dependencies. `tokio-util`'s codec is not used. `rustix` features: `process` already on (`kill_process_group`, `setrlimit`, `set_parent_process_death_signal`) [code Cargo.toml:72]. New: `libproc` for macOS only (C5 otherwise). Removed: `bytes`' `serde` feature if nothing else uses it [measure: `grep`].

**`vendor/` patch 51: the engine's out of memory has an exit code of its own.** `src/security/heap_limit.rs` `oom_error_handler` ends the process with `_exit(OUT_OF_MEMORY_EXIT)` after its log line; `src/platform.rs` installs `v8::V8::set_fatal_error_handler` [openworkers-v8-152.2.0 src/V8.rs:309-316] whose handler `_exit`s with `OUT_OF_MEMORY_EXIT` for V8's "invalid size" and "invalid array length" fatal errors and with 70 for any other; `src/security/mod.rs` exports `pub const OUT_OF_MEMORY_EXIT: i32 = 86`, which the program reads from there (one home). Held by `process_fault.rs` (`an_allocation_the_engine_cannot_make_...`) and `natives_uncatchable.rs`.

**Black-box tests**: none needs to change [reasoned from their names and the assertions read: `process_fault.rs:226-262`, `process_memory.rs:103-163`, `process_engine.rs:373-406`, `process_ends.rs:88-130`], provided section 11's measurements M3 and M4 hold. `process_engine.rs`'s open-files test is why the child keeps `async-io` (section 0).

## 11. What I am not sure of

1. **The worst ratio of `length` to `size`** (D2). Read: the native counts `size = max(T, 32 x values)` where T is `JSON.stringify`'s UTF-8 length [code vendor/.../runtime/call_args.rs:23-56]; the engine sends `serde_json::to_vec` of the parsed `Value`. Reasoned: strings, keys and integers serialize to the same length (keys are reordered, not lengthened); a number outside 64-bit integers that JS writes in full (e.g. `18446744073709552000`) can come back one byte longer from `ryu`, and a body marker rewritten to `NO_STREAM_ID` 19 bytes longer [code engine/host.rs:232,284]. So `length ≤ size + size/32 + 40`; every call stage 1 accepted is still accepted unless it lands within that slack of the 16 MiB or of the share. The four pinning files use strings and small integers (read from their fixture helpers' names and comments, not run) [reasoned]. Settled by: a unit test of `to_vec` against JS's text for the fixtures of `host_call_bounds.rs`, or by sending the engine's original text (it would need a vendor patch to keep it).
2. **h2's real cost per stream and per task** (B13, B15 assume 1 KiB and a few KiB). Settled by measuring a program with 768 runs and 256 O streams open.
3. **`initial_connection_window_size` applies at once** [assumed] and **a `PUSH_PROMISE` to a client with push off is a connection error** [reasoned]: read `h2/src/proto/streams/recv.rs` `recv_push_promise` and `client.rs` `handshake2` fully. h1 and h8 settle it.
4. **M1: the sampler's period** assumes no fill faster than 8 GiB/s. Measure `/wasm`'s rate on the development machine and on a hosted runner.
5. **M2: the engine's `VmData`** with 256 requests in flight, to check `RLIMIT_DATA` 2 GiB + 192 MiB is far above an honest process; and whether V8 reserves writable private memory it does not commit (that would count). Settled by `/proc/<pid>/status` under `process_memory.rs`' second test.
6. **M3: which of the out-of-memory cases** (`new Array(2**27).fill(0)`, `Array.from({length:1e8})`, the 16 MiB `Array.from`, `padEnd(2**28).split`, a million properties, a million promises, the allocating `catch`) reach the isolate's OOM handler, which reach V8's fatal handler, and with which message; patch 51 must give every one exit 86 or `natives_uncatchable.rs` turns red. I could not read V8's sources (the crate ships built libraries).
7. **M4: `/wasm` against `RLIMIT_DATA`**: if the limit is hit before the sampler acts, the code gets a `RangeError`, its request is the fixed `500` and the process lives, and `process_memory.rs` (which expects `memory`) is red. Settled by 20 runs; if it fails, raise the limit or drop it on Linux.
8. **`set_parent_process_death_signal`** is in `rustix::process` with the features on [assumed: name and feature not read]. If not, the channels' end (W21) is the only way the engine ends itself, as today.
9. **macOS**: `libproc` is not in the registry here, so its API (`pidrusage`, `RUsageInfoV2::ri_phys_footprint`) is from memory [assumed]; whether a dependency for one system is wanted is the driving session's call (C5 is the alternative). `RLIMIT_DATA` not holding `mmap` on macOS is from memory [assumed].
10. **`END_WAIT` = deadline + 5 s** covers an honest engine thread that runs 32 requests of one Application, each in a loop until its CPU limit: 32 x 2 s = 64 s would pass it [reasoned]. Then an honest but busy process is ended as `fault` (`end-wait`). Settled by a measurement of `process_fault.rs`' CPU case with 32 such requests on one thread; if it fails, END_WAIT becomes `deadline + requests_per_thread x cpu_ms`.
11. **D6, the draft's reason for threads**: the logs named in the brief do not show one. `process_engine-async-io*.log` is the secret search taking 19.8 s; `engine-fd-trace.log` shows the child's descriptors (fd 3 at entry is the listing's own [reasoned]); `tokio-features.log` shows `process` on and `signal` off. The only reason found in the code is the child's (section 0), which does not apply to the program's side. Nothing blocks `tokio::process`.
12. **Blocking**: whether a test agent can see `SETTINGS` values through h2's public API alone (h1) — `max_concurrent_send_streams` and capacity growth are public [h2 server.rs:576, client.rs:557]; the window values may need the raw-frame reader.
