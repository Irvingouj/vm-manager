# The outside of the `vibe` program

What the black-box tests assume about the program. Tests are written from this file and the tickets' acceptance criteria; the implementation conforms to it. A change to the outside is made here first.

Each section says which ticket introduced it. Words in capitals are from `CONTEXT.md`.

## JSON, wherever the program writes or reads it (the product owner's decision of 2026-11-29, ADR 0029)

- **The order of an object's members is not part of this contract**, anywhere: an answer's body, a log record, an Operation log entry, what the tool prints with `--json`, a file the tool keeps. A test reads JSON as JSON and never compares its bytes or the order of its members. (The order of an array's elements is, where a section says so.) Where an older section shows an object, it shows its members and their values, not their order.
- **What does not change with that**: a member's name, whether it is `null` or absent, the words of a closed set (a `reason`, an `outcome`, an access level, a kind), a status, an exit code.
- **Reading is strict.** Where the program reads JSON it did not write (a request's body, what Application code passes the platform, a Manifest, a file a person edits), a member it does not know and a member given twice are refused, with the status and the `reason` that section gives for a malformed body or argument; the sentence beside the `reason` is for a person and no test compares it. What somebody else writes is never read so (a provider's token, a discovery document: members the program does not know are ignored). A query's parameters are read as "The platform's API: How a request is read" says (a parameter nobody names is ignored, but a broken escape anywhere in the query is refused). Every body of the platform's API is read by this rule, and a request that sends a member its path does not take is refused (issue #103 asks the product owner whether it stays so; the default is this). Where an older section outside the API says a body's or an argument's unknown members are ignored, that sentence is changed, with a test first, when its reader is moved to this rule; until then the older leniency may still be met there.

## How the tests get the program

The harness runs `cargo build -p vibe --bin vibe` once and starts `target/debug/vibe`, unless the environment variable `VIBE_BIN` names a binary to use instead. `blackbox` depends on no product crate.

## How the tests get a Postgres

The harness runs a private Postgres of its own, never through the program under test: from the binaries in the directory `VIBE_TEST_PG_BIN` names (`postgres`, `initdb`, `pg_ctl`), else from a Postgres found on the machine, else from prebuilt binaries it downloads once to a cache (`docs/research/local-postgres-without-docker.md`). No Docker, no administrator rights. It is a Postgres 18, the one version the platform supports ("One Postgres version"): nothing chooses another. A `VIBE_TEST_PG_BIN` that names a Postgres that is not 18 stops the harness with words that say so; a Postgres found on the machine that is not 18 is passed over, and the 18 is downloaded. For the tests that need a server of another version, the harness downloads a Postgres 17 beside it. A download of the harness that does not bring the file (the connection fails or is cut, the time limit passes, or the answer's status is not 200) is tried again: four tries in all, two, four and eight seconds apart, each failed try said in the test's output with its address and what happened; after the fourth the harness stops with the last failure and the number of tries. What was fetched but is wrong is never tried again: an archive whose checksum is not the one pinned in the harness, or one larger than the limit, stops the harness at once. The harness asks the network for the archive alone: the checksum it holds the archive to is the pinned one, and the checksum file published beside the archive (`<archive>.sha256`) is not fetched, since it could only say the same or stop a test that had the right archive within reach. (The release run for `v0.1.0` and the rehearsal before it each lost their image job to a `404` from Maven Central for that checksum file, which was there minutes later and which the gate jobs of the same runs had been given.) It hands the program a superuser's connection address. Each test's program gets a platform database of its own name on that instance.

## Serving (ticket: Walking skeleton)

### Starting and stopping

```
VIBE_DATABASE_URL=postgres://<role>:<password>@<host>:<port>/<platform database> \
vibe serve --domain <domain> --listen <ip:port> [--stand-in-sign-in] [--administrators-group <group>]
```

- `--domain` is the installation's domain. `--listen 127.0.0.1:0` picks a free port.
- `--administrators-group` names the Group whose members are Platform administrators. Without it nobody is one. (From the ticket on the tool's sign-in through the browser on, it belongs to the stand-in; with OIDC the Group is the connection's.)
- `VIBE_DATABASE_URL`, in the environment and never on the command line, names the platform database and a role that may create databases and roles. See "The platform database".
- A start-up that cannot work exits non-zero, within 15 seconds, with a message on standard error naming the problem: no `VIBE_DATABASE_URL`, one that cannot be parsed, a Postgres that cannot be reached or refuses the role, a platform database written by a newer program. The message never shows the password.
- (Ticket: Walking skeleton named fixture Applications with `--application <name>=<path>`. That option is gone: Applications enter through the platform's API.)
- The program writes its log to standard error, one JSON object per line, each with `"event"` and `"time_ms"`.
- When it is ready to serve it writes `{"event":"listening","address":"127.0.0.1:<port>","stand_in_sign_in":<bool>, ...}`.
- Installation startup (implementation choice by the agent): load and validate the stored login configuration before binding, use the bound address to finish authentication setup, then activate execution last. A failed start never announces `listening`. Each step consumes the preceding state; only a ready installation can activate execution.
- **Which records are written** (`VIBE_LOG`; chosen by the agent, ADR 0028). Each record has a level of its own, one of `error`, `warn`, `info`, `debug`: a failure of the program or of something it depends on is `error`; something refused, dropped or not available that the program lives through is `warn`; what happened in the ordinary course (`request`, `printed`, `host-call`, a Grant set, a Version deployed) is `info`. `VIBE_LOG` names the least level that is written: `error`, `warn`, `info` or `debug`. Unset, every record is written, as before this variable. `listening` is written whatever it says. A value that is none of the four does not stop the program: it writes one record `{"event":"log-level-unreadable","given":"<the value>","taken":"debug"}` and goes on writing every record (it does not refuse to start: a typing mistake in a variable about the log must not take the installation down). A record that is not written is not made up for later, and what the sections below say a record carries or when it is written holds for the records that are written.
- It is stopped by ending the process. Nothing is promised about requests in flight at that moment.

### The open files it needs (ticket: The program may open fewer files than the connections it serves at once)

- The program serves at most 1,024 connections at once; each is an open file, beside its connections to Postgres and its own files. Its bounds need 4,096 open files.
- At start `vibe serve` reads its own limit of open files and, when the soft limit is below 4,096, raises it towards the hard limit (at most to 65,536), which any process may do. It writes one record before `listening`: `{"event":"open-files-limit","soft":<n or null>,"hard":<n or null>,"raised_from":<the soft limit it found, or null when it raised nothing>}` (`null` for unlimited; `raise_failed` beside them, in words, when raising was refused). Started under a soft limit of 1,024 and a hard limit of 4,096 or more, it says `raised_from: 1024` and a soft limit of at least 4,096, `/proc/<pid>/limits` says the same, and it then serves its 1,024 connections at once with no `accept-failed`.
- When even the hard limit is below 4,096 it writes `{"event":"open-files-limit-low","soft":<n>,"hard":<n>,"needed":4096,"message":"..."}`, the message saying what to raise (the limit of open files of its process: `ulimits: nofile` with Compose, `LimitNOFILE=` with systemd, `ulimit -n` in a shell). It is not a start-up failure: it serves all the same.
- When accepting a connection fails (too many open files, say), the program tries again 50 ms later and writes `{"event":"accept-failed","error":"<words>","failures":<n>}` once when a cause begins (`failures: 1`), then at most once every 10 seconds while it lasts, with the failures since the last such record; the ones not yet said are said when the cause changes or an accept succeeds again. Never twenty records a second. (Not provoked by a black-box test: the program raises its limit before it could happen; held by a test below the seam, `server.rs`'s `accept_failures_tests`.)

### Addresses

- A request whose `Host` is `<application>.<domain>` goes to that Application's serving Version. Letter case and a port in `Host` are ignored.
- `api.<domain>` is the platform's API. The names `api`, `auth`, `dashboard`, `git`, `admin` and `www` are the platform's own and can never be an Application's.
- Tests connect to the listening address and set `Host`.

### Stand-in sign-in

A development-only way for a caller to state who the User is, for tests and the local run. Real sessions are in "Sign-in and sessions".

- It does nothing unless the program was started with `--stand-in-sign-in`.
- `x-vm-stand-in-user: <id>` states the User, exactly once. `x-vm-stand-in-groups: g1,g2` states their Groups; optional, at most once; entries are trimmed, empty ones dropped, repeats kept once.
- Values are UTF-8 and are handed over unchanged; a User id need not be ASCII. A value of 256 bytes is accepted.
- Malformed (two User headers, two Groups headers, an empty User, control characters, bytes that are not UTF-8, a value longer than 256 bytes): `400`. When the stand-in is off these headers are not looked at, so they are never malformed.
- Groups keep the order in which they were first stated.
- Every request header whose name starts with `x-vm-`, in any letter case, is removed before the request reaches Application code, whether the stand-in is on or off.

### Responses the program itself gives

Checked in this order:

| Condition | Status |
|---|---|
| No `Host` | 400 |
| Sign-in malformed | 400 |
| Not signed in (this includes every request when the stand-in is off) | 401 |
| `Host` is not `<application>.<domain>` for a known Application, or the Application has no serving Version | 404 |
| The Application threw, rejected, answered with something that is not a `Response`, or failed while loading | 500 |

- Sign-in is checked before the Application is looked up, so someone who is not signed in cannot learn which Applications exist.
- These bodies are `text/plain`, between 1 and 200 bytes. The `401` body is the same whatever was asked for. The `500` body is fixed: it holds neither the error's message nor its stack.
- Every response carries `x-vm-request-id`, unique per request.

### What the log records per request

| `event` | Fields |
|---|---|
| `printed` | `request`, `application`, `user`, `level`, `message` |
| `uncaught` | `request`, `application`, `user`, `error` (message and stack) |
| `host-call` | `request` (or null), `application`, `user` (or null), `operation`, `outcome` (`allowed` or `refused`), `reason` (when refused) |
| `request` | `request`, `application` (or null), `version` (or null), `user` (or null), `method`, `path`, `status`; and `static` (`true`) for a request a static file answered, and no other ("Static files: A file's answer") |

- **Every record made while a request is served carries its `request`** (ADR 0028): beside the four above, any other record the program writes on a request's way through it (a Grant set or revoked through the API, a Resource registered, a Version deployed, the platform database failing under an API call, a cookie dropped) has a member `request` with that request's id, the value of the response's `x-vm-request-id`. So everything the log holds about one request is found by one id. A record made outside any request (at start, by a task that runs on its own time such as the writer of Logs or the reader of a Resource's reach) has no `request` member, and nothing else about a record changes.
- `operation` in a `host-call` record is the name the Application's code called, as sent: `query`, `execute`, `sql` (what the SDK sends for every statement; the Operation log entry of that call says `query` or `execute`), `history`, `tx.begin`, `storage.get`, `fetch`, and so on, a name the host does not know included (refused `unknown-operation`).
- `request` in these records is the value of `x-vm-request-id`. `user` is the User's id. `level` is the name of the console method. `path` is the path without the query.
- For a `400` or `401`, `application` and `user` are null. For a `404`, `user` is the signed-in User's id and `application` is null.
- The `request` record is written last for its request, before the response is sent: no record carrying a request's id comes after it, also when the Application left calls unawaited. A `host-call` record is written when the host decides, and an allowed one always names its request.
- A `printed` record from code that runs after its request ended, or while a script loads, has a null `request`.
- "No Application code ran" for a request means: no `printed`, `uncaught` or `host-call` record carries its id.

### What else the log records

Each record is one object a line with `event` and `time_ms`, as above, and the member `request` when it is made while a request is served. A record has one level (see "Which records are written"). A member named `error` or `problem` whose text comes from a failure is text for a person, not compared: nothing reads its words. A member that says it is `null` is written as `null`; one that says it is absent is not written at all. Nothing in these records holds a password, a key, a token or a connection's address with its secret.

| `event` | Level | Written when | Fields |
|---|---|---|---|
| `platform-database` | `info` | at start, once the platform database is open and its structure is in step | `database` (name), `server` (`host:port`), `steps_applied` (the numbers of the steps of structure applied by this start, an array, empty when none), `structure_step` (the number of steps the program knows) |
| `platform-database-created` | `info` | at start, when the platform database did not exist and the program created it | `database`, `server` |
| `platform-database-connection-ended` | `warn` | a connection of the platform database's pool ended with an error while the program ran | `error` (text) |
| `platform-database-failed` | `error` | a read or write of the platform database that a request needed failed (the answer is `503` `unavailable`, or the Dashboard's `503` page); not written for a write that only waits on a lock | `error` (text) |
| `sessions-unavailable` | `error` | the platform database could not be used to find, renew or end a session or a tool credential | `error` (text) |
| `usage-write-failed` | `error` | the write of the counts of requests of Usage failed or did not end in time; those counts are not tried again | `requests` (the number of requests not written), `error` (text) |
| `log-entries-unwritten` | `error` | a batch of Logs entries could not be written (or not within its time); they are counted as dropped and the next entry kept for that Application tells how many | `entries` (the number of entries in the batch), `error` (text) |
| `operation-log-unwritten` | `error` | the Operation log's entry of a `vibe pull` could not be completed once the pull had ended | `resource`, `error` (text) |
| `application-unknown` | `warn` | the program does not know the state of an Application until it is read back: at start, for the Applications that were locked by a write of another program at that moment, and later when the answer of a write to one Application was lost | `applications` (an array of names; present only for the first case, absent in the second), `application` (a name; present only for the second case, absent in the first) |
| `resource-unknown` | `info` | a Resource's registration could not be read back (it is read again at its next use) | `resource`, `error` (text) |
| `own-database-created` | `info` | an Application's own database was created (or finished after an earlier attempt left it half made) | `application`, `database` (its name) |
| `own-database-brought-to-form` | `info` | an own database that was in an earlier form, or had a migration role open, was brought to the form the program expects | `application`, `database`, `form` (the number of the form, an integer) |
| `own-database-not-in-form` | `warn` | at start, an own database could not be brought to the form the program expects; it is not served until it can be | `application`, `problem` (a fixed description) |
| `own-databases-not-checked` | `warn` | at start, the own databases could not be listed to be brought to form | `error` (text) |
| `own-database-failed` | `error` | a Version sent could not be taken by the Application's own database (the answer is `503` `unavailable`) | `application`, `step` (a fixed description of the step that failed), `code` (the SQLSTATE, or `null` when the failure has none) |
| `own-database-unavailable` | `warn` | an Application's own database could not be used for an operation of its code | `application`, `problem` (a fixed description, never anything of the connection) |
| `shared-database-unavailable` | `warn` | a shared database (a Resource) could not be used for an operation of an Application's code | `resource`, `problem` (a fixed description, never anything of the connection) |
| `structure-unreadable` | `error` | the catalogs of a database answered something the program does not read (a newer Postgres, or a defect); the operation is unavailable | `problem` (a fixed description) |
| `history-not-read` | `warn` | the change history of an Application could not be read whole (the answer to its code is unavailable; never a row's values left out) | `application`, `table` (the table whose changes failed; absent when the failure is of the whole read), `problem` (a fixed description) |
| `answer-not-written` | `error` | an answer the gateway makes for an Application's code could not be written as JSON, a defect: the code receives `null` (the SDK names it `unreadable`) | none |
| `storage-busy` | `warn` | a Storage operation was refused because the pool of file threads and its queue were full for the time it may wait | `waiting` (the size of the queue, 64), `threads` (the number of file threads, 8) |
| `storage-threads-left` | `warn` | when the pool of file threads was let go, some did not end | `threads` (how many did not end) |
| `engine-failed` | `error` | the engine could not run an Application's code: either its Version's code could not be loaded or run (`application`, the name), or the engine's thread could not build its runtime (`error`, text) | `application` (a name; only in the first case, absent in the second), `error` (text; only in the second case, absent in the first) |
| `randomness-failed` | `error` | the operating system gave no randomness for something that needed it; the operation is `503` `unavailable` | `for` (what the randomness was for: `a tool credential`, `the OIDC connection` or `a transaction's id`) |
| `oidc-connect-failed` | `warn` | `PUT /v1/oidc` could not prepare the platform's calls to the identity provider (the answer is `503` `unavailable`; nothing was changed) | `error` (text) |
| `tool-credential-ended` | `info` | a tool credential was ended when its renewal at the identity provider came to nothing | `reason` (one of the reasons of `session-ended`: `refused`, `no-refresh-token`, `unreadable-refresh-token`, `no-id-token`, `invalid-id-token`, `another-sub`) |
| `tool-sign-in-ended` | `info` | a sign-in of the tool was ended by the platform after five wrong check codes | `reason` (`wrong-check-codes`) |
| `project-looked-at` | `debug` | only in the local run's own log (`.vibe/local/vibe.log`, not the terminal): a look at the project's files took longer than 50 milliseconds | `entries` (the number of files and folders looked at), `micros` (how long it took, in microseconds) |

### What an Application is handed

- (From the ticket "Static files": a `GET` or `HEAD` that a static file of the serving Version answers is not given to the code at all; everything below is for the requests that are.)
- An Application's code is its serving Version's bundle: a classic script that registers its handler by assigning `globalThis.default = { fetch(request, ctx) { ... } }`. `fetch` may be async and returns a `Response`.
- Every request gets a fresh context. The script's top level runs again for each request, before the handler, **with no request in flight**. Nothing in memory survives from one request to another. The program may also run a script's top level when it starts, equally with no request in flight.
- `request` is a standard `Request`: the method, `http://<host><path-and-query>`, the headers without any `x-vm-*`, and the body.
- **The request's body is not read before the code asks for it or hands it on** (a Storage put can take it as its own, "Storage: Through the SDK"). Sign-in, sharing and every other check still come before the first byte is read. A request whose body the code never reads is answered as the code answers it; the unread body is dropped, and the connection is closed after the answer when the client had not finished sending it. A client that sent `Expect: 100-continue` is told `100 Continue` only when the body is asked for: never before the code runs, and not at all when nobody asks.
- A request whose `content-length` is over 5,368,774,656 bytes (5 GiB and 64 KiB; exactly that is taken) is answered `413` before the code runs (after every other check: a request that is not signed in, not shared with its User, to an Application that is disabled or not there, or with a method the platform does not hand on (`405`) is answered as that, whatever length it states), under `vibe serve` and in the local run (`vibe dev`, and a request `vibe dev` passes on) alike. A body with no stated length that passes that bound, and a body from which no byte arrives for 10 seconds while it is being read, fail the stream the code (or the put) is reading, and the request is then answered by the platform with `413` when the body passed the bound and with `408` when no byte arrived, whatever the code does next. The 10 seconds run only while the platform itself waits for a byte: a body nobody has asked for yet is not read and not timed, however long the code runs; once the code (or a put, or the sending of the body given back) has asked for it, the platform reads a little ahead (at most 4 MiB) and waits for more only while that room is not full, so a body whose reader is itself held back (a response the client is slow to take) is not timed either. The code is not stopped by the failure: its read rejects (a put answers `body-failed`) and it goes on to its end, within the request's time; the platform's `413` or `408` is then sent in place of whatever the code answered. When the response's head had already been sent (the code gave the request's own body back, and the host was sending it), there is no place left for a `413` or `408`: the body being sent is ended early and the connection closed without a clean end. Such a request was given to the Application's code, so it has its log entry ("Logs"), with what the code printed after the failure too, and its records. (No test reads 5 GiB through the code: its CPU limit ends it long before. The bound for a body of no stated length is shown where the host does the reading: the body given back and sent by the host is cut once the request has passed the bound.)
- A request to an Application disabled meanwhile is answered as disabled ("Requests in flight"), also when its body had failed: the `413` or `408` does not take the place of that answer.
- **What the program held for a request's body is given back when the request ends**, whether the code read the body whole, in part or not at all, and whatever it answered: requests one after another whose bodies were not read to their end do not make the program's memory grow (a test may measure the program's resident memory: 200 requests of 4 MiB each, answered without reading, or after reading one chunk, leave it less than 64 MiB above where it was).
- **A response's body that is a body the host itself feeds and the code did not read** — the request's own body given back, a Storage file's body — **is sent by the host itself**: the bytes never enter the Application's memory, the sending goes on after the code has ended (the request's time and CPU limits bound the code, not the sending), and the platform sets `content-length` itself, whatever the code set: to the file's size for a file; for the request's own body given back, to the request's stated `content-length`, and when the request stated none, no `content-length` is set and the body is sent chunked. The request's record and the Application's log entry are written when the response's head is decided, as before: they do not wait for the body's end.
- A body being sent is ended early, and the connection closed without a clean end (so the client can tell, by `content-length`), when the client takes no byte for 30 seconds, when the client goes away, when the Application is disabled ("Requests in flight", within its 1 second), or when the program stops ("Starting and stopping": nothing is promised then). The close does not wait for the client to take what was already on its way to it: the connection is reset, so that a client taking no byte sees the end as soon as one that reads (what it had not yet taken may be lost with it). The limit on one connection's life does not cut a body being sent. The time a body was being sent is not counted in that limit: after the body the connection has its limit as after any answer.
- Any other response body — one the code has begun to read and then gives back, or one the code itself makes (a `ReadableStream` of its own, a `TransformStream`'s output, a string, bytes) — is as before: whole, at most 8 MiB, collected within the request's time; a larger one fails the request as code that throws does (the platform's fixed `500`, the reason in the program's log). A body the code still holds a reader on when it answers (the stream is locked: a read it started and did not release) is not a body it can give back: the request fails as code that throws does, as `new Response` of a locked stream throws in a browser. A body the code cancelled and then gives back is an empty body (`content-length: 0`) or that same failure, never the client's bytes; cancelling the request's body does not ask for it, and neither does a read after the cancel (no `100 Continue`, no byte taken from the client).
- **How a response is framed is the platform's, never the code's.** `content-length`, `transfer-encoding`, `connection`, `keep-alive`, `upgrade`, `te` and `trailer` set by the code on its response are not sent: the platform sends the length of the body it has, or sends it chunked, whatever the code said. A response whose code set `content-length: 5` over a body of 10 bytes arrives as those 10 bytes with `content-length: 10`, and the next request on the same connection is answered as its own (a length that lied would let one Application's bytes be read as the answer to the next request on a connection a proxy shares between Users).
- **An answer that has no body on the wire has none whatever the code answered**: the answer to a `HEAD`, and one whose status is `204` or `304` (however the code came to such a status with a body). Nothing of a body is sent, a `204` carries no `content-length`, a body given back is not asked for (the request's own is dropped as an unread one is; a file's is closed), and the next request on the same connection is answered as its own. The answer to a `HEAD` carries the `content-length` the code gave it when that is a number ("Storage: Reading part of a file, and reading on a condition"), and none otherwise; what a `304` carries is not promised.
- `ctx` is frozen. `ctx.user()` returns a frozen `{ id: string, groups: string[] }`: the User of the request in flight, as the host knows it. Called when the request is over, it throws an `Error` whose message starts with `no request in flight`.
- What the Application prints with `console.log` / `info` / `warn` / `error` / `debug` appears as `printed` records: one for each call, in the order of the calls, however many and however fast (a request that prints 5,000 lines in one turn has 5,000 records, in order; code that prints faster than the log is written waits for it, as it always did).
- **A client that goes away while the code runs does not end the code.** The request runs on to its own end as if the client were there (its time and CPU limits bound it): its operations happen and have their `host-call` records and Operation log entries, what it prints has its `printed` records, a write it makes after the client left is kept, and its transactions end with it. Only a body being sent is ended early (above).

### The raw host interface

The SDK wraps this later; Application authors never write it by hand. Fixture Applications use it directly.

- `env.VM.invoke(operation, args)` returns a Promise of either `{ ok: <value> }` or `{ refused: { refusal: { reason: <string>, ... }, fix: <string> } }`. It does not reject for a refusal.
- The host decides who is asking from the request in flight, read on entry. Nothing the Application passes, sets or overwrites changes that.
- An operation may also fail without being refused: `{ error: { kind: <string>, ... } }`. See "Operations on a shared database".
- Operation `whoami` (no arguments) answers `{ ok: { user: { id, groups }, application: <name>, version: <number>, request: <request id> } }`.
- Called with no request in flight (at the top level while loading, or from a timer or a kept reference after the request ended): refused with reason `no-request`. Code left running after its request may also simply never run; what must not happen is a call that is allowed.
- An operation the host does not know: refused with reason `unknown-operation`.
- Outbound `fetch` from Application code is refused (it rejects) until the ticket on outbound calls.

### Refusal reasons

Kebab-case strings, the same everywhere a refusal is reported (to Application code, in the log, later in the Operation log and in the tool's output). Known so far: `no-request`, `unknown-operation`, `not-own-database`, `not-declared`, `not-registered`, `declared-lower`, `no-grant`, `log-unavailable`; and, from the ticket on a write whose answer is lost, `grants-unknown`. Later tickets added `application-disabled` and, for an outbound request, `not-https`, `platform-itself`, `host-not-listed` and `address-not-allowed` (their sections say when). The whole set is what the SDK's type `Refusal` names, and a test holds the two equal (`blackbox/tests/structure_facts.rs`).

## The platform database (ticket: Applications and their Versions live in the platform database)

- The program keeps everything it must remember in the platform database named by `VIBE_DATABASE_URL`. If that database does not exist the program creates it. It creates its tables at first start and brings an older platform database up to date at start, in place.
- Stopping the program and starting it again against the same platform database loses nothing: Applications, Contributors, Versions and which Version is serving are as they were.
- Two tests' programs on the same Postgres instance with different platform databases do not see each other.

## The platform's API (ticket: Applications and their Versions live in the platform database)

Served at `api.<domain>`; letter case and a port in `Host` are ignored, as for Applications. Requests and answers are JSON. The caller is a signed-in User, by the same sign-in as everywhere (for now the stand-in). The checks for a missing `Host`, a malformed sign-in and not being signed in are the ones in "Responses the program itself gives", with their plain-text bodies, and come before everything below, whatever the request's path or body. Requests to the API have `request` records like any other, with `application` and `version` null.

An answer that is not a success is:

```json
{ "error": { "reason": "<kebab-case>", "message": "<a sentence a Coding agent can act on>" } }
```

| Status | When | `reason` |
|---|---|---|
| 400 | The body is not the JSON asked for | `malformed` |
| 400 | An Application name that is not a lower-case DNS label of 1 to 63 characters (letters, digits and hyphens; it may start with a digit; not starting or ending with a hyphen), or that starts with `xn--` | `invalid-name` |
| 400 | An Application name that is exactly one of the platform's own (`apis` or `my-api` are fine) | `reserved-name` |
| 403 | The User is not a Contributor of the Application | `not-a-contributor` |
| 403 | The request is for Platform administrators and the User is not one | `not-an-administrator` |
| 404 | No such Application, Version or path | `not-found` |
| 405 | A path the API has, with a method it does not have there. `HEAD` and `OPTIONS` are such methods on every path of the API (`HEAD` is not answered as `GET`), **after who is calling and who may**: someone not signed in is `401` first, and on a path whose methods are all for Platform administrators (the administrators' paths, and `/v1/resources`, whose `POST` is theirs: every method but `GET` there, `HEAD` and `OPTIONS` included) someone who is not one is `403` `not-an-administrator` first, as for any other method; only a Platform administrator (or, on a path of every User, any signed-in User) is told `405`. The answer carries an `allow` header listing the methods the path has, separated by `, ` (never `HEAD` or `OPTIONS`; their order is not promised); no other answer of the API carries `allow` | `method-not-allowed` |
| 409 | The Application's name is taken | `name-taken` |
| 409 | A Version's migrations do not continue the Application's earlier ones | `migrations-diverged` |
| 413 | A body larger than 16 MiB (exactly 16 MiB is accepted) | `too-large` |
| 422 | A Version's migration failed in the database | `migration-failed` |
| 422 | A Version's migration breaks a rule of the platform's | `migration-refused` |
| 408 | The body did not arrive in time | `timed-out` |
| 503 | The platform database cannot be reached or did not answer in time | `unavailable` |

When several apply, the first of these wins: `too-large`, `not-an-administrator`, `not-found`, `method-not-allowed`, `not-a-contributor`, `malformed`, then the rest. `not-an-administrator` comes before `not-found` so that someone who is not a Platform administrator learns nothing from an administrators' path. So someone who is not a Contributor learns nothing about whether their body was well formed.

### How a request is read

- **A body is a JSON object with the members its request names and no other** ("JSON, wherever the program writes or reads it: Reading is strict"). A missing or wrongly typed member, a member the request does not have (also one the platform sets, like `created_by` or `number`), a key given twice, a body that is not an object, a body with anything after the object, an empty body where one is asked for, or JSON that does not parse is `400` `malformed`, whatever the `content-type`, and the refused request changes nothing. The message names the member and the place, never a value.
- **A request that takes no body, or an optional one, takes none: an empty one (or only white space) or `{}`, and nothing else.** That is `POST /v1/tool-credentials` and `POST /v1/applications/<name>/disable` and `.../enable`: a body with a member, or one that is not an object, is `400` `malformed`. A request of no body at all (`GET`, `DELETE`, and `PUT /v1/outbound-hosts/<entry>`) does not look at one.
- **A list in a body that holds more than 100 entries is `400` `malformed`** (`add` and `remove` of a change of Contributors or of whom an Application is shared with, "Contributors and sharing"): a longer list is refused as it is read, and no request makes the program hold it.
- **A query is read the same way on every path of the API that has parameters** (an Application's Versions and logs, the Operation log, the administrators' lists and Grants by Group). `+` is a space in every name and value (a plus is written `%2B`), the `after` and `request` of an Application's logs included; a `%` that is not followed by two hexadecimal digits, or an escape that does not make UTF-8, anywhere in the query, in a parameter the path does not name too, is `400` `malformed`; a parameter the path names, given twice, is `400` `malformed`; a parameter the path does not name is ignored whatever it holds (given twice too). A path that has no parameters does not look at a query.
- **A body is read whole, to a bound and within a time, before the path's method is looked at** (after who is calling, and before who may: `413` and `408` come before `403`, as the table above orders them). At most 16 MiB (`413` `too-large`; exactly 16 MiB is read) from a signed-in User; at most 64 KiB (`413` `too-large`) from anyone who is not signed in or who sends the setup credential, on every path (`GET /v1/installation` and `POST /v1/tool-sign-ins` among them), and from anyone, signed in or not, on these paths of the Resources and their Grants: `/v1/resources`, `/v1/resources/<name>`, `/v1/resources/<name>/grants`, `/v1/resources/<name>/grants/<group>`, `/v1/resources/<name>/connection`, `/v1/resources/<name>/location`, `/v1/admin/resources`, `/v1/admin/resources/<name>` and `/v1/admin/grants`. `/v1/resources/<name>/structure` is not one of them: 16 MiB like any other. A body has 30 seconds to arrive whole (`408` `timed-out`). A page's form is bounded the same way, at 4 KiB (4096 bytes) within 10 seconds ("The Dashboard"). A request that takes no body has its body bounded all the same. What a list may hold is each list's own bound: 100 entries in a body's list, 100 an administrators' page, 1,000 the entries of a reading of the Operation log or the Versions or the logs of an Application, 1,000 Grants on a Resource, and 5,000 entries of an Application's logs kept.
- **When the operating system gives no randomness for a request's id, the request is refused before any route looks at it**: on the API `503` `unavailable` with `retry-after`, and on a page of the Dashboard or the sign-in address the plain-text `503` ("Unavailable: the sign-in cannot be checked just now. Try again shortly.") with `retry-after`; in both cases nothing is changed (and no `request` record is written: there is no id to write it under).

### Applications

`POST /v1/applications` with `{ "name": "<name>", "description": "<text, optional>" }`. Any signed-in User may. Answers `201` with the Application:

```json
{ "name": "incident-board", "description": "...", "address": "incident-board.<domain>",
  "contributors": [ { "user": "<user id>" } ], "serving_version": null,
  "created_by": "<user id>", "created_at": "<RFC 3339 time>" }
```

The creator is its first Contributor. A `description` of `null` is the same as none. Names are unique in the installation. `description` is null when none was given; `serving_version` is a number, or null before the first Version.

`GET /v1/applications/<name>` answers `200` with the same object. In this ticket every signed-in User may read it; from the ticket on Contributors and sharing on, only who can open it and Platform administrators ("Contributors and sharing", which also adds to the object).

### Versions

`POST /v1/applications/<name>/versions`, by a Contributor, with:

```json
{ "bundle": "<the classic script, as text>",
  "declared_access": { "resources": { "<name>": { "kind": "postgres", "access": "read" } } },
  "git_commit": "<40 hex characters>" }
```

All three fields are required (and, from the ticket "Static files", an optional `static`: "Static files: On the platform's API"). `declared_access.resources` may be an empty object; `kind` is `postgres`; `access` is `structure`, `read` or `write`. `bundle` is any text, and a Version is made only of a bundle that loads ("A Version is made only of a bundle that loads": until that ticket what did not run was still a Version). Answers `201` with the Version, which from then on is the Application's serving Version:

```json
{ "application": "incident-board", "number": 1, "declared_access": { ... }, "git_commit": "...",
  "bundle_sha256": "<hex>", "created_by": "<user id>", "created_at": "<RFC 3339 time>" }
```

- Versions of an Application are numbered 1, 2, 3, ... in the order they were sent. `bundle_sha256` is the SHA-256 of the bundle's UTF-8 bytes.
- A Version is immutable: `GET /v1/applications/<name>/versions/<number>` answers the same object for ever, whatever is sent later. Which Version serves is a fact about the Application (`serving_version`), not about the Version.
- `GET /v1/applications/<name>/versions` answers `{ "versions": [ ... ] }`, oldest first. (Who may read Versions: "Contributors and sharing: On the platform's API".)
- Once the `201` has been received, every new request to the Application is served by the new Version. Requests already in flight finish on the Version they started on.
- A bundle that loads and then fails in a request is a Version; that request gets the fixed `500`. A bundle that does not load makes no Version ("A Version is made only of a bundle that loads").

## Resources and Grants (ticket: A User's read of a shared database is authorized and logged)

On the platform's API. Writing is for Platform administrators only; everyone else gets `403 not-an-administrator`.

`POST /v1/resources`, by a Platform administrator:

```json
{ "name": "devops", "kind": "postgres", "description": "...", "owner": "...", "contact": "whom to ask for access",
  "connection": { "host": "...", "port": 5432, "database": "...",
                  "read": { "role": "...", "password": "..." },
                  "write": { "role": "...", "password": "..." } } }
```

`connection.write` is optional (ticket: Write access, and the database role as the boundary). The platform installs nothing in a shared database and never changes role in it: what each login may do there is the Platform administrator's to set with ordinary Postgres privileges.

- A Resource's name is 1 to 63 characters: lower-case letters, digits and underscores, starting with a letter. Otherwise `400 invalid-name`. A taken name is `409 name-taken`. `kind` is `postgres`.
- `name`, `kind`, `description`, `owner`, `contact` and `connection` with its `read` login are required.
- Answers `201` with `{ "name", "kind", "description", "owner", "contact", "created_by", "created_at" }`.
- **No answer of the API, no log record and no error message ever holds a Resource's password**, and none holds its host, port, database or role either.
- Registering does not connect to the database (the ticket on Resources in full adds that check).

`GET /v1/resources/<name>` and `GET /v1/resources` (`{ "resources": [ ... ] }`, by name): the same object, for every signed-in User. A Resource's existence, description and whom to ask are visible to all; nothing else is.

`POST /v1/resources/<name>/grants`, by a Platform administrator, with `{ "group": "<Group>", "access": "structure" | "read" | "write" }`: sets that Group's Grant on the Resource, replacing the level if the Group already had one. Answers `200` with `{ "resource", "group", "access" }`. A Group is 1 to 256 bytes with no control characters, compared exactly; anything else, or an unknown `access`, is `400 malformed`.

`GET /v1/resources/<name>/grants`, by a Platform administrator: `{ "grants": [ { "group", "access" } ] }`, by Group.

A Grant holds in every Application: nothing is set up per Application.

## Operations on a shared database (same ticket)

Through the raw host interface:

```js
env.VM.invoke("query", { resource: "devops", sql: "select id, title from incidents where open = $1", params: [true] })
```

- `sql` is one statement. `params` is optional; each is `null`, a string, a number or a boolean, and is sent to Postgres as text for the server to interpret.
- The operation needs Access level `read`. It runs in a read-only transaction as the Resource's read login, so a statement that writes fails in the database.
- Answer when it ran: `{ ok: { columns: ["id", "title"], rows: [[1, "..."], ...], row_count: 2 } }`. A value is `null`, a boolean, a number (for `int2`, `int4`, `float4`, `float8`), parsed JSON (for `json`, `jsonb`), and otherwise the text Postgres prints for it (so `int8`, `numeric`, timestamps and `uuid` are strings). The SDK ticket may refine this.
- Answer when Postgres refused or failed the statement: `{ error: { kind: "database", code: "<SQLSTATE>", message: "<Postgres's message>" } }`.
- A result of more than 10,000 rows or 8 MiB, or a statement running longer than 10 seconds, is ended: `{ error: { kind: "limit", limit: "rows" | "bytes" | "time" } }`. (The ticket on limits makes these settable.)
- Malformed arguments (arguments that are not an object; `resource` or `sql` missing or not a string; `params` not an array; a param that is an object or an array): `{ error: { kind: "malformed", message } }`, and nothing reaches any database. An argument the operation does not take (a member not named here, for `query`, `execute` and `sql` alike) is `malformed` too, and nothing reaches any database: the host reads an operation's arguments strictly, as the section on reading says.
- A shared database that cannot be reached or refuses the Resource's login: `{ error: { kind: "unavailable" } }`, with nothing about the connection in it.
- The program preserves the database's `TimeZone` and requests ISO output for `DateStyle` at the start of each transaction, preserving the database's date input order (chosen by the agent). This also applies to raw operations.

### Who is allowed

Decided by the host from the request in flight, the serving Version's Declared access, and the Grants of the User's Groups; never from anything the Application passes. Checked in this order, the first that applies refuses:

| Reason | When | Also in `refusal` |
|---|---|---|
| `no-request` | No request in flight | |
| `not-declared` | The Version does not declare a Resource of this name (whether or not one is registered) | `resource` |
| `not-registered` | Declared, but no such Resource is registered | `resource` |
| `declared-lower` | Declared at a level below what the operation needs | `resource`, `declared`, `needed` |
| `no-grant` | No Group of the User holds a Grant at the level needed | `resource`, `user`, `needed`, `held` (the highest level the User's Groups hold, or null), `contact` |
| `grants-unknown` | In place of the check of the Grant: the program cannot tell now which Grants are on the Resource ("A write whose answer is lost") | `resource` |
| `log-unavailable` | The Operation log entry could not be written | `resource` |

- `fix` is a sentence a Coding agent can act on. For `no-grant` it names the Resource's contact.
- A User holds the highest level any of their Groups is granted. `structure` < `read` < `write`.
- A Grant written or changed applies to every operation decided after it: from the next request at the latest, and also to the later operations of a request already in flight.
- The program decides from what it holds in memory (Applications, Versions, Resources, Grants, and from the ticket on Contributors and sharing each Application's two lists), which it keeps exactly in step with the platform database it alone writes. So while the platform database cannot be reached, Applications are still routed and operations are still decided; what cannot be logged is refused. What "in step" means when the answer of a write is lost: "A write whose answer is lost".
- A refused or malformed operation sends nothing to the shared database.

## The Operation log (same ticket)

- Every `query` operation, allowed or refused, has one entry, written to the platform database **before** the statement is sent to the shared database and completed when it ends. If the entry cannot be written the operation is refused with `log-unavailable` and the statement is not sent. An operation refused for another reason keeps that reason: when its entry cannot be written it is answered, once the program has stopped waiting for the entry, with its own refusal (`no-grant` stays `no-grant`), and the program's log has an `operation-log-failed` record.
- `GET /v1/operation-log`, by a Platform administrator: `{ "entries": [ ... ] }`, oldest first. `?limit=<n>` gives the newest `n` (1 to 1000, default 100), still oldest first; any other value is `400 malformed`.

```json
{ "id": 17, "time": "<RFC 3339>", "request": "<request id or null>", "user": "<user id or null>",
  "application": "incident-board", "version": 2, "resource": "devops", "operation": "query",
  "statement": "select id, title from incidents where open = $1",
  "outcome": "allowed" | "refused" | "failed" | "unfinished",
  "reason": "<refusal reason, when refused>", "error": "<SQLSTATE, or the limit, when failed>",
  "rows": 2, "duration_ms": 3 }
```

- `statement` is the statement **without its values**: every constant written into the SQL text is replaced by a placeholder, and parameters are never recorded. A statement that cannot be parsed is recorded as `"<unparsed>"`. No field of any entry holds a value from a statement, a parameter, or a row.
- `reason` and `error` are null when they do not apply. For a `failed` entry `error` is the SQLSTATE, the limit's name, or `unavailable`. `rows` is null unless the statement ran to its end; `duration_ms` is null unless the statement was sent. `outcome` is `unfinished` while it runs, and stays so if the program died meanwhile.
- A malformed operation has no entry. `whoami` is not an operation on a Resource and has none.
- An entry for a refusal made with no request in flight is written beside the answer, not before it, and may be dropped when the program is saturated; the program's log then has an `operations-busy` record.
- The program's own log still gets its `host-call` record for each call, as before. It records the Authorization decision at the moment of the call: a malformed call is `refused` with reason `malformed`; a call later refused with `log-unavailable` was recorded as `allowed`.

## Lower seam: the Authorization decision (same ticket)

The one place tests go below the program's outside in this ticket (spec, Testing Decisions). A crate `authz` under `crates/`, depending on nothing, with exactly this interface; its tests live in `crates/authz/tests/` and are written by the test agent.

```rust
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AccessLevel { Structure, Read, Write }

#[derive(Clone, Copy, Debug)]
pub struct Grant<'a> { pub group: &'a str, pub level: AccessLevel }

#[derive(Clone, Copy, Debug)]
pub struct Question<'a> {
    /// Is there a request in flight?
    pub request_in_flight: bool,
    /// The Groups of the User whose request it is.
    pub groups: &'a [&'a str],
    /// What the serving Version declares for the Resource asked for, if anything.
    pub declared: Option<AccessLevel>,
    /// Is a Resource of that name registered?
    pub registered: bool,
    /// The Grants on that Resource.
    pub grants: &'a [Grant<'a>],
    /// The level the operation needs.
    pub needed: AccessLevel,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision { Allow, Refuse(Reason) }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    NoRequest,
    NotDeclared,
    NotRegistered,
    DeclaredLower { declared: AccessLevel, needed: AccessLevel },
    NoGrant { held: Option<AccessLevel>, needed: AccessLevel },
}

pub fn decide(question: &Question<'_>) -> Decision;
```

The order of checks is the order of the table in "Who is allowed". It knows nothing of HTTP, Postgres or V8.

## Writing to a shared database, and the role as the boundary (ticket: Write access, and the database role as the boundary)

```js
env.VM.invoke("execute", { resource: "devops", sql: "update incidents set open = false where id = $1 returning id", params: [7] })
```

- `execute` needs Access level `write`: the Version must declare the Resource at `write` (else `declared-lower`) and a Group of the User must hold a Grant at `write` (else `no-grant`, with `held` and `needed`). Arguments and malformed arguments are as for `query`.
- It runs in one read-write transaction as the Resource's **write** login, committed when the statement succeeds and rolled back when it fails or a limit ends it.
- Answer: `{ ok: { columns, rows, row_count, rows_affected } }`. `rows` are what `RETURNING` gave (empty without it); `rows_affected` is Postgres's count for the statement.
- On a Resource registered without a write login: `{ error: { kind: "read-only-resource" } }`; nothing is sent. Its Operation log entry is `failed` with error `read-only-resource`.
- A `SELECT` through `execute` is allowed: it runs as the write login, and `rows` are its rows.
- Order for any operation: who is allowed (a refusal) first, then `read-only-resource`, then the statement check, then the database.
- The row and byte limits count the rows `RETURNING` gives.
- SQL that holds no statement is `kind-not-allowed`; a statement longer than 1 MiB is `unparsed`.
- `query` is unchanged: `read`, the read login, a read-only transaction, whatever the User's and the Version's levels are.
- In the Operation log, `operation` is `execute`, and `rows` is the rows affected. A failed `execute` records the SQLSTATE; a statement that never reached the database records why.

### The login is the boundary

Each Access level has its own connections, logged in directly as that level's login. The program never issues `SET ROLE` or `SET SESSION AUTHORIZATION`, and connections are never shared between levels or Resources. Whatever Application SQL does:

- `current_user` and `session_user` are the level's login in every operation, and no statement of an operation at `read` changes a row, a table or a sequence in the shared database, also when the read login itself would be allowed to write.
- Nothing one operation leaves in its session reaches a later operation: settings, the search path, temporary tables, prepared statements, cursors, session advisory locks, `LISTEN`. A connection that cannot be shown clean is closed, not reused.
- The limits of "Operations on a shared database" hold whatever settings Application SQL changes.

These must hold in the database itself. Tests assert them on the shared database, not on the statement check below.

### The identity label

The host's first statement in each transaction on a shared database sets three transaction-local settings, readable by Application SQL and by the database owner's own triggers: `vm.user` (the User's id), `vm.application`, `vm.request`. They are a label: Application SQL can overwrite them inside its own transaction, and nothing on the platform relies on them. They are gone when the transaction ends.

### The statement check

Before a statement is sent, the host parses it with Postgres's own parser and refuses what the platform never needs. This is hygiene, not the boundary: SQL exists that passes it and still does what it tries to stop (`docs/research/what-postgres-sees.md`).

- Allowed: exactly one statement that is a `SELECT`, `INSERT`, `UPDATE` or `DELETE`, with or without `WITH` and `RETURNING`.
- Refused: several statements; a statement that cannot be parsed; every other kind (`MERGE`, `CREATE`/`ALTER`/`DROP`, `TRUNCATE`, `SET`/`RESET`, `DO`, `CALL`, `COPY`, `EXPLAIN`, `PREPARE`/`EXECUTE`/`DEALLOCATE`, `LISTEN`/`NOTIFY`, `LOCK`, transaction control, `SELECT ... INTO`, and the rest); a call, anywhere in the statement, of `set_config`, `pg_terminate_backend`, `pg_cancel_backend`, `pg_notify`, `pg_reload_conf`, `query_to_xml` and its family, `dblink` and its family, the large-object functions (`lo_*`), the server file functions (`pg_read_file`, `pg_read_binary_file`, `pg_ls_dir`, `pg_stat_file`); a reference to `pg_authid`, `pg_shadow` or `pg_stat_activity`. A family is every function whose name starts with `query_to_xml`, `dblink` or `lo_`. Names are matched as Postgres resolves them: in any letter case, quoted, or qualified with `pg_catalog`. A listed name that is only inside a string, a comment or an alias is not a call or a reference.
- Answer: `{ error: { kind: "statement", reason: "several-statements" | "unparsed" | "kind-not-allowed" | "function-not-allowed" | "relation-not-allowed", message } }`. Nothing is sent to the shared database.
- The Operation log entry has outcome `failed` and `error` `statement`; its `statement` is recorded without values as always (`<unparsed>` when it could not be parsed).
- This replaces what the first ticket did with a statement that cannot be parsed: it is no longer sent for Postgres to refuse.

## The Application's own database (ticket: An Application's own database)

### Migrations travel with the Version

`POST /v1/applications/<name>/versions` takes one more field, optional:

```json
"migrations": [ { "name": "0000_first_tables", "sql": "<the file drizzle-kit generated, as text>" }, ... ]
```

- The list is the Application's whole history of migrations, in order, as `drizzle-kit` generates them (statements separated by its `--> statement-breakpoint` line). A name is 1 to 200 characters of letters, digits, `_` and `-`, unique in the list. Otherwise `400 malformed`, which is checked before `migrations-diverged`. A migration's `sha256` is of its text's UTF-8 bytes.
- A Version's list must begin with exactly the previous Version's list (same names, same text) and may add to it. Otherwise `409 migrations-diverged`, and nothing changes. Leaving the field out means an empty list.
- The Version's record gains `"migrations": [ { "name", "sha256" } ]`.

### What happens when a Version is sent

1. With an Application's first Version, the platform creates the Application's own database on the platform's Postgres instance, whether or not there are migrations.
2. The migrations not yet applied are applied, in order, in **one transaction**, by the platform; the platform runs no `drizzle-kit` and no Node.
3. Only then is the Version recorded and made the serving one, and the `201` answered.

If a migration fails: the transaction is rolled back, so the own database is exactly as before; no Version is recorded and no number is used up; the previous Version goes on serving; the answer is

```json
{ "error": { "reason": "migration-failed", "message": "...", "migration": "<name>",
             "code": "<SQLSTATE>", "database_message": "<Postgres's message>" } }
```

with status `422`.

### What it looks like in Postgres

For an Application the platform numbers `n`, with `<p>` the platform database's name:

- database `<p>_app_<n>`, whose comment is `vibe application <name>`;
- role `<p>_app_<n>_owner`: applies migrations and owns what they make (and, from the ticket "The Change history is kept out of a Contributor's reach" on, nothing of the platform's: see that section for the third role);
- role `<p>_app_<n>_runtime`: what Application code runs as. It owns nothing. It may read and change rows in the tables the migrations made (`SELECT`, `INSERT`, `UPDATE`, `DELETE`, and use of their sequences), in tables made by later migrations too, and nothing else: it cannot create, alter or drop anything, not even temporary tables; it cannot `TRUNCATE`; it is a member of no other role; it cannot connect to the platform database or to any other Application's own database, and no other Application's roles can connect to this one.
- The schema `vm` in an own database is the platform's: it may hold the platform's own tables and functions, which the runtime role cannot change. Everything the Application's migrations make is its own, by default in `public`.
- Their passwords are the platform's own and never appear in an answer, a log record or an error message.
- The platform needs only what `VIBE_DATABASE_URL`'s role was promised: creating databases and roles. It does not need a superuser.
- What this does not close, because a role without superuser cannot close it or because it is the Application's own affair: every role of a Postgres instance may connect to `postgres` and `template1` unless the instance's owner revokes that; a role may change its own settings (`ALTER ROLE ... SET`) and create large objects; and a migration is the Contributors' own code, so one that creates a function running with its owner's rights gives the Application whatever that function does. The platform does not defend an Application's own database against its own Contributors.
- If an Application's first Version fails in a migration, the own database may already exist, empty. A sequence a failed migration advanced stays advanced, as in any Postgres transaction.

### Operations on the own database

`query` and `execute` take a target and an actor:

```js
env.VM.invoke("query",   { own: true, as: "user",        sql, params })
env.VM.invoke("execute", { own: true, as: "application", sql, params })
env.VM.invoke("query",   { resource: "devops", sql, params })          // as before; `as` defaults to "user"
```

- Exactly one of `own: true` and `resource` names the target; both or neither is `malformed`, and so is an `own` that is not exactly `true`. `as` is `"user"` (the default) or `"application"`; anything else is `malformed`.
- On the own database no Declared access and no Grant is needed: being served the Application is enough. Both actors are allowed whenever a request is in flight.
- **Acting as the Application is only for the own database.** `as: "application"` with a `resource` is refused with `not-own-database` (`refusal.resource` names it), whatever is declared or granted: Grants are held by Users. It is checked right after `no-request`, before anything about the Resource.
- Everything else is as on a shared database: `query` runs in a read-only transaction and `execute` in a read-write one, as the runtime role; one statement; the statement check; the limits; the answers and errors; a connection returned only clean.
- The identity label has a fourth setting, `vm.actor`: `user` or `application`. `vm.user` is the User in flight for both actors. It stays a label here too; what cannot be forged is `vm.identity()` ("Identity and Change history in the own database").
- Before an Application's first Version there is no own database; there is also no Version to serve, so no operation can reach that state.

### The operation `sql`

`env.VM.invoke("sql", args)` is the operation the SDK sends for every statement (ADR 0031): the SDK does not read SQL to tell a read from a write, the host does. `args` are those of `query` and `execute` (the target and actor above, `tx`, `sql`, `params`, `values`), read as for them.

- **The host classifies a text that parses as exactly one statement.** When it is one `SELECT` (with or without `WITH`, a set operation of selects, a `VALUES` list or a `TABLE` statement) the call is a `query`; any other statement is an `execute`, and so is a text of several statements (a caller with only `read` Access who sends `select 1; delete from t` is refused `declared-lower` or `no-grant`, as for `execute`). A text Postgres cannot parse, or longer than 1 MiB, is classified by its first token that is not a comment among its first 4 KiB (a prefix the scanner cannot read, a literal open at the cut, is an `execute`): `select`, `with` or `(` is a `query` (and fails at the database with its syntax error, as a `query` does), anything else, an empty text included, is an `execute`.
- **From there on the call is the operation it was classified as, in every respect**: the Access level it needs (`read` for a `query`, `write` for an `execute`; so a statement that writes, sent as `sql` to a Resource declared at `read`, is refused `declared-lower`), the Authorization decision and its order, the statement check, the transaction it runs in, the limits, the answer. Its Operation log entry says `query` or `execute`, never `sql`, and holds the statement without values as for them.
- **The program's log** has one `host-call` record for the call, as for any operation, whose `operation` is `sql` (not `query` or `execute`) with the call's `outcome` and, when refused, its `reason`. A `query` or an `execute` sent as such is recorded under its own name, as before.
- A host that does not know `sql` (one older than the SDK) refuses it as any operation it does not know: `unknown-operation`. Deploy the platform before the Applications whose SDK sends `sql`; a Version already deployed carries the SDK it was built with and goes on sending `query` and `execute`, which are accepted as before.

### In the Operation log

Every entry gains `"actor": "user" | "application"` and `"own_database": true | false`. For the own database `resource` is null. `user` is the User in flight for both actors.

### The Authorization decision

The interface of `authz` gains the actor and the own database:

```rust
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Actor { User, Application }

pub struct Question<'a> {
    pub request_in_flight: bool,
    /// Who the operation acts as.
    pub actor: Actor,
    /// Is the target the Application's own database? When true, `declared`,
    /// `registered`, `grants` and `groups` do not matter.
    pub own_database: bool,
    pub groups: &'a [&'a str],
    pub declared: Option<AccessLevel>,
    pub registered: bool,
    pub grants: &'a [Grant<'a>],
    pub needed: AccessLevel,
}

pub enum Reason { NoRequest, NotOwnDatabase, NotDeclared, NotRegistered, DeclaredLower { .. }, NoGrant { .. } }
```

Order: `NoRequest`; then the own database is allowed; then `NotOwnDatabase` for `Actor::Application` on a Resource; then the rest as before.

## Identity and Change history in the own database (ticket: Identity in the own database, and Change history)

The platform keeps its own things in the schema `vm` of every own database, from the moment the database is made. Three of them are part of this contract: the function `vm.identity()`, the table `vm.history`, and the setting `vm.ctx`. The rest of the schema is the platform's own affair and may change.

### Identity

For every operation on the own database the host attaches who the operation is for, before the Application's statement runs, in a way Application SQL can read and cannot make.

- `SELECT * FROM vm.identity()` gives one row: `user_id` (the User in flight), `application`, `actor` (`user` or `application`), `request`. All are text. It works in `query` and in `execute`, for both actors.
- When no identity is attached, or what is attached does not verify, `vm.identity()` raises an error with SQLSTATE `VM001`. It never answers with an empty or made-up identity.
- The attached identity lives in the transaction-local setting `vm.ctx`, as opaque text. Application SQL may read it. It is bound to the transaction it was attached in: the same text set in any other transaction, on the same connection or another, does not verify.
- Only the host can attach. Whatever the runtime role sends (setting `vm.ctx` or any other setting, calling any function in `vm` with any arguments, anything else), `vm.identity()` afterwards gives the identity the host attached to that transaction, or raises `VM001`.
- What the platform keeps secret for this is in tables of schema `vm` that the runtime role cannot read, and nowhere else in the own database.
- The label of "Operations on the own database" (`vm.user`, `vm.application`, `vm.request`, `vm.actor`) is still set, and is still only a label.

### Change history

(Since the ticket "The Change history lives in the platform database, shipped from an outbox" these rows are kept in the platform database's `change_history`, not in `vm.history`, and are read through the operation `history`: see "The Change history in the platform database". What a change records is as described here.)

Every table an Application's migrations make, in any schema but `vm`, is captured from the end of the migration that made it, with nothing done by the Contributor. Each row inserted, updated or deleted leaves one row in `vm.history`, written in the same transaction as the change:

| Column | Type | What |
|---|---|---|
| `id` | `bigint` | Increasing in the order the changes were recorded. |
| `at` | `timestamptz` | When the change was made. |
| `schema_name`, `table_name` | `text` | The table. |
| `kind` | `text` | `insert`, `update` or `delete`. |
| `key` | `jsonb` | The row's primary key as `{ "<column>": value, ... }`, as it was before the change (for an insert: of the new row). Null for a table without a primary key. |
| `old` | `jsonb` | The whole row before, as `to_jsonb` gives it. Null for an insert. |
| `new` | `jsonb` | The whole row after. Null for a delete. |
| `changed` | `jsonb` | For an update: the names of the columns whose value differs, as an array, in the table's column order; empty when none does. Null for an insert and a delete. |
| `user_id` | `text` | The User in flight, for both actors. |
| `application` | `text` | The Application. |
| `actor` | `text` | `user`, `application` or `migration`. |
| `request` | `text` | The request's id, as in the Operation log. Null for `migration`. |
| `migration` | `text` | For `migration`: the migration's name. Null otherwise. |

- A statement that changes many rows leaves one history row per changed row. A row changed because of another (a cascading delete, an `ON CONFLICT DO UPDATE`) is recorded like any other, under the same identity.
- A change that is rolled back leaves no history row; a history row is never left for a change that did not happen.
- Rows a migration changes in a table that an earlier migration made are recorded with `actor` `migration`, `user_id` the Contributor who sent the Version, the migration's name, and no request. Rows a migration puts into a table it makes itself are not recorded: that table's history begins when the migration ends.
- The runtime role may read `vm.history` (`SELECT`), so an Application can show its own history through `query`, under the usual limits. Whoever can use the Application can therefore read its history, as ADR 0005 says.

### A change with no identity fails

A row of a captured table cannot be inserted, updated or deleted, by any role, in a transaction with no verifiable identity: the statement fails with SQLSTATE `VM001`, nothing is changed and nothing is recorded. (A superuser, and the role that owns the tables, can still switch the capture itself off; for what Application code can make of the owner's rights, see "What a migration leaves behind".) There is no history row "made by nobody". Through the host this cannot happen to an Application; if it did, the answer would be the usual `{ error: { kind: "database", code: "VM001", ... } }`.

### What the runtime role cannot do

These hold in the database itself, for anyone logged in as, or become, the runtime role, with or without the statement check. Tests assert them there.

- Make `vm.identity()` answer anything but what the host attached: not by forging `vm.ctx`, not by replaying a `vm.ctx` read in another transaction, not by calling whatever the host calls to attach.
- Read what the platform keeps secret in `vm`.
- Stop the capture: disable, drop or replace a capture trigger or any function in `vm`; change `session_replication_role`; `TRUNCATE` a captured table or `vm.history`.
- Insert, update or delete a row of `vm.history`, other than by changing a captured row.
- Create anything in `vm`, or anything anywhere that is found before `vm`'s or the catalog's own names.

It can read: `vm.identity()`, `vm.ctx`, `vm.history`.

### The server log

With statement logging fully on in the own database (`log_statement = all`, `log_min_duration_statement = 0`, parameters logged whole), the Postgres server log gives its reader nothing to attach an identity with:

- no value the platform keeps secret in `vm` appears in it, whole or as the hex or base64 of it;
- sending again what the log shows the host sent, as the runtime role, in another transaction, attaches nothing: `vm.identity()` raises `VM001` or the statement itself fails.

### What this does not close

(Closed by the ticket "The Change history is kept out of a Contributor's reach"; what follows is how it stood before.)

A migration is the Contributors' own code and runs as the role that owns the database (ADR 0013), `vm` included. A migration can therefore read the platform's secret, change `vm.history` and remove the capture. The platform records every migration's text (`vm.migrations`), so this is visible afterwards, not prevented.

## The SDK (ticket: The SDK: a typed Manifest and Trusted context, queried with Drizzle)

From this ticket on, an Application is a TypeScript project written with the SDK and Drizzle (ADR 0012, ADR 0014), built into the one classic script of "What an Application is handed". New fixture Applications are written this way; the raw host interface stays what the SDK itself is built on.

### Where things are, and what the gate needs

- The SDK is the npm package `@vm/sdk`, in `sdk/`. It has `drizzle-orm` as a peer dependency (0.45 or later, below 1.0).
- The repository root is an npm workspace (`package.json`, `package-lock.json`): `sdk`, the type tests in `blackbox/sdk-types`, and the fixture projects under `blackbox/fixtures/sdk/`. One `node_modules` at the root, so there is one copy of `drizzle-orm`.
- The gate needs Node 22 or later and `npm`. It runs `npm ci` when the lock file is newer than `node_modules`, then `npm test` at the root (the type tests, and the SDK's own checks), before `cargo test`. The black-box tests build their fixture projects with the SDK's tooling (below) and send the result to the real program.

### A project

A project is these files (the section "A project: the template, creating one and checking one" says what a new one holds besides):

```
manifest.ts                    export default defineManifest({ ... })
src/index.ts                   export default defineApp(manifest, { fetch(request, ctx) { ... } })
src/db/schema.ts               the own database's structure, as a Drizzle schema (optional)
resources/<name>/schema.ts     a shared database's structure, as a Drizzle schema (pulled; hand-written until pull exists)
resources/<name>/relations.ts  its Drizzle relations (optional)
resources/<name>/index.ts      the generated link, below
tsconfig.json                  with "paths": { "@vm/own-structure": ["./src/db/schema.ts"] }
```

The generated link from a Resource's name to its structure is exactly this file, with the name filled in (and without the `relations` lines when there is no `relations.ts`):

```ts
// Generated. Do not edit.
import type * as schema from "./schema.ts";
import type * as relations from "./relations.ts";

declare module "@vm/sdk" {
  interface SharedStructures {
    "devops": typeof schema & typeof relations;
  }
}
```

### The Manifest

```ts
import { defineManifest } from "@vm/sdk";
export default defineManifest({
  name: "incident-board",
  description: "Open incidents, for the people on call.",
  resources: { devops: { kind: "postgres", access: "read" } },
});
```

- `name`: as the API takes an Application's name. `description`: a string. `resources`: each `{ kind: "postgres", access: "read" | "write" }`; `structure` is not something an Application declares. `static` (optional, from the ticket "Static files"): `{ directory, notFound? }`, the folder of the project whose files the Application serves ("Static files: The Manifest").
- The argument of `defineManifest` must be a **plain literal**: object literals with plain or quoted keys, string literals, numbers, booleans, `null`, arrays, and `as const`. No identifier, call, spread, computed key, shorthand property or template with a substitution. The file may hold other code; it is never run.

### The tooling

`@vm/sdk` ships a Node program for the build side. It is what the tool's deploy will call; nothing of it is in an Application's bundle.

- `node <sdk>/tooling/main.js manifest <project directory>` reads `manifest.ts` **without running it or anything it imports**, and prints on standard output, exit code 0:

  ```json
  { "name": "incident-board", "description": "...", "declared_access": { "resources": { "devops": { "kind": "postgres", "access": "read" } } } }
  ```

  `declared_access` is exactly what `POST /v1/applications/<name>/versions` takes. A Manifest with `static` also has `"static": { "directory", "not_found" }` in the answer, and only then ("Static files: The Manifest").
- A Manifest that cannot be taken: exit code 2, and on standard output `{ "error": { "reason", "message", "file", "line", "column" } }`. Reasons: `manifest-missing` (no `manifest.ts`, or no `defineManifest(...)` call in it, or more than one); `manifest-not-literal` (the message says what was found and where, and that the Manifest must be a plain literal because the platform reads it without running code); `manifest-invalid` (a plain literal of the wrong shape: the message names the field). `line` and `column` start at 1 and point at the offending expression; they are `null` when there is nothing to point at (no file, no call). `file` is always the path of `manifest.ts`, as it was looked for.
- `node <sdk>/tooling/main.js bundle <project directory>` prints the Application's bundle on standard output, exit code 0: one classic script with no `import` and no `export`, which assigns `globalThis.default`, containing the Application, the SDK's runtime, Drizzle and the structures. A project that does not build: exit code 2 and `{ "error": { "reason": "build-failed", "message", "errors": [ { "file", "line", "message" } ] } }`. `bundle` does not type-check; that is `tsc`'s job.
- Any other failure: exit code 1 and a message on standard error.

### What Application code is given

```ts
import { defineApp, PlatformError } from "@vm/sdk";
import manifest from "../manifest.ts";

export default defineApp(manifest, {
  async fetch(request, ctx) {
    const user = ctx.user();                    // { id, groups, db(name), ownDb() }
    const open = await user.db("devops").select().from(incidents).where(eq(incidents.open, true));
    await user.ownDb().insert(notes).values({ incident: 1, text: "seen" });   // as the User
    await ctx.app().ownDb().update(counters).set({ n: sql`${counters.n} + 1` }); // as the Application
    return Response.json(open);
  },
});
```

- `ctx.user()`: the User of the request in flight. `id: string`, `groups: readonly string[]`. (The sign-in ticket adds the email and the display name.)
- `ctx.user().db(name)`: a shared database declared in the Manifest, as the User. `ctx.user().ownDb()`: the own database, as the User. `ctx.app().ownDb()`: the own database, as the Application. In the types `ctx.app()` has nothing else. At run time `ctx.app().db(name)` exists all the same, so that code forced past the types gets the host's refusal `not-own-database` and its fix, not a `TypeError`.
- A handle is a Drizzle database (`drizzle-orm/pg-proxy`), typed with that database's structure, relational queries (`db.query.<table>`) included.
- **Every statement Drizzle sends is exactly one host operation**, named `sql`, with `resource: <name>` or `own: true`, and `as: "user"` or `"application"` (the raw interface's `query` and `execute` stay as they are). The SDK does not read the statement: the host classifies it (see "The operation `sql`" below) as a read, which it decides and logs as a `query`, or a write, which it decides and logs as an `execute`. So each shows as one Operation log entry, `query` for a `select` (also one that begins with `with` and whose main statement is a `select`, and a set operation of selects such as `union`) and `execute` otherwise, with the statement Drizzle built, without values. The program's log has one `host-call` record for it, whose `operation` is `sql`, not `query` or `execute`.
- The handles offer no raw SQL: there is no `execute` on them. (Drizzle's `sql` fragments inside a typed query remain, as ADR 0012 says; the database role is the boundary, not the types.) `transaction` comes with its own ticket.
- A context holds no identity. Application code gets a context only in `fetch`, so it has no handle at the top level. A handle kept and used after its request is over would be refused by the host with `no-request`. The fresh context is discarded at the end of the request. A timer there cannot report a result to a later request, so a black-box test cannot demonstrate that rejection.

### Values

Rows come back as Drizzle's column types promise, and values written through Drizzle come back equal. At least:

| Postgres | Drizzle column | In Application code |
|---|---|---|
| `integer`, `smallint`, `serial` | `integer()`, `smallint()`, `serial()` | number |
| `bigint` | `bigint({ mode: "bigint" })` | `BigInt`, exact beyond 2^53 |
| `bigint` | `bigint({ mode: "number" })` | number |
| `numeric` | `numeric()` | string, every digit kept |
| `numeric`, `bigint` nested under relational `with:` | `numeric()`, `bigint({ mode: "bigint" })` | exact string and `BigInt` respectively, including trailing fractional zeros for `numeric` |
| `real`, `double precision` | `real()`, `doublePrecision()` | number |
| `boolean` | `boolean()` | boolean |
| `text`, `varchar`, `uuid` | `text()`, `varchar()`, `uuid()` | string |
| `timestamp`, `timestamptz` | `timestamp()`, `timestamp({ withTimezone: true })` | `Date`, the same instant to the millisecond, whatever the database's `TimeZone` |
| the same | `{ mode: "string" }` | the text Postgres prints |
| `date` | `date()` | `"YYYY-MM-DD"` |
| `date`, `timestamp`, `timestamptz` in BC or at `infinity` or `-infinity`; `timestamptz` with seconds in its offset | string modes | Postgres text, including the suffix or offset |
| the same exceptional values | `Date` modes | correct instant to the millisecond or a rejected operation (`PlatformError`, `unreadable`); always reject infinities |
| `json`, `jsonb` | `json()`, `jsonb()` | the value: object, array, string, number, boolean or null, each as itself (a JSON string `"123"` stays the string `"123"`) |
| `text[]`, `integer[]` and other arrays | `.array()` | array; elements with commas, quotes, backslashes, braces, empty strings and nulls intact |
| `timestamp[]`, `bigint[]` | `.array()` | each SQL NULL stays `null`, other elements as above |
| any, null | | `null` |

The same holds for parameters: in `values(...)`, `set(...)` and `where(...)`, and for what `returning()` gives.

The SDK's peer dependency admits only the tested Drizzle release (`0.45.4`). The SDK checks in the gate identify any missing driver internals by name. Negative SDK type cases specify the TypeScript diagnostic code.

For this the raw interface gained one optional argument; its answers without it are unchanged:

- `query`, `execute` and `sql` take `values: "text"`. With it, every non-null value in `rows` is the text Postgres printed, as a string, and the answer gains `"types": [<the type OID of each column>, ...]`, numbers in the order of `columns`. The SDK asks for this on every operation and reads the values as Drizzle's columns expect them.
- Any other `values` (another string, not a string, `null`) is `{ error: { kind: "malformed", ... } }`.

### Refusals and failures

The SDK has one error class, `PlatformError` (exported from `@vm/sdk`; an `Error`). Everything an operation can end in other than an answer rejects with one: a refusal, a failure, and an answer the SDK cannot read. There are no classes `Refused` and `OperationFailed`.

- `error instanceof PlatformError` is true in Application code, also for an operation made through Drizzle (the SDK takes Drizzle's own error wrapper off); `error.name` is `"PlatformError"`.
- `error.code` is a word: the host's `reason` when the host refused the operation, the host's `error.kind` when it failed (`database`, `statement`, `limit`, `unavailable`, `invalid-key`, `transaction-aborted`, ...), or one of the SDK's own two, `unreadable` and `unknown` (below). `error.refused` is `true` for a refusal and `false` for a failure and for `unreadable`; for `unknown` it is what the platform said. `PlatformError.is(error, "no-grant", ...)` is true when `error` is a `PlatformError` of one of those codes.
- `error.detail` is what the host said of that code, as the host gave it: the whole `refusal` object (`reason` and its details) for a refusal, the whole `error` object (`kind` and its details) for a failure, members the SDK does not read included. `error.fix` is the sentence that says what to do, for a refusal, and `undefined` for a failure. `error.sqlstate` is the SQLSTATE when `code` is `database`, and `undefined` otherwise.
- `error.message` is `"<reason>: <fix>"` for a refusal. For a failure it names the kind (and the SQLSTATE and the database's message when it has them); no test compares more of it.
- **`unreadable`**: the platform answered the operation with something this contract does not promise (an answer that is not the shape of its operation, a member of the wrong type, a word of a set of the contract that it is not in). The operation rejects with `code` `unreadable`, `refused` `false`, and a message that says what could not be read; the SDK does not go on with a guess (no empty rows, no values left as text). It reaches the code as itself, not inside Drizzle's "Failed query" error. This is reachable only from a host that answers wrongly, so no black-box test shows it: `sdk/check.js` holds it.
- **`unknown`**: the platform refused or failed an operation with a word this SDK does not know (a platform newer than the SDK), or with one it knows but without the members the contract gives it. The operation still rejects as the platform said: `refused` is what the platform said (`true` for a refusal, so that an escaping one is still the `403`), `error.detail` has `word` (what the platform said, or `null`) and `raw` (its object). Also held by `sdk/check.js`.
- Application code cannot make a `PlatformError`: `new PlatformError(...)` is a compile error, and at run time it throws a `TypeError`.
- A refusal that escapes `fetch` (a `PlatformError` with `refused` `true`) becomes the response `403` with `content-type: application/json` and the body `{ "refusal": { ... }, "fix": "..." }`. A `PlatformError` that is not a refusal and escapes `fetch` is an uncaught error like any other: the program's fixed `500`.
- What `JSON.stringify(error)` gives for a `PlatformError` is not promised.

### The types

The types are guidance for the Coding agent, not the boundary (ADR 0014). These are compile errors, and the tests assert the compiler's words, because a Coding agent reads them:

- `ctx.user().db("payroll")` when the Manifest does not declare `payroll`: the message lists the declared names (`... is not assignable to parameter of type '"devops" | "hr"'`).
- `insert`, `update` or `delete` through a handle declared at `read`: the message contains `'devops' is declared at 'read' in manifest.ts. Declare it at 'write' to change rows.`
- `ctx.user().db("devops")` when `devops` is declared and its structure has no generated link: using the handle fails with a message that contains `The structure of 'devops' has not been pulled.`
- `ctx.app().db(...)`: `Property 'db' does not exist on type 'ActingAsApplication'.`
- `new PlatformError(...)`: the constructor is private.
- `execute` on any handle: it does not exist.
- A context cannot be made by Application code from an object literal.

Forced past the types (a cast), each of these still ends at the host: `not-declared`, `declared-lower`, `not-own-database`.

## Transactions (ticket: Transactions through the SDK)

### Through the SDK

```ts
const moved = await ctx.user().ownDb().transaction(async (tx) => {
  const [grace] = await tx.select().from(users).where(eq(users.email, "grace@example.com"));
  await tx.update(tasks).set({ owner: grace.id }).where(eq(tasks.title, "write the spec"));
  await tx.insert(notes).values({ text: "reassigned" });
  return grace.id;
}, { isolationLevel: "serializable" });   // the second argument is optional
```

- Every handle has `transaction`: a shared database, the own database as the User, the own database as the Application. `tx` is a Drizzle database on the same target, with the same types (through a handle declared at `read`, `tx` offers reads only).
- When the callback returns, the transaction is committed and `transaction` resolves to what the callback returned. When it throws or rejects, everything is rolled back and `transaction` rejects with that same error. `tx.rollback()` is Drizzle's: it rolls back and `transaction` rejects with Drizzle's `TransactionRollbackError`, as Drizzle makes it (`error instanceof TransactionRollbackError`; Drizzle 0.45 gives it the `name` `DrizzleError`).
- The second argument is Drizzle's: `isolationLevel` (`read committed`, `repeatable read`, `serializable`) and `accessMode` (`read write`, `read only`). Through a handle declared at `read` the transaction is always read-only. The SDK begins the transaction with `access: "read"` when the handle is declared at `read` or `accessMode` is `read only`, and with `access: "write"` otherwise.
- An answer of `tx.begin` that has no `tx` that is a text is a `PlatformError` of code `unreadable` that rejects `transaction` before the callback runs and before anything else is sent.
- **Nesting is refused.** `tx.transaction(...)` rejects with an `Error` whose message contains `Transactions cannot be nested`, and nothing is sent to the host. It is not in the types of `tx`.
- A commit that cannot be made (a statement in the transaction had failed and the Application went on) rejects with a `PlatformError` of code `transaction-aborted` (`refused` `false`); everything was rolled back.
- Statements go one at a time on the transaction's connection, in the order Application code awaited them.

### Through the raw interface

Three operations and one argument. A transaction belongs to the request that began it.

- `env.VM.invoke("tx.begin", { resource: "devops" | own: true, as, access: "read" | "write", isolation })` answers `{ ok: { tx: "<id>" } }`. `access` is required and is `"read"` or `"write"`; anything else, `"structure"` included, is `malformed`. `isolation` is optional: `"read committed"`, `"repeatable read"` or `"serializable"`; anything else is `malformed`. Without it the transaction has the database's default isolation.
  - It is decided like an operation that needs `access` on that target: the same refusals in the same order (`no-request`, `not-own-database`, `not-declared`, `not-registered`, `declared-lower`, `no-grant`). On the own database both are allowed.
  - `read` begins a read-only transaction: on a shared database as the read login, on the own database as the runtime role. `write` begins a read-write one: the write login (a Resource registered without one answers `read-only-resource` as `execute` does), or the runtime role.
  - It takes one connection from that pool and keeps it until the transaction ends. A pool with none to give within the usual wait answers `unavailable`.
- `query`, `execute` and `sql` take `tx: "<id>"` **instead of** `resource`, `own` and `as` (any of those beside `tx` is `malformed`): the statement runs in that transaction, as its target and actor. Each is still one operation: decided again (a Grant taken away meanwhile refuses it), checked by the statement check, limited, and logged. `execute` in a transaction begun with `access: "read"` is refused as it would be outside (`declared-lower`, `no-grant`), or fails in the database, which refuses the write.
  - **In a transaction begun with `access: "write"`, every statement needs `write`, `query` included.** There a `query` runs as the write login in a read-write transaction, where Postgres would let it write (`with moved as (insert ... returning ...) select ...`); outside a transaction a `query` is held to reading by its read-only transaction. So a User whose Grant is lowered from `write` to `read` while such a transaction is open has its next statement refused `no-grant` with `needed` `write`, whether it is a `query` or an `execute`. The Operation log entry still says `query`.
- `env.VM.invoke("tx.commit", { tx })` and `env.VM.invoke("tx.rollback", { tx })` answer `{ ok: {} }` and end the transaction. Neither is decided again: a commit keeps what was allowed when it was done. A `tx` that is missing or not a string is `malformed`, here and on `query`, `execute` and `sql`. Committing a transaction in which a statement had failed rolls it back and answers `{ error: { kind: "transaction-aborted", message } }`.
- An id that is not an open transaction **of the request in flight** answers `{ error: { kind: "no-transaction", message } }`, for every one of `query`, `execute`, `sql`, `tx.commit` and `tx.rollback`: never begun, already ended, ended by the host, or begun by another request. The answer does not say which. An id is opaque and cannot be guessed. Such a use has no Operation log entry: nothing was touched (the program's log has its `host-call` record).
- A statement that Postgres refuses leaves the transaction open and aborted, as Postgres does: later statements fail with SQLSTATE `25P02` until it is rolled back.

### What the host does on its own

- **The request ends** (its response is sent, or it fails): every transaction it left open is rolled back. Nothing it did is kept. A statement still running in one at that moment is cancelled; its Operation log entry is `failed` with `error` `request-ended`. (From the ticket on limits per request a request ended at its own limits ends this way too, and a statement outside a transaction is given up as one inside is.)
- **The cap.** A transaction may be open for 10 seconds. Past that the host ends it: the statement running is cancelled, everything is rolled back, and every later use of the id answers `no-transaction`. A statement in a transaction is also cut at the transaction's remaining time (`{ error: { kind: "limit", limit: "time" } }`).
- **A statement the host ends** for a limit (rows, bytes, time) ends its transaction too: rolled back, then `no-transaction`.
- **At most 4 transactions open at once per request.** A fifth `tx.begin` answers `{ error: { kind: "limit", limit: "transactions" } }`.
- **At most 16 Application transactions across the program**, counting from reservation before checkout through settlement, across own and shared databases together. After the request's own limit, a begin finding all places taken answers `unavailable` without waiting for a transaction to end (`begin` failed, `error` `unavailable`, null `transaction`). An own database's runtime pool has five connections so one request holding four transactions leaves room for another request's query. These bounds are chosen by the agent: four full requests and one spare connection per own pool.
- One transaction takes at most 64 waiting commands beside the one running. An excess command answers `unavailable` without execution or an Operation log entry; it leaves the transaction usable. Ending a request releases its handles, queues and queued arguments after cancellation and rollback. Repeated requests leaving full queues behind must reuse memory.
- When Postgres closed an idle connection, the host may replace it once before any successful setup reply. Connecting, authenticating and starting the replacement transaction share the original begin deadline. This never retries an Application statement or a `COMMIT`. If the Operation log cannot be started inside a transaction the operation is refused `log-unavailable`; an unlogged commit rolls back. A serializable `COMMIT` rejected by Postgres answers `database` with code `40001`, is logged as failed with that code and ends the transaction.
- If a reused connection fails partway through `statement-time` and replacement authentication is still waiting at the original deadline, `tx.begin` answers `unavailable` without waiting another `statement-time`. A later begin can use the pool again.
- A connection goes back to its pool only after its transaction is over and it is clean, as for any operation; otherwise it is closed. Two requests never share a transaction's connection: between a transaction's begin and its end, its connection runs nothing but that transaction's statements.

### Identity, the Operation log and the Change history

- The label, and on the own database the attached identity, are set once when the transaction begins and hold for all of it: `vm.identity()` answers the same in every statement, and every change is in the Change history with the User, the Application, the actor and the request, as outside a transaction.
- Every Operation log entry gains `"transaction": "<id>" | null`. Each statement in a transaction has its own entry, as before. `tx.begin`, `tx.commit` and `tx.rollback` have entries too, with `operation` `begin`, `commit` and `rollback`, `statement` the same word, and `rows` null; a refused `tx.begin` is logged like any refusal, with `transaction` null. A rollback the host makes on its own has a `rollback` entry with `outcome` `allowed` whose `error` says why: `request-ended`, `time` or the limit's name. A commit of an aborted transaction is `failed` with `error` `transaction-aborted`. A `tx.begin` that could not begin is `failed` with `transaction` null and `error` `transactions` (the fifth at once) or `unavailable` (no connection to give). A use of `tx` with no request in flight is refused `no-request` and has no entry, since no target is known.
- The id in the Operation log is the id Application code holds. Knowing an id gives nothing: it works only inside the request that began it.

## The platform's part of an own database is out of a migration's reach (ticket: The Change history is kept out of a Contributor's reach)

ADR 0017. A migration is a Contributor's code. From this ticket on it cannot read or change what the platform keeps in the own database, cannot end the platform's transaction, and cannot leave a table without its capture. This section replaces what earlier sections say of the role `_owner`, and "What this does not close" under "Identity and Change history in the own database".

### Three roles

For an Application the platform numbers `n`, with `<p>` the platform database's name:

- `<p>_app_<n>_platform`: the platform's own role for this database. It owns the database and the schema `vm` with everything in it.
- `<p>_app_<n>_owner`: what migrations run as. It owns what the migrations make and nothing else. **It cannot log in** (`rolcanlogin` false) except while the platform is applying migrations, and **no password a migration gave it is ever good**: see "The migration role's password" below.
- `<p>_app_<n>_runtime`: as before.
- The platform still needs only `CREATEDB` and `CREATEROLE`.
- An own database in the earlier form (its `vm` owned by `_owner`) is brought to this form when the program starts, before it serves; its history, its keys and its tables' rows are unchanged.

### What a migration cannot do

Each of these, in a migration's text, fails in the database: the answer is `422 migration-failed` with the SQLSTATE given, nothing the Version's migrations did is kept, and the keys, the history, the record of migrations and the capture are as before.

- Read `vm.keys` (`42501`).
- Insert, update, delete or truncate `vm.history` or the platform's record of migrations (`vm.migrations`); lock them; put a rule, a trigger or a child table on them (`42501`).
- Create, replace, alter, rename, take over or drop anything in `vm`, or `vm` itself; move a table into it (`42501`).
- Become the platform's role or the runtime role, give itself their rights or theirs to another, change the database's settings or owner (`42501`, or another refusal of Postgres's own; a few such attempts Postgres answers with a warning and does nothing, and then the Version applies and the platform's part is as before).
- A migration may change the migration role's own password or settings (Postgres lets any role); it is not refused and is of no use: the platform sets what it needs each time, and see "The migration role's password" below.
- Make a trigger of its own that calls a function of `vm` (`42501`): the capture's functions are the platform's alone to attach. So a capture trigger that a migration drops cannot be made again by it, in the right form or with old and new exchanged.
- `TRUNCATE` a table that has history, directly, through `CASCADE` or through a partition (`VM002`; the message says to `DELETE`, which is recorded).

It can still read `vm.history`, and `vm.identity()`, which during a migration answers the Contributor who sent the Version as `user_id`, `actor` `migration` and no request.

Whatever else a migration tries that Postgres refuses to a role without superuser (temporary objects, untrusted languages and extensions, event triggers, publications of all tables, the server's files, other sessions, the statistics), the Version fails or applies as Postgres decides, and either way the platform's part is as before.

### How migrations are sent, and what is refused before anything is sent

- The platform splits each migration at `drizzle-kit`'s breakpoint lines and then into single statements with its own Postgres parser, and sends them one at a time.
- A Version is refused with `422` and

  ```json
  { "error": { "reason": "migration-refused", "rule": "<kebab-case>", "message": "<what was found, where, and what to do instead>", "migration": "<name>" } }
  ```

  when a rule of the platform's is broken. When several are broken the answer names one of them. `migration` is the migration whose text broke the rule, or after which the check failed. Nothing is kept, no Version is recorded, the previous Version goes on serving, exactly as for `migration-failed`. In the order of "The platform's API", `migration-refused` stands where `migration-failed` does.
- Rules checked on the text, before any statement of any migration is sent:
  - `transaction-control`: a statement that begins, ends, chains, prepares or savepoints a transaction (`BEGIN`, `START TRANSACTION`, `COMMIT`, `END`, `ROLLBACK`, `ABORT`, `COMMIT AND CHAIN`, `ROLLBACK AND CHAIN`, `PREPARE TRANSACTION`, `COMMIT PREPARED`, `ROLLBACK PREPARED`, `SAVEPOINT`, `RELEASE`, `ROLLBACK TO`). The word inside a string, a comment, a dollar-quoted body or an identifier is not one.
  - `unparseable`: text the parser cannot read. The message gives Postgres's own words and the line of the migration.
  - `copy-stream`: `COPY ... FROM STDIN` or `COPY ... TO STDOUT`. A migration is sent statement by statement and has no stream to give or take; rows are put in with `INSERT`.
- A `DO` block or a procedure that tries to commit fails in the database (`2D000`), which is `migration-failed`.

### What is checked before a Version's migrations are committed

After the last migration's last statement, and before the commit, the platform makes sure nothing of the migration's can still run, then checks. A broken rule is `migration-refused`:

- `capture-changed`: a capture trigger that existed before one of the Version's migrations (the capture of a table is made at the end of the migration that makes the table) was disabled, dropped or renamed during a later one, **also when it was put back** (disable, change rows, enable). The message names the table. (A migration that drops one and tries to make it again fails at that statement with `42501`, which is `migration-failed`.)
- `capture-missing`: a table outside `vm` is without its whole capture at the end, or carries another trigger that calls a function of `vm`.
- `deferrable`: a trigger or a constraint that is `DEFERRABLE`. Their work would run at the commit, after the checks. (A constraint that failed when made immediate is `migration-failed` with its own SQLSTATE.)
- `json-cast`: a cast from one of the Application's types to `json` or `jsonb` whose function is not Postgres's own. Postgres would call it inside the capture, with the platform's rights.
- `in-vm`: an extension, or any object the platform did not make, in schema `vm` (`CREATE EXTENSION hstore SCHEMA vm` is allowed by Postgres to this role).
- `security-definer`, `index-code`, `type-code`: see "What a migration leaves behind" below.

A cursor left open `WITH HOLD` is closed by the platform before the checks; its query never runs, and the Version applies.

A cast of the `json-cast` kind followed by a change of a captured table in the same Version may also end as `migration-failed` with `VM003` (below): whichever comes first.

### The capture itself

- A row of a table with a column named `t`, `vm_row`, `vm_new` or `vm_old`, of any type, is recorded whole, like any row.
- What is recorded does not depend on the writer's session settings: with `extra_float_digits`, `TimeZone`, `IntervalStyle`, `DateStyle` or `bytea_output` set otherwise in the transaction that writes (a migration can set them; the runtime role can through its own role settings), the history row holds every digit, and times with the offset `+00:00`.
- While a cast of the `json-cast` kind exists, every change of a captured table fails with `VM003`, whoever makes it. (A migration that makes one is refused, so this is seen only if one was made otherwise.)
- A virtual generated column (Postgres 18) is recorded as null: it holds no data of its own, and the capture computes nothing. Postgres itself refuses one that calls a function of the Application's.

### The migration role's password

A migration can give the migration role a password (`ALTER ROLE CURRENT_USER PASSWORD '...'`), hoping to log in as the owner of the Application's tables once the migrations are committed.

- No login as `_owner` with a password a migration set ever succeeds: not while the Version is being applied, not after it is accepted or refused, **not when the platform is held up or stopped between committing the migrations and closing the role**. From the commit on, the role has no password.
- When closing the role is held up (the platform's `ALTER ROLE` waits on a lock, or fails), the Version is still answered as its migrations ended, at most 15 seconds after their commit; the role is closed before the own database is next used, and the program's log has an `own-database-migration-role-not-closed` record naming the Application.
- When the program is stopped while a Version's migrations are being applied: nothing of the Version is kept (or all of it, if the commit was made); at the next start, before the program serves, `_owner` cannot log in and has no session; the same Version can be sent again.
- When the client that sent the Version goes away before the answer: the same, without a restart. Within 15 seconds `_owner` cannot log in and has no session, and the migrations were applied whole or not at all.
- At most 8 Versions are being applied at once in the program, whoever sent them and whether or not their senders still wait. One more is answered `503 unavailable` at once and nothing of it is kept; it can be sent again.
- Two first Versions of one Application sent at once: one own database and one set of roles are made; each is answered `201` or with a refusal of "The platform's API" (`migrations-diverged` when their lists differ), never `500`; those accepted are numbered 1 and 2; `_owner` cannot log in afterwards.

### What a migration leaves behind

Code a migration leaves in the database can run later with the migration role's rights, though the role cannot log in: Postgres runs a `SECURITY DEFINER` function as its owner, and it runs the triggers, constraints and index expressions of a table as the table's owner while it carries out a foreign key's `ON DELETE` or `ON UPDATE` action, analyzes the table or refreshes a materialized view (`docs/research/change-history-out-of-reach.md`, part F). As the owner such code could switch the capture off, change rows and switch it on again, with no migration running. The platform holds run time to what it holds a migration to.

**Refused when the migration is applied** (`migration-refused`, checked before the commit with the other rules):

- `security-definer`: a function or a procedure of the migrations' marked `SECURITY DEFINER`, in any schema. The message names it and says the runtime role may already read and write every table the migrations make.
- `index-code`: an index (in an expression or in its `WHERE`) or an extended statistic that calls a function a role of the Application's owns (the migration role, or the runtime role where a migration let it create), directly or through an operator, a cast or a domain of theirs (a domain's constraint can be given a function later). Postgres's autovacuum would run it as the owner. The message names the index or statistic and the function. Indexes on Postgres's own functions and operators (`lower(name)`, `(a + b)`, `WHERE deleted_at IS NULL`) are allowed, and on a trusted extension's (`pg_trgm`, `citext`): those belong to a superuser, and no role of the Application's can change them. A function of the Application's that a migration adds to an extension it installed (`ALTER EXTENSION ... ADD FUNCTION`) is still the Application's, and refused.
- `type-code`: a range type whose `subtype_diff` is a function a role of the Application's owns, whether or not a table has a column of it yet. Postgres's autovacuum would run that function as the owner of any table with such a column, with no index on it. The message names the type and the function, and says that `subtype_diff` may be left out or be one of Postgres's own (`float8mi`, `int4range_subdiff`). A range type with no `subtype_diff`, or with one that belongs to a superuser, is allowed, and so are Postgres's own range types. The function may come from an earlier migration or an earlier Version than the type.

**Checked before every commit that could carry a change.** On the own database, an `execute` outside a transaction, and the commit of a transaction begun with `access: "write"`, end like this: the host makes deferred constraints immediate, closes every cursor (one declared `WITH HOLD` never runs its query), and checks that **the statement or the transaction changed neither the structure of a table nor the capture on one**. If it did:

- everything the statement or the transaction did is rolled back, what it did to the structure and the capture included;
- the answer is `{ error: { kind: "database", code: "VM004", message } }`, from `execute` or from `tx.commit` (through the SDK: a `PlatformError` of code `database` with that code as its `sqlstate`); the message says that an Application's structure changes in migrations only;
- the Operation log entry (of the `execute`, or of the `commit`) is `failed` with `error` `VM004`; the transaction is over, as after any commit.

At the least these are such a change, whoever's rights the statement that made them ran with, whoever comes to own what it made, and however it came to run:

- a capture trigger disabled, dropped or renamed, **also when it was put back** in the same transaction;
- a table (outside `vm`) made, dropped, renamed or moved to another schema;
- a column added, dropped, or given another type;
- a trigger or a constraint made that is `DEFERRABLE`;
- a partition attached or detached.

The platform refuses more than these: whatever takes a lock on a table, an index, a view or a sequence that reading and writing rows does not need is answered the same way. That is every change of a definition, and also `LOCK TABLE` in a mode stronger than `ROW EXCLUSIVE`, `ANALYZE`, and the refresh of a materialized view, when a function of the Application's does them. At run time an Application reads and writes rows; everything else is a migration's. What reading and writing rows brings with it is as before: a foreign key's cascade with the Application's own triggers and constraints, functions that read and write rows, `SELECT ... FOR UPDATE`, sequences, `ON CONFLICT`, any isolation level.

A `query` outside such a transaction is in a read-only transaction, where Postgres itself refuses such a change (`25006`). A lock or an `ANALYZE` that Postgres allows there changes nothing and ends with the `query`; it is let through.

This is the host's doing, on every connection it gives an Application; the runtime role's password is the host's alone.

**What something else changed.** A change made by something that is not a transaction of the host's (a way nobody foresaw; a superuser or somebody else with the database's own rights) cannot be rolled back by the platform. It is found and said:

- The platform keeps, in the platform database, what the structure and the capture of each own database were when the last Version's migrations ended, and compares: when it first uses the own database after the program starts (so also a change made while the program was not running is found); when a Version is sent, before its migrations are applied; and with a write, whenever the last comparison is 30 seconds old or older. When it finds them otherwise, it
  - writes an Operation log entry: `operation` and `statement` `capture-check`, `outcome` `failed`, `error` `changed-outside`, `application`, `own_database` true, `actor` `platform`, and null `user`, `request`, `resource`, `transaction`, `rows`;
  - writes a `capture-changed-outside` record to the program's log, with `application` and `tables`: the tables, as `"<schema>.<table>"`, whose structure or capture is not what it was (one that was dropped or made is named too);
  - puts the capture back whole on every table: a capture trigger found disabled is enabled, one missing is made, a table found without capture is given it. A table the platform may not put the capture on, because it belongs to a role that is not the Application's migration role (a superuser made it there), is left as it is and named in the record's `uncaptured` (an array like `tables`, empty otherwise); while it is there, a Version with migrations to apply is refused `capture-missing`, naming it, and a Version with none to apply is accepted;
  - and goes on from what it now finds.
- The write that finds it may itself be answered `VM004` and rolled back. The next write is not, and is recorded in the history. A Version that finds it is applied as it would have been.
- One change is said once: not again at the next write, nor after a restart. And it is never lost: the entry and what the platform keeps are written together, so when the entry cannot be written, nothing is kept and the change is found and said at the next occasion.
- A comparison that cannot be made or finished now (the own database does not answer in time, a lock is in the way of putting the capture back) leaves an `own-database-not-compared` record with `application` in the program's log, is made again at the next occasion (a start, a Version, or a write 30 seconds or more after it), and holds no operation up for more than 20 seconds; the operation then goes on as it would have. The same holds while the entry cannot be written: the operation or the Version that found the change is answered as it would have been.
- A Version's migrations and what the platform keeps of them are two databases' affairs. Whenever the program is stopped between them, or keeping fails after the commit (the program's log then has `own-database-structure-not-kept` with `application`, and the Version is still answered `201`), nothing false is said afterwards and nothing true is lost: after a stop before the commit, nothing is found changed and the Version can be sent again; after a stop or a failure after the commit, nothing is found changed either, and a change made outside later is found as always. (After a stop after the commit the Version itself may not be recorded; sent again, it is accepted, its migrations being applied already.)
- Ordinary maintenance is not a change: after `VACUUM (FREEZE, ANALYZE)`, `VACUUM FULL` (of a table, of the catalogs), `REINDEX`, `CLUSTER` and `ANALYZE` by a superuser, no such entry is written and writes go on.
- After the Postgres under the platform is replaced (a restore of a dump, `pg_upgrade`), each own database is found changed once: to the platform it is every table changed at once, the same finding as any above.
- A Version sent while writes are being made does not make them fail: a write is checked against what holds for the Version whose migrations were last committed, and none is answered `VM004` for the Version's own change.

**The platform's own sessions run nothing of the Application's.** Whatever a migration left in `public` or any schema of its own (functions, operators, types of any name), no session the platform opens as `_platform` in the own database calls it: not when the database is brought from an earlier form, not when the keys are read, not when the migration role is closed.

### What this does not close

- A superuser, and whoever else holds the database's own rights outside the platform, can still switch the capture off. The platform says so when it finds it ("What something else changed"); it cannot say which rows were changed meanwhile.
- A materialized view cannot be refreshed at run time: its refresh runs the view's query as the owner and takes a lock that reading and writing rows does not need. It is filled when a migration makes it or refreshes it.
- **A column or a table dropped, and a table replaced under its name,** leave no history row per row: each is one `structure` entry of the table's history, with the Contributor and the migration's name ("Changes of structure that change data"). A table whose rows a migration writes anew is recorded row by row ("A rewrite records each row it changed").
- The Application's own triggers, which a migration may make on its own tables, change rows under the User in flight and are recorded so. That is the Application's behaviour, as any of its code is.
- (Closed by the next ticket: the history is in the platform database.)

## Reading the Change history (ticket: Read a row's Change history through the SDK)

(How a read reaches the host, where the history is kept and what a `structure` entry is: see "The Change history in the platform database", which replaces what this section says of `vm.history` and of `query`.)

An Application reads the Change history of its own database through the SDK, to show who changed what. Nothing restores from it.

```ts
import type { Change } from "@vm/sdk";
import { tasks } from "./db/schema.ts";

const changes: Change<typeof tasks>[] = await ctx.user().ownDb().history(tasks, { id: 7 });
for (const change of changes) {
  change.kind;        // "insert" | "update" | "delete"
  change.old?.title;  // the row before, typed as `select()` types a row of `tasks`; null for an insert
  change.new?.title;  // the row after; null for a delete
  change.changed;     // for an update: the properties whose value differs; null otherwise
  change.userId;      // the User the change was made for
  change.application;
  change.actor;       // "user" | "application" | "migration"
  change.at;          // Date
}
```

### The call

- `history(table, key?, options?)` is on both handles of the own database: `ctx.user().ownDb()` and `ctx.app().ownDb()`. It resolves to an array of `Change<typeof table>`, **newest first**.
- `table` is a table of the own database's structure (a Drizzle table, in any schema; one declared without a schema is read in `public`, where its migrations make it). Anything else throws a `TypeError`.
- Both handles accept only tables exported by `src/db/schema.ts`. An unrelated table is a compile error. At runtime the exported object must match, even for a separately declared lookalike; a mismatch throws `TypeError` before any host call.
- A keyed read finds the same row for equivalent `timestamp`, `numeric`, `uuid`, array and `jsonb` keys. A decimal `before` greater than every stored id includes the newest change. An explicit schema stays authoritative even when visible on `search_path`; omission still means `public`. With a million changes of one table, the host uses the row-key index for a selective read. Record the elapsed time and index evidence.
- For a `jsonb` primary key the SDK sends JSON text to the host. JSON `null`, numbers and booleans name different keys from strings with the same spelling. Pass JSON `null` as a property value (`{ id: null }`); passing `null` as the entire key still fails.
- `key` names one row by its primary key: an object with exactly the table's primary key columns, by their property names in the Drizzle table (`{ id: 7 }`; for a composite key `{ orderId: 3, line: 2 }`). A key with a property missing, or one that is not of the primary key, or given for a table without a primary key, throws a `TypeError` that names the primary key's properties; nothing is sent to the host. A key the types can check (the wrong property, the wrong type of value, for a primary key declared on its column with `.primaryKey()`) is a compile error.
- Without `key` (or with `undefined`), the changes of every row of the table. That is the only way to read the history of a table without a primary key. `null` is not a key: it throws the same `TypeError`, so that a value that was meant to be there and is not does not read the whole table.
- The history is kept under the key the row had **before** each change. A row whose primary key was updated has its earlier changes, and that update, under the old key, and its later ones under the new.
- `options.limit`: how many changes at most; an integer from 1 to 1000, by default 100. Anything else (`null` too; `undefined` is the default) throws a `TypeError`, nothing sent. `options.before`: a change's `id`, a string of decimal digits; only changes older than it are answered. Anything else but `undefined` throws a `TypeError`, nothing sent. With both, an Application pages back through a long history.
- It is not on a shared database's handle (Milestone 1 keeps no Change history there) and not on a transaction's `tx`. Neither has it in its types. Forced past them on a shared handle, it throws an `Error` whose message contains `Change history is kept only in the own database`, and nothing is sent to the host.

### A change

| Property | Type | What |
|---|---|---|
| `id` | `string` | The change's place in the history: `vm.history.id`, as decimal digits. Later changes have greater ids (compare as numbers, or use `before`). |
| `at` | `Date` | When the change was made. |
| `kind` | `"insert" \| "update" \| "delete"` | |
| `old` | the table's row, or `null` | The whole row before; `null` for an insert. |
| `new` | the table's row, or `null` | The whole row after; `null` for a delete. |
| `changed` | `string[] \| null` | For an update, the properties whose value differs, in the order the Drizzle table declares them; `null` for an insert and a delete. |
| `userId` | `string` | The User in flight when the change was made, whichever the actor; for `migration`, the Contributor who sent the Version. |
| `application` | `string` | |
| `actor` | `"user" \| "application" \| "migration"` | |
| `request` | `string \| null` | The request's id, as in the Operation log; `null` for `migration`. |
| `migration` | `string \| null` | The migration's name, for `migration`; `null` otherwise. |

- `old` and `new` are rows exactly as `select()` from that table gives them: the same properties, and each value as "The SDK: Values" promises for its column (a `bigint({ mode: "bigint" })` exact beyond 2^53, a `timestamp` a `Date`, a `numeric` a string with every digit, `jsonb` the value, an array an array). A row read from the history equals the row a `select()` gave at that time.
- **They are read in the table's present shape.** A column a later migration dropped is not shown; a column added later is `null` in rows from before it; a renamed column is `null` under its new name in rows from before the rename. In `changed`, a column the Drizzle table does not declare (one the table no longer has) is given by its database name, after the others. A value that no longer fits its column's present type (a later migration changed the type and the old value does not cast to it) makes a read whose answer would hold it fail whole with a `PlatformError` of code `database` (its one Operation log entry is `failed`, with the SQLSTATE as `error`): the Application cannot read that part of the table's history through the SDK until the structure fits again (a read whose `limit` and `before` keep such a change out of the answer is not touched by it). What is stored is never changed by this; a `query` on `vm.history` through the raw interface still shows it.

### An operation like any other

- Each `history(...)` call is exactly one host operation: a `query` on the own database, as the handle's actor, for the request in flight. It has one Operation log entry (`operation` `query`, `resource` null, the actor, `outcome`, `rows` the number of changes answered) whose `statement` reads from `vm.history` and holds no value: not the key, not the limit.
- It is decided and limited as any `query`: with no request in flight it is refused `no-request` (rejects with a `PlatformError` of code `no-request`), should such code ever run (through the SDK it does not: once the response is given, neither a timer nor the continuation of an awaited call runs, so no black-box test shows this); the limits on rows, bytes and time apply (a `PlatformError` of code `limit`).
- Whoever can use the Application can read all of its history through it, as the Application's code decides (ADR 0005). The history says who changed a row; it does not restrict who may read that.

### Only its own, and only to read

- The history an Application reads is its own database's. There is nothing by which Application code can name another Application's own database: `own: true` is always the database of the Application in flight. Two Applications with a table of the same name and a row of the same key each read only their own changes.
- The SDK has no call that writes, changes or deletes history, and exports no table object for `vm.history`. An Application that declares `vm.history` as a Drizzle table of its own and inserts, updates or deletes through it gets a `PlatformError` of code `database` with `sqlstate` `42501` (the runtime role may only read it), and the history is unchanged. So is one that does the same through the raw interface.

## The Change history in the platform database (ticket: The Change history lives in the platform database, shipped from an outbox)

ADR 0017, second slice. The Change history is no longer kept in the Application's own database. This section replaces what earlier sections say of the table `vm.history`, of reading it with `query`, and of how `history(...)` reaches the host; what they say of what a change records (its columns, one row per changed row, the identity, rolled-back changes, migrations' changes) holds as before.

### Where it is kept

- **In the own database there is no `vm.history`**: for every role, a statement that names it fails with `42P01`. The capture writes each change, in the same transaction as the change, to the outbox, the table `vm.outbox`. Its columns are the platform's own affair, and only the platform's role can read or change it (the tests, as the Postgres administrator, only count its rows: it is empty once everything committed has been shipped). For the migration role and the runtime role, reading it, writing it, locking it or truncating it fails with `42501`, as for anything else in `vm` they were not given.
- **The history is in the platform database**, in the table `change_history`, one row per Application and change:

| Column | Type | What |
|---|---|---|
| `application` | `text` | The Application's name. |
| `id` | `bigint` | The change's id: increasing, per Application, in the order the changes were recorded. |
| `at`, `schema_name`, `table_name`, `kind`, `key`, `old`, `new`, `changed`, `user_id`, `actor`, `request`, `migration` | | As "Change history" gives them. `kind` may also be `structure` (below). |
| `structure` | `jsonb` | For `structure`: what changed. Null otherwise. |

  `(application, id)` is unique. The tests read this table as the Postgres administrator; the rest of how the platform keeps it is its own affair.
- **No role of an own database can connect to the platform database**: none of the platform's role for that database, the migration role and the runtime role has `CONNECT` on it, and one that can log in is refused with `42501`. So none can read or change the history where it is kept. The program takes `CONNECT` on the platform database from `PUBLIC` when it starts. When it may not (IT made the database and owns it) and `PUBLIC` still has it, the program does not start: it exits with a status other than 0 and a `platform-database-open` record whose `statement` is what to run (`REVOKE CONNECT ON DATABASE "<name>" FROM PUBLIC`). Once `PUBLIC` has it no longer, the program starts in such a database (the tests give its role `CONNECT`, `CREATE` and `TEMPORARY` on the database and `USAGE` and `CREATE` on its schema `public`).
- **No API for Platform administrators reads the history.** `GET /v1/operation-log` shows that a history was read and of which table, never a row of it; no route under `/v1` answers changes.
- An own database from before this ticket is brought to this form when the program starts, before it serves: once the program listens, `vm.history` is gone. What it held is shipped like anything in the outbox (by the shipment at start, and at the latest before the next read of that Application's history) and is then in `change_history`, each change once and with the `id` it had; later changes have greater ids.

### Shipping

The host ships what the outbox holds to `change_history` and then deletes it from the outbox.

- **When.** After every `execute` and every committed transaction on the own database, **after it was answered** (the answer does not wait for the shipment); after a Version's migrations are committed and the Version answered; before every read of the history; and for every own database when the program starts, without delaying serving.
- **Exactly once.** Every change that was committed is in `change_history` exactly once, and a change that was rolled back is never there. This holds also when:
  - the program is stopped (killed) between a change's commit and its shipment, or in the middle of a shipment: after the next start the change is there, once;
  - a shipment fails or is held up (the tests hold a lock on `change_history`): the write that caused it was answered all the same, the changes stay in the outbox, and the next shipment takes them. The program's log has a `history-not-shipped` record with `application` and nothing of any row;
  - shipments are asked for at once: many writes and reads of the history at the same time, for one Application and for several.
- **How soon.** With both databases answering, a change is in `change_history` within 10 seconds of its write's answer (the tests wait that long), and always before a read of the history that began after the write was answered gives its answer.
- **Bounded.** Changes are shipped in batches: each batch is one transaction in the platform database, with no savepoint (its rows in `change_history` share one `xmin`), and holds at most 1,000 changes and, past its first change, at most 4 MiB of `old` and `new` as text. Each step of a batch (reading the outbox, writing `change_history`, deleting from the outbox) is ended after 10 seconds. One shipment runs per own database at a time. A statement that changes 100,000 rows is shipped whole, in such batches; the time that takes is written down by the test that does it.
- **Nobody waits for what is not theirs.** A read of the history waits only for the changes committed before it began: writes made after that, however many and however fast, do not hold it up. One Application's shipments do not hold up another's: the relay takes turns of one batch each, so while several Applications ship large outboxes, a write of another Application is shipped and a read of its history answered as soon as their own changes are. Two bounds, and what happens at each:
  - Only a read is given a place to wait for a shipment, never a write: writes, however many requests they are and whenever they are made, take no place and move no read's. One own database has 64 such places for reads begun at different moments. While they are all taken, a read that begins waits also for what was committed until a place came free; it is still answered, or ended at its `time` limit, and never answered without what was committed before it began.
  - The relay keeps at most 32 connections to own databases at once (their `application_name` is `vibe relay`), and an own database keeps one no longer than one batch while another waits for one. So the promise holds also when more than 32 own databases have large outboxes to ship at once: a write of yet another Application is shipped, and a read of its history answered, after a number of batches that does not grow with the size of the others' outboxes.
- A shipment has no Operation log entry: it is the platform's own work and no operation of an Application's.

### Reading: the operation `history`

Through the raw host interface:

```js
env.VM.invoke("history", { own: true, as: "user", schema: "public", table: "tasks",
                           key: { id: 7 }, limit: 100, before: "1234", values: "text" })
```

- `own` must be exactly `true` (there is no history of a shared database); `as` is as for `query`. `table` is a string; `schema` is a string and defaults to `public`; neither is longer than 63 bytes (no table is named so). `key`, `limit`, `before` and `values` are optional: `key` an object whose values are each `null`, a string, a number or a boolean; `limit` an integer from 1 to 1000, by default 100; `before` a string of decimal digits; `values` as for `query`. Anything else, `null` for any of them included, is `{ error: { kind: "malformed", message } }`, and nothing reaches any database. An argument the operation does not take is `malformed` too, as for `query`.
- It is decided as a `query` on the own database is: allowed for both actors whenever a request is in flight, refused `no-request` otherwise, refused `log-unavailable` when its Operation log entry cannot be written. It is not an operation of a transaction: it never takes a `transaction`, and what an open transaction has changed and not committed is not in it.
- Answer: `{ ok: { columns, types?, changes: [ ... ] } }`, **newest first**. `columns` are the table's columns as it is now, in its order (`types` their type OIDs, with `values: "text"`). Each change:

```json
{ "id": "1234", "at": "<RFC 3339, UTC>", "kind": "insert" | "update" | "delete" | "structure",
  "key": { "id": 7 } | null, "old": [ ... ] | null, "new": [ ... ] | null, "changed": ["title"] | null,
  "user_id": "...", "application": "...", "actor": "user" | "application" | "migration",
  "request": "..." | null, "migration": "..." | null, "structure": { ... } | null }
```

  `old` and `new` are rows in the order of `columns`, each value as `query` gives a value of that column (so as text with `values: "text"`). `changed` names columns by their names in the database.
- **Which changes.** Those of the table `schema`.`table` of the Application in flight, and of no other Application, whatever is passed. With `key`: the changes of rows recorded under that key, and every `structure` entry of the table. The key is compared as the table's key columns compare values, not as text: `7` and `"7"` name the same `integer` or `bigint` key, `"1.5"` the `numeric` key `1.50`, a `timestamptz` in any notation the same instant. A number or a boolean given for a `text` key is compared as its text. A `key` that names something other than exactly the table's primary key columns (one missing, another column, a name the table does not have, any key for a table without a primary key) answers no row's changes (the `structure` entries only); a value its column's type refuses is `{ error: { kind: "database", code } }` with Postgres's SQLSTATE. `before`: only changes with a lesser `id`. `limit` counts every change answered, `structure` entries too.
- **In the table's present shape**, as "Reading the Change history" says: read by the host in the own database, **as the runtime role, in a read-only transaction**. Code of the Application's that this runs (a domain's check, a type's input) runs with the runtime role's rights and can write nothing. A table that is not there now is `{ error: { kind: "database", code: "42P01" } }`; a value that no longer fits its column's type fails the read whole with that SQLSTATE.
- One correction to "Reading the Change history": **a `jsonb` (or `json`) column that held JSON `null` reads as JSON `null`**, not as SQL null. (With `values: "text"` that is the string `"null"` against `null`; without it, and in Application code through the SDK, both are `null`, as for `query`.) A `json` column reads as the capture recorded it: as `jsonb` does (key order, white space and duplicate keys are not kept).
- **It ships first.** The answer holds every change of that table committed, and its write answered, before the read began: in the same request or an earlier one. What it shipped is out of the outbox when the read answers.
- **Limits.** A read whose shipment and reading together take more than 10 seconds is ended: `{ error: { kind: "limit", limit: "time" } }` (the shipment goes on by itself; a later read finds it done). An answer of more than 8 MiB is `{ error: { kind: "limit", limit: "bytes" } }`. When the own database cannot be reached, or the shipment before the read fails otherwise than by taking too long: `{ error: { kind: "unavailable" } }` (when the platform database cannot, the entry cannot be written and the read is refused `log-unavailable`, like any operation). A read never answers part of what it was asked for.
- **In the Operation log**: one entry, written before anything is read and completed at the end: `operation` `history`, `own_database` true, `resource` null, the actor, `transaction` null, `statement` the text `history "<schema>"."<table>"` with the two names as given (no key, no limit, no value), `rows` the number of changes answered, `outcome` and `error` as for a `query`.

### Through the SDK

`history(table, key?, options?)` is as "Reading the Change history" describes it, with these changes:

- Each call is exactly one host operation `history` (no longer a `query`), with one Operation log entry as above.
- `Change<T>["kind"]` is `"insert" | "update" | "delete" | "structure"`, and a change has one more property, `structure`: `null` for a row's change; for `structure` an object (below), with `old`, `new`, `changed` and (in what the host answers) `key` null. Its type is exported as `StructureChange`: a union discriminated by `change`, each member with exactly the properties the table below gives it (`column`, `from`, `to`, `type`, `partition` strings; `columns` a `string[]`). `Change<T>` is narrowed by `kind`: for `"structure"`, `structure` is a `StructureChange` and `old`, `new` and `changed` are `null`; for the others `structure` is `null`.
- `id` is the change's id in `change_history`.
- The last paragraphs of "Only its own, and only to read" now read: the SDK has no call that writes, changes or deletes history; there is no table for an Application to declare. `vm.history` does not exist, and whatever an Application sends at the outbox (declared as a Drizzle table of its own, or through the raw interface) fails with a `PlatformError` of code `database`, `sqlstate` `42501`, and changes nothing.

### Changes of structure that change data

Some changes a migration makes to a table that already has history change or remove data with no row inserted, updated or deleted. The platform sees each from the catalogs at the end of the migration that made it, before the Version's migrations are committed, and records it as an entry of that table's history: `kind` `structure`, `actor` `migration`, `user_id` the Contributor who sent the Version, `migration` the migration's name, `request` null, `key`, `old`, `new` and `changed` null, and `structure`:

| `structure` | When |
|---|---|
| `{ "change": "column-type", "column": "<name>", "from": "<type>", "to": "<type>" }` | A column's type was changed (with or without `USING`; the catalogs do not say whether values changed). The types as Postgres's `format_type` prints them (`integer`, `numeric(10,2)`, `character varying(20)`), a type that is not Postgres's own always with its schema (`public.mood`). |
| `{ "change": "column-dropped", "column": "<name>" }` | A column was dropped. |
| `{ "change": "table-dropped" }` | The table was dropped, and none is there under its name. |
| `{ "change": "table-replaced" }` | Another table is there under the name (the first dropped, or renamed away, and a new one made). |
| `{ "change": "table-rewritten" }` | Postgres wrote the table's rows anew and no `column-type` entry of the same migration shows why: a column's type "changed" to the type it had, with `USING` (which changes values), and also what rewrites without changing a value (`CLUSTER`, `SET LOGGED`, a column added with a volatile default). The catalogs do not tell these apart. A partitioned table has this entry when any of its partitions was written anew (its rows' changes are recorded under its name), and so has that partition. |
| `{ "change": "enum-value-renamed", "type": "<schema.type>", "from": "<value>", "to": "<value>", "columns": ["<name>", ...] }` | A value of an enum type was renamed; on every table with a column whose values hold values of that type: the type itself, an array, a domain, a range or multirange, or a composite type with such an attribute, of it or of any of these in turn, to any depth (a domain over a domain, an array of a domain, a composite type with an attribute that is an array of the enum). `columns` in the table's column order. |
| `{ "change": "partition-attached", "partition": "<schema.table>" }`, `{ "change": "partition-detached", "partition": "<schema.table>" }` | A table that was there when the migration began was attached to the table as a partition (one the migration makes with `CREATE TABLE ... PARTITION OF` brings no rows and has no entry); a partition was detached from it, or dropped. The entry is the parent's; the partition's own history has none. |

- Each entry has an `id` like any change, greater than those of the rows the same migration changed before it. It is in the same transaction as the migration: a Version that is refused or fails leaves none.
- **It is in every row's history of that table**: a read with a `key` answers it among that row's changes, in the order of `id`.
- A table has such entries from the end of the migration that made it: none for what that same migration did to it, and one for each such change a later migration makes, of the same Version or of a later one.
- A dropped table's entries (and its rows' earlier changes) stay in `change_history`; `history` cannot read them while no table is there under the name (`42P01`).
- Names of columns in `structure` are the database's, also through the SDK.
- For a row's change, `changed` also names a `json` or `jsonb` column that went from JSON `null` to SQL null or back: the two are different values.
- A change of structure that changes no data has no entry: a column or a table renamed (history is kept under the table's name at the time of each change, so a renamed table's earlier changes stay under its old name), a column added, a default, a constraint, an index, a table made to inherit from another (`INHERIT`: each table's rows stay its own).
- The rows a rewrite changed are recorded one by one, besides the `column-type` or `table-rewritten` entry: "A rewrite records each row it changed", below.

### What the roles of an own database can and cannot do

"What the runtime role cannot do" and "What a migration cannot do" hold with `vm.history` read as "the outbox", and with these changes: neither role can **read** the outbox (`42501`); the runtime role can read `vm.identity()` and `vm.ctx` only; a migration can no longer read the history at all. An Application's code reads its history through `history`, and only its own.

**Neither role can make an entry of the history other than by changing a row.** Whatever a migration or the runtime role calls in `vm`, with whatever arguments (the functions the platform itself calls to record a migration's changes of structure among them), `change_history` afterwards holds for that Application only the changes of rows that were made, under the identity they were made with, and the `structure` entries of changes of structure that were made, with the migration that made them. A Version whose migration tries is refused or fails, or applies with nothing forged; none leaves an entry for a change that did not happen, or under another User, migration or table.

### What this does not close

- The platform database grows with every change of every Application; nothing bounds an Application's share of it yet.
- Between a change's commit and its shipment the change is in the own database's outbox, where the platform's role, a superuser and whoever else holds the database's own rights outside the platform can reach it. No role a Contributor's code runs as can.
- A superuser of the Postgres instance can read and change `change_history`, as it can everything.

## A rewrite records each row it changed (ticket: A migration that rewrites values records each changed row)

ADR 0017, third slice. A migration can change every value of a table with no row trigger firing: `ALTER TABLE ... ALTER COLUMN ... TYPE ... USING <any expression>` makes Postgres write the table's rows anew. From this ticket on, each row such a statement changed is an entry of the history, like a row an `UPDATE` changed.

### When

- **A rewrite** is a statement of a migration after which a table has a new file node: Postgres wrote its rows anew. It is seen from the catalogs, not from the statement's text, so it is recorded the same however the statement does it: `ALTER TABLE` itself, dynamic SQL in a `DO` block, a function or a procedure the statement calls.
- It is recorded for a table that had history when the migration began (it was made by an earlier migration, of this Version or of an earlier one) and is still there after the statement. A table the same migration made has no such entries, as it has no `structure` entries.
- A partitioned table's rows are in its partitions: when a statement writes a partition anew, the rows are recorded under the name of the partitioned table at the top, where the Application reads them. "At the top" among the tables that had history when the migration began: when the migration itself puts such a table under a new partitioned table and rewrites it through that one, the rows are recorded under the table's own name. A partition the migration itself made under a partitioned table with history is part of that table: when a statement writes it anew, also the statement that made it, the partitioned table's rows are recorded as above. So is one made at any depth under it (a partition of a partitioned table the migration made under the table with history), and so it is whatever the own database's server has `track_counts` set to. A partition the migration only makes or attaches records no row: only a statement that writes rows anew does. A table with history that the migration attaches under a partitioned table with history is part of that table from then on: when a later statement writes it anew, its rows are recorded under the partitioned table's name. A partition the migration detaches is a table of its own from then on: when a later statement writes it anew, its rows are recorded under its own name. A table that inherits from another (`INHERITS`) is a table of its own: a statement that retypes a column of the parent writes both anew, and each has its own rows' entries under its own name (the parent's rows are those it holds itself, not its children's).

### What is recorded

The platform takes the table's rows before the statement and after it, and pairs them by primary key.

- **A row whose value differs** is one entry: `kind` `update`, `actor` `migration`, `user_id` the Contributor who sent the Version, `migration` the migration's name, `request` null, `key` the row's primary key after the statement (of a `delete`, below, the key it had before), `old` the row before the statement and `new` the row after it, each whole and as the capture records a row, `changed` the columns whose values differ, by their names after the statement, in the table's column order.
- **Which columns are compared**: those the table has both before and after the statement. A column the statement renamed is the same column. A column it added is in `new` and not in `changed`; one it dropped is in `old` and not in `changed` (the `column-dropped` entry says so).
- **When a value differs**: when its JSON form in `old` and in `new` are different JSON values. Numbers are compared by value: `12` as `integer` and as `bigint`, and `1.50` and `1.5000`, are the same; a number and a string are different (`5` and `"5"`), and so are a time without and with its offset. For a `json` or `jsonb` column, JSON `null` and SQL null are different, as for any change.
- **A row whose value does not differ has no entry.** A change of type that changes no value records no row and is not refused: `integer` to `bigint`, `varchar(50)` to `text`, `numeric(10,2)` to `numeric(12,4)`, and whatever writes rows anew without changing them (`SET UNLOGGED`, a column added with a volatile default).
- **The same row** before and after is the one with the same primary key: each key column equal as JSON values, or one a number or a boolean and the other the string that reads the same (so a key retyped from `integer` to `text` still pairs). A row before with no row after under its key is an entry of `kind` `delete` with its `old`; a row after with none before is one of `kind` `insert` with its `new`; both with `actor` `migration` and the rest as above. A statement that gives every row a new key is so recorded as each row deleted and each inserted.
- The entries are in the migration's transaction: a Version that is refused or fails leaves none. Their `id`s are greater than those of the rows the same migration changed before the statement and of the rows the statement itself changed (an `UPDATE` in the same `DO` block), and less than those of what the migration changes after it and of its `structure` entries. Their order among themselves is not promised.
- They are read as any change is: `history` with the row's `key` answers them among that row's changes.
- The row before is the row as it was before the statement. A statement that both changes rows with `UPDATE` and rewrites the table (a `DO` block) has its `UPDATE`s recorded by the capture as always, and the rewrite's entry on top, with `old` the row before the statement. A row the statement itself inserted before it wrote the table anew was not there before the statement: it has the capture's `insert`, with the row as it was put in, and the rewrite's `insert`, with the row as the statement left it.

### A table without a primary key

Rows without a key cannot be paired. When a rewrite leaves such a table with other rows than it had (compared as the rows are recorded, over the columns it has both before and after, each row as many times as it is there), the Version is refused: `migration-refused`, rule `rewrite-without-key`, the message names the table and says to give it a primary key in an earlier statement. When the rows are the same, nothing is recorded and the Version applies. A table whose primary key is not the same columns before and after the statement is treated so too; one whose primary key was dropped and made again on the same columns in the statement is paired by it as any other.

### The reading cannot be made to lie

The platform reads the rows on the migration's own session, as the migration role, never with its own rights: reading a table can run code (a policy, a cast), and it would run with the reader's rights. What could make that reading show other rows or other values than the table holds is refused, or does not matter:

- **Row security.** When row security would apply to the migration role's reading of the table, before or after the statement (`FORCE ROW LEVEL SECURITY`, with a policy or without), the Version is refused: `migration-refused`, rule `rewrite-row-security`, the message names the table and says to take `FORCE ROW LEVEL SECURITY` off before the statement and put it back after. Row security that is enabled and not forced does not apply to the table's owner, and is not refused.
- **A cast to `json` or `jsonb`** from one of the Application's types whose function is not Postgres's own, when it exists at a rewrite's reading, is `migration-refused` with rule `json-cast`, also when the migration drops it again before its end. (A rewrite is not a change the capture sees, so this is not the `VM003` of a row changed while such a cast exists.)
- **A virtual generated column** (Postgres 18) is null in `old` and in `new`, as in the capture, and never in `changed`; the stored columns of such a table are recorded as of any other.
- **Nothing a migration calls in `vm`** changes what is recorded: "Neither role can make an entry of the history other than by changing a row" holds with the rows a rewrite changed counted among the rows changed. Whatever a migration calls, with whatever arguments, before, in or after the statement that rewrites, the history afterwards holds for each rewritten row what it was before the statement and what it is after, and no entry for a row the rewrite did not change.

### A statement may run more than once

To have the rows before, the platform must know that a statement rewrites before it runs it. It may therefore run a Version's migrations, or some of their statements, more than once, each earlier run undone before the next. A Version none of whose statements rewrites a table with history is run once.

- What stays of a Version is one run's work: a row a migration inserts before its rewrite is there once, and once in the history. What Postgres does not undo (a sequence's values) may show the earlier runs.
- At most 5 runs. The platform remembers every table a statement was seen to rewrite, in whichever run, and takes the rows of all of them before it: a statement that rewrites one of two tables in turn settles by the third run and is recorded as the run that stayed. A Version with a statement that in its fifth run still rewrites a table with history it had rewritten in none before (so that the platform has not that table's rows before) is refused: `migration-refused`, rule `rewrite-unsteady`, the message names the migration and the tables that statement was seen to rewrite.
- All runs together, with the reading and the comparing, are held to the time a Version's migrations have.

### What this does not close

- A change of type that Postgres makes without writing the rows anew records no row: the stored values are the same. For `timestamp` to `timestamptz` while the session's time zone is UTC, the JSON form of the same instant gains its offset from then on; the `column-type` entry is what says so.
- A column or a table dropped, a table replaced under its name, an enum's value renamed and a partition detached are one `structure` entry each, not an entry per row: the rows' last values are in the history already.
- Every changed row of a rewrite is a row of `change_history`: a rewrite of ten million rows that changes each writes ten million, and nothing bounds an Application's share of the platform database yet.


## The tool (ticket: The tool signs in, and lists Resources and Applications)

The same program, run on a Builder's machine by their Coding agent (ADR 0006, ADR 0015). Its first reader is an agent: every command has a machine-readable form, exit codes that say what kind of ending it was, and messages that say what to do next.

### Every command

- **Exit codes.** `0`: done. `1`: failed (the installation cannot be reached, it answered something unexpected, a file cannot be read or written). `2`: the command line is wrong. `3`: refused, or waiting for the Builder (the platform said no, or the next step is a person's: the message says whose and what). `4`: not signed in (no credential, or one that has expired or was revoked): sign in and run the command again. `vibe --help` lists these five, each with its number and meaning.
- **`--json`**, on every command: standard output is exactly one JSON object and a line end, nothing else. A command that does not end with `0` prints `{ "error": { "reason": "<kebab-case>", "message": "<a sentence a Coding agent can act on>" } }` there (for exit code `2` the usual usage text on standard error is enough). Without `--json`, the result is text on standard output and an error is its message on standard error.
- Reasons the tool itself gives: `not-signed-in` (4), `sign-in-expired` (4), `sign-in-refused` (3), `unreachable` (1), `unexpected-answer` (1), `output-not-written` (1: what the command would print with `--json` cannot be written as JSON; none of the tool's outputs can make it today, and no test reaches it), `credential-file` (1: the credential file or its folder cannot be read, written or made, or the file does not hold what the tool wrote there; the message names the path). A refusal of the platform's API (an answer of `4xx` other than `401`) keeps the API's own `reason` and `message` and ends with `3`; an answer of `5xx` keeps them too and ends with `1`: the platform could not do it now.
- Every wait has an end: an installation that does not accept the connection within 5 seconds, or does not answer within 30, is `unreachable`. An answer whose body is larger than 8 MiB is `unexpected-answer`.

### Builder capability summary (Expose effective platform capabilities to Builders in machine-readable form)

`vibe capabilities [--json]` reports what this tool can build and simulate and
what the signed-in User can discover now. It works outside a project. Example
of the version 1 shape (versions illustrative):

```json
{
  "schema": 1,
  "tool_version": "0.1.10",
  "sdk": {"bundled_version":"0.1.0","storage":["user","application","shared"],"postgres":true},
  "local": {"storage":"simulated","postgres":"simulated","file_bytes":5368709120,"request_body_bytes":5368774656},
  "installation": {"status":"available","version":"0.1.8","matches_tool":false,"file_bytes":5368709120,"request_body_bytes":5368774656,"private_storage":"available","storage":"available","postgres":"unavailable"},
  "resources": [{"name":"media","kind":"storage","your_access":null,"status":"refused"}],
  "learn_more":["vibe docs storage","vibe docs database","vibe docs testing","vibe resources"]
}
```

Technical choices (chosen by the agent): one signed `GET /v1/resources`
as for `vibe resources`, no other probe, project read, credential change or
write. Its successful response gains headers `Vibe-Version` (release),
`Vibe-File-Bytes` and `Vibe-Request-Body-Bytes` (decimal runtime ceilings),
and `Vibe-Private-Storage` (`available` with a configured storage root,
`unavailable` without one, never its path; `private_storage` is `unknown`
if absent, invalid or discovery failed);
the body stays unchanged. Missing or invalid metadata (including older
servers) means null for that fact; `matches_tool` is null without a version.
Only single headers are accepted. Releases use numeric `major.minor.patch`.
An entry missing `your_access` (as distinct from explicit null), with an
invalid name, reflecting the credential in its name, or claiming structure
access to Storage makes discovery `unknown`.
Never infer remote limits from local ones. A mismatch is informational.
The SDK is the bundled one. Local facts describe stand-ins and runtime
ceilings, independent of any project's setup.

On successful discovery, each kind says whether any such shared Resource
is registered (`available` or `unavailable`). Show every Resource by name in
discovery order, with `available` for an effective Grant (`structure`, `read`
or `write`), `refused` for none. A Grant alone cannot authorize an Application
operation: its Manifest and the calling User still matter. No contact,
credential, connection details, arbitrary server messages or headers in output.

A partial report also succeeds (exit 0): without sign-in or on authentication
or permission refusal, installation status is `refused`; for unreachable,
malformed, failed or otherwise indeterminate discovery it is `unknown`.
In either case both kinds are `unknown`, remote metadata and `resources`
are null, local and SDK facts remain, and human output suggests signing in
or checking connectivity as appropriate. Human output conveys the same
facts, including mismatches, limits and guidance, with terminal-safe text.

### Terminal output and sign-in errors for every command

- **Without `--json`, nothing the installation answered reaches the terminal raw**: a control character in a name, a description or any other text of the installation's (also a line end, and the escape character that begins a terminal's control sequence) is printed as `\u{<hex>}`, so that what one User wrote cannot move the cursor, recolour or hide text on another's terminal. The same for the characters that reorder text without being control characters: the bidirectional marks and overrides U+061C, U+200E, U+200F, U+202A to U+202E and U+2066 to U+2069. With `--json` each of these is written as a JSON escape (`\u001b`, `\u202e`), so the output holds none raw and still parses to the original text.
- A command whose standard output is closed before it has written (`vibe resources | head -0`) ends without a crash: with the exit code it would have had, or `1`, and nothing but an ordinary message, if anything, on standard error. A closed standard error is no crash either.
- The messages for `not-signed-in` and `sign-in-expired` say to run `vibe sign-in`, and `sign-in-expired` gives the whole command with the installation it was signed in to.

### Offline Builder reference (`vibe docs`, #180)

```
vibe docs [<topic> | --search <text>] [--project <directory>] [--json]
```

Chosen by the agent. Works outside a project, without sign-in, network,
Node or npm. Reads only bundled documentation and optionally the installed
SDK package metadata in the given project (default current directory).
Never executes project code, updates a project or contacts an installation.

- With no topic list the complete index, by topic id. `--search` matches a
  nonblank literal substring, ignoring ASCII case, in id, title, summary or
  Markdown body. No matches is a successful empty list. A topic is an
  exact id, never a filename. An unknown topic is exit 1 `topic-not-found`
  with guidance to run `vibe docs`. Combining a topic and search or giving
  a blank search is usage (2).
- JSON success: `{ "tool_version", "sdk_version", "project_sdk_version",
  "warnings", "topics" }`. Versions are strings as in `vibe --version`
  (version only) and the SDK bundled by `vibe new`. The project's installed
  `@vm/sdk` version is null when not known. `warnings` is an array of
  strings, empty unless the installed SDK is known to differ, then naming
  both SDK versions and `vibe sdk update`. Use the same build and workspace
  comparison as `vibe check`; do not order hashes. No claim about a remote
  installation's version. Human output gives the versions, warnings and
  topic ids with titles and summaries; a detail also prints the body.
- Each entry has string `id`, `title`, `summary`, and, only for an exact
  lookup, `body` (Markdown). Include at least `database`, `deployment`,
  `frontend`, `jobs`, `storage` and `testing`, with practical code or
  command examples and prerequisites. Cover private and shared Storage,
  testing allowed and denied Users, the build-free and Vite paths, and
  verification before deployment. All `vibe docs <id>` references resolve.
- Both new starters' `AGENTS.md` keep the essential access, confirmation,
  destructive change and verification rules and a short topic index.
  Move extended explanations to the reference: at most 16 KiB per starter
  guide, in addition to the existing line limit. Each starter's index
  contains a `vibe docs <id>` command for every topic in the catalogue.
  Keep existing projects intact.

### Signing in

```
vibe sign-in --domain <domain> --connect <ip:port> --stand-in-user <id> [--stand-in-groups g1,g2] [--json]
vibe sign-out [--json]
vibe whoami [--json]
```

- `vibe sign-in` asks the installation for a **tool credential** for that User and keeps it on the Builder's machine. While sign-in is the stand-in, the User and their Groups are stated on the command line (`--stand-in-user`; from the ticket on the tool's sign-in through the browser on, the tool asks the installation which sign-in it has, and the stand-in without `--stand-in-user` is `sign-in-refused`, not exit code `2`); with OIDC the tool signs in through the browser ("The tool signs in through the browser, and OIDC is connected from the tool"), and nothing else here changes.
- With `--connect` the tool speaks plain HTTP and only to the address given, which must be a loopback address (`127.0.0.1:<port>`, `[::1]:<port>`); another address is exit code `2`. It sends `Host: api.<domain>`. Without `--connect` it speaks HTTPS to the installation ("The tool reaches an installation over HTTPS"); until that ticket `--connect` was required.
- It prints the User, their Groups and the installation: `{ "user": "<id>", "groups": [...], "platform_administrator": <bool>, "domain": "<domain>", "expires_at": "<RFC 3339 time>" }`. An installation that does not accept the sign-in (the stand-in is off) is `sign-in-refused`, exit code `3`, and nothing is kept.
- Signing in again replaces the credential kept; the earlier one is ended at the installation if it can be reached. A sign-in whose credential cannot be kept (the file cannot be written) is `credential-file`, and the credential just made is ended at the installation: none is left alive that no file holds.
- `vibe whoami` asks the installation who the credential is: `{ "user", "groups", "platform_administrator", "domain" }`. The Groups are those of the sign-in.
- In words, both `vibe sign-in` and `vibe whoami` say `Signed in to <domain> as Name <email> (id)` with the signed-in User's own display name and email, as in `vibe deploy`. With only one, say `Name (id)` or `<email> (id)`; with neither (including the stand-in or an older installation), say just `id`. Treat blank details as missing. Escape terminal controls as for other installation text. Keep the Group and Platform administrator information.
- Compatibility and privacy choices by the agent: keep both commands' `--json` shapes unchanged (`user` remains the id), accept replies without the details, and keep the details out of the credential file and request logs. The tool requests `Vibe-Show-Identity: 1`. Only with that header once and that exact value may the confirmed `201` of `POST /v1/tool-sign-ins` and the OIDC `200` of `GET /v1/me` add optional `name` and `email` strings for the authenticated User alone, including a User in no Group. Otherwise both replies keep their existing fields exactly. The stand-in adds neither.
- `vibe sign-out` ends the credential at the installation and removes it from the machine: `{ "signed_out": true, "ended_at_installation": <bool> }`, exit code `0`. If the installation cannot be reached the credential is removed from the machine all the same (`ended_at_installation` false). A credential the installation says has ended already counts as ended there (`ended_at_installation` true). With nothing to sign out of: `{ "signed_out": false, ... }`, exit code `0`.

### The credential

- It is kept in the user's own configuration folder: `$XDG_CONFIG_HOME/vibe/` when that variable holds an absolute path, else `$HOME/.config/vibe/` (Linux and macOS; Windows comes with the ticket on the three systems). The tool makes the folder with mode `0700` if it is not there, and writes the file with mode `0600` whatever mode it had. After a sign-in the folder holds one file, a text file with the credential in it; its name and the rest of its form are not promised.
- **It is never printed**: not on standard output or standard error of any command, with or without `--json`, not in an error message, and it is not taken from the command line or the environment. It is not in the program's log on the installation's side, and the platform database does not hold it in a form that can be used (it keeps a digest).
- It is 32 random bytes or more, made by the installation, and cannot be guessed. Its text begins with `vmtc_`, so that one found where it should not be can be recognised.
- It ends when its time is up, when it is signed out, and when its User makes a seventeenth: a User holds at most 16 live credentials (one a machine), and making one more ends the one made longest ago. Never otherwise in this ticket. Its lifetime is 30 days from the sign-in; `vibe serve --tool-credential-lifetime <seconds>` sets another (tests use a short one).

### On the platform's API

- `POST /v1/tool-credentials`, by a signed-in User who signed in otherwise than with a tool credential (for now: the stand-in), with an empty body or `{}`: `201` with `{ "credential": "<the credential>", "user": "<id>", "groups": [...], "platform_administrator": <bool>, "expires_at": "<RFC 3339 time>" }`. This is the only answer that ever holds a credential. Asked with a tool credential it is `403` with reason `not-with-a-tool-credential`: a credential cannot renew itself.
- `Authorization: Bearer <credential>` on a request to `api.<domain>` is a sign-in like any other, as the User and the Groups of the moment the credential was made: every request of the API may be made with it. A request with an `Authorization` header is decided by it alone: a credential that is unknown, expired or signed out is the usual `401` (the same plain body as for anyone not signed in), whatever stand-in headers come with it; malformed stand-in headers are still `400` first.
- A tool credential is not a sign-in on an Application's address: there the header counts for nothing, and the request is `401` unless signed in otherwise. An `Authorization` header that holds a tool credential, or what looks like one (`Bearer vmtc_...`, the scheme in any letter case; by the prefix alone, alive or not, so nothing is looked up), is never handed to an Application's code: the request reaches it without that header, so a credential sent to the wrong address by mistake is not an Application's to use. Any other `Authorization` header is handed on as before.
- `DELETE /v1/tool-credentials/current`, with the credential: `204`, and the credential is ended at once. Signed in otherwise: `404` `not-found`. Any other method on the two paths is `405` `method-not-allowed`.
- `GET /v1/me`, by any signed-in User: `{ "user": "<id>", "groups": [...], "platform_administrator": <bool> }`.
- The `401` for a credential that has ended does not say whether it expired, was signed out or never existed. The tool calls all three `sign-in-expired`.

### Listing Resources

```
vibe resources [--json]
```

- `GET /v1/resources` and `GET /v1/resources/<name>` gain, in each Resource, `"your_access": "structure" | "read" | "write" | null`: the highest Access level the User holds on it through their Groups, null when they hold no Grant.
- `vibe resources --json` prints `{ "resources": [ { "name", "kind", "description", "owner", "contact", "your_access" } ] }`, by name: **every** registered Resource, also those the User holds no Grant on.
- Without `--json`, one block per Resource with the same facts in words. For a Resource with no Grant it says so and says whom to ask, with the Resource's `contact` (`no access: ask <contact>`); for one held at `structure` it says that rows cannot be read at that level.
- It shows no structure: no table, no column, nothing of what is inside a Resource, and nothing of its connection.
- With no Resource registered: `{ "resources": [] }`, and in words that none is registered and that a Platform administrator registers them.

### Listing Applications

```
vibe applications [--json]
```

- `GET /v1/applications`, by any signed-in User: `{ "applications": [ { "name", "description", "address", "contributor": <bool>, "serving_version": <number or null> } ] }`, by name: the Applications the User contributes to or can open. `address` is `<name>.<domain>`.
- **Until the ticket on Contributors and sharing says who can open an Application, the list holds the Applications the User is a Contributor of** (`contributor` true), and no other. That ticket adds the ones shared with them ("Contributors and sharing").
- `vibe applications --json` prints the same object. Without `--json`, one block per Application: name, description, address, and whether a Version is serving.
- With none: `{ "applications": [] }`, and in words that the User contributes to no Application yet.

## Pulling a Resource's structure (ticket: Pull a Resource's structure as a typed Drizzle definition)

The Structure puller (ADR 0003, ADR 0012, ADR 0014). The platform reads a shared database's catalogs and answers a Drizzle definition and a fingerprint; the tool writes them into the project.

### The structure login

- `POST /v1/resources` takes, in `connection`, an optional `"structure": { "role": "...", "password": "..." }`, beside `read` and `write`. `null` is the same as none; anything else that is not an object with those two strings is `400` `malformed`. Like every other part of `connection` it is in no answer, log record or error message.
- A pull connects with the structure login when the Resource has one, and with the read login otherwise. It never uses the write login.

### What a pull reads

- **Catalogs only.** Every statement the puller sends is a fixed text of the program's, with values as parameters, that reads from `pg_catalog` and nothing else: no table, view or function of the shared database's own, no row of any of them, and no statistics (`pg_statistic`, `pg_stats`, `pg_stat_*`, `pg_class.reltuples`). It runs in a read-only transaction and changes no setting but its own session's (`search_path`, a statement timeout, the transaction's read-only state). With statement logging fully on in the shared database, the server log shows it.
- **At most 2 pulls of one Resource run at once.** A third is answered at once with `503` `structure-unavailable` (the message says pulls of this Resource are running and to try again shortly; the Operation log entry's `error` is `busy`) and sends nothing. So pulls, which may share the read login with Applications, never hold more than two of its connections, and an Application's operations on the Resource are served while pulls run.
- A pull is held to 10 seconds in all, and its answer's body to 4 MiB. Past either: `503` `structure-unavailable` (the Operation log entry's `error` is `time`) or `422` `structure-too-large` (`bytes`).

### On the platform's API

`GET /v1/resources/<name>/structure`, by a signed-in User:

```json
{ "resource": "devops", "fingerprint": "sha256:<64 hex>", "your_access": "structure" | "read" | "write",
  "schema_ts": "<the definition, as text>",
  "unsupported": [ { "schema": "public", "table": "sites", "column": "area", "type": "polygon" } ] }
```

- Allowed for a User who holds a Grant on the Resource at any level (`structure` is enough). The decision is the Authorization decision's, with `structure` needed.
- No Grant: `403` with reason `no-grant`; the message names the Resource's `contact` as whom to ask and says not to build against the Resource until then. Beside `reason` and `message` the error has `"resource"` and `"contact"`. Nothing is sent to the shared database.
- No such Resource: `404` `not-found`. A shared database that cannot be reached, refuses the login, or does not answer in time: `503` `structure-unavailable`, with nothing about the connection in it.
- Every pull, allowed or refused, has one entry in the Operation log: `operation` `structure`, `application` and `version` null, `request` the request's id, `user` the User, `resource`, `statement` null, `outcome` `allowed`, `refused` (`reason` `no-grant`) or `failed` (`error` `unavailable`, `time` or `bytes`), `rows` null. It is written before anything is sent to the shared database; if it cannot be written the pull is `503` `unavailable` and nothing is sent.

### What is in the structure

- Every ordinary table, partitioned table, view and materialized view of every schema except Postgres's own (`pg_catalog`, `information_schema`, `pg_toast`, and any `pg_*`), whatever the pulling login may do with them. A partition is not listed apart from its partitioned table. Tables of an extension are listed like any other.
- Of each: its schema and name; its columns in order, each with its type, whether it may be null, whether it has a default (and the default's expression), whether it is an identity column (always or by default) or a generated column; of a table also its primary key, its unique constraints and its foreign keys (each with its name; columns, the table and columns referred to, `ON DELETE` and `ON UPDATE`).
- Every enum type a listed column uses, with its labels in order.
- Not in the structure: indexes that back no constraint, check constraints, triggers, functions, privileges, row security, comments, sequences, owners, storage. Changing one of these changes neither the definition nor the fingerprint.

### The fingerprint

- `sha256:` and 64 hex digits, over the structure as listed above and nothing else: the same structure gives the same fingerprint, whichever login pulled it, on whichever server of the same major version of Postgres, however and in whatever order its tables were made (object ids and creation order are not in it). A default's or a generated column's expression is in it as Postgres prints it, which another major version may print otherwise.
- Any change to what is listed gives another: a table, view, column, enum label, key or foreign key added, dropped or renamed; a column's type, nullability, default, identity or generation changed; a column moved.

### The definition

`schema_ts` is one TypeScript module for `drizzle-orm/pg-core` (0.45 or later, below 1.0) that type-checks under the project's `tsconfig.json`:

- Its first lines are `// Generated by vibe pull. Do not edit.` and `// Resource: <name>  Fingerprint: sha256:<64 hex>`.
- A table of schema `public` is `export const <name> = pgTable("<table>", { ... })`; one of another schema hangs off `export const <schema>Schema = pgSchema("<schema>")`. A view is `pgView("<view>", { ... }).existing()`, a materialized view `pgMaterializedView(...).existing()`; of another schema, `<schema>Schema.view(...)` and `<schema>Schema.materializedView(...)`. An enum is `pgEnum`, or `<schema>Schema.enum`.
- **Export names.** A table, view or enum of `public` is exported under its name in camel case (`incident_notes` → `incidentNotes`); one of another schema under the schema's name and its own, in camel case (`crm.accounts` → `crmAccounts`). A column's key is its name in camel case; the column's real name is always given. Camel case: the name is cut at every run of characters other than ASCII letters and digits, each piece after the first gets its first letter in upper case, and the pieces are joined; nothing else changes case (`stockLevels` stays as it is, `per-user code` → `perUserCode`). What then begins with a digit, or is empty, gets a `_` in front (`2fa codes` → `_2faCodes`). Where the result is a reserved word of TypeScript, or meets one already given (exports among the module's exports, keys among their table's keys; taken in the order of schema, then name, as Postgres sorts them in `C` collation, columns in the order of their names), `_2` is added, or `_3`, ...: the first that is free. The same rule for exports and for column keys; the result depends on the structure alone. The names the module itself uses are taken before any other (`sql`, so a table `sql` is `sql_2`), then the schemas' exports (`<schema>Schema`), then tables, views and enums.
- **Types expressed**: `smallint`, `integer`, `bigint` (Drizzle's `bigint` with `mode: "number"`, as `drizzle-kit pull` writes it), `smallserial`, `serial` and `bigserial` where a column is one, `boolean`, `text`, `varchar(n)`, `char(n)`, `numeric(p,s)`, `real`, `double precision`, `date`, `time` with and without time zone, `timestamp`, `timestamptz` (with their precision), `interval`, `uuid`, `json`, `jsonb`, an enum, and an array of any of these (any number of dimensions as one). `date`, `timestamp` and `timestamptz` are in Drizzle's `mode: "string"`: the value is the text Postgres prints, as the host hands it over.
- A table whose foreign keys refer to itself, and two tables whose foreign keys refer to each other, type-check like any other. A foreign key to a table that is not listed (a partition) is in the fingerprint and not in the definition. An enum with no label is a type it cannot express.
- **A type it cannot express** (`bytea`, a range, a geometric or network type, a domain, a composite, an extension's type, ...) is not dropped: the column is in the definition as a custom type whose TypeScript type is `unknown` and whose database type is the type's name, and it is listed in `unsupported` with its `type` as Postgres prints it with nothing on the search path (`polygon`, `int4range`, `public.positive_int`). Its value reads as the text Postgres prints.
- A primary key of one column is `.primaryKey()` on it, of several a `primaryKey({ columns: [...] })`; `NOT NULL` is `.notNull()`; a default is `.default(sql\`<expression>\`)`; identity is `.generatedAlwaysAsIdentity()` or `.generatedByDefaultAsIdentity()`; a generated column `.generatedAlwaysAs(sql\`<expression>\`)`; unique constraints and foreign keys are in the table's extra config (`unique(...)`, `foreignKey({ ... })` with its actions). So an `insert` type-checks without the columns that have a default, and not without a required one.
- The same structure gives the same text, byte for byte (under another Resource's name only the second line differs): tables by schema then name, as Postgres sorts them (`C` collation); columns in their order.
- No relations are generated in this ticket: `resources/<name>/relations.ts`, when a project has one, is the Builder's.

### The tool

#### The agent interface (MCP)

`vibe mcp` serves one Coding agent over standard input and output. The
transport choices here are chosen by the agent (ADR 0006 and ADR 0015).
Use UTF-8 JSON-RPC 2.0, one object per line, in order. `initialize`
negotiates `2025-11-25`, `2025-06-18`, `2025-03-26` or `2024-11-05`
(offer the newest for an unknown version), gives serverInfo and advertises
tools. Send `notifications/initialized` before discovery or calls. No
notification gets a reply. Support `ping`. Preserve string and integer ids.
Malformed JSON, invalid requests, unknown methods and invalid parameters
use the standard RPC errors without echoing input. Discard a line over
1 MiB through its newline and resume. Only protocol replies go to stdout.

`tools/list` gives one tool per executable Builder command, including
nested commands. Use `vibe_` followed by the command path with spaces and
hyphens changed to underscores (`vibe_go_back`, `vibe_local_reset`).
Each description explains its use and arguments. No administrator, setup,
server, engine, recursive MCP or arbitrary command tool. `tools/call` takes
`name` and optional `arguments`, a closed object with optional `args`, an
array of individual command arguments after that fixed path. For example
`vibe_request` takes `{"args":["/","--as","builder"]}`. Never interpret a
shell string. The adapter supplies JSON output. Use `vibe_logs` for a
snapshot (no `--follow`). `vibe_dev` returns its listening event and the
session owns that local run until disconnect. Allow one local run and
one foreground call per session. End owned work on EOF, including during
a call. Give child commands closed input and private output, never the
protocol streams. Limit captured command output to 64 MiB per result;
stop an overflowing command and return a tool error without partial data.
Apply option restrictions to parsed command arguments, including equivalent
spellings, leaving option-like text in a value untouched.
Manual sign-in (`--no-browser`) needs the terminal's prompt: return a
usage result directing the Builder there before contacting an installation.
Accept up to 4,096 arguments. Stop the session on overflow of its 16
queued lines. Stop a foreground command after 75 minutes, and report
that its outcome should be checked before a retry.

The result has `content` with one `text` item containing the command's
JSON object, and `isError` true for a nonzero exit. Command failures,
invalid command arguments and refusals are tool results. Preserve reason,
message, contact and details. Reuse the current tool sign-in; accept no
credential override and never return the credential or raw diagnostics.
Use only trusted local projects as with the shell tool. A local request
can take inline data; refuse `--data-file` over MCP to prevent reading the
credential file as a request body. Keep the same authorization, checks
and consent as the command. Never supply `--allow-data-loss` automatically:
show the Builder exactly what would be lost and ask before passing it
unless they already explicitly agreed. Generation and deployment each stop
independently. A refusal leaves the session usable.

```
vibe pull <resource> [--project <directory>] [--json]
```

- The project is `--project`, or the current directory. A directory without `manifest.ts` is not one: reason `not-a-project`, exit code `1`, nothing written.
- It asks the installation for the structure and writes two files: `resources/<name>/schema.ts` (the definition, as answered) and `resources/<name>/index.ts` (the generated link of "A project", with the `relations` lines exactly when `resources/<name>/relations.ts` is there). It makes the folders it needs. Each file is written whole or not at all.
- It prints `{ "resource", "fingerprint", "your_access", "files": [ { "path": "resources/<name>/schema.ts", "changed": <bool> }, ... ], "unsupported": [ ... ] }`, exit code `0`. `path` is relative to the project. Without `--json`, the same in words; each unsupported column is one line that names the table, the column and the type, and says the column is typed `unknown`.
- **Pulling twice changes nothing**: the second pull of an unchanged structure writes no file (each `changed` is false, the files' bytes and modification times are as they were).
- A file at one of the two paths that does not begin with its generated first line (`// Generated by vibe pull. Do not edit.` for `schema.ts`, `// Generated. Do not edit.` for `index.ts`) was not written by the tool: neither file is written; reason `not-generated`, exit code `1`, the message names the file.
- **Refused** (`no-grant`): exit code `3`, the API's reason and message (whom to ask; do not build against the Resource), and nothing is written or changed, also when an earlier pull's files are there.
- Not signed in, an installation that cannot be reached, and the other endings are as for every command.
- A Resource's name is checked by the tool before it is used in a path: what is not a Resource's name as the API takes one is exit code `2`.
- The tool writes inside the project only: when `resources` or `resources/<name>` is a symbolic link, or `schema.ts` or `index.ts` there is one, nothing is written anywhere; reason `not-a-project`, exit code `1`, the message names the link.

## A project: the template, creating one and checking one (ticket: The project template, and creating and checking a project)

What a Coding agent starts from (ADR 0006), and the one command that says whether a project will deploy.

### Creating a project

```
vibe new <name> [--template vite] [--directory <directory>] [--json]
```

- `<name>` is an Application's name as the API takes one; anything else, or one of the platform's own names, is exit code `2`.
- The project is made in `--directory`, or in `./<name>`. A directory that is there and not empty is reason `directory-not-empty`, and a path that is there and is no directory is reason `not-a-directory`: exit code `1`, and nothing is written. An empty directory is used; a missing one is made (with its parents). A file that cannot be written is reason `project-file`, exit code `1`, and the message names it.
- It needs no installation and no sign-in, and runs nothing but itself: no `npm`, no `git`, no network.
- It prints `{ "project": "<absolute path>", "name": "<name>", "files": [ "<path relative to the project>", ... ], "next": [ "<command>", ... ] }`, the files in the order of their paths; `next` is what to run now, in order, the first being `npm install`. Without `--json`, the same in words.
- The same program makes the same project: every file's bytes depend only on the program and `<name>`.

### Vite and TypeScript starter (Offer a Vite and TypeScript starter for Applications with browser dependencies)

Without `--template` the simple page below still works without a browser
build. `--template vite` opts in; an unknown template is a usage error
(exit 2, nothing written). Creation has the same offline, directory, SDK,
determinism and output rules above, but `next` starts with `npm ci`,
`npm test`, `npm run build`. The following details are chosen by the agent:

- A clean checkout includes `package-lock.json`, the local SDK archive and
  all browser sources. `npm ci` installs the locked dependencies including
  Vite. Like the default starter, the direct registry dependencies have
  exact versions; shared tools match the workspace lock. The SDK entry in
  the lock records the same exact Drizzle peer as the bundled SDK archive
  and the project's direct dependency, including after `vibe sdk update`.
  `AGENTS.md` stays within 120 lines and points to the browser build instructions.
  `npm test` checks both the browser TypeScript project (DOM) and
  the separate SDK project (`tsconfig.json`, no `window` or `document`).
- `npm run build` produces the static site in `public/`. The project explains
  prerequisites, the commands above, rebuilding before `vibe dev` or
  `vibe check`, and committing the sources, lock and built files before
  ordinary `vibe deploy`. Only explicit `dev --vite` and `deploy --build-static`
  workflows run Vite on the Builder's behalf.
- At `/` in `vibe dev` and on a deployed Application, a phone-width page
  (device-width viewport, no horizontal scrolling) greets the current User
  by id from `GET /api/hello` (JSON `{ "id": "<User id>" }`). On page load
  a dynamic import and a Web Worker load as separate same-origin scripts;
  the page shows “Module ready” and “Worker ready” on their respective
  successes. The User id is text, not markup.

### What a new project holds

```
AGENTS.md                 the instruction file for the Coding agent (below)
CLAUDE.md                 one line: @AGENTS.md
manifest.ts               defineManifest({ name: "<name>", description: "...", resources: {} }), a plain literal
src/index.ts              defineApp(manifest, { fetch }) answering one page that greets the signed-in User by id
src/db/schema.ts          the own database's Drizzle schema, with no table yet
migrations/               empty but for `.gitkeep`, which keeps the folder
vibe.dev.json               the test Users file: one User, `outsider`, in no Group, and no Grant
test-rows/README.md       what test rows are and how their files are named (since the ticket on the local loop in the browser)
package.json              private; dependencies @vm/sdk, drizzle-orm; devDependencies typescript, drizzle-kit, esbuild; exact versions
tsconfig.json             strict; "paths": { "@vm/own-structure": ["./src/db/schema.ts"] }; includes manifest.ts, src, resources
.gitignore                node_modules/, and what is in the tool's own folder .vibe/ but for .vibe/packages/ (git keeps the tarball)
.vibe/packages/vm-sdk-<version>.tgz   the SDK this program carries, which package.json names by this path
```

- The SDK is not fetched from anywhere: the program carries it and writes it into the project, and `package.json` depends on that file (`"@vm/sdk": "file:.vibe/packages/vm-sdk-<version>.tgz"`). So `npm install` needs the registry (or its cache) only for the other packages. Their versions are exact and are those of the repository's own lock file, which from this ticket on has `drizzle-kit` too: what a project installs is what the gate tested.
- **A new project installs and passes the check untouched**: `npm install`, then `vibe check`, ends with `0`, with no problem, no warning and no note.
- **A new project is an Application as it stands**: built with the SDK's tooling and sent as a Version, it answers `GET /` with `200`, `text/html`, and a page that has the User's id, written as text of the page (escaped for HTML).
- The default starter's page greets the User first, then gives one short instruction to edit `src/index.ts`. It has a device-width viewport and a small inline stylesheet (chosen by the agent): system font, space around the text, and readable light and dark colours following the browser. Even a long User id wraps at 320 CSS px without horizontal scrolling.
- `migrations/` of a new project holds `.gitkeep` and nothing else, and is in step with the schema, which has no table.
- `vibe.dev.json` is `{ "about": "<what the file is for>", "users": [ { "id": "outsider", "displayName": "Outsider (no access)", "email": "outsider@example.com", "groups": [] } ], "grants": [] }`. The local loop's tickets say how it is used.

### The instruction file

`AGENTS.md` is written for the Coding agent, in plain words, at most 120 lines. It says what an Application is and how it reaches data (`ctx.user().db(name)`, `ctx.user().ownDb()`, `ctx.app().ownDb()`), that access belongs to people and a refusal for a missing Grant is not a bug to work around, and how to work: look for an existing Application first, find the data, keep the Application's own data in its own database, check, deploy. It names only commands this program has: every `vibe <command>` in its code spans and code blocks is one that `vibe --help` lists, `vibe pull` and `vibe check` among them, and each later ticket that adds a command adds it to the file.

It carries the three corrections of `docs/research/agent-facing-discovery.md`:

- **Data loss.** A migration that destroys data is never confirmed by the agent on its own: it tells the Builder exactly what would be lost and asks, **unless the Builder has already clearly said that this data may be lost**, in which case it goes on and says what was lost. The file has the words `unless the Builder has already clearly said that this data may be lost`.
- **The test User with no access.** The file says `vibe.dev.json` holds a test User, `outsider`, in no Group and so with no Grant, and tells the agent to check what that User gets before it calls the work done. The file names `vibe.dev.json` and `outsider` in one paragraph.
- **Who can see a new Application.** The agent is told to report who can see a new Application **from the tool's own output**, naming the people or Groups the tool named, and never from its own guess. The file has the words `from the tool's own output`.

And one rule the trial showed is needed: when `vibe pull` is refused for want of a Grant, the agent stops and tells the Builder which Resource, what for, and whom to ask; it does not invent the Resource's tables, mock its data or quietly drop the feature. This is one paragraph of the file, which names `vibe pull` and the Builder and has the words `refused`, `ask`, `invent` and `mock`.

### Checking a project

```
vibe check [--project <directory>] [--timeout <seconds>] [--json]
```

The project is `--project` or the current directory; one without `manifest.ts` is `not-a-project`, as for `vibe pull`. The check needs the tool signed in (it asks the installation which Resources are registered and what the Builder holds), Node 22 or later on the `PATH`, and the project's packages installed. It writes nothing in the project, not even for a while: no file or folder of the project is made, changed or removed, `migrations/` included. It makes four checks (and the later checks of "A Version is made only of a bundle that loads" and "Static files"), each from what is on the machine now, and reports every problem it finds, not only the first:

| `check` | What must hold | `reason` when it does not |
|---|---|---|
| `manifest` | `manifest.ts` is a plain literal of the right shape (as the SDK's tooling reads it, without running it) | the tooling's own: `manifest-missing`, `manifest-not-literal`, `manifest-invalid`, with `file`, `line`, `column` |
| `resources` | every Resource the Manifest declares is registered on the installation | `resource-not-registered` |
| | and is pulled: `resources/<name>/schema.ts` and `resources/<name>/index.ts` are both there, each beginning with the first line `vibe pull` gives it | `resource-not-pulled` |
| `migrations` | `migrations/` is in step with `src/db/schema.ts`: generating migrations now would write no migration (no `.sql` file; the journal `drizzle-kit` keeps beside them is not one). `migrations/` is as `drizzle-kit generate --dialect postgresql --schema src/db/schema.ts --out migrations` leaves it, or holds no migration at all. A change `drizzle-kit` asks a question about and writes nothing for (a renamed column) is not in step either | `migrations-behind`; and `own-schema-failed` when `drizzle-kit` cannot load `src/db/schema.ts` (it is not there, it throws, it imports what is not there): the message has the tool's own words and says to correct the file; and `migrations-unreadable` when `drizzle-kit` cannot read `migrations/` itself (a journal or a snapshot that is not as it wrote them), or when the journal and the `.sql` files do not agree (a migration the journal names whose `.sql` file is not there, which `drizzle-kit` does not look at; a `.sql` file the journal does not name): the message has the tool's own words or names the file, and says that migrations are never edited by hand and to bring the folder back as it was last committed. The journal is read up to 4 MiB (a larger one is `migrations-unreadable`); of the files that do not agree the message names ten, and then says how many more |
| `types` | the project type-checks (`tsc --noEmit` with the project's own `tsconfig.json` and TypeScript) | `type-error`, one problem per error, with `file`, `line`, `column` and the compiler's message; at most 50, and then one last problem of the same check and reason, with `"more": <how many more>` and no `file`, `line` or `column`, whose message says how many more |

- A tool's own words in a message are its error, not its stack: no line of a stack trace, and no path of the check's own folder (a file of the copy of `migrations/` is named as the project's, `migrations/...`).
- **Every problem's message names the fix**: for `manifest-not-literal`, what was found and that the Manifest must be a plain literal because the platform reads it without running code; for `resource-not-registered`, that no such Resource is registered, the names that are, and to correct the name or ask a Platform administrator; for `resource-not-pulled`, the command `vibe pull <name>` (and, when a file is there that the tool did not write, which file, and that it is to be moved away first); for `migrations-behind`, that `src/db/schema.ts` changed since the last migration and how migrations are generated (the command `vibe generate`, of the section "Generating migrations"); for `type-error`, the file and line (an error the compiler gives with no place, such as a `tsconfig.json` that is not there, is a `type-error` whose `file`, `line` and `column` are null).
- **A warning does not fail the check.** When the Builder's own Access level on a declared Resource is below the declared one (`structure` or none against `read`; `read` against `write`), the check warns: reason `own-grant-below-declared`, with `resource`, `declared`, `held` (`"structure"`, `"read"`, or `null` for no Grant) and `contact`; the message says that the Builder, and every User whose Groups hold no Grant at that level, will be refused that Resource's operations by the Application, and whom to ask.
- **A note says what is worth knowing.** A Resource that is pulled (a folder `resources/<name>/` whose `schema.ts` begins with the first line `vibe pull` gives it) and not declared in the Manifest is a note: reason `pulled-not-declared`, with `resource`; the message says to declare it or remove the folder.
- With `--json`, standard output is one object: `{ "ok": <bool>, "problems": [ { "check", "reason", "message", ... } ], "warnings": [ { "reason", "message", ... } ], "notes": [ { "reason", "message", ... } ] }`, and when `ok` is false also `"error": { "reason": "check-failed", "message": "<how many problems, and the first>" }`, as every command that does not end with `0` has. Without `--json`, the problems, warnings and notes in words: on standard output when the check passes, on standard error when it fails. Text of the installation's and of the project's files is printed as the tool prints any text that is not its own.
- **Exit codes**: `0` when there is no problem (warnings and notes or not); `1` when there is a problem (`check-failed`); `4` not signed in; and as for every command otherwise. What is looked at first, in this order: the command line (`2`), the project (`not-a-project`), the sign-in (`4`), then `node` (`node-missing`), then the packages (`not-installed`). What the check itself needs and does not find is exit code `1` with its own reason and the fix: `node-missing` (no `node` on the `PATH`, or older than 22), `not-installed` (the project's packages are not installed: run `npm install`; decided by whether `@vm/sdk`, `typescript` and `drizzle-kit` resolve from the project as Node resolves them).
- **The check has an end**: 300 seconds in all, or `--timeout <seconds>` (a whole number from 1 to 3600; anything else is exit code `2`). Past it the check ends with exit code `1`, reason `check-timed-out`, and the message names the check it was in. What it starts it also stops, and what those started in their turn: each tool runs in a process group of its own, and nothing of the group is left running when the check ends, in time or not. (A process that leaves its group on purpose is not followed; the check runs the Builder's own project as the Builder.)
- **A check that is interrupted** (`SIGINT`, `SIGTERM` or `SIGHUP`, as a Coding agent's harness sends when it gives up on a command) ends the same way: it stops what it started, and ends with exit code `1`, reason `interrupted`.
- What the check needs to write, it writes in a folder of its own (mode `0700`) in the system's temporary folder (`TMPDIR`), the tools it runs included (that folder is their `TMPDIR`), and removes it in every ending: passed, failed, out of time, interrupted. This holds too for a project whose `tsconfig.json` has the compiler keep build information (`incremental`, `composite`): none is written in the project.
- The check runs the project's own tools (`tsc`, `drizzle-kit`, the SDK's tooling), each found as Node resolves its package from the project and run with the `node` on the `PATH` (`typescript`'s `tsc` and `drizzle-kit` by the `bin` of their `package.json`; the SDK's `tooling/main.js`), and so whatever `src/db/schema.ts` imports: as the Builder, on the Builder's machine, like any build. It does not run the Manifest, runs of `src/index.ts` only its top level (the `load` check of "A Version is made only of a bundle that loads"; no request is made), and it reads no `drizzle.config.*`: the schema is `src/db/schema.ts` and the migrations are in `migrations/`, always.
- When the Manifest cannot be read, the `resources` check has nothing to go by and is left out; the other checks are still made.

## Generating migrations (ticket: Generate migrations, stopping before data is lost)

Nobody writes a migration by hand: the tool makes it from `src/db/schema.ts`, by running the project's `drizzle-kit` on the Builder's machine, and stops before one that destroys data.

### The command

```
vibe generate [--project <directory>] [--name <name>] [--allow-data-loss] [--empty] [--timeout <seconds>] [--json]
```

- The project, `node`, the packages, the end of the command (`--timeout`, 300 seconds without it, `check-timed-out` becoming `generate-timed-out`), an interruption, the folder of its own in `TMPDIR`, the process groups, and the way a tool's words are quoted are all as for `vibe check`. It needs no sign-in and asks the installation nothing. What is looked at first, in order: the command line (`2`), the project (`not-a-project`), `node` (`node-missing`), the packages (`not-installed`; only `drizzle-kit` is needed).
- It runs `drizzle-kit generate --dialect postgresql --schema src/db/schema.ts` against a copy of `migrations/` in its own folder, looks at what that wrote, and only then writes in the project. **Nothing is written in the project unless a migration is generated**: every other ending leaves every file and folder of the project as it was.
- **A migration generated** is three files in `migrations/`: the migration `<name>.sql`, its snapshot `meta/<number>_snapshot.json`, and the journal `meta/_journal.json`, each written whole (a temporary file beside it, then renamed), the journal last. **All three or none**: when one of them cannot be written (reason `project-file`, exit code `1`, the message names it), those written before it are removed again, and the project is as it was. `migrations/` or `migrations/meta/` that is a symbolic link is not written through: reason `not-a-project`, nothing written. It prints, exit code `0`:

  ```json
  { "generated": { "name": "0001_add_notes", "file": "migrations/0001_add_notes.sql", "statements": 2, "destroys": [] },
    "files": [ "migrations/0001_add_notes.sql", "migrations/meta/0001_snapshot.json", "migrations/meta/_journal.json" ] }
  ```

  `files` in the order of their paths. `generated` has these four fields and no other. Without `--json`, the same in words, with the three files by path and the SQL's statements, and saying to read them and to commit the three files.
- `--name <name>` gives the migration's name after its number (`0001_<name>`): 1 to 100 lower-case letters, digits and `_`; anything else is exit code `2`. Without it the name is `drizzle-kit`'s own.
- **Nothing to generate**: when `src/db/schema.ts` has not changed since the last migration, exit code `0`, `{ "generated": null, "files": [] }`, and in words that the migrations are in step with the schema. Nothing is written.
- After a migration is generated, `vibe check` finds `migrations/` in step, and generating again generates nothing.
- **The platform applies what it generates**: the migrations of `migrations/`, in the journal's order, each as `{ "name": "<its tag>", "sql": "<the file's text>" }`, are what a Version carries (section "Migrations travel with the Version").

### A migration that destroys data

A generated migration destroys data when one of its statements:

| The statement | What is lost | In `destroys` |
|---|---|---|
| drops a table | the table's rows | `{ "what": "table", "table": "<schema.table>" }` |
| drops a column | the column's values | `{ "what": "column", "table", "column" }` |
| changes a column's type to one that is not wider | values that do not fit the new type are cut or the migration fails | `{ "what": "type", "table", "column", "from": "<type>", "to": "<type>" }` |
| drops a schema | what was in it | `{ "what": "schema", "schema": "<name>" }` |

- `table` is always `<schema>.<table>` (`public.notes`). `from` is the type as the last snapshot has it and `to` as the statement has it (`numeric(10, 2)`, `varchar(20)`). A dropped schema whose tables are dropped with it is each table and then the schema, in the order of the statements. A statement that destroys nothing (such as the `DISABLE ROW LEVEL SECURITY` that `drizzle-kit` writes before a `DROP TABLE`) is in neither list.
- **Wider** is exactly: `smallint` to `integer` or `bigint`; `integer` to `bigint`; `real` to `double precision`; `varchar(n)` to `varchar(m)` with m ≥ n, to `varchar` without a length, or to `text`; `char(n)` to `text`; `numeric(p,s)` to `numeric(p2,s2)` with s2 ≥ s and p2 − s2 ≥ p − s, or to `numeric` without precision. Every other change of type counts as destroying: the tool does not guess. The old type is read from the last snapshot; a type it cannot find there counts as not wider, and `from` is then null.
- **It stops**: exit code `3`, reason `data-loss`, nothing written. Beside `reason` and `message` the error has `"destroys": [ ... ]` (every one, in the order of the statements) and `"statements": [ "<each destroying statement, as the migration has it, without the breakpoint line>" ]`, and nothing else. The message names each thing that would be lost, says that deploying an older Version later does not bring it back, and says: ask the Builder, telling them exactly what would be lost, unless the Builder has already clearly said that this data may be lost; then run the command again with `--allow-data-loss`.
- **With `--allow-data-loss`** the migration is generated as any other, exit code `0`, and `generated.destroys` lists what it destroys; in words it says what will be lost when the migration is applied.
- `--allow-data-loss` on a migration that destroys nothing changes nothing.
- The decision is made on the statements, read with the platform's own Postgres parser (the one that splits a migration), not on a pattern in the text: `DROP TABLE` inside a string or a comment is not a statement. A migration the parser cannot read stops the command with reason `migration-unparseable`, exit code `1`, nothing written.

### A change `drizzle-kit` asks about

When a table or a column disappears from `src/db/schema.ts` and another appears in the same place, `drizzle-kit` asks whether it was renamed, and without a terminal it writes nothing and still ends with `0`. The tool notices: exit code `1`, reason `rename-not-generated`, nothing written, and never a word that says a migration was generated. The message says that `drizzle-kit` cannot tell a rename from a removal and an addition, and gives the path that needs no question, one step at a time, each followed by `vibe generate`:

1. add the new column (or table) to `src/db/schema.ts`, keeping the old one: `vibe generate`;
2. copy the values: `vibe generate --empty --name <name>` writes an empty migration; put the one statement that copies the values in it (`UPDATE ... SET <new> = <old>`);
3. remove the old column (or table) from `src/db/schema.ts`: `vibe generate`, which stops for the data that the old one holds, as above.

### An empty migration

`vibe generate --empty [--name <name>]` writes a migration with no statement, for the Builder's own SQL (copying values, as above): the only migration ever edited by hand, and only until it is committed. It is generated only when the schema is in step with the migrations (otherwise reason `migrations-behind`, exit code `1`: generate the pending change first; so too when the pending change is one `drizzle-kit` asks about). Output as for a generated migration, with `"statements": 0`. What is written into it afterwards is not looked at by this command; the deploy looks at every migration it sends.

### What stops it before `drizzle-kit` is asked

As `vibe check` reports them, here as the command's ending (exit code `1`, nothing written): `own-schema-failed` and `migrations-unreadable`, with the same messages. From this ticket on, the fix both commands give for `migrations-unreadable` names `vibe generate` for the migrations the schema then needs (never `drizzle-kit` run by hand), and, for a `.sql` file the journal does not name, says to remove it if it was never committed (bringing the folder back does not remove a file git does not know).

### The instruction file and the check

From this ticket on, the template's `AGENTS.md` names `vibe generate` in its table of commands and in its rules (where it said how to run `drizzle-kit` by hand), and `vibe check`'s `migrations-behind` message gives the command `vibe generate`.

### What this does not close

- A removed enum label, a tightened constraint (`NOT NULL`, a check, a unique) and a dropped default make a migration that may fail on the rows that are there; they lose nothing and are not stopped.
- What a Builder writes into an empty migration is theirs; the deploy asks again about every migration that destroys data when a Version is already serving.

## Deploying (ticket: Deploy: a Version built on the Contributor's machine goes live)

One explicit command that never waits for an approval (ADR 0009, ADR 0016). The Version is built on the Contributor's machine and sent whole; the platform creates the Application at its first deploy, applies the migrations, and switches the address.

### On the platform's API

- `POST /v1/applications/<name>/versions` takes one more field, optional: `"structures": { "<resource>": "sha256:<64 hex>" }`, the fingerprint of each shared structure the Version was built against. Every key must be a Resource the Version declares and every value a fingerprint in that form; otherwise `400 malformed`. Left out or `null`, it is an empty object. The hex digits are lower-case. The Version's record gains `"structures"`, as sent, for ever.
- The messages of `migration-failed` and `migration-refused` say that a Version still serves only when one does: for an Application with no Version serving they say that nothing was applied and name no Version. `vibe deploy` gives the words of `migration-refused` as the API has them.
- Nothing else of the API changes: the tool creates the Application with `POST /v1/applications` when there is none of the Manifest's name, with the Manifest's `description`.

### The command

```
vibe deploy [--project <directory>] [--allow-data-loss] [--timeout <seconds>] [--json]
```

The project, `node`, the packages, the folder of its own in `TMPDIR`, the process groups, an interruption and the way a tool's words are quoted are as for `vibe check`. `--timeout` (300 seconds without it; `deploy-timed-out`, the message naming what it was doing) holds everything the command does on the machine; sending the Version has its own end, below. What is looked at, in this order, each ending the command when it does not hold:

1. The command line (`2`), the project (`not-a-project`), the sign-in (`4`).
2. **Git.** `git` on the `PATH` (`git-missing`, exit code `1`); the project is inside a Git repository with at least one commit (`not-a-repository`, exit code `1`; also a repository whose commits are not named by 40 hex digits, the SHA-256 object format, since the platform records a commit by them); and **nothing of the project's folder is uncommitted**: no file changed, staged, removed or untracked (ignored files do not count), else reason `uncommitted-changes`, exit code `1`, with `"files": [ "<path relative to the project>", ... ]` (each file by its own path, also those of a folder git does not know and those whose names have spaces or other letters, a file renamed by both its names, in the order of their paths; at most 50, and `"more": <n>` when there are more), and a message that says to commit them and deploy again. The Version's commit is the repository's `HEAD`.
3. `node` and the packages, as for `vibe check`.
4. **The Application.** A Manifest that cannot be read has no name to look for: this step is left out and the checks of step 6 end the deploy. When the installation has an Application of the Manifest's name and the User is not a Contributor of it: exit code `3`, reason `not-a-contributor`; the message names its Contributors and says to ask one of them, or to choose another `name` in `manifest.ts`. Nothing is built or sent. When it has none, the deploy will create it.
5. **Each declared Resource is pulled again**, as `vibe pull` does. A structure that has changed since it was pulled is written into `resources/<name>/` (the only files a deploy changes in the project). A Resource the User holds no Grant on cannot be pulled, and neither can one whose shared database does not answer (`structure-unavailable`): the pulled definition in the project is used as it is, with the fingerprint its second line gives, and the deploy warns (below). A declared Resource that is not registered, or not pulled, is left to the checks.
6. **The checks of `vibe check`**, on the project as it now is: `manifest`, `resources`, `migrations`, `types`, `load` ("A Version is made only of a bundle that loads") and, for a Manifest with `static`, `static` ("Static files"). A problem ends the deploy exactly as it ends the check: exit code `1`, reason `check-failed`, the same report. So a changed structure fails the deploy only when the code no longer type-checks against it; the files stay updated, and the message of the failed deploy says which Resources' structure changed.
7. **Data loss.** When a Version is already serving and a migration this Version adds destroys data (as "Generating migrations" decides it, and besides: a `TRUNCATE` or a `DELETE`, at the top of a statement or in its `WITH`, which only a migration written by hand has; `{ "what": "rows", "table" }`): exit code `3`, reason `data-loss`, with `"migrations": [ { "migration": "<its name>", "destroys": [ ... ], "statements": [ ... ] } ]`, one item for each such migration in their order, unless `--allow-data-loss` is given. The message is the one of `vibe generate`, and says this is asked again at deploy because the rows are there now. With no Version serving, nothing is asked: there are no rows. A changed type is judged against the snapshot of the migration before it, each migration by its own. An added migration the parser cannot read ends the deploy, when a Version is serving, with reason `migration-unparseable`, exit code `1`, as in `vibe generate`. With `--allow-data-loss` the migrations are sent as they are; a `TRUNCATE` is then refused by the platform, which never truncates a table that has history (`migration-failed`, code `VM002`, below): only a `DELETE` removes rows.
8. The migrations the serving Version has must be the beginning of the project's (same names, same text): else reason `migrations-diverged`, exit code `1`, saying which migration differs and to bring `migrations/` in line with the repository's history (another Contributor's migrations may not be pulled yet).

Then the Application is created when there is none, and the Version is sent: the bundle that the `load` check of step 6 built and loaded (a project that does not build is that check's problem `build-failed`, one problem for each of the tooling's `errors`, and the deploy ends `check-failed` there; until "A Version is made only of a bundle that loads" the bundle was built after the checks and such a project ended the deploy with reason `build-failed`), the Declared access of the Manifest, the migrations of `migrations/` in the journal's order, the commit, and the fingerprints. A migration whose text is not UTF-8 ends the deploy with reason `migrations-unreadable`, exit code `1`. When the bundle and the migrations together are over 16 MiB the tool sends nothing and ends with reason `too-large`, exit code `1`.

### What it prints

Exit code `0`:

```json
{ "application": "incident-board", "address": "incident-board.<domain>", "version": 3,
  "created": false, "git_commit": "<40 hex>",
  "migrations_applied": [ "0002_add_notes" ],
  "structures": { "devops": "sha256:..." },
  "pulled": [ { "resource": "devops", "changed": true, "files": [ "resources/devops/schema.ts" ] } ],
  "visible_to": { "contributors": [ "<user id>", ... ] },
  "warnings": [ ... ], "notes": [ ... ] }
```

- `created` is true when this deploy created the Application. `migrations_applied` are those this Version added. A Manifest with `static` adds the member `static` (`{ files, sent, bytes_sent }`, "Static files: The command"), and a Manifest without it does not. `pulled` has every declared Resource, by name; `files` are the ones the deploy changed.
- **Who can see it**: `visible_to.contributors` are the Application's Contributors, by user id, as the installation answers them. (From the ticket on Contributors and sharing on, `visible_to` is the object of "Contributors and sharing: The tool", and the words name whom the Application is shared with.) In words: that the Application is live at its address as Version n, and that it is visible to its Contributors only, each by name, and to nobody else until it is shared. The words never say more than that (no Group, no "your team").
- When a structure changed: the words (and a note, reason `structure-updated`, with `resource` and `files`) say that the pulled definition was updated, that the Version was built against the new structure, and to commit those files.
- **Warnings and notes** are the check's (`own-grant-below-declared`, `pulled-not-declared`); the deploy goes on. For a declared Resource the User holds no Grant on, the warning also says its structure could not be pulled again and the definition in the project was used. For one whose shared database did not answer, the warning is reason `structure-not-pulled`, with `resource`, and says the same.

### What the installation may answer

- `migration-failed` (`422`): exit code `1`, the reason, and beside it `migration`, `code` and `database_message` as the API gave them; the message has the database's error and says that nothing was changed and that the Version that was serving, when there was one, goes on serving.
- `migration-refused` (`422`): exit code `1`, with `rule` and `migration`.
- `not-a-contributor` (`403`, when the User stopped being one meanwhile), `migrations-diverged` (`409`), `too-large` (`413`: the bundle and the migrations together are over 16 MiB): the API's reason and message, exit code `3` for the first and `1` for the others.
- **An Application this deploy created stays** when its Version is then not taken, whichever way the deploy ends after creating it (a refusal above, no answer): it has no Version and nothing is at its address. The error then has `"created": true` beside its reason, and its message says that the Application now exists with no Version. The next deploy has `created` false.
- Sending a Version waits up to 120 seconds for the answer (migrations run before it). Past that: exit code `1`, reason `unreachable`, and the message says the Version may or may not have gone live and to look with `vibe applications` before deploying again.

### From a new project

A project made by `vibe new`, with its packages installed and committed, deploys as it stands: `vibe deploy` creates the Application, and a signed-in User gets the template's page at `<name>.<domain>`.

### The instruction file

(The passage on static files is "Static files: The instruction file".) From this ticket on the template's `AGENTS.md` names `vibe deploy` in its table of commands and in "How to work" (in place of the sentence that there is no deploy command), says a deploy needs everything committed, that a destroying migration is asked about again at deploy, that a migration written by hand removes rows with `DELETE` and never with `TRUNCATE` (which the platform refuses), and that the agent tells the Builder who can see the Application from the deploy's own output.

### What this does not close

- The Application's `description` is the Manifest's at its first deploy; a later change of it is not sent.
- The confirmation for data loss is the tool's: the API takes a Version whose migrations destroy data from whoever is a Contributor.
- A structure that changes between the pull and the answer is not noticed until the next deploy.
- The data-loss question reads the statements of a migration, not what they run: SQL inside a `DO` block or a function is not looked at, and an `UPDATE` that overwrites values is not counted.

## Versions, going back, and logs (ticket: Versions: list them, go back to the previous one, read logs)

A Contributor sees an Application's Versions and which one serves, goes back to an earlier one with one command, and reads what the Application printed and the errors it raised, request by request.

### Going back, on the platform's API

`POST /v1/applications/<name>/go-back`, by a Contributor, with `{ "from": <number>, "to": <number, optional> }`. A Platform administrator who is not a Contributor is `not-a-contributor` here, as anyone else: reading logs is all this ticket gives them.

- `from` is the Version the caller saw serving; `to` is the Version to serve instead, `from - 1` when it is left out or `null`. Answers `200`:

  ```json
  { "application": "incident-board", "serving_version": 2, "was": 3,
    "migrations_not_undone": [ "0002_add_notes" ] }
  ```

- **At once.** Once the `200` has been received, every new request to the Application is served by Version `to`, with its bundle and its Declared access. Requests already in flight finish on the Version they started on. `GET /v1/applications/<name>` has `serving_version` `to`.
- **Migrations are not undone.** The Application's own database stays as the latest Version's migrations left it. `migrations_not_undone` names the migrations the Application's latest Version has and Version `to` has not, in their order: Version `to`'s code now runs against a database that has them.
- **Versions are not removed or renumbered.** The Version gone back from is still a Version; the next one sent is numbered after the latest, and its migrations must continue the latest Version's, as before (they are the ones applied).
- **Only backwards.** `to` must be a Version of the Application numbered below `from`. To serve a later Version again, send it again.
- Refusals, after the ones every request of the API has (`not-found` for no such Application, then `not-a-contributor`, then `malformed`):

  | Status | When | `reason` |
  |---|---|---|
  | 400 | `from` is missing or not a positive integer; `to` is given and is not a positive integer below `from` | `malformed` |
  | 409 | The Application's serving Version is not `from` (someone deployed or went back meanwhile; also when it has no Version); the message names the one that serves | `serving-changed` |
  | 409 | `from` serves and is Version 1: there is none before it | `no-previous-version` |

  A refused go-back changes nothing. Two go-backs with the same `from` sent at once: one answers `200`, the other `serving-changed`.
- The program's log gets one record: `event` `went-back`, with `application`, `user`, `from`, `to`.
- Any other method on the path is `405`.

### The latest Version, and the list of Versions

- The Application's object (`POST /v1/applications`, `GET /v1/applications/<name>`) gains `"latest_version": <number or null>`: the highest-numbered Version, null when there is none. After a go-back it is above `serving_version`.
- `GET /v1/applications/<name>/versions` takes `?limit=<n>` (1 to 1000; any other value, or the parameter given twice, is `400` `malformed`): the newest `n` Versions, still oldest first. Without it: the newest 1,000. An answer never holds more.

### Logs, on the platform's API

The platform keeps, for each request an Application was given, what its code printed and the errors it did not catch, and gives them to the Application's Contributors and to Platform administrators.

`GET /v1/applications/<name>/logs`, by a Contributor of the Application or a Platform administrator; anyone else is `403` `not-a-contributor` (after `not-found`). Answers `200`:

```json
{ "entries": [
    { "id": "<cursor>", "time": "<RFC 3339>", "request": "<the request's x-vm-request-id>",
      "version": 3, "user": "<user id>", "method": "GET", "path": "/notes", "status": 500,
      "printed": [ { "level": "log", "message": "loading notes", "loading": false } ],
      "uncaught": [ "<the error's message and stack>" ],
      "truncated": false, "dropped_before": 0 } ],
  "next": "<cursor>" }
```

- **One entry for each request the Application's code was given.** A request answered before that (the platform was busy, a body whose stated length is over the bound, a method the platform does not hand on) has none; a request whose body failed while it was being read (no length stated and past the bound, or no byte for 10 seconds) was given to the code and has one, whatever the platform answered in the end ("What an Application is handed"). `version` is the Version that served it; `user` the signed-in User's id; `path` is without the query; `status` is what was answered. `printed` is what its code printed, in order, `level` the console method's name: the lines the script printed while it was loaded for this request first, with `"loading": true` (the program's log has those records with a null `request`, as before), then the lines of the request itself, with `"loading": false`. `uncaught` are its `uncaught` records' `error`, each the message and the stack as the program's log has it.
- **What code prints after its request ended** (work it left unawaited, if it runs at all) is in no entry: only the program's log has it. So every entry is a request's, and none of its fields is null.
- **Order.** Entries are oldest first, in the order the requests ended. `id` is a cursor: text, not promised to be a number.
  - Without `after`: the newest `limit` entries (`?limit=<n>`, 1 to 1000, default 100).
  - `?after=<cursor>`: the entries after that one, the oldest `limit` of them. `next` is the cursor of the last entry answered; with no entry answered it is `after` as given, or, without `after`, a cursor after which only entries made later come. So reading with `after=<next>` again and again gives every entry once: this is how logs are followed.
  - `?request=<id>`: only the entry of that request (none when there is none, or when it is another Application's). It goes with `after` and `limit`.
  - A `limit` outside 1 to 1000, an `after` that has not the form of a cursor, a parameter given twice: `400` `malformed`. (A cursor is opaque: one the caller made up may be taken, and then answers as a place in the log.) Unknown parameters are ignored.
- **When it can be read.** An entry can be read within 2 seconds of its response, when the platform database answers. It is written after the request and never in its way: no request waits for it, and a request is answered the same when it cannot be written.
- **Bounds.** Each has a stated end, and `truncated` is true in an entry any of them cut:
  - a `message` longer than 8,192 bytes is cut to that (at a character boundary); an `uncaught` error longer than 16,384 bytes likewise;
  - at most 200 `printed` records and 64 KiB of messages for one request (the record whose message would pass 64 KiB is not kept, nor any after it), and at most 10 `uncaught`; what comes after is not kept in the entry (the program's log still has every record).
  - A NUL character in a message or an error is kept as U+FFFD (the platform database cannot hold it); the program's log has it as it was.
  - The platform keeps the newest 5,000 entries of an Application; older ones are deleted as new ones are written, at the latest when 100 more have been: an Application never has more than 5,100.
  - When entries are made faster than the platform database takes them (more than 1,024 waiting), entries are dropped, not requests held: the next entry kept has in `dropped_before` how many were dropped before it.
- Logs hold what the Application chose to print. They are not the Operation log: a Platform administrator's record of every operation is that one, and nothing here replaces or feeds it.
- Entries of an Application stay when a Version is gone back from. Any other method on the path is `405`. (A request a static file answers has no entry: "Static files: Serving".)
- The program's own log (standard error) is as before: every record, unchanged.

### The commands

```
vibe versions <application> [--limit <n>] [--json]
vibe go-back <application> [--to <number>] [--json]
vibe logs <application> [--request <id>] [--after <cursor>] [--limit <n>] [--follow] [--json]
```

All three need a sign-in (`4`) and name the Application on the command line; an Application the installation does not have is the API's `not-found`, exit code `3`.

**`vibe versions`** prints the Application's Versions, oldest first, exit code `0`:

```json
{ "application": "incident-board", "address": "incident-board.<domain>", "serving_version": 2, "latest_version": 2,
  "versions": [ { "number": 1, "git_commit": "<40 hex>", "deployed_at": "<RFC 3339>", "deployed_by": "<user id>", "serving": false },
                { "number": 2, "git_commit": "...", "deployed_at": "...", "deployed_by": "...", "serving": true } ] }
```

- `deployed_at` and `deployed_by` are the Version's `created_at` and `created_by`. `latest_version` is beside `serving_version`. It prints the newest 100 Versions, or the newest `--limit <n>` (1 to 1000; else exit code `2`); when there are older ones, in words it says how many are not shown and that `--limit` shows more. The serving Version has `serving` true when it is among those printed; `serving_version` names it always (null, and `versions` empty, when the Application has no Version).
- In words: one line for each Version with its number, its commit, when and by whom, and the serving one marked with the word `serving` (no other line has that word); with none, that the Application has no Version yet and that `vibe deploy` sends the first.

**`vibe go-back`** asks which Version serves, then goes back from it: to the one before it, or to `--to <number>`. Exit code `0`:

```json
{ "application": "incident-board", "address": "incident-board.<domain>",
  "serving_version": 2, "was": 3, "migrations_not_undone": [ "0002_add_notes" ] }
```

- In words: that Version 2 serves now at the address, in place of Version 3; **that migrations are not undone**, always, and when `migrations_not_undone` names some, which they are, that the own database keeps what they made, that Version 2's code now runs against it, and that the next deploy must still carry them in `migrations/` (a deployed migration is never removed).
- `--to` must be a positive integer (else exit code `2`). An Application with no Version, or whose serving Version is its first: reason `no-previous-version`, exit code `3`, and the message says there is nothing to go back to. `--to` that is not an earlier Version of the Application: reason `no-such-version`, exit code `3`, naming the Versions there are. The API's `serving-changed` (someone deployed or went back between the tool's two requests): exit code `3`, with the API's message; run the command again after looking with `vibe versions`. `not-a-contributor`: exit code `3`.
- It asks nobody: going back destroys nothing and is undone by deploying.

**`vibe logs`** prints the Application's log entries, oldest first, exit code `0`:

```json
{ "application": "incident-board", "entries": [ ... as the API gives them ... ], "next": "<cursor>" }
```

- `--request`, `--after` and `--limit` are the API's (`--limit` outside 1 to 1000 is exit code `2`; an `--after` the API does not take is its `malformed`, exit code `3`). Without `--after` it prints the newest; `--after <next>` of an earlier run prints what came since.
- In words, for each entry: a first line with the time (RFC 3339, UTC), the request's id, the User, the Version, the method, the path and the status; then each printed line with its level; then each uncaught error with its stack, indented. A cut entry says it was `cut`, and dropped entries are said where they are missing. With no entry: `no entries` (yet).
- Everything of an entry is text of the Application's or of a User's: in words it is escaped as any text of the installation's is (a control character never reaches the terminal raw; a line end inside a message begins a new, indented line).
- **`--follow`** prints the newest entries as without it, then goes on printing each new entry as it is made, until it is interrupted (`SIGINT`, `SIGTERM`, `SIGHUP`): exit code `0`. It asks the installation again about once a second. With `--json` it prints one JSON object on a line for each entry (the entry, with `"application"` beside its fields) and no enclosing object: the one command whose `--json` output is more than one object. When the installation stops answering it ends with `unreachable`, exit code `1`, after what it has printed; when the sign-in ends, with exit code `4`. With `--json` such an ending is one last line, the usual `{ "error": ... }` object.
- A closed standard output ends `--follow` without a crash: exit code `1`, reason `output-closed`, whether it was closed before the command started or while it ran (it is noticed when the next entry is printed).

### Deploying after going back

`vibe deploy` compares the project with the Application's **latest** Version (`latest_version`, read by itself: a deploy never reads the list of Versions), not the serving one: its migrations are the ones applied. So after a go-back, `migrations_applied` names only what the new Version adds to the latest Version's, the data-loss question is asked about those alone, and `migrations-diverged` is told against the latest Version's. (In "Deploying", "the serving Version" and "a Version is already serving" read so from this ticket on: the Application's latest Version, and an Application that has a Version.)

### The instruction file

From this ticket on the template's `AGENTS.md` names `vibe versions`, `vibe go-back` and `vibe logs` in its table of commands, and says: to debug, read `vibe logs <name>` (a response's `x-vm-request-id` is what `--request` takes; `--after` with the `next` of the last run reads what came since; `--follow` does not end by itself); that `vibe go-back` is the quick way out of a bad deploy and does not undo migrations, so `migrations/` keeps them.

### What this does not close

- An entry is made when its request ends: a request that never ends within the platform's limits has none until then, and what was printed by a request in flight when the program stops is only in the program's log.
- Who went back and when is in the program's log only; the API does not list it.
- Entries still waiting to be written when the process is ended are lost (at most the last 2 seconds' when the platform database answers); the program's log has their records.
- The queue of entries waiting is one for all Applications: when one Application makes entries faster than the platform database takes them, other Applications' entries are dropped with its own, each told by `dropped_before`. No request is slowed.
- Logs are kept by count (5,000 entries an Application), not by age; an installation cannot set another number yet.
- A Contributor reads everything the Application printed, whatever User's request printed it.

## The local loop: one request as a test User (ticket: Local loop: run the Application on the Builder's machine and send a request as a test User)

The same program in its local mode (ADR 0010, ADR 0015). One command builds the project, runs it on the Builder's machine beside a private Postgres with a stand-in for each pulled Resource, sends it one request as a test User of the project, prints the response, and stops everything it started. Nothing of it reaches the installation, and nothing of a real Resource but its structure is on the machine.

### What a pull writes, from this ticket on

- `GET /v1/resources/<name>/structure` gains `"standin_sql"`: the statements that make an empty stand-in of the structure, an array of texts, one a statement, each ending with `;`, and `"contact"`: the Resource's contact. `vibe pull` writes a third file, `resources/<name>/standin.sql`, under the same rules as the other two (written whole or not at all, not written over a file the tool did not write, no link followed, unchanged when the structure is; it is in `files`). Its first lines are `-- Generated by vibe pull. Do not edit.`, `-- Resource: <name>  Fingerprint: sha256:<64 hex>` and `-- Contact: <the contact, on one line>`; then an empty line and the statements of `standin_sql` in order, an empty line after each.
- **A deploy's pull** (step 5 of "Deploying") writes `schema.ts` and `standin.sql` when the structure has changed since it was pulled, and both are in that `pulled` entry's and that note's `files`; it writes nothing when the structure is the same (a `standin.sql` that is missing stays missing until `vibe pull`), and it never touches `vibe.dev.json`.
- **The stand-in's statements**, one a statement, in this order, the same text for the same structure:
  1. each schema but `public`; each enum, with its labels;
  2. each table, with its columns in order, each with its type, `NOT NULL`, identity (`serial` kinds as such), a generated column with its expression, and the table's primary key and unique constraints. A view, a materialized view and a partitioned table are each an ordinary table with the same columns. A column whose type is not Postgres's own nor an enum listed (a domain, a composite, an extension's type) is `text`;
  3. each default, as one `ALTER TABLE ... ALTER COLUMN ... SET DEFAULT ...`;
  4. each foreign key between listed tables, as one `ALTER TABLE ... ADD CONSTRAINT ...`.
  It holds no row, no privilege, no owner, no comment of the database's, and nothing of the Resource's connection.
- **The Builder's own Grant is copied into `vibe.dev.json`** by the same pull: the file gains (or keeps) a test User `{ "id": "builder", "displayName": "The Builder (your own access)", "email": "builder@example.com", "groups": [ "builder" ] }` and the Grant `{ "group": "builder", "resource": "<name>", "access": "<your access>" }`, replacing the one that Group had on that Resource. A User `builder` already in the file is kept as it is, with `builder` added to its `groups` when it is not among them; a new one is added after the others, and a new Grant after the others. Everything else in the file stays as it was (other Users, other Grants, keys the tool does not know, each key in its place; a number keeps its value, not its spelling), and the file is written whole, two spaces a level, only when something changed. The pull's output gains `"test_users": { "file": "vibe.dev.json", "changed": <bool>, "grant": { "group": "builder", "resource", "access" } }`.
- A `vibe.dev.json` that is not there is made, with `outsider` as a new project has it. One that cannot be read as the file described below ends the pull before anything is written: reason `test-users-file`, exit code `1`, the message says what is wrong in it.

### The test Users file

`vibe.dev.json`: `{ "about": <any>, "users": [ { "id", "displayName", "email", "groups": [ "<Group>", ... ] } ], "grants": [ { "group", "resource", "access": "structure" | "read" | "write" } ] }`.

- `users` is required; `grants` left out is no Grant; `about` is anything or left out. A User's `id` is 1 to 256 bytes with no control character, unique in the file; `groups` is required and may be empty; `displayName` and `email` are optional text. A Grant's `group` is a Group as the API takes one, `resource` a Resource's name, and one Group has at most one Grant on one Resource. Keys the tool does not know are ignored. Anything else is reason `test-users-file`, exit code `1`, naming what is wrong and where.
- The Grants of the file are the Grants of the local run, all of them and no other: one removed from the file is gone at the next run. A Grant on a Resource that is not pulled is a note (`grant-without-resource`) and does nothing.

### The command

```
vibe request <path> --as <test user> [--method <METHOD>] [--header "<name>: <value>"]... [--data <text> | --data-file <file>]
           [--project <directory>] [--timeout <seconds>] [--json]
```

- `<path>` begins with `/` and may have a query. `--method` is `GET` without it, `POST` when `--data` or `--data-file` is given; any token is taken by the tool. One the platform does not hand to an Application (anything but `GET`, `HEAD`, `POST`, `PUT`, `PATCH`, `DELETE` and `OPTIONS`) gets the platform's own `405`, as deployed: that is the response printed (exit code `0`), with nothing printed by the code and no operation. `--header` may be given several times; `Host`, `Content-Length` and every header whose name begins with `x-vm-` (in any letter case) are the tool's and are refused on the command line (exit code `2`), as is a `<path>` that does not begin with `/`, a header without `:`, both `--data` and `--data-file`, and a body over 1 MiB.
- The project, `node`, the packages, the end of the command (`--timeout`, 300 seconds without it: `request-timed-out`, the message naming what it was doing), an interruption, the folder of its own in `TMPDIR`, the process groups and the way text is quoted are as for `vibe check`. **It needs no sign-in and asks the installation nothing**: it works signed out and with no installation reachable.
- What is looked at first, in order: the command line (`2`), the project (`not-a-project`), `vibe.dev.json` (`test-users-file`), `--as` (a User that is not in the file: reason `no-such-test-user`, exit code `1`, naming those that are), `node` and the packages (`node-missing`, `not-installed`).
- **Exit code `0` whenever the Application was given the request and a response came back, whatever its status**: a `500` is a result, not a failure of the command.
- Three more ways it ends with exit code `1`, each message naming the fix: a `--data-file` that cannot be read is reason `data-file`; a `.vibe/local/` that cannot be used (it is not a folder, or what it holds cannot be read) is `local-state`, and the message says that removing it starts the local databases anew; a private Postgres that does not start or does not answer is `postgres-failed`, and the message names `.vibe/local/postgres.log`, which has its own words. Whichever it is, nothing the run started is left running.

### What a run does

1. **A private Postgres**, version 18 (the one downloaded is 18.6.0: `io/zonky/test/postgres/embedded-postgres-binaries-<platform>/18.6.0/embedded-postgres-binaries-<platform>-18.6.0.jar` under the base address). Its programs are looked for in the user's own folder: `$XDG_DATA_HOME/vibe/postgres/` when that variable holds an absolute path, else `$HOME/.local/share/vibe/postgres/`. When they are not there they are downloaded once, into that folder (made with mode `0700`): the build for this machine from `https://repo1.maven.org/maven2` (the archive `io.zonky.test.postgres:embedded-postgres-binaries-<platform>`), checked against the SHA-256 the program carries for it before anything of it is unpacked or run, and unpacked beside its final place and renamed, so that an interrupted download leaves nothing that looks complete. The words of that run (not the JSON) say that Postgres is being downloaded, once, and where to.
   - `VIBE_LOCAL_POSTGRES_MIRROR=<base URL>` is used in place of `https://repo1.maven.org/maven2` (a company's mirror); the checksum is the program's all the same, so a mirror cannot hand over another archive. A download that fails, is cut short, is larger than 256 MiB or has another checksum: reason `postgres-unavailable`, exit code `1`, nothing left in the folder but what was complete before, and the message says what failed and names the two variables. What a download that was killed outright left there (a part of an archive, a folder half unpacked) is removed by the next download once it is 15 minutes old; a younger one may be another command's, at work, and is left.
   - A `VIBE_LOCAL_POSTGRES_MIRROR` that is not text, or is not an `http://` or `https://` address with a host, stops the command before any work begins (whether or not a download is needed): reason `postgres-unavailable`, exit code `1`, naming the variable and never repeating it.
   - `VIBE_LOCAL_POSTGRES_BIN=<directory>` names a Postgres 18 the Builder already has (`postgres`, `initdb`, `pg_ctl`): it is used, and nothing is downloaded. The version is the number after `(PostgreSQL)` in what `postgres --version` says, whatever follows it (a distribution's note in brackets, `beta1`). A directory without them, or of another version: `postgres-unavailable`.
   - A machine the program has no build for: `postgres-unavailable`, naming `VIBE_LOCAL_POSTGRES_BIN`.
   - Nothing needs Docker, administrator rights, or anything installed by hand; nothing is written outside the user's own folder, the project and `TMPDIR`.
2. **The project's local state** is the folder `.vibe/local/` of the project (git ignores it): the data of that Postgres, made at the first run (mode `0700`), and what the run needs to find it again. The Postgres listens on a loopback address only, on a port free at that moment, with a password of its own made at the first run; it is started for the run and **stopped before the command ends, however it ends** (also interrupted or timed out): no process the run started is left. A Postgres left running by a run that was killed outright is stopped and started anew by the next run. It is stopped only once it has shown it is this project's (it takes this project's own password on the port its `postmaster.pid` names, and says its data folder is this one): **no process is ever signalled on the word of a file alone.** A `postmaster.pid` left by a Postgres that is gone (the machine was switched off) is not believed, whatever process has its number now: that process is left alone, the file is removed, and the run goes on.
   - The folder also holds `vibe.log` (the program's own log of the run, which a local run does not write to the terminal) and `postgres.log`: each is started anew by every run, so neither grows from run to run.
3. **One local run a project at a time.** A second command of this section in the same project waits for the first, up to its own `--timeout`; then `request-timed-out`, saying that another local command of this project is running.
4. **A stand-in for each pulled Resource** (each `resources/<name>/standin.sql` the tool wrote): a database of its own in the private Postgres, made by running the statements of `standin.sql`, each on its own, as a role that owns that database and nothing else and is not a superuser (a statement that would read or write a file, run a program or reach another database fails like any other that fails). It has two logins: one that may only `SELECT` from every table, one that may also `INSERT`, `UPDATE` and `DELETE` (and use the sequences). It holds no row. It is made again from nothing when the file's fingerprint is not the one it was made from. A statement that fails (a default or a generated column whose expression needs something the local Postgres does not have) is left out, and the run warns: `{ "reason": "stand-in-incomplete", "message", "resource", "statement": "<the statement's first line>", "error": "<the database's message>" }`. A pulled Resource without `standin.sql` (pulled before this ticket) has no stand-in: a warning, reason `stand-in-not-pulled`, that says to run `vibe pull <name>` again. The stand-in of a Resource that is no longer pulled (its folder was removed) is removed by the next run, its database and its logins.
5. **The Resources and Grants of the run** are the stand-ins, each registered under its Resource's name with the contact of its `standin.sql`, and the Grants of `vibe.dev.json`. A Resource the Manifest declares that has no stand-in is not registered: operations on it are refused `not-registered`, as in an installation.
6. **The Application** is the project as it is now, built with the SDK's tooling as `vibe deploy` builds it (a Manifest the tooling cannot read: reason `check-failed`, with that problem as `vibe check` reports it; a project that does not bundle: `build-failed`). Uncommitted changes are fine, and no check of types or migrations is made: this is the quick loop. It becomes the local Application's serving Version: a new local Version whenever the bundle, the Declared access or the migrations differ from the local one before, numbered as an installation numbers them. A project whose Version would be larger than an installation takes ends as a deploy ends before it sends (`too-large`, exit code `1`), in the local run's own words. The local Application keeps its newest 50 Versions and forgets the earlier ones (their numbers are not used again), so the local state does not grow with every change of the code.
7. **The own database** is a local one, made at the first run, with the three roles and the capture of an installation. The migrations of `migrations/` that it has not yet are applied by the same rules as at a deploy, by the same code: so **a migration generated since the last run is applied by the next**, and one that fails or breaks a rule ends the command as it ends a deploy (`migration-failed`, `migration-refused`, exit code `1`, nothing changed). The data-loss question is not asked: a local database holds test rows only. When `migrations/` no longer begins with what the local own database has (a migration not yet deployed was generated again): reason `local-migrations-diverged`, exit code `1`; the message names the migration and says that removing the folder `.vibe/local/` starts the local databases anew.
8. **The request** is given to the Application as that test User: signed in as the User's `id` with the User's `groups`, at the address `<application>.localhost`. The same Operation gateway, Authorization decision and Database executor decide and run its operations as in an installation, against the stand-ins and the local own database; the Operation log and the Change history are written locally, in the private Postgres, and nowhere else.
9. **What the request recorded is waited for** before the command ends: its operations' entries, its log entry, its changes in the local Change history, each for at most 10 seconds. A part that did not come in that time is a warning, reason `records-incomplete`, naming the part; the response is printed all the same.

### What it prints

```json
{ "as": "builder", "method": "GET", "path": "/incidents",
  "application": "incident-board", "version": 3, "request_id": "<the response's x-vm-request-id>",
  "status": 200, "headers": { "content-type": [ "application/json" ] },
  "body": "<the body as text>", "body_base64": null, "body_truncated": false,
  "printed": [ { "level": "log", "message": "...", "loading": false } ], "uncaught": [],
  "operations": [ { ... the request's Operation log entries, as `GET /v1/operation-log` gives them ... } ],
  "migrations_applied": [ "0001_add_notes" ],
  "standins": [ { "resource": "devops", "made": true } ],
  "warnings": [ ... ], "notes": [ ... ] }
```

- `path` is `<path>` as it was given, with its query. `headers` has each response header's name in lower case with its values in order, as the platform sends them: a name the code appended twice is one value, the two joined with `, ` (as `fetch` has it), and each `set-cookie` is a value of its own. `body` is the body when it is UTF-8 text, else null and `body_base64` has it; the response to a `HEAD` has no body, as on the wire, whatever the code answered; at most 1 MiB of the body is printed (`body_truncated` true when it was longer).
- `printed` and `uncaught` are what the request's log entry holds ("Logs"); `operations` are the entries of the local Operation log whose `request` is this one, oldest first: so a refusal's `reason` and a statement's outcome are in the command's own output. `migrations_applied` are those this run applied; `standins` has every pulled Resource, `made` true when this run made or remade its stand-in.
- In words: the status and the headers, an empty line, the body; then what was printed, the uncaught errors, and one line for each operation (its Resource or the own database, its outcome, the reason of a refusal); then the warnings and notes. Everything of the Application's and of the project's is escaped as any text is (a control character never reaches the terminal raw); the body's line ends are kept.
- **A refusal is the same as deployed.** A request as a test User whose Groups hold no Grant on a Resource gets from `ctx.user().db(<name>)` the refusal an installation gives (`no-grant`, with `resource`, `user`, `needed`, `held` and the Resource's `contact`); one whose Grant is `structure` gets the `no-grant` of a User who may not read rows (`held` `structure`). The Application's own handling of it is what the response shows.

### Reading what was recorded locally

```
vibe local operation-log [--limit <n>] [--project <directory>] [--timeout <seconds>] [--json]
vibe local change-history [--table <[schema.]table>] [--limit <n>] [--project <directory>] [--timeout <seconds>] [--json]
```

- Both start the project's private Postgres as a run does, read, and stop it. They read everything the project's local runs recorded: a project whose Manifest's name was changed keeps what the earlier name's local Application recorded, until `.vibe/local/` is removed. A project that has had no local run: `{ "entries": [] }` and `{ "changes": [] }`, and nothing is made or downloaded.
- `vibe local operation-log --json` prints `{ "entries": [ ... ] }`: the newest `limit` entries (1 to 1000, 100 without it), oldest first, each as `GET /v1/operation-log` gives it.
- `vibe local change-history --json` prints `{ "changes": [ ... ] }`, newest first, at most `limit` (1 to 1000, 100 without it), of the table `--table` names (`public` without a schema) or of every table: each change with `id` (text), `at`, `schema`, `table`, `kind`, `key`, `old`, `new`, `changed`, `user_id`, `actor`, `request`, `migration` and `structure`, as the Change history records them (`old` and `new` are the rows as they were recorded, by column name). Every change committed by an earlier run is there: a run does not end before the changes of its request are in the local Change history.
- In words, one block an entry or a change. Exit code `2` for a `--limit` outside 1 to 1000.

### The instruction file

From this ticket on the template's `AGENTS.md` names `vibe request` in its table of commands and says: try the Application with `vibe request <path> --as <user>` before deploying, as `builder` and as `outsider`; that the Resources there are empty stand-ins with the real structure, so a list is empty and a refusal is real; that the Grants of `vibe.dev.json` decide, and `vibe pull` copies the Builder's own there; that the output has what the code printed and each operation's outcome; and `vibe local operation-log` and `vibe local change-history`.

### What this does not close

- Test rows in the stand-ins, opening the local Application in a browser, a command that resets the local databases, and working with a pull that cannot reach the installation are the next ticket's.
- Windows: the ticket on the three systems.
- A stand-in gives its read login every table and its write login every table: an installation's logins may be allowed less, table by table, and a view's stand-in can be written to where the view cannot.
- The archive of Postgres is a third party's build, pinned by its checksum; for the first release it stays that build, said in the release's notes (the ticket "A first, minimal release").
- Each run starts and stops its Postgres and builds the project: a request takes seconds, not milliseconds. The next ticket keeps the local Application running.
- `vibe.dev.json` is in the repository: the Grant a pull copies there is the one of whoever pulled last.

## The local loop, kept running: the browser, test rows and reset (ticket: Local loop in the browser, with test rows, reset and working offline)

`vibe dev` keeps the project's local Application running, so that the Builder opens it in a browser and chooses which test User they are; the stand-ins and the local own database get test rows from files of the project; one command starts the local databases over. Everything here is the local run of "The local loop: one request as a test User", kept up: the same private Postgres, stand-ins, Grants, Version and records, and nothing of it reaches the installation.

### The command

```
vibe dev [--vite] [--port <n>] [--project <directory>] [--json]
```

- It does what a run of `vibe request` does up to the request (the private Postgres, the stand-ins, the Grants of `vibe.dev.json`, the local Version, the migrations, the test rows), then **listens and serves until it is interrupted**. Failures before it listens are those of `vibe request`, with the same reasons and exit codes. `SIGINT`, `SIGTERM` and `SIGHUP` end it: everything it started is stopped, as a run stops it, and the exit code is `0`.
- It listens on the loopback address only: `127.0.0.1`, and `::1` where the machine has it, on `--port` (1 to 65535; `7480` without it). A port that is taken: reason `port-in-use`, exit code `1`, naming `--port`.
- The address is `http://<application>.localhost:<port>/`. Browsers resolve `*.localhost` to the loopback address by themselves; a tool that does not connects to `127.0.0.1:<port>` and names the Application in `Host`.
- When it listens it says so: in words, on standard output, the address and that it runs until interrupted; with `--json`, one JSON object a line, the first `{ "event": "listening", "url": "http://<application>.localhost:<port>/", "application", "port", "version" }`. Then one line for each request the Application's code was given: in words the method, the path, the status and the test User; with `--json` `{ "event": "request", "as", "method", "path", "status", "request_id" }`. What the local run answers by itself (a `307`, a `421`, a `404`, anything under `/_vm/`, a request with no chosen User) has no line. A rebuild (below) is a line too: `{ "event": "rebuilt", "application", "url", "version", "migrations_applied", "standins", "test_rows" }`, or `{ "event": "rebuild-failed", "error": { "reason", "message", ... } }`. An output that is closed ends it as `vibe logs --follow` ends.
- **One `vibe dev` a project.** A second one in the same project: reason `already-running`, exit code `1`, at once, the message giving the address of the first. One started while the first has not yet said that it listens ends so as soon as the first does: it does not wait for the first to end.

### Unified frontend development (chosen by the agent)

`vibe dev --vite` runs the Vite starter after `npm ci`, without a build,
without needing or changing `public/` and without installing anything.
Plain `vibe dev` keeps its static-only workflow. The flag explicitly trusts
the project's installed frontend tooling to run as the Builder.

- Print the usual `listening` only after both the local runtime and the
  frontend are ready. A missing frontend entry or broken Vite installation
  fails with exit 1, `frontend-failed` and useful guidance, never a stale
  page. Keep normal port conflict and project lock errors. Interrupt,
  termination, startup failure and frontend death release the address,
  project and owned process trees; unexpected frontend death fails the run.
- Keep one browser origin and the same loopback, Host, test User and
  `/_vm/` gates. `/api` and `/api/...` always run the Application, with
  the chosen User and normal runtime permissions. Serve the browser entry,
  imports (including lazy modules), module workers and Vite hot updates
  on that same origin. A hot-accepted edit updates the open page without
  navigation; ordinary edits can trigger Vite's automatic reload.
- Do not expose a second public frontend, cross-origin hot sockets, a
  general proxy or arbitrary files: no filesystem URLs, traversal, links
  out, dotfiles, project metadata, backend sources or local state.

### Installed browser packages in live development (#185)

`vibe dev --vite` also resolves bare imports of installed, locked npm
browser libraries from the project's `browser/` modules. This includes
static imports, literal dynamic imports and module workers. Use the
project's direct registry dependencies and their public entry points;
do not install anything or read stale `public/` output. Missing, undeclared
or mismatched dependencies cannot be supplied by an ancestor installation.
Restart after changing the dependency set and running `npm ci`.

On the Application origin an authenticated Firefox session observes the
library's result, a hot-accepted edit without navigation, and the same
edited result after `vibe deploy --build-static`. The same User, API,
Host and origin checks apply as above. Only browser code produced for
imports may be served, not a general package or file resolver. Direct
requests for `node_modules`, package metadata, private files, server
code, filesystem URLs or unrequested dependency paths remain refused.

### Which requests it serves

- **Only its own name.** A request whose `Host` is `<application>.localhost` (with or without the port) is the Application's. `localhost` and `127.0.0.1` (and `[::1]`), with or without the port, are answered `307` to the same path at `<application>.localhost:<port>`. Any other `Host` is answered `421` with a page of the local run's own that gives the address, and the Application's code is not run: a page of another site that points a name of its own at the loopback address reaches nothing.
- **Paths under `/_vm/` are the local run's own** and never reach the Application's code. Only `/_vm/test-user` is a page; `/_vm/control/` is what the tool's own commands talk to (below); anything else there is `404`.
- **Every answer of the local run's own** (its pages, its redirects, its refusals) carries `cache-control: no-store`, `x-content-type-options: nosniff` and a `content-security-policy` with `default-src 'none'`, `frame-ancestors 'none'`, `base-uri 'none'` and `form-action 'self'`: a page of the local run runs no script, loads nothing, and is shown inside no other page.
- Every other path is the Application's, served as an installation serves it (the same limits, the same headers taken away and added, `x-vm-request-id`), as the chosen test User.

### Choosing the test User

- To switch after choosing, open `/_vm/test-user` on the same Application's address. The human-readable `vibe dev` listening line gives the full URL for switching, including the selected port. The chooser offers a bookmarkable link to that path without `next`. These are local conveniences (chosen by the agent); the JSON events and the Application's responses stay unchanged.
- Above the User cards, both the normal chooser and the `400` for an unknown User name the Application and show `local Version N`, the serving number reported at startup or by the latest successful rebuild or reset. A failed build does not offer the previous Version.
- `GET /_vm/test-user` is a page (`200`, `text/html; charset=utf-8`, `cache-control: no-store`) listing every test User of `vibe.dev.json` as it is now: the `id`, the `displayName` and `email` when there are, the Groups, and for each pulled Resource the access those Groups' Grants give (`write`, `read`, `structure`, or `none`), with one button for each User, and which one is chosen now. Everything of the file's is escaped as HTML.
- `POST /_vm/test-user` with a form body `user=<id>` and optionally `next=<path>` chooses: `303` to `next` (when it begins with one `/` and not with `//` or `/\`; else to `/`), with `Set-Cookie: vm_test_user=<the id, percent-encoded>; Path=/; HttpOnly; SameSite=Lax`. A `user` that is not in the file: `400`, the page again saying so. A `POST` with an `Origin` that is not this address (another site's, or `null`) is `403`; one without `Origin` is taken.
- Every `Location` the local run sends but the `307` is a path, not an absolute address. Where it percent-encodes (the cookie's value, `next`), every byte is encoded but letters, digits, `-`, `.`, `_` and `~` (and `/` in `next`).
- **A request with no chosen User** (no `vm_test_user` cookie, or one naming a User that is not in the file now) does not reach the Application: a `GET` or `HEAD` whose `Accept` has `text/html` is answered `303` to `/_vm/test-user?next=<the path and query, percent-encoded>`; any other is answered `401`, `text/plain`, saying to choose a test User at that address (or to send `Cookie: vm_test_user=<id>`).
- The Application is given the request as that User: the User's `id` and `groups` as the file has them at that moment. The cookie `vm_test_user` is taken out of the `Cookie` header before the request reaches the code (other cookies stay, byte for byte, also one whose value holds bytes that are not ASCII; a `Cookie` header left empty is left out). The chosen User is found whatever the other cookies hold.
- **This page is the local run's only.** `vibe serve` has no such page, with the stand-in sign-in or without: `/_vm/test-user` on a deployed Application is a path like any other and is given to its code.

### The project as it is now

- Before each request it serves (the browser's, or one a command sends), `vibe dev` looks whether the project changed since it last built: any file of the project but those under `node_modules/`, `.vibe/` and `.git/`, by its size and its time of modification (at most 20,000 entries are looked at; a project with more is rebuilt only when it is started again, and `vibe dev` says so once, when it finds it (as it starts, or at the request that found the project grown past them): `{ "event": "too-many-files", "message" }`, or the sentence in words). When it changed, it does again what a run does: the stand-ins of the pulled Resources (remade when their structure changed), the Grants of `vibe.dev.json`, the build, a new local Version when the bundle, the Declared access or the migrations differ, the new migrations, the test rows that changed. Requests wait for it, and those under way are finished first.
- **A change of the Application's name** in `manifest.ts` is a change like any other, and the address changes with it: the `rebuilt` line gives the new `application` and `url`, the request that found the change is answered by the `Host` rule as it is after the rebuild (`421` at the old name, which serves nothing any more), and the tool's own commands go on finding `vibe dev`. The local Application of the old name keeps what it had until a reset.
- **A project that does not build** (or whose `vibe.dev.json` cannot be read, whose migration fails, whose test rows fail): the request that found it is answered `500` with a page of the local run's own, `text/html`, giving the reason and the message that `vibe request` would give, escaped. The Version built before is not served meanwhile: every request is answered so until the project is corrected, and the first request after a change tries again.

### The tool's own commands while it runs

- While `vibe dev` runs in a project, `vibe request`, `vibe local operation-log`, `vibe local change-history` and `vibe local reset` in that project do not wait for it and start nothing: **they are answered by it**, with the same output, the same reasons and the same exit codes as alone. A `vibe request` is served like a browser's request (after the same look at the project), as the User `--as` names, and takes milliseconds, not seconds. Its `migrations_applied` and `test_rows` are what the rebuild it caused did (empty when it caused none); `standins` has every pulled Resource as always, `made` true for those that rebuild made.
- **A command started while `vibe dev` is starting** (it holds the project's lock and does not listen yet) waits as it waits for any other local command, and is answered by `vibe dev` as soon as that listens: it does not wait for `vibe dev` to end.
- **A `vibe request` is served alone**: it waits for the requests under way to end, and those that come meanwhile wait for it, so that the operations, the printed lines and the changes it reports are its own. Whatever `vibe request` takes alone it takes here: a body of 1 MiB with as many headers as a command line holds is answered the same.
- **The Application's code is given the same time in every local run**, alone or in `vibe dev`: the time an installation gives a request (30 seconds, until the ticket Limits per request says otherwise). A handler still running after that time is answered as an installation answers it (exit code `0`: a response came back); `--timeout` holds the whole command, and one shorter than that ends the command first (`request-timed-out`).
- An answer of `vibe dev` that is not the command's (it is stopping, or busy for longer than the command may wait) ends the command with exit code `1`, reason `failed`, the message saying that `vibe dev` runs in this project and could not do it now.
- They find it through a file of `.vibe/local/` (mode `0600`) that holds its port and a secret made for that run from the system's randomness. The secret is 64 lower-case hex digits. `/_vm/control/` answers `404` to a request without that secret, whatever it asks, and the secret is in no output, no log and no page. A file left by a `vibe dev` that was killed outright is not believed: the command sees that nothing holds the project's lock and runs alone.
- **`vibe.log` and `postgres.log` do not grow without end while `vibe dev` runs**: each is started anew once it is larger than 16 MiB.

### Test rows

- **Files of the project**: `test-rows/<resource>.sql` for the stand-in of a pulled Resource, and `test-rows/own-database.sql` for the own database. Each is SQL the Builder or the Coding agent writes: `INSERT` statements for the most part. A new project has the folder with a `README.md` saying this; a file for a Resource that is not pulled is a note (`test-rows-without-resource`) and does nothing. A file is at most 16 MiB (`test-rows-failed` past it). A `test-rows/<name>.sql` that is not a file (a link, a folder) is `test-rows-failed` too, with `file`, saying that test rows are files of the project: a link is not followed. `test-rows/own-database.sql` in a project that has no migration (its own database holds no table of the Application's yet) is a note (`test-rows-without-own-database`, with `file`, naming `vibe generate`) and does nothing.
- **A stand-in's rows.** The file's statements are run in order in one transaction by the stand-in's write login (so they can insert into, update and delete from every table, a view's and a materialized view's stand-in included, and can do nothing else: no table is made or changed). Before, every table of the stand-in is emptied and its sequences and identities start again, so loading the same file twice gives the same rows. It is loaded when the stand-in is made or remade, when the file's content is not the one loaded last (a file removed: the stand-in is emptied), and by a reset; **not otherwise**, so that what the Application wrote into a stand-in through a `write` Grant stays from one run to the next.
- **The own database's rows.** `test-rows/own-database.sql` is run in order in one transaction after the migrations, by the role the Application's own statements run as, so only what the Application itself could do. Each row it changes is recorded in the local Change history like any other change, with `user_id` `test-rows`, `actor` `application` and a `request` that begins with `test-rows-`; it is not in the Operation log. It is loaded when the own database is made, and when the file's content is not the one loaded last: then **the own database is made anew first** (emptied, its migrations applied again, so `migrations_applied` names every one of them), since rows cannot be loaded twice into tables that have them.
- **A statement that fails** ends the loading: reason `test-rows-failed`, exit code `1`, with `file`, `statement` (its first line) and `error` (the database's message) beside the message; nothing of that file is loaded (a stand-in is left empty; the own database is left as the migrations make it), and the next run tries again. `vibe dev` answers requests with its page for a project that does not build until the file is corrected.
- The output of `vibe request` gains `"test_rows": [ { "file": "test-rows/devops.sql", "rows": <the rows the file's statements changed> } ]`: the files this run loaded, in name order; empty when it loaded none. In words, one line for each.
- The statements are split by Postgres's own scanner. Test rows are the Builder's: they are never sent anywhere, and a deploy does not read them.

### Starting over

```
vibe local reset [--project <directory>] [--timeout <seconds>] [--json]
```

- It removes everything the local runs made in the project: the local own database, the stand-ins, the local Versions, the local Operation log, Change history and logs. Then it does a run's work again up to the request: a new private Postgres, the stand-ins, the Version (numbered from 1), every migration, the test rows. It prints `{ "reset": true, "application", "version": 1, "migrations_applied": [ ... ], "standins": [ ... ], "test_rows": [ ... ], "warnings", "notes" }`; in words, what it did. Its failures are a run's.
- The programs of Postgres in the user's own folder are not touched, and nothing is downloaded again. `vibe.dev.json`, the test rows and every other file of the project are not touched.
- While `vibe dev` runs, the reset is done by it: requests under way are finished, those that come meanwhile wait, and it goes on serving at the same address afterwards. The chosen test User stays chosen.
- A project that never had a local run: the same, from nothing.

### Without a connection

- With the structure pulled, the packages installed and Postgres in the user's own folder (or `VIBE_LOCAL_POSTGRES_BIN`), `vibe dev`, `vibe request`, `vibe local operation-log`, `vibe local change-history` and `vibe local reset` open no connection but to the private Postgres and their own loopback address: no name is looked up, the installation is not asked, no sign-in is needed, and nothing is downloaded. They work with the installation stopped and with `VIBE_LOCAL_POSTGRES_MIRROR` naming an address that does not answer.

### The instruction file

From this ticket on the template's `AGENTS.md` names `vibe dev` and `vibe local reset` in its table of commands, and says: that `vibe dev` serves the project at `http://<name>.localhost:7480/` for the Builder's browser, where the Builder chooses the test User, and that the agent's own `vibe request` is answered by it while it runs; that test rows are SQL files in `test-rows/` (one a pulled Resource, and `own-database.sql`), loaded when they change; and that `vibe local reset` starts the local databases over.

### What this does not close

- Static files (their section is "Static files") and the limits of a request in full ("Limits per request").
- Windows, where the system does not resolve `*.localhost`: the ticket on the three systems.
- The chosen test User is a cookie anyone on the machine can set: the local run holds test rows only, and listens on the loopback address only.
- A change of a file is seen at the next request, not before: nothing is rebuilt while nobody asks. (A change of a static file alone is not even a rebuild: "Static files: The local run".)

## Sign-in and sessions (ticket: OIDC sign-in and per-subdomain sessions)

The platform is the OIDC relying party (ADR 0011, the answer of "Sign-in, sessions and Application URLs"). **From the ticket on the tool's sign-in through the browser on**, the issuer, the client id, the client secret, the Groups claim and the scopes are no longer given to `vibe serve`: they are the connection a Platform administrator makes with `vibe admin connect-oidc` ("The tool signs in through the browser, and OIDC is connected from the tool"). What each of them means, and everything else in this section, stands. A session lives on the platform's side; a browser holds opaque cookies, one for the platform's sign-in address and one for each Application's address, none of them valid anywhere else. The stand-in sign-in stays for tests and the local run only.

### Starting with OIDC

```
VIBE_OIDC_CLIENT_SECRET=<secret> \
vibe serve --domain <domain> --listen <ip:port> \
         --oidc-issuer <URL> --oidc-client-id <id> \
         [--oidc-groups-claim <name>] [--oidc-scopes "<scope> <scope> ..."] \
         [--public-scheme <https|http>] [--public-port <n>] \
         [--session-renewal <seconds>] [--session-lifetime <seconds>]
```

- `--oidc-issuer` is the identity provider's issuer, `https://...`; `http://` is taken only for a loopback host (`127.0.0.1`, `[::1]`, `localhost`). `--oidc-client-id` and `VIBE_OIDC_CLIENT_SECRET` (in the environment, never on the command line) are the platform's registration there. The two options need each other and the secret: one of them without the other, or both without the secret, or an issuer that is not such a URL, and the start-up fails as "Serving" says, naming each thing that is missing. The secret in the environment without the options is not looked at. The secret is in no log and no message.
- `--oidc-groups-claim` names the claim of the ID token that holds the person's Groups (`groups` without it): an array of strings, or one string (one Group). Absent, or of another shape: no Groups. Entries are trimmed, empty ones dropped, repeats kept once, the order kept; at most 1,000 Groups of at most 256 bytes each (more, or longer: the sign-in fails, below).
- `--oidc-scopes` are the scopes asked for (`openid profile email offline_access` without it); `openid` is always among them.
- `--public-scheme` and `--public-port` say how a browser reaches the installation, whatever the sign-in, for the addresses the platform writes into redirects and compares an `Origin` with: `https` and `443` without them; with `--public-scheme http`, the port without `--public-port` is the one the program listens on. The platform's sign-in address is `<scheme>://auth.<domain>[:<port>]`, an Application's is `<scheme>://<application>.<domain>[:<port>]` (the port left out when it is the scheme's own). The redirect address registered at the identity provider is `<sign-in address>/callback`.
- `--session-renewal` (1 to 86400 seconds; `600` without it) and `--session-lifetime` (60 to 2592000; `43200` without it): below.
- **The stand-in is for tests and the local run.** `--stand-in-sign-in` together with `--oidc-issuer` is a start-up failure, and so is `--stand-in-sign-in` with a `--listen` address that is not a loopback address. The listening line says `"sign_in": "oidc" | "stand-in" | "none"` beside `stand_in_sign_in`.
- The identity provider is not asked anything at start-up: the program starts with it unreachable. Its configuration (`<issuer>/.well-known/openid-configuration`) and its keys are fetched when first needed and kept for at most an hour (the keys are fetched again, at most once a minute, when a token names a key not among them). Every call to it ends within 10 seconds; its answers are read up to 1 MiB.

### The way through sign-in

1. **A request to an Application without a session there** (no cookie, or one that is not valid): a `GET` or `HEAD` whose `Accept` has `text/html` is answered `302` to `<sign-in address>/sign-in?application=<name>&next=<the path and query, percent-encoded>&state=<a value made for this browser>`, with a short-lived cookie holding that value on the Application's address; any other request is answered `401`, `text/plain`, and the Application's code is not run. This is "Not signed in" of "Responses the program itself gives", so it comes before the Application is looked up: an address that is no Application's is answered the same, and someone who is not signed in cannot learn which Applications exist.
2. **`GET <sign-in address>/sign-in`**. `application` is a name an Application could have (else `400`), `state` is the value of step 1, at most 128 bytes (missing, empty or longer: `400`), `next` begins with one `/` and not with `//` or `/\` (else it is `/`). With a valid platform session in this browser, and `application` not a known Application: `404`, a page of the platform's own (only someone signed in learns it). With a valid platform session and a known Application: `302` to `<the Application's address>/_vm/session?code=<a one-time code>&state=<as given>&next=<next>`. Without: `302` to the identity provider's authorization endpoint, an authorization-code request with PKCE (`S256`), `state` and `nonce`, the scopes above and the redirect address above; on this way a `next` longer than 1,024 bytes is `/`.
3. **`GET <sign-in address>/callback`** takes the provider's answer. The code is exchanged at the token endpoint (the client authenticated with `client_secret_basic`, or `client_secret_post` when the provider's configuration names only that); the ID token must be signed with `RS256` or `ES256` by a key of the provider's, and its `iss`, `aud`, `exp` and `nonce` must hold (30 seconds of clock difference are allowed; a time given with a fraction of a second is read as its whole seconds). Then the User's record is made if this is the first time, a platform session begins, its cookie is set on the sign-in address, and the browser goes on as in 2. Anything else: a page of the platform's own, saying what failed and giving a link to try again at the Application's address when it is known which Application the sign-in was for (else the page says to open the Application again, and links nowhere); no session begins, and nothing of a token is shown. It is `502` when the provider could not be reached, did not answer in time, answered `408`, `429` or `5xx`, or answered what cannot be read (larger than the bound, not JSON, without an ID token; a configuration that names another issuer or lacks an endpoint; keys that cannot be read), in step 2 as well, and the page says which of these it was; it is `400` for everything else (a `state` this browser did not start, an `error` from the provider, a code the provider refuses, an ID token that does not hold, too many Groups or one too long, counted once repeats are dropped).

   **Where step 3 finishes (chosen by the agent).** With OIDC connected, every `GET` or `HEAD /callback` after the origin gate answers `302` with an empty body, `Cache-Control: no-store` and `Referrer-Policy: no-referrer`. Its Location is on the sign-in address, `/sign-in/result?view=<public selector>` (a relative path is fine), or `/sign-in/result` for a generic failed sign-in. No provider parameters, credentials, form values or return addresses travel in this Location or the request log. The selector alone grants no access. The platform session cookie, when issued, is set on the callback.

   `GET` (also `HEAD`) of that address gives the outcome described above: the existing step 2 redirect to step 4, the `404` for an unknown Application, the tool confirmation below, or the existing refusal with its status and safe retry link. This includes malformed callback queries. Only the initiating browser may receive a handoff, Application details, retry address or tool form; interleaved sign-ins stay distinct. A missing, invalid or expired view fails closed (`400`, no link or form). A handoff is delivered once. A spent provider callback visited again redirects to a failed sign-in, with no new session or tool approval. The result route takes no destination from its query and obeys the same origin, method (`405` otherwise) and page security rules as `/callback`.

   Chosen by the agent: the sign-in address keeps at most 1,024 completed results in memory, each for 60 seconds, dropping the oldest when full. A matching browser consumes its result once. Restart, eviction or the end of the associated platform session before an Application result is read gives the same `400` as an expired view, even for an unknown Application.

4. **`GET <application address>/_vm/session`** takes the one-time code: it was made for this Application, is at most 60 seconds old, was not used before, and `state` is the value of this browser's cookie from 1 (else `400`, a page of the platform's own; nothing is set). A code is used up by the first request that shows it, whatever comes of that request. Then the Application's own session cookie is set and the browser is sent (`302`) to `next`. The cookie of step 1 is left to run out, so that two pages of one Application that sign in at once in one browser both land. This path is the platform's on every Application's address and never reaches Application code; every other path under `/_vm/` is the Application's, as before.

- **One sign-in for all**: a browser that has a platform session goes through 1, 2 and 4 for a second Application without seeing the identity provider.
- A redirect of the platform's never leaves the installation but in step 2's second case: `next` is only ever a path, `application` only ever a name.
- At most 10 minutes may pass between 2 and 3. **The platform keeps nothing of a sign-in under way.** The `state` it sends to the identity provider holds what the callback needs (where the browser goes afterwards, and what the token is checked against), sealed with a key of the platform's own, so that nobody else can read one or make one, and good only in the browser that began it (a cookie on the sign-in address says which). So sign-ins begun and never finished, however many, stop no other; and one under way goes on when the program is started again meanwhile with the same key (the client secret's until the ticket on the tool's sign-in through the browser, the installation's from then on).
- **The sign-in address's paths take the methods they have, and read an address strictly.** `/sign-in`, `/callback`, `/sign-in/result` and `/me` take `GET` (and `HEAD`, answered as `GET`), `/tool` and `/sign-out` take `GET` and `POST`; another method is `405`, a page of the platform's own **with no `allow` header**. An Application's `/_vm/session` takes `GET` (and `HEAD`) and answers any other method with the `400` page of a failed sign-in. With OIDC connected, a query of `/sign-in`, `/callback`, `/sign-in/result` or `/_vm/session` that has a `%` that is not an escape, or bytes that are not UTF-8, in any parameter, or a parameter the step reads given twice, ends at the `400` page of a failed sign-in (after the step 3 redirect for `/callback`), whatever else it holds; a parameter the step does not read is ignored. (`/tool`'s own refusal of a parameter given twice is in "Signing the tool in".)

### The cookies

- The platform session's cookie is set on the sign-in address only; an Application's on that Application's address only. Neither has a `Domain` attribute: **no cookie spans the wildcard domain.** Each is `HttpOnly; SameSite=Lax; Path=/`, and with `--public-scheme https` also `Secure` and named with the `__Host-` prefix (`__Host-vm-session`; `vm-session` with `http`). The cookie of step 1 is the same but for its name (`__Host-vm-sign-in` or `vm-sign-in`) and its age (10 minutes).
- Their values are random (256 bits; step 1's too) and mean nothing: the platform database holds only their SHA-256. Their names are matched exactly, letter case included.
- **An Application's cookie is valid on that Application only.** Sent to another Application's address, or to the sign-in address, it is no session.
- **Application code never sees them**: the platform's cookies (`vm-session`, `vm-sign-in`, with or without `__Host-`) are taken out of the `Cookie` header before the request reaches the code (other cookies stay, byte for byte; a header left empty is left out). Nor can it set them: a `Set-Cookie` of an Application's response that names one of them, or that has a `Domain` attribute (it would be sent to the other Applications), is dropped, and the program's log gets `{"event":"set-cookie-dropped","application","reason":"platform-name"|"domain"}`.

### Whose request it is

- A request with a valid Application session is given to the code as the session's User: `id` is the `sub` of the ID token, `groups` are the session's Groups. `x-vm-stand-in-*` headers mean nothing.
- **A request from another origin is refused**, `403`, `text/plain`, the code not run, the Operation log untouched:
  - a request whose method is not `GET`, `HEAD` or `OPTIONS`, when it has an `Origin` that is not the Application's address, or has no `Origin` and a `Sec-Fetch-Site` other than `same-origin` or `none` (with both headers, `Origin` decides);
  - a `GET` or `HEAD` with an `Origin` that is not the Application's address, or whose `Sec-Fetch-Site` is `cross-site` or `same-site`, unless it is a navigation of the whole page (`Sec-Fetch-Mode: navigate` and `Sec-Fetch-Dest: document`, and no `Origin`);
  - an `OPTIONS` with an `Origin` that is not the Application's address.
  **An `Origin` of `null` together with `Sec-Fetch-Site: same-origin` is the Application's own origin** in all three (from the ticket "The Dashboard" on): it is what a browser sends with a form posted from a page of that same origin whose referrer policy is `no-referrer`, which an Application's own pages may well have, and their forms must work. `Origin: null` with any other `Sec-Fetch-Site`, or with none, is another origin as before. (A browser sets `Sec-Fetch-Site` itself and no page can; it says `same-origin` only when the page that made the request, and every redirect on the way, is of this very origin. A page in a sandboxed frame or at a `data:` address has no origin, and its requests are `cross-site`.)
  A request with neither header is no browser's and is taken as before. This holds with the stand-in sign-in too. So one Application's page cannot call another as the same User, cannot post a form to it, and cannot show it in a frame (the last in a browser that sends `Sec-Fetch-Site`, as every current one does).
- The check comes after the sign-in in "Responses the program itself gives": a request with no session is answered as in 1 whatever its origin.
- The same rule, with the same exception, guards the sign-in address (its forms: sign-out, the tool's confirmation) and the Dashboard's, each with its own address where the Application's is.
- **A form of the platform's own pages, submitted as a browser submits it, is taken.** A browser sends with it `Origin` (the page's origin, or `null` when the page's referrer policy is `no-referrer`), `Sec-Fetch-Site: same-origin`, `Sec-Fetch-Mode: navigate` and `Sec-Fetch-Dest: document`; the tests submit every form of the platform's so, reading the policy from the page that holds the form. Until the ticket "The Dashboard" the platform's pages had `referrer-policy: no-referrer` and the rule refused `null`: sign-out and the tool's confirmation were refused in a real browser (seen in Firefox 159), though every test passed, each sending the `Origin` a browser would not.

### Renewal and the end of a session

- **Groups are read again at each renewal.** When a request finds its session last renewed more than `--session-renewal` ago, the platform first asks the identity provider with the session's refresh token. A new ID token that holds (its signature, `iss`, `aud` and `exp`; a `nonce` is not asked of it): the session's Groups are those of the new token from that request on, in every Application. A refusal (the token endpoint answers `4xx` other than `408` and `429`: `invalid_grant` when the person was disabled or the token revoked), an answer without an ID token, an ID token that does not hold, or one of another `sub`: the session ends. A provider that does not answer (not reached, late, `408`, `429`, `5xx`, an answer that cannot be read): the request is answered `503` with `Retry-After`, the code not run, and the session stays; the Groups read before are never used past their time.
- **One renewal serves every request of its session that comes meanwhile**: they wait for it and take its outcome, whatever it is, and the provider is asked once. A renewal ends within 10 seconds, so each of them is answered within about that. It is the platform's work and not the request's: it goes on to its end when the request that began it goes away, so a refresh token the provider replaced meanwhile is not lost. At most 256 sessions are being renewed at once, a quarter of the 1,024 connections the program serves at once, so that requests waiting for a provider that does not answer never take them all: a request whose session's renewal cannot begin is answered `503` at once, and the requests of other sessions, of nobody signed in and to the API go on being answered meanwhile.
- A session's refresh token is kept sealed, with a key made from the installation's key (`VIBE_SECRET_KEY`, which is not in the platform database; until the ticket on the tool's sign-in through the browser it was made from the client secret). A session whose refresh token no longer opens (the installation's key was changed and OIDC connected again) ends at its next renewal.
- A session whose sign-in brought no refresh token ends at its first renewal.
- A session ends, for every Application at once: at `--session-lifetime` after its sign-in; at a renewal as above; at sign-out. A request with an ended session is one without a session (1 above): a page goes through sign-in again, which the identity provider may answer without asking.
- **Sign-out.** `GET <sign-in address>/sign-out` is a page with one button; `POST <sign-in address>/sign-out` (same origin, by the rule above) ends the platform session and every Application session made from it, clears the cookie, and answers a page saying so, and that the company's own sign-in may still be open. The identity provider is not told.
- A User holds at most 20 sessions: the oldest ends when a twenty-first begins. A session that has ended is deleted from the platform database, its refresh token with it, at the latest when anyone next signs in.
- **What the program's log says.** Why a session ended at a renewal: `{"event":"session-ended","session","reason":"refused"|"no-refresh-token"|"unreadable-refresh-token"|"no-id-token"|"invalid-id-token"|"another-sub"}`. Each call to the identity provider that brought no answer it could use: `{"event":"identity-provider-unanswered","call":"configuration"|"keys"|"token","problem":"unreachable"|"timed-out"|"too-large"|"status"|"not-json"|"no-id-token"|"another-issuer"|"lacks-endpoint"|"unreadable-keys","status":<n>|null}` (`status` is always there: the answer's, `null` when the call had none). A refusal of the token endpoint: `{"event":"identity-provider-refused","status","error"}` (`error` its code when that is a short token of letters, digits and `_.-`; never its description). Nothing of a token, a code, a cookie or a secret is in any of them.

### The User's record

- Made at the first sign-in: the `sub` as `id`, with `name` and `email` from the ID token when it has them (each at most 256 bytes, else left out), and the time. `name` and `email` are brought up to date at each sign-in and renewal.
- `GET <sign-in address>/me`: `200`, `application/json`, `{ "id", "name", "email", "groups", "first_sign_in", "session_started", "session_renewed" }` for this browser's platform session (the three times as everywhere in the API: RFC 3339, UTC; `name` and `email` null when there is none); `401` without one. Every other path of the sign-in address is `404`.

### The harness

The black-box harness has an identity provider of its own (`blackbox`, no product crate): an issuer on a loopback address with test people, their Groups, a signing key, and switches a test turns (a person's Groups changed, a person disabled, the provider not answering, a token signed with another key, no refresh token).

### What this does not close

- The tool's own sign-in (`vibe sign-in`) still uses the stand-in: the ticket "The tool signs in through the browser" (closed there).
- Whom an Application is shared with: the ticket on Contributors and sharing ("Contributors and sharing: Opening an Application"). Until then every signed-in User may open every Application.
- The Dashboard at `dashboard.<domain>`: its ticket; it signs in by the same way through ("The Dashboard: Signing in to it").
- Signing out at the identity provider, and being signed out by it (back-channel logout).
- TLS: the program listens in plain HTTP behind what ends TLS: the Compose file's proxy or the administrator's own ("Installing: one image and a Compose file"). The program serving TLS itself is the ticket "The program serves TLS itself with a supplied wildcard certificate".
- An identity provider whose certificate is signed by a company's own certificate authority: closed since, by `VIBE_CA_FILE` ("A company's own certificate authority").

## The tool signs in through the browser, and OIDC is connected from the tool (ticket: The tool signs in through the browser; Platform administrators come from the directory)

From this ticket on OIDC is not a way of starting the program: it is a **connection** a Platform administrator makes from the tool, kept in the platform database (ADR 0018). Nobody can sign in before it is made, so the first one is made with a one-time **setup credential** that whoever installs the platform prints. The tool then signs in through the Builder's browser, and Platform administrators are the members of the Group the connection names.

### The installation's key

- `VIBE_SECRET_KEY`, in the environment of `vibe serve` and never on the command line: 32 random bytes in base64 (`openssl rand -base64 32`). Set to anything else (empty included): a start-up failure as "Serving" says, whose message names `VIBE_SECRET_KEY` and never shows the value.
- With it the platform seals what it keeps secret in the platform database (AES-256-GCM, a key of its own for each use, made from this one): the client secret of the OIDC connection, each session's and each tool credential's refresh token, and the `state` of a sign-in under way. This replaces the key made from the client secret in "Sign-in and sessions": a changed client secret ends no session. A dump of the platform database holds none of them in a form that can be used.
- Without it the program serves all the same, but OIDC cannot be connected (`409` `no-secret-key`), and a connection that is in the platform database is not used: the listening line says `"sign_in":"none"` and the log gets `{"event":"oidc-connection-unusable","reason":"no-secret-key"}`. With another key than the one the connection was made under: the same, with `"reason":"another-secret-key"`. `GET /v1/installation` says `none` in both. Then OIDC is connected again (below).

### The setup credential

```
VIBE_DATABASE_URL=postgres://... vibe setup [--json]
```

- Run by whoever installs the platform, beside the platform database, whether the program is running or not (it brings the platform database's structure up to date first, as `vibe serve` does). It makes **the setup credential** and prints it, once: `{ "setup_credential": "vmsc_<...>", "expires_at": "<RFC 3339 time>" }` with `--json`; without, the credential alone on standard output and what to do with it on standard error (naming `vibe admin connect-oidc`). The platform database keeps only its SHA-256. It is 32 random bytes or more.
- It is good for 24 hours and for one thing: connecting OIDC (below), once. Any other request made with it is `401`. A second `vibe setup` ends the first one's credential.
- It is also the way back in when nobody can sign in (a connection that turned out wrong, a lost key): `vibe setup` again, by someone who has the platform database's address. Its failures are those of a start-up: exit code `1` and a message that never shows a password; without `VIBE_DATABASE_URL`, or with one that cannot be read, the message names `VIBE_DATABASE_URL`.

### Connecting OIDC

```
VIBE_SETUP_CREDENTIAL=vmsc_... VIBE_OIDC_CLIENT_SECRET=<secret> \
vibe admin connect-oidc --domain <domain> --connect <ip:port> \
    --issuer <URL> --client-id <id> --administrators-group <Group> \
    [--groups-claim <name>] [--scopes "<scope> <scope> ..."] [--json]
```

- `VIBE_OIDC_CLIENT_SECRET`, in the tool's environment and never on the command line, is required (without it: exit code `2`). With `VIBE_SETUP_CREDENTIAL` in the environment the command is made with the setup credential, and `--domain` says where (required then: without it, exit code `2`); the installation is reached as `vibe sign-in` reaches it ("Where the tool connects"): over HTTPS, with `--port` and `--resolve` when given, or over plain HTTP at a loopback `--connect` (until the ticket of that section `--connect` was required here too). Without it the command is made with the tool's own credential, at the installation it is signed in to and the way the credential file keeps (`--domain`, `--port`, `--resolve` and `--connect` are each exit code `2` then), and its User must be a Platform administrator.
- A `VIBE_OIDC_CLIENT_SECRET` or a `VIBE_SETUP_CREDENTIAL` that is set and is not text (UTF-8) is exit code `2`, nothing asked, with a message that names the variable, says it is not text and never shows a value (a value that is not text is not "not set").
- `--issuer`, `--client-id`, `--groups-claim` (`groups` without it) and `--scopes` (`openid profile email offline_access` without it; `openid` always among them) mean what "Sign-in and sessions: Starting with OIDC" said of the options of `vibe serve` that are gone now. `--administrators-group` names the Group whose members are Platform administrators (1 to 256 bytes, no control characters).
- It prints the connection: `{ "issuer", "client_id", "groups_claim", "scopes": [...], "administrators_group", "connected_at", "connected_by" }` (`connected_by` is the User's id, or `setup-credential`). Neither secret is ever printed, and neither is kept on the Builder's machine.
- Reasons of its own: `setup-credential-refused` (exit code `3`: the installation answered `401` to the setup credential; the message says it is used up, replaced or expired and to run `vibe setup` again). The API's refusals keep their reasons, as for every command.

On the platform's API:

- `PUT /v1/oidc`, by a Platform administrator, or with `Authorization: Bearer <the setup credential>`: `{ "issuer", "client_id", "client_secret", "administrators_group", "groups_claim"?, "scopes"? }` (`scopes` one string, separated by spaces). Answers `200` with the connection as above.
  - `400` `invalid-issuer` for an issuer that is not `https://...` or `http://` on a loopback host (no user, query or fragment); `400` `malformed` for the rest (a `client_id` or `client_secret` that is empty, longer than 256 bytes (the secret: 1,024) or has control characters, a Group that is no Group, an empty `groups_claim`).
  - `409` `stand-in-sign-in` when the program was started with `--stand-in-sign-in`; `409` `no-secret-key` when it has no `VIBE_SECRET_KEY`.
  - In this order: who asks (`401`, `403`: a setup credential that is not the live one is `401` whatever else is wrong), then the two `409` (the stand-in first), then the body (`400`; a member that is missing or of another type, and a body that is not JSON, are `malformed`, `invalid-issuer` is for an issuer that is a string), then the provider (`422`). A refusal changes nothing and leaves the setup credential good.
  - **The provider is asked before the connection is taken**: the platform fetches the issuer's configuration (within 10 seconds, read up to 1 MiB). When it cannot be used (not reached, late, not JSON, another issuer, an endpoint missing or one that cannot be used): `422` `identity-provider-unusable`, the message says which of these it was, and nothing is changed. **An endpoint's scheme follows the issuer's**: with an `https` issuer each of the three endpoints the platform needs (authorization, token, keys) must be `https`, on whatever host, a loopback one included; an `http` endpoint is taken only with an `http` issuer, which is a loopback one. A configuration that names an `http` endpoint under an `https` issuer cannot be used, at `PUT /v1/oidc` and at a sign-in alike (there it is the `502` of step 3 of "The way through sign-in", logged as `lacks-endpoint`). The client secret cannot be checked this way: a wrong one shows at the first sign-in.
  - It takes effect at once, in the running program: the sign-in address serves, and `GET /v1/installation` says `oidc`. The log gets `{"event":"oidc-connected","issuer","client_id","administrators_group","by"}` and never a secret.
  - Made with the setup credential, it ends that credential in the same act: used again, it is `401`.
  - A connection made over an earlier one: when the issuer or the client id differ, every session and every tool credential that came from a sign-in ends (they were another provider's people). Otherwise they stay, and their next renewal is made with the new settings; who is a Platform administrator follows the new Group at once.
- `GET /v1/oidc`, by a Platform administrator: the connection; `404` `not-found` when there is none.
- `GET /v1/installation`, by anyone, signed in or not: `{ "domain", "sign_in": "oidc" | "stand-in" | "none", "sign_in_address": "<scheme>://auth.<domain>[:<port>]" | null }` (the address only with `oidc`).

### Starting, from this ticket on

- `vibe serve` no longer has `--oidc-issuer`, `--oidc-client-id`, `--oidc-groups-claim` and `--oidc-scopes` (each is exit code `2`, like any option it does not have), and does not look at `VIBE_OIDC_CLIENT_SECRET`. `--public-scheme`, `--public-port`, `--session-renewal` and `--session-lifetime` stay as they are. At its start the program uses the connection the platform database holds: the listening line says `"sign_in":"oidc"` then, and the provider is still asked nothing before someone signs in.
- `--stand-in-sign-in` on a platform database that holds a connection is a start-up failure whose message names `--stand-in-sign-in` (the stand-in cannot be on together with OIDC), whether or not the connection can be used with the key given.
- `--administrators-group` belongs to the stand-in: given without `--stand-in-sign-in` it is a start-up failure whose message names `vibe admin connect-oidc`.
- **A tool credential made with the stand-in signs nobody in at a program started without `--stand-in-sign-in`**: `401`, as one that is not known (it states its own User and Groups, which nobody checked, so it must not outlive the stand-in and become a Platform administrator's once OIDC is connected). It is good again at a start with the stand-in, until its lifetime.
- The bounds of `--session-renewal` and `--session-lifetime` are checked at every start, whatever the sign-in.

### Who is a Platform administrator

- With OIDC: a User whose Groups, as last read from the provider, hold the connection's administrators' Group. A session or a tool credential of someone taken out of that Group at the provider stops being an administrator's at its next renewal, and of someone put into it becomes one then. Everyone else is refused (`403` `not-an-administrator`) as before.

### Signing the tool in

```
vibe sign-in --domain <domain> --connect <ip:port> [--no-browser] [--timeout <seconds>] [--json]
```

- The tool asks `GET /v1/installation`. `none`: `sign-in-refused` (exit code `3`), the message says that OIDC is not connected yet and that a Platform administrator connects it with `vibe admin connect-oidc`. `stand-in`: as before, with `--stand-in-user` (without it: `sign-in-refused`, saying so). `oidc`: through the browser, as follows; `--stand-in-user` is `sign-in-refused` there.
- The tool makes a **verifier** (256 random bits, kept in its memory only) and sends its **challenge** (`BASE64URL(SHA-256(verifier))`) through the browser. Nothing is copied by hand, and the Builder never sees a credential.
- **With a browser on the machine**: the tool listens on `127.0.0.1:<a free port>` and opens `<sign-in address>/tool?challenge=<challenge>&port=<port>&machine=<the machine's host name>`: with the command in `BROWSER` when that is set (the address is its last argument), else with the system's own (`xdg-open`, `open`). It also writes the address to standard error, for a browser that did not open. **The tool does not wait for that command to end** (it may be the browser itself, as with `BROWSER=firefox`): it listens and goes on at once, the browser is answered at its port as fast as with a command that ends, and a command still running when the sign-in ends is left running.
- **Without one** (`--no-browser`; or no `BROWSER`, and on Linux neither `DISPLAY` nor `WAYLAND_DISPLAY`): it writes to standard error the address `<sign-in address>/tool?challenge=<challenge>&machine=<name>`, to open on any device, and a **check code** of eight characters (`XXXX-XXXX`: digits and capital letters without `I`, `L`, `O` and `U`) that the page will ask for. It is made from the challenge: the first 40 bits of SHA-256 of the 43 bytes `vm: the check code of a sign-in of the tool`, one zero byte and the challenge's 32 bytes, five bits a character, the first bits first, in the alphabet `0123456789ABCDEFGHJKMNPQRSTVWXYZ`. The page takes it in either case, with or without the hyphen and spaces, and never shows it.
- At the sign-in address:
  1. `GET /tool` with a `challenge` of 43 base64url characters, a `port` of 1024 to 65535 when there is one, and a `machine` of at most 64 bytes (control characters dropped): `302` to the identity provider, an authorization of its own (so the tool's credential has its own refresh token), sealed into `state` as every sign-in under way. Anything else, one of the three given twice included: `400`, a page of the platform's own. Other parameters are not looked at.
  2. Signed in at the provider, after the redirect from `/callback` to `/sign-in/result?view=<public selector>`: a page that says who is being signed in (name, email, id), on which machine, and asks. With a `port` it says the tool is on this computer; without, it asks for the check code the tool shows. One form, `POST /tool` (`application/x-www-form-urlencoded`), same origin by the rule of "Whose request it is": a hidden `sign_in` (which sign-in awaiting an answer; of no use without the browser's cookie of the sign-in address it was made for), a text input `code` when there is no `port`, and two submit buttons named `answer`, with the values `confirm` and `decline`. The page says to go on only if the person ran `vibe sign-in` themselves.
  3. `POST /tool`, confirmed: with a `port`, the browser is sent to `http://127.0.0.1:<port>/?grant=<a one-time value>` (never to another host), where the tool answers a page saying it is signed in (it needs only the request's first line, and reads a head of up to 64 KiB within 5 seconds: a browser sends there the cookies other programs on `127.0.0.1` set; to anything but `GET /?grant=<...>` it answers `404`); without, a page (`200`) says so and to go back to the tool. A wrong check code shows the page again (`200`, with its form); the fifth ends the sign-in. Declined: a page (`200`) says nothing was signed in, and the sign-in is over. A `POST /tool` for a sign-in that is over or not known (answered already, five wrong codes, pushed out by a sixth, 10 minutes gone, another browser): `400`, a page with no form that says to run `vibe sign-in` again. Anything else that is not such a form: `400`.
  - The platform keeps something only from step 2 on, when someone has signed in at the provider: at most 5 sign-ins of the tool awaiting an answer for each User (the oldest goes), each for 10 minutes. Before that there is nothing of the platform's to use up.
- `POST /v1/tool-sign-ins`, by anyone, with `{ "verifier": "<...>", "grant": "<...>"? }`: `201` with the answer of `POST /v1/tool-credentials` (the credential, once) when the sign-in whose challenge this verifier makes has been confirmed, and, if it was begun with a `port`, the `grant` is the one the browser was sent to the tool with. **The two ways are kept apart**: a request that carries a `grant`, whatever it is, takes only a sign-in begun with a `port`, and one without takes only a sign-in begun without (so nothing sent to the port of a tool that waits there, by a page in the browser or a program on the machine, makes it take a sign-in confirmed elsewhere with a check code). Until then, for a verifier nothing is known of, and once the credential has been given (the same verifier asked again): `409` `sign-in-not-confirmed`. A body that is not such JSON: `400` `malformed`. So a link sent to someone else gains nothing: without a `port` they must type a code only the sender's tool shows, with one the grant goes to their own machine. The other way round, someone who has seen the address of a sign-in begun without a port can make its check code and sign that tool in as themselves, never as anyone else: the tool says whom it was signed in as, and the address is the Builder's to keep.
- Without a port the tool asks every 2 seconds. **With a port it asks only with a grant its port was given**: at once when the browser reaches the port, then every 2 seconds with that grant while the answer is `409`; it never asks without one, so a sign-in confirmed elsewhere under the same challenge and no port does not sign it in. Either way for at most `--timeout` seconds (10 to 600; `300` without it). Then: `sign-in-not-finished`, exit code `3`, the message gives the address again and says to run the command again when the Builder is ready. Nothing is kept.
- What it prints and keeps is as in "The tool: Signing in" and "The credential". The credential's User is the `sub`; **its Groups are read again at each renewal, like a session's** (`--session-renewal`), with its own refresh token: a refusal of the provider ends it (the usual `401`; the tool says `sign-in-expired`), a provider that does not answer is `503` `unavailable` and the credential stays, and one whose sign-in brought no refresh token ends at its first renewal. `GET /v1/me` and `vibe whoami` give the Groups as last read. It still ends at its lifetime, at `vibe sign-out`, and when its User makes a seventeenth.

### The instruction file

- `AGENTS.md` of a new project tells the Coding agent that when a command says it is not signed in, it runs the `vibe sign-in` command the message gives, which opens the Builder's browser (or shows an address for the Builder to open), tells the Builder so, and runs its own command again after; and that `sign-in-not-finished` means the Builder has not answered yet: ask them, then run `vibe sign-in` again. It never asks the Builder for a password or a token.

### The harness

The harness connects OIDC as an administrator would (`vibe setup`, then the connection), walks a browser through `/tool`, and plays the opened browser with a `BROWSER` command of its own.

### What this does not close

- Other commands for Platform administrators: the tickets on Resources and Grants in full and on what Platform administrators see.
- A Platform administrator ending someone else's tool credential or session.
- The tool spoke plain HTTP to a loopback address only; closed since ("The tool reaches an installation over HTTPS"). The Dashboard: its ticket.

## Contributors and sharing (ticket: Contributors and sharing: who may change and who may open an Application)

An Application belongs to the company (ADR 0007). Two lists are kept for each: its **Contributors**, who may change and deploy it, and whom it is **shared with**, who may open it. Until it is shared it is visible to its Contributors alone. Sharing never widens anyone's access to a shared database: that stays with their Grants.

### The two lists

- An entry of the Contributors names a person or a Group: `{ "user": "<user id>" }` or `{ "group": "<Group>" }`. An entry of whom it is shared with is one of those, or `{ "everyone": true }`: every User who can sign in to the installation.
- A user id and a Group are each 1 to 256 bytes with no control characters, compared exactly (as a Grant's Group). Nothing checks that such a person or Group exists: an Application can be shared with someone before their first sign-in.
- **A User is a Contributor** of an Application when their id is among its Contributors or one of their Groups is. **A User can open** an Application when they are a Contributor of it, or it is shared with everyone, with them, or with one of their Groups. Their Groups are the ones their sign-in holds, as last read ("Sign-in and sessions: Renewal"): taken out of a Group at the identity provider, a person stops being a Contributor or stops being able to open at the next renewal.
- The creator is the first Contributor (`{ "user": ... }`). The Contributors are never empty.
- At most 100 Contributors and 1,000 entries of whom it is shared with.
- Wherever this contract says "by a Contributor" or `not-a-contributor`, this is who is meant from this ticket on: sending a Version, going back, reading Versions and logs, deploying with the tool.
- **An Application that was there before this ticket** keeps its Contributors, each as added by its creator when it was created, and is shared with nobody: from the first start of the program of this ticket on it is opened by its Contributors alone, until one of them shares it.

### Opening an Application

In "Responses the program itself gives", after the `404` of an address that is no known Application's and before the `404` of an Application with no serving Version:

| Condition | Status |
|---|---|
| The Application is not shared with the User, and the User is not a Contributor of it | 403 |

- The Application is not asked anything: none of its code runs, none of its files is given, whatever the path and the method. The `request` record has the Application's name, `version` null and `status` 403.
- A `GET` or `HEAD` whose `Accept` has `text/html` is answered with a page of the platform's own (`text/html; charset=utf-8`, with `cache-control: no-store`, `x-content-type-options: nosniff`, `referrer-policy: same-origin` (`no-referrer` until the ticket "The Dashboard"; see below) and a `content-security-policy` that has `default-src 'none'` and `frame-ancestors 'none'`, as every page of the platform's own; a `HEAD` gets them without a body): it says that the Application of that name is not shared with the person, names whom they are signed in as (their id, and their name when the platform knows it), and says to ask one of the Application's Contributors to share it. It names no Contributor and nothing else of the Application, and everything it shows of the person is escaped as HTML. With OIDC it has one link, to `<sign-in address>/sign-out` (the whole address, scheme and port included: the Application's own `/sign-out` is not the platform's), for someone signed in as the wrong person; with the stand-in, which has no sign-out, it has no link at all. Any other request: `text/plain`, 1 to 200 bytes, one sentence that names the Application and says it is not shared with the User.
- So someone signed in can learn that an Application of a name exists (`403` and not `404`), as they can from `name-taken`; nothing more.
- It is decided at each request: sharing and unsharing take effect at the next one, with nothing to wait for and no sign-in again. Once the `200` of a change has been received, every new request is decided by the lists as that change left them; changes made at once leave the program deciding by the lists as the API answers them afterwards.
- It is decided from the two lists as the program holds them in memory, in step with the platform database like Grants ("The program decides from what it holds in memory"): it adds no round trip to the platform database to a request, and while the platform database cannot be reached whoever could open still opens and anyone else still gets the `403`. (With OIDC a session is still read from the platform database, as before.) A change that is answered `503` `unavailable` may or may not have been made, and may still be made after that answer (its commit was on its way when the program stopped waiting for it). The program never goes on deciding by the lists as they were while it cannot tell: from that answer on, a request to that Application is `503` (with `retry-after`, soon, and without waiting for the platform database) until the program has read from the platform database what became of the change, which it does at a request once the change is settled; from then on requests are decided by the lists as the database has them. The same at a start: the program does not serve an Application by lists read while a change of them was still on its way. Nobody is let in on a guess.
- With the stand-in every path of the Application's address is under this rule (`/_vm/session` is the Application's own path there).
- With OIDC the steps of a sign-in come first as they do now (a person without a session is sent to sign in before anything is said of the Application), and `/_vm/session` is answered whoever the code is for.
- **The local run does not share**: `vibe request` and `vibe dev` serve every test User of the project, as before.
- A User who opens an Application and holds no Grant on a Resource it uses is refused by that Resource exactly as before (`no-grant`, with its Operation log entry): being able to open gives nothing there.

### On the platform's API

The Application, wherever the API answers it (`POST /v1/applications`, `GET /v1/applications/<name>`, and the two requests below):

```json
{ "name": "incident-board", "description": "...", "address": "incident-board.<domain>",
  "contributors": [ { "user": "<user id>", "name": "<name>" | null, "email": "<address>" | null,
                      "added_by": "<user id>", "added_at": "<RFC 3339 time>" },
                    { "group": "<Group>", "added_by": "...", "added_at": "..." } ],
  "shared_with": [ { "user": ... }, { "group": ... }, { "everyone": true, "added_by": "...", "added_at": "..." } ],
  "contributor": true, "serving_version": 3,
  "created_by": "<user id>", "created_at": "<RFC 3339 time>" }
```

- `contributors` and `shared_with` are in the order they were added; an entry added again keeps its place, its `added_by` and its `added_at`. Every person's entry, in either list, has `name` and `email`; every entry has `added_by` and `added_at` (the creator's entry: the creator and the Application's `created_at`). Wherever an entry is answered (here, in the tool's `added`, `removed` and `visible_to`) it has these members; a removed one is shown as it was kept. `name` and `email` of a person are what the platform last read of them at a sign-in, null for someone who never signed in here (and always with the stand-in, which keeps no record of people). `contributor` says whether the asker is one.
- `GET /v1/applications/<name>`: by whoever can open it, and by a Platform administrator. Anyone else: `403` `not-shared` (after `not-found`), the message saying to ask one of its Contributors. To someone who is neither a Contributor nor a Platform administrator, `shared_with` is null: they see who maintains it, not who else uses it.
- `GET /v1/applications/<name>/versions` and `GET /v1/applications/<name>/versions/<number>`: by a Contributor, and by a Platform administrator, as the logs are; someone it is only shared with uses the Application and does not read how it is made. Anyone else: `403` `not-a-contributor`, after the `not-found` of the Application and `method-not-allowed`, and before anything is said of a Version or of `?limit` (so that a Version's `not-found` tells nobody else how many there are): a number the Application has, one it has not, and a `<number>` that is no number are all that same `403` to them. `vibe versions`: exit code `3`.
- `GET /v1/applications`: the Applications the User is a Contributor of (`contributor` true) and those they can open besides (`contributor` false), by name, each once; exactly those, for a Platform administrator as for anyone. An Application with no serving Version is listed like any other.
- `POST /v1/applications/<name>/contributors` and `POST /v1/applications/<name>/sharing`, by a Contributor, with `{ "add": [ <entry>, ... ], "remove": [ <entry>, ... ] }` (each optional, together 1 to 100 entries): the change is made whole or not at all, and the answer is `200` with the Application as it is after and two more members, `added` and `removed`: the entries this request added and the entries it removed, as kept (a removed one as it was kept), in the order of the list (those added as the request gives them, those removed as they stood in it); both empty when everything was so already. Someone else's change at the same moment is never in them.
  - An entry is `{ "user": "<id>" }`, `{ "group": "<Group>" }`, for `sharing` also `{ "everyone": true }`, or **`{ "email": "<address>" }`**: the one person the platform knows by that email address (as last read at their sign-in; letter case ignored). The entry kept is that person's `{ "user": ... }`.
  - Adding an entry that is there, and removing one that is not, change nothing and are not refused. `400` `malformed`: the same entry in `add` and in `remove` (also when one names a person by `user` and the other the same person by `email`: that one is judged once the emails are resolved, so after `unknown-email` and `ambiguous-email`, and changes nothing); `{ "everyone": true }` for the Contributors (or `"everyone"` with another value than `true`); an entry that names two things or none; a body with neither `add` nor `remove`, with no entry in all, or with more than 100.
  - Refusals, after the ones every request of the API has (`not-found`, `method-not-allowed`, `not-a-contributor`, `malformed`, in that order): `422` `unknown-email` (nobody who signed in here has that address: the message says to use their user id, which `vibe whoami` shows them, or to ask them to sign in once), `409` `ambiguous-email` (more than one person has it: use the user id), `409` `last-contributor` (the change would leave no Contributor), `409` `too-many` (the list as it would be after the whole change has more than 100 Contributors or 1,000 entries of whom it is shared with: one removed and one added at the bound is taken). Each names what it is about and changes nothing: `unknown-email` and `ambiguous-email` have `error.entry`, the `{ "email": ... }` as given; `last-contributor` has `error.entries`, the entries the request would have removed, and `too-many` the entries it would have added, each as the API answers an entry anywhere (a person's with `name` and `email`). Only what the change would really have done is in them: an entry asked to be removed that is not there, or asked to be added that is there, is left out. They are in the order of the list: those removed as they stand in it, those added as the request gives them.
  - A Contributor may remove themselves when a Contributor is left. A Platform administrator who is not a Contributor is `not-a-contributor` here, as anyone.
  - The log gets `{"event":"contributors-changed","application","by","added":[...],"removed":[...]}` or `{"event":"sharing-changed", ...}` with the entries as kept, when something changed.
- Stopping the program and starting it again loses neither list.

### The tool

```
vibe show <application> [--json]
vibe share <application> (--user <id> | --email <address> | --group <Group> | --everyone)... [--json]
vibe unshare <application> (--user <id> | --email <address> | --group <Group> | --everyone)... [--json]
vibe contributors add <application> (--user <id> | --email <address> | --group <Group>)... [--json]
vibe contributors remove <application> (--user <id> | --email <address> | --group <Group>)... [--json]
```

- All need a sign-in (`4`) and name the Application on the command line. Each of `--user`, `--email` and `--group` may be given several times; none given (for the four that change something) is exit code `2`. The API's refusals keep their reasons: exit code `3` for `not-a-contributor`, `not-shared`, `not-found`, `unknown-email`, `ambiguous-email` and `last-contributor`, `1` for the rest.
- **`vibe show`** prints the Application as the API answers it. In words: its name, description, address, the serving Version, its Contributors and whom it is shared with (or, to someone who is not a Contributor, that only its Contributors see that list).
- **The four that change something** print:

  ```json
  { "application": "incident-board", "address": "incident-board.<domain>",
    "added": [ <entry>, ... ], "removed": [ <entry>, ... ],
    "visible_to": { "contributors": [ <entry>, ... ], "shared_with": [ <entry>, ... ] } }
  ```

  `added` and `removed` are what this command changed, as the API answered them (entries as kept: an `--email` shows as the person's `user`, with `name` and `email`), empty when everything was so already. The command is one request: it does not read the Application first. `visible_to.shared_with` is `null` when the API answers null (a Contributor who has just taken themselves off the Contributors), and the words then say that only its Contributors see whom it is shared with. In words: what changed, then **who can see the Application now, each by name**: every Contributor and everyone it is shared with, a person by their name and email when known and by their id, a Group as a Group, and `everyone` as everyone who can sign in to the installation; or that it is visible to its Contributors only. A person the platform has never seen sign in is said so beside their id (a mistyped id shows there).
- **`vibe deploy`**: `visible_to` is that same object from this ticket on (`contributors` were user ids before), and the words name its Contributors and whom it is shared with (people, Groups, everyone), or say that it is visible to its Contributors only and that `vibe share` shares it; this replaces the sentence of "Deploying: What it prints" that the words name no Group and nobody else. Step 4 of "Deploying: The command" still ends a deploy to a name whose Application the User is not a Contributor of with `not-a-contributor`, exit code `3`, before anything is built or sent: when the User can open that Application the message names its Contributors as before; when they cannot (the API answers `not-shared`), it says that an Application of that name exists and is not shared with them, names no Contributor, and says to choose another `name` in `manifest.ts` or to ask whoever maintains it.
- **`vibe applications`** lists what `GET /v1/applications` answers: the Applications the User contributes to and those shared with them, saying which is which.
- The instruction file of a new project (`AGENTS.md`) says that a deployed Application is visible to its Contributors only until it is shared, names `vibe share`, `vibe unshare`, `vibe contributors add` and `vibe show`, and says to tell the Builder who can see it after a deploy or a share, and to ask the Builder before sharing with everyone.

### What this does not close

- A Platform administrator changing the Contributors of an Application whose Contributors have all left (the ticket on what Platform administrators see lists every Application; taking one over is not built).
- Sharing from the Dashboard, and the list there: the ticket on the Dashboard ("The Dashboard").
- A record of who was removed and when, beyond the log's line: each entry says who added it and when; a removal leaves only the log.
- Disabling and deleting an Application: their ticket.

## A write whose answer is lost (ticket: Review findings: a write whose answer is lost can land after its read-back)

"The program decides from what it holds in memory, which it keeps exactly in step with the platform database it alone writes." This section says what that means when the program cannot tell what became of a write. It holds for everything the program holds in memory: an Application's two lists (already so, "Contributors and sharing: Opening an Application"), **which Version serves**, **a Resource's Grants**, and **the Resources**.

### What can happen

A request of the API that writes one of these and is answered `503` `unavailable` may or may not have been made, and may still be made after that answer: its commit was on its way when the program stopped waiting for the platform database. Nothing new is promised about the answer itself: it stays `503`, and asking again is safe (a Version sent again is `migrations-diverged` or a new Version as before; a go-back asked again is `serving-changed` when the first was made; a Grant set again is the same Grant; a Resource registered again is `name-taken`).

### The rule

From that answer on, **the program never goes on deciding by what it held** while it cannot tell what became of the write. It reads the platform database again only in a way that cannot be earlier than the write (a write that is still on its way is waited out, never read past), and until it has:

| What was being written | Meanwhile | Once it is settled |
|---|---|---|
| Which Version serves (a Version sent, a go-back) | Every request to that Application's address is `503` with `retry-after`, as for lists not known: no Version of it is run on a guess | Requests are served by the Version the database says serves |
| A Resource's Grant | Every operation on that Resource that would come to the check of a Grant is refused `grants-unknown` (the refusals checked before it, `no-request` to `declared-lower`, are given as ever), nothing is sent to the shared database, and its Operation log entry is written like any refusal's; a pull of its structure and `GET /v1/resources/<name>/grants` are `503` `unavailable`; in `GET /v1/resources` and `GET /v1/resources/<name>` the User's `access` to that Resource is not guessed: those answers are `503` `unavailable` too | Operations are decided by the Grants the database has: an operation of a request that arrived after the write was settled is never refused `grants-unknown` ("When the program finds out") |
| A Resource being registered | The program does not know it: operations on it are `not-registered`, as before the request | The program knows it from the next request of the API that names it (registering it again answers `name-taken`, and from that answer on it is there for operations too); never only after a restart |

- "Meanwhile" answers come at once: a request to an Application's address and a request of the API never wait for the platform database to settle, and a request is not held while another reads. An operation is decided at once (its `host-call` record says `refused`, `grants-unknown`); like every refused operation its Operation log entry is written before the Application is answered, and when that entry cannot be written the Application is answered `grants-unknown` all the same, once the program has stopped waiting for the entry ("The Operation log": a refused operation keeps its reason).
- Other Applications and other Resources are not touched: they are served and decided as ever.
- **When the program finds out.** It reads when something needs what it does not know, not before. A request to an Application's address reads, before any of the Application's code runs, what the program does not know of that Application (who may open it, which Version serves) and the Grants it does not know on the Resources its serving Version declares; a request of the API that would show a Resource's Grants, or a User's access to it, reads them. So once the write is settled, the next request to the Application is served by the Version the database says serves, and its operations are decided by the Grants the database has: none of them is refused `grants-unknown`. An operation refused `grants-unknown` makes the program read as well, once it is answered, so that a request already running when the write is settled is not refused to its end. These readings are bounded: at most four are made at once in the program, and those of one request take at most 1 second together; a request that comes while four are being made, or whose readings are not done in that time, gets the "meanwhile" answers.
- `grants-unknown` joins the reasons of "Refusal reasons"; its `fix` says that the platform is finding out the Resource's Grants after a change whose answer was lost, and to try again shortly. The SDK's `Refusal` type has it: `{ readonly reason: "grants-unknown"; readonly resource: string }`, so Application code can tell it apart as it does `no-grant`. The template's `AGENTS.md` names `grants-unknown` and `log-unavailable` beside the other reasons and says of both that nothing in the project is wrong (the platform could not decide or record the operation just then, and the same request works again shortly), so there is nothing to fix in the code and nothing to code around.
- **The same at a start**: the program does not serve an Application by a serving Version, or decide operations by Grants, read while a write of them was still on its way (from the program that ran before). It starts all the same; what was on its way is "meanwhile" above until settled.
- Before the `503` of the write itself is answered, nothing has changed: the database does not hold the write yet, and the program decides by what it held, which is still right.

### What this does not close

- The Operation log and the Change history are written by the program and read from the platform database; they are not held in memory and are not part of this.
- Sessions and tool credentials are read from the platform database at each use.

## The Dashboard (ticket: The Dashboard)

The first page an employee sees: the Applications they contribute to and those shared with them, what each one is, what of it will not work for them, and, for a Contributor, the sharing of it. The program serves it at **the Dashboard's address**, `<scheme>://dashboard.<domain>[:<port>]` (written as "Sign-in and sessions: Starting with OIDC" writes an Application's address). It is pages of the platform's own with links and forms and **no script**: it works in a browser that runs none.

### Signing in to it

- With OIDC the Dashboard is signed in to exactly as an Application is ("Sign-in and sessions: The way through sign-in"), with `dashboard` where the Application's name is. Step 1 on the Dashboard's address: a `GET` or `HEAD` whose `Accept` has `text/html` and that has no session there is answered `302` to `<sign-in address>/sign-in?application=dashboard&next=...&state=...`, any other request `401`, `text/plain`. Step 2: from this ticket on the sign-in address takes `dashboard` as it takes a known Application (never its `404`). Step 4 at `<the Dashboard's address>/_vm/session`. Its session cookie has the name and attributes of an Application's and is valid on the Dashboard's address only: an Application's cookie is no session there, and the Dashboard's is none on an Application's address, on the API or on the sign-in address. Renewal, the end of a session and sign-out are those of every Application session: `POST <sign-in address>/sign-out` ends the Dashboard's too.
- With the stand-in: the `x-vm-stand-in-*` headers, as everywhere. With neither: "Not signed in", as everywhere.
- A request from another origin is refused as "Sign-in and sessions: Whose request it is" says, with the Dashboard's address in place of the Application's: no other page, an Application's included, can share an Application in someone's name or read the Dashboard.
- **Opening an Application from the Dashboard does not ask to sign in again.** An Application's link is its address; a browser with a platform session goes through steps 1, 2 and 4 there without the identity provider being asked ("One sign-in for all").
- A request to the Dashboard has a `request` record like any other, with `application` and `version` null.

### What it answers

| Request | Answer |
|---|---|
| `GET /` | `200`, the list (below); `400` for a `page` that is not a whole number from 1 to 10000 |
| `GET /applications/<name>` | `200`, one Application (below) |
| `POST /applications/<name>/sharing` | a change of whom it is shared with (below) |
| One of these paths with another method | `405`, with `allow`: `GET, HEAD` for the first two, `POST` for the third |
| Any other path | `404` (the paths under `/admin`: "The Dashboard for Platform administrators") |

- `HEAD` is answered as `GET`, without a body. Every path that takes `GET` takes `HEAD` so; a path's `405` page says `allow` with the methods it takes (the table above), which the pages of the sign-in address do not.
- **What a page reads of its address and its form is read strictly**, as the API reads a query ("The platform's API: How a request is read"): `+` is a space; a `%` that is not an escape, or bytes that are not UTF-8, in any name or value, one the page does not name included, is refused; a field the page names, given twice, is refused, and the refusal names the field; a field the page does not name is ignored, whatever it holds. What a refusal looks like is each page's own (the sections below: `GET /` is `400` for a `page` given twice or with a broken escape; `?changed=` read so is no notice). A form's body is at most 4 KiB and must come whole within 10 seconds (`400` `malformed`, `408` `timed-out`), and a page reads it when its route asks, after the page has decided what comes first (`404`, `403`), so that a body that is large or wrong does not change what those answer.
- Every answer to someone signed in is a page of the platform's own, the refusals included: `text/html; charset=utf-8`, with the headers every such page has ("Contributors and sharing: Opening an Application": `cache-control: no-store`, `x-content-type-options: nosniff`, `referrer-policy: same-origin`, a `content-security-policy` with `default-src 'none'` and `frame-ancestors 'none'`), and a policy that lets a form lead only to the Dashboard itself (`form-action 'self'`). No page has a `<script>`, an event-handler attribute or a `javascript:` address.
- **Everything on a page that is not the platform's own text is escaped as HTML**, in text and in attributes alike: names, descriptions, Groups, user ids, people's names and emails, a Resource's contact. A description of `<script>alert(1)</script>` is shown as those characters.
- **Every page of the platform's own that the program serves has `referrer-policy: same-origin`** from this ticket on: the sign-in address's pages, the pages an Application's address answers in the platform's name, and the Dashboard's. No address of the platform's is told to another origin (a link to an Application or to the identity provider carries no `Referer`), and a form of such a page is sent with the page's real origin by every browser, also one that sends no `Sec-Fetch-Site` ("Sign-in and sessions: Whose request it is"). The page the tool itself serves on the loopback address while it signs in has no form and keeps `no-referrer`.
- **A page is never wider than its window**, down to a phone's 320 CSS pixels: a name, a description, an address or a contact with no place to break (an Application's name may be 63 characters, a description may hold one long address) is broken where the line ends, never laid out past the edge. Each page declares `<meta name="viewport" content="width=device-width, initial-scale=1">`. No test of the gate can see a layout (none runs a browser): this is checked by hand in a real browser when the pages change.
- Every page says whom the person is signed in as: an element with `data-vm-user="<user id>"`, whose text has their name when the platform knows it. With OIDC it has a link to `<sign-in address>/sign-out`; with the stand-in none.
- While the platform database cannot be reached: `503` with `retry-after`. With the stand-in it is a page saying to try again shortly. With OIDC the session itself cannot be read then, so the program cannot tell who asks, and the answer is the one every address gives someone it cannot tell: `503`, `text/plain`, with `retry-after`, never a redirect to sign in again.

Pages are read by people; the attributes named `data-vm-...` below are what a test (and a Coding agent) reads. The words beside them say the same.

### The list (`GET /`)

- **Exactly the Applications `GET /v1/applications` answers that User**: those they are a Contributor of, then those they can open besides, each group by name (byte order, as the API's). So the Dashboard and `vibe applications` show the same Applications to the same person, and say the same of each which of the two it is. An Application with no serving Version is listed like any other.
- 100 Applications to a page. `?page=<n>` is the n-th page of that order (from 1; without it, the first). When there are more, the page has a link `a[data-vm-next]` to the next one, and from the second on a link `a[data-vm-previous]`. A page past the last is `200` with no Application. A page with no Application says so in words: on the first, that nothing is shared with the person yet and that an Application is made with the `vibe` tool.
- **The list shows what is needed to find an Application and open it, and no more** (ticket: The pages follow the product owner's four UI/UX rules; until then each element of the list also held the Contributors and every Resource with its standing). Each Application is one element with `data-vm-application="<name>"`, `data-vm-relation="contributor"` or `"shared"`, `data-vm-serving="<the serving Version's number>"` or `"none"`, and `data-vm-attention` (below). Inside it:
  - its name, which is the link `a[data-vm-details]` to `/applications/<name>`, its own page;
  - its description when it has one, in an element with `data-vm-description`;
  - when a Version serves: a link `a[data-vm-open]` whose `href` is the Application's address in full, with the path `/` (`<scheme>://<name>.<domain>[:<port>]/`); the link's name, as a screen reader says it, holds the Application's name. When none serves: no such link, and a mark with the words "Not deployed";
  - **one mark, at most, for what of it will not work for the person**: `data-vm-attention` says the worst standing among the Resources its serving Version declares ("One Application", below): `"missing-access"` when one is `lower` or `none`, else `"not-registered"` when one is `not-registered`, else `"unknown"` when one is `unknown`, else `"none"` (also when it declares no Resource or no Version serves). For the first three the element holds a mark of that kind with a few words ("Missing access", "Not set up", "Access unknown"); for `"none"` it holds no such mark. Which Resource, what the person holds and whom to ask are on the Application's page.
  - No Contributor, no Resource, no Version's number as text and no address as text is in the list: they are on the Application's page.
- Nothing of an Application the person cannot open is on any page of theirs.

### One Application (`GET /applications/<name>`)

- By whoever can open it, and by a Platform administrator, as `GET /v1/applications/<name>`. Anyone else: `403`, a page saying that the Application of that name is not shared with them and to ask one of its Contributors, naming none (as its own address answers them). A name no Application has, or that none could have: `404`.
- The Application in an element with the list's attributes (`data-vm-application`, `data-vm-relation`, `data-vm-serving`, `data-vm-attention`), with its name, its description (`data-vm-description`), the serving Version's number, its address as text, and `a[data-vm-open]` when a Version serves (words saying that nothing is deployed yet when none does).
- **Its Contributors**, every one, in the order of the list: each an element with `data-vm-contributor="user"` or `"group"` and `data-vm-id="<user id or Group>"`, whose text is the person's name when the platform knows it (and their id), or the Group. Words there say that Contributors are changed with the tool.
- **The Resources its serving Version declares**, by name: each an element with `data-vm-resource="<name>"`, `data-vm-declared="<the declared level>"`, `data-vm-yours="structure" | "read" | "write" | "none" | "unknown"` (what `your_access` of `GET /v1/resources/<name>` says for that User; `none` for no Grant and for a Resource that is not registered; `unknown` while the program cannot tell, "A write whose answer is lost": the page reads as `GET /v1/resources/<name>` does there, within the same bound, and is answered `200` all the same, never held until the write is settled), and `data-vm-standing`:

    | `data-vm-standing` | When | What the element says |
    |---|---|---|
    | `enough` | The User holds at least the declared level | the level declared and the level held |
    | `lower` | The User holds a Grant below the declared level | the two levels, and whom to ask |
    | `none` | The User holds no Grant on it | the level declared, that they hold nothing, and whom to ask |
    | `not-registered` | No Resource of that name is registered | the level declared, and that it is not registered |
    | `unknown` | The program cannot tell just now | the level declared, and that it cannot be told just now |

    Each standing has a mark of its own kind (not colour alone), whose name, as a screen reader says it, says the standing in words and, for `lower` and `none`, that what needs more is refused for them. For `lower` and `none` the element has `data-vm-ask="<the Resource's contact>"` and its text shows that contact: **whom to ask**. An Application that declares no Resource, or that no Version serves, has no such element. The list's own Dashboard page holds none of these elements.
- **A Platform administrator who cannot open it** reads the page all the same, and it does not offer what would be refused: the element has `data-vm-relation="none"` and no `a[data-vm-open]` (the address is still there, as text), and words saying that they read it as a Platform administrator and that it is not shared with them. The Resources are marked for them as for anyone.
- **A person the platform has never seen** (it knows neither a name nor an email of them: nobody of that id signed in here, so a mistyped id shows): with OIDC their element, among the Contributors or among whom it is shared with, has the attribute `data-vm-unseen` and words saying that they were not seen signing in here yet and to check the id, as the tool says it. Someone the platform knows a name or an email of has neither. The stand-in keeps no record of people: there nobody has the attribute or the words.
- **To a Contributor and to a Platform administrator: whom it is shared with**, in the order of the list: each an element with `data-vm-shared="user" | "group" | "everyone"` and, for the first two, `data-vm-id`; a person with their name and email when known. When it is shared with nobody, words saying that only its Contributors can open it. To anyone else no such element, and words saying that only its Contributors see whom it is shared with.
- **To a Contributor: the forms.** One `form[data-vm-form="share"]` and, beside each entry of whom it is shared with, one `form[data-vm-form="unshare"]`; each `method="post"` with `action="/applications/<name>/sharing"`. Someone who is not a Contributor gets no form. With `?changed=shared`, `?changed=unshared` or `?changed=nothing` the page has an element with `data-vm-notice` of that value saying so (what a change redirects to); any other `changed` is ignored.

### Sharing from it (`POST /applications/<name>/sharing`)

- The body is `application/x-www-form-urlencoded`, at most 4 KiB, with the fields `action` (`share` or `unshare`), `kind` (`email`, `user`, `group` or `everyone`) and `value` (the email address, user id or Group; surrounding white space dropped; for `everyone` it is not looked at and may be left out). The share form has a `select` or radio buttons named `kind` with those four values and a text input named `value`; each unshare form has its three fields hidden, naming its entry (a person by `user`).
- **It is the change `POST /v1/applications/<name>/sharing` makes** with that one entry in `add` (`share`) or in `remove` (`unshare`): by a Contributor, with the same rules, the same refusals and the same `sharing-changed` record. It takes effect as that change does: the person shared with finds the Application on their Dashboard and opens it at their next request, and after an unshare neither.
- Made: `303` to `/applications/<name>?changed=shared` or `?changed=unshared`, or `?changed=nothing` when everything was so already.
- Refused: a page with the status the API gives and an element with `data-vm-error="<the API's reason>"`, and a link `a[data-vm-back]` to `/applications/<name>`; nothing is changed. The element's text is for a person at a browser, not a Coding agent: it says what was refused and what to do, in the Dashboard's own words (no path of the API, no command's JSON). It names what the refusal is about: the Application's name for `not-found`; the address as given for `unknown-email` (saying that nobody who signed in here has it, and to use the person's user id or ask them to sign in once) and for `ambiguous-email` (to use the user id); the bound of 1,000 for `too-many`; for `not-a-contributor` it says that only the Application's Contributors change whom it is shared with, and names none of them; for `malformed` what was wrong with the form. `404` `not-found`; `403` `not-a-contributor` (also for someone who cannot open it, as on the API); `400` `malformed` (another content type, a body over 4 KiB, a field missing or given twice, an `action` or `kind` that is none of those, a `value` the API would not take); `422` `unknown-email`; `409` `ambiguous-email`; `409` `too-many`; `503` `unavailable` (with `retry-after`; also while the platform database cannot be reached: a change's `503` always has this element); `408` `timed-out` when the form's body has not come whole within 10 seconds.
- A Contributor cannot take themselves off the Contributors here, and nobody is made a Contributor here: the Contributors are changed with the tool.

### What this does not close

- Changing the Contributors, creating, describing, disabling or deleting an Application from the Dashboard.
- Searching the list.
- What a Platform administrator sees of every Application: "The Dashboard for Platform administrators". An administrator's own list (`GET /`) is their own, as anyone's.
- A Dashboard in another language than English.

## The local run on a busy machine (ticket: The local run's private Postgres passes its time limits under the gate's load, and the refusal does not say which limit)

A local run that ends `postgres-failed` (exit code `1`; "The local loop: one request as a test User") says **what happened to which step**, so that a failure on a busy machine is read from the command's own output and not guessed.

### What `postgres-failed` says

- The message keeps what it has (the step in words, `.vibe/local/postgres.log`, what to run next) and says the cause in words: that the step did not end within its limit, with the limit in seconds; or that the connection to the private Postgres could not be opened or was lost; or that the server refused, with its SQLSTATE; or that the private Postgres did not start or ended.
- With `--json` the `error` object has, beside `reason` and `message`:
  - `"step"`: a short fixed name of what the run was doing, the same for the same step in every run (lower-case words joined by `-`, for instance `own-database-create`, `own-database-connect`, `stand-in-create`, `start`; the program's own list, each documented by its message);
  - `"cause"`: `"timed-out"`, `"connection"`, `"server"` or `"ended"`;
  - `"limit_seconds"`: a number, with `timed-out` only;
  - `"sqlstate"`: five characters, with `server` only.
  A member that does not apply is left out, not `null`. When a step was tried more than once before the run gave up (a connection opened again and again), `limit_seconds` is the whole time the run gave the step, and the words say that time, not one try's.
- Nothing of a password or a connection string is in any of them.
- The exit code, the reason, and that nothing the run started is left running are unchanged.

- Only a failure of the private Postgres is `postgres-failed`. A `.vibe/local/` that cannot be written (its `state.json` included) is `local-state`, as before, with the same words (removing `.vibe/local/` starts the local databases anew): so is a `.vibe/local/postgres.log` that cannot be written (for instance, it is a folder), and a data folder `.vibe/local/postgres/` that holds no Postgres data yet and cannot be made anew (for instance, it is a file). Neither has a `step` or a `cause`; something of the program's own that is not Postgres's (no randomness for a password, a local platform database written by a newer program) is `failed`, with what to do.

### The local databases do not wait on the disk

Measured for this ticket (the numbers are in the ticket): with 34 local runs starting at once on the gate's machine, making the own database took up to 18.8 s of its 20 s limit and stopping the private Postgres a median of 15 s, all of it waiting on `fsync` (checkpoints of 813 files after `initdb`, the journal's commits under `CREATE DATABASE`), none on the processor; with `fsync` off the same steps took 0.24 s and 0.1 s.

- **The private Postgres of the local run runs with `fsync` off and `full_page_writes` off.** Everything in it can be made again: the stand-ins from the pulled structures and the project's test rows, the own database from the migrations and `test-rows/own-database.sql`, the local records by running again.
- What this costs, and what the Builder is told: the local databases are **not kept through a crash of the machine or a loss of power** (a kill or a crash of `vibe` or of Postgres loses nothing that was answered: a commit is with the operating system before its answer is given, so the private Postgres no longer runs with `synchronous_commit` off, which let an answered commit be lost to a kill in the moment after; with `fsync` off that costs a write and no wait on the disk). After such a crash a local run may end `postgres-failed`; `vibe local reset` starts the local databases anew and loads the test rows again. Rows that must be there after that belong in the project's `test-rows/` files. The project template's `AGENTS.md` says so where it describes `vibe local reset`.
- A private Postgres made by an earlier program is started with the same settings: nothing is to be migrated.
- The time limits of the steps stay as they are (they bound a step that hangs; they are no longer what a busy disk runs into).
- This is the local run only. An installation's platform database and the own databases on it are IT's Postgres and are not touched.

### The harness

- A program the harness writes for a test to start (a stand-in `node`, a stand-in tool) is never started while it is still open for writing in any thread's child: "Text file busy" is the harness's own race, not the program's, and no test may fail by it.

## The command's name (ticket: The tool's command is `vibe`)

The program is `vibe`: one binary, built as the package `vibe` (`cargo build -p vibe --bin vibe`, `target/debug/vibe`), and every name that follows the command follows it:

- the command in the usage text, in every message that says what to run, in the project template (`AGENTS.md`, `package.json`'s scripts, `gitignore`) and in the first line of a generated file ("Generated by vibe pull.");
- the project's folder `.vibe/` (`.vibe/local/`, `.vibe/packages/`), the tool's log `.vibe/local/vibe.log`, the project's file `vibe.dev.json`;
- the tool's folders: `vibe/` in the user's configuration folder and in the user's data folder, on each system where `vm/` was;
- every environment variable the program reads, `VIBE_...` where it was `VM_...`, and the harness's own (`VIBE_BIN`, `VIBE_TEST_PG_BIN`).
- what the program calls itself to Postgres: the `application_name` of its connections (`vibe`, and `vibe relay` for the relay's) and the comment it puts on an own database (`vibe application <name>`).

The platform's own names inside are not the command's and stay: the schema `vm` of an own database and everything in it, the settings `vm.ctx` and `vm.actor`, the marks `data-vm-...` of the platform's pages, the headers `x-vm-...`, the cookies' names, the paths under `/_vm/` that the platform serves on an Application's address (`/_vm/test-user`), the error codes `VM...`, the SDK's package `@vm/sdk`, the bytes a check code is derived from.

Nothing is kept for the old name (nothing was installed anywhere):

- No output of the program, to the terminal, in a page, in a log record or in a file it writes, tells anyone to run `vm`, or names `.vm/`, `vm.dev.json`, `vm.log` or a variable `VM_...`.
- A project that has a `.vm/` folder and a `vm.dev.json` from before is a project without local state and without a file of test Users: neither is read, moved or removed; the run makes `.vibe/` beside them.
- A `VM_...` variable in the environment is not read: with `VM_LOCAL_POSTGRES_BIN` naming a folder that does not exist and no `VIBE_LOCAL_POSTGRES_BIN`, a local run goes as if neither were set; `serve` with `VM_DATABASE_URL` set and no `VIBE_DATABASE_URL` ends as it does with no address at all.

## One Postgres version (ticket: One Postgres version: 18)

The platform supports **Postgres 18** and no other major version: the installation's Postgres, the local run's private Postgres, and the harness's.

- **An installation.** `vibe serve` and `vibe setup` look at the server's version when they first connect, before anything is written to it. A server whose major version is not 18 is a start-up failure as "Serving" says (exit code not `0`, within 15 seconds, a message on standard error): the message says the version the server has (as the server gives it, for instance `17.6`) and that Postgres 18 is needed. Nothing was written: no platform database was made, and in a platform database that was there no table, row, role or database was made or changed. The message is for a person and is on standard error; beside it `vibe serve` writes the log line `{"event":"postgres-version-unsupported","found":"<version>","needed":"18"}` (`vibe setup` writes no such line: of this refusal the message is all it says, and it prints no credential).
- **The local run.** The private Postgres is the 18 the tool downloads. A `VIBE_LOCAL_POSTGRES_BIN` that names a Postgres of another major version ends `postgres-unavailable` as before, and the message says the version found, that 18 is needed, and what to do: unset `VIBE_LOCAL_POSTGRES_BIN` and the tool downloads one.
- A minor version is never looked at: any 18.

## The tool reaches an installation over HTTPS (ticket: The tool reaches an installation over HTTPS, and a company's own certificate authority is trusted)

Until this ticket the tool spoke plain HTTP to a loopback address only, so it could not reach an installation on another machine. From here on HTTPS is the way, and plain HTTP stays what it was.

### Where the tool connects

```
vibe sign-in --domain <domain> [--port <n>] [--resolve <ip>] [--no-browser] [--timeout <seconds>] [--json]
vibe sign-in --domain <domain> --connect <ip:port> ...                      (plain HTTP, as before)
VIBE_SETUP_CREDENTIAL=... VIBE_OIDC_CLIENT_SECRET=... \
vibe admin connect-oidc --domain <domain> [--port <n>] [--resolve <ip>] | --connect <ip:port>  ...
```

- **Without `--connect`** the tool speaks HTTPS (TLS 1.2 or later) to `api.<domain>`, on port `443` or the one `--port` gives (1 to 65535; anything else is exit code `2`). The name is resolved by the system; `--resolve <ip>` (an IPv4 or IPv6 address, written alone; anything else is exit code `2`) connects to that address instead and changes nothing else: the TLS server name is `api.<domain>`, the certificate is checked for that name, and `Host` is `api.<domain>` (with `:<port>` when the port is not 443). It is for a name that is not in DNS yet, and for tests.
- **With `--connect <ip:port>`** everything is as it was: plain HTTP, a loopback address only (another address is exit code `2`), `Host: api.<domain>`. `--connect` together with `--port` or `--resolve` is exit code `2`. No option makes the tool speak plain HTTP to another machine, and none turns the certificate's check off.
- **The certificate** must be valid now, for the name `api.<domain>`, and issued under an authority the program trusts: the public ones built into it, and those of `VIBE_CA_FILE` ("A company's own certificate authority"). When it is not, the command ends with reason `certificate`, exit code `1`, before any request is sent (no credential, no setup credential, no verifier left the machine), and the message says which it was: the certificate is for another name (it says the name asked for), its authority is not known (it names `VIBE_CA_FILE`), or it is expired or not valid yet; any other failure of the handshake is the same reason with the handshake's own words.
- An installation that cannot be reached (the name does not resolve, nothing listens, no answer in time) ends as it does with `--connect`: the same reason and exit code, the message naming `api.<domain>` and the port. Connecting and the handshake together have the connection's time limit, as before; every wait has one.
- **The credential file keeps how the installation is reached** (HTTPS with its port and, when given, the address of `--resolve`; or the `--connect` address), so every later command of the tool (`vibe whoami`, `vibe applications`, `vibe deploy`, `vibe logs --follow`, `vibe sign-out`, `vibe admin connect-oidc` with the tool's own credential, ...) reaches it the same way with no option. A credential file written before this ticket (it has a `--connect` address) is read as before. The command the `sign-in-expired` message gives has the same options the sign-in was made with.
- **Application links in the tool's human output.** Wherever a command prints a deployed Application's address (including lists, sharing, Version and administrator commands, and every mention in `vibe deploy`, even when disabled), it prints the full root URL: `https://hello.vibe.example.com/` on 443 or `https://hello.vibe.example.com:8443/` on port 8443. Use the port kept at sign-in and the Application's hostname even with `--resolve`. For loopback `--connect` (chosen by the agent), use HTTP with the Application's hostname and the connection port, omitting port 80. API and `--json` `address` fields remain bare hostnames.
- The tool follows no redirect, as before, and sends its credential to `api.<domain>` over the checked connection only.
- Signing in through the browser is unchanged: the tool opens the sign-in address the installation gives it, and listens on `127.0.0.1` for the browser's return.

### A company's own certificate authority

- `VIBE_CA_FILE=<path>`, in the environment of any command of the program, names a file of certificates in PEM form (one or more; at most 1 MiB). They are trusted **beside** the public authorities built into the program, for every HTTPS connection the program itself makes: the tool to the installation, the platform to the identity provider (its configuration, its keys, its token endpoint), and the local run's download of Postgres. Unset or empty: the built-in ones alone.
- The file is read when the command starts (`vibe serve`: at start, before it listens; a changed file counts from the next start). A file that is not there, cannot be read, is larger than 1 MiB, holds no certificate, or holds one that cannot be read or used (every `CERTIFICATE` section of the file must be a certificate the program can take as an authority: one that is not fails the whole file, it is not skipped; sections of another kind are passed over): `vibe serve` and `vibe setup` fail at start as "Serving" says, the message naming `VIBE_CA_FILE` and the path; a command of the tool that is about to make an HTTPS connection ends with reason `ca-file`, exit code `1`, before anything is sent (a command that makes none, such as `vibe new` or one that reaches its installation with `--connect`, does not look at the file). Never a silent fall back to the built-in ones.
- It is not a secret (certificates are public) and may be named in a message; no key is ever read from it, and a private key in the file is not a certificate: a file with nothing else is the failure above.
- **The identity provider.** With the provider's certificate issued under an authority of the file, `PUT /v1/oidc` and every sign-in work as with a public one. Without the file (or with a file that does not hold that authority), `PUT /v1/oidc` is `422` `identity-provider-unusable` as before, and the message says that the provider's certificate was not trusted and names `VIBE_CA_FILE`; a certificate that is for another name than the issuer's, expired or not valid yet is the same refusal whatever the file holds, and the message says which of these it was; a connection that is in the platform database is kept and its sign-ins end as with a provider that cannot be reached.
- **The local run's download of Postgres** ("The local run": `VIBE_LOCAL_POSTGRES_MIRROR`). From an `https` mirror whose certificate is issued under an authority of the file, the download works as from a public one. Without that authority it is `postgres-unavailable` as any failed download, and when the certificate's authority is the one not known the message names `VIBE_CA_FILE`; a certificate that is for another name than the mirror's, expired or not valid yet is `postgres-unavailable` whatever the file holds, the message saying which of these it was, and nothing is asked of the mirror. A file that cannot be used is reason `ca-file`, exit code `1`, found when the download is about to make an HTTPS connection and before anything is asked over it: with an `https` mirror (its scheme in any letter case) that is before anything is asked at all; with an `http` mirror that redirects to `https`, it is at the redirect. A download that never leaves `http` does not look at the file.
- Nothing the program serves changes by it: it gives no certificate to anyone and trusts nothing more on what it listens on.

## Installing: one image and a Compose file (ticket: Install: one image and a Compose file, hardened)

Installing is one container image and one Compose file beside a Postgres 18 (ADR 0015). What is said here is what an outsider with Docker can observe; it is tested by the install tests (`blackbox/tests/install_*.rs`), which are not part of the gate: they need Docker and a built image, are marked ignored with that reason, and are run by `scripts/install-gate.sh`, which builds the image from the working tree first and gives its name to the tests in `VIBE_INSTALL_IMAGE`. The release workflow currently skips these tests.

### The image

- Built by `docker build .` from the `Dockerfile` at the repository's root, with nothing else on the machine than Docker (the build stage brings the toolchain of `rust-toolchain.toml` and what the build needs; the lock file is honoured: a build whose lock file would change fails).
- **Storage and glibc** (ticket: After a burst of large puts the program keeps about 1.4 GiB): the final runtime stage alone sets `ENV MALLOC_MMAP_THRESHOLD_=32768` once, with no other allocator tuning. `deploy/README.md` shows `MALLOC_MMAP_THRESHOLD_=32768 vibe serve` for a manual glibc launch and explains the image default, scope, possible CPU cost and limits of the evidence. The value was chosen by the agent ([research](../docs/research/allocator-89/README.md)). The regression checks the Dockerfile and guide together; there is no promised RSS or throughput.
- It holds the program `vibe` on the path and runs it: `docker run --rm <image> --version` prints what `vibe --version` prints (its first line, the name and the version, is the same as the tool's of the same source; the lines after it describe the build). Its default command is `serve`; what `serve` needs comes from the environment and the command line as "Serving" says.
- It runs as a user that is not root, given as a number (so that `runAsNonRoot` can check it), and needs nothing writable: it starts and serves with a read-only root filesystem, every capability dropped, `no-new-privileges`, no volume and no tmpfs. The program writes its log to standard error and nothing to disk.
- It needs no certificate authorities of the system: the public ones are built into the program. A company's own authority is a file mounted read-only and named by `VIBE_CA_FILE` ("A company's own certificate authority").
- It holds `/usr/share/doc/vibe/THIRD-PARTY-LICENSES`: every crate of the lock file that is built into the program for the image's target, with its version, its licence as its manifest states it, and the licence texts its source carries (a crate whose source carries none is listed with its manifest's statement and that fact). It is made at the image's build from the lock file, never kept by hand. It is plain text: each crate begins with a line `## <name> <version>`, the next line is `License: <its manifest's statement>`, and its texts follow, each line of a text indented by four spaces, so that no line of a text stands at the margin as a `## ` line does (a licence's own text may have such lines: a `## ` line begins an entry only when the line after it begins `License: `); the workspace's own crates are not in it. After the crates comes a part for **the code built into the program that is not a crate's own** and whose licence texts no crate's source carries: V8, the libraries linked into V8's prebuilt build each as an entry of its own (ICU, the C++ library libc++, abseil, and the smaller ones: whatever of them has code in the program), and Postgres's parser (libpg_query, the PostgreSQL source it is made of, and what libpg_query vendors). The Rust standard library and the crates it brings that the lock file does not name are in this part too, built in through `rustc`. Each begins with a line `## <name> <version> (built in through <crate>)` (the version is the commit where the project gives that build no other), the next line is `License: <its SPDX name>`, then a line `Taken from: <the address and the tag or commit>`, and its texts follow. Those texts are kept in the repository under `deploy/third-party-licenses/`, each fetched from its project's own repository at the version that is built in, never written by hand. The licences of what the image's base brings (the C library and the like) are the base's own files under `/usr/share/doc/`, left as they are. The program's own `LICENSE` comes with the ticket of the first release.
- It holds no compiler, no package manager, no source, and no shell is needed to run it (there is none).
- Its labels say where it comes from: `org.opencontainers.image.source` (the repository), `org.opencontainers.image.version` (the version of the first line of `vibe --version`) and `org.opencontainers.image.licenses`.

### The Compose files

`deploy/compose.yaml` works as downloaded, alone (a folder holding it, the `.env` and `certs/` with the two certificate files, and nothing else: no `ca/` folder, no other file), with a `.env` file beside it holding the values; `deploy/.env.example` lists every value with how to make it, and `deploy/README.md` is the install document (from a machine with Docker to a signed-in person, every command written out).

| Value | What it is | Without it |
|---|---|---|
| `VIBE_DOMAIN` | the installation's domain; Applications are at `<name>.<domain>` | Compose refuses, naming it |
| `VIBE_SECRET_KEY` | the installation's key ("The installation's key"): `openssl rand -base64 32` | Compose refuses, naming it |
| `POSTGRES_PASSWORD` | the bundled Postgres's password: `openssl rand -hex 24` | the bundled Postgres does not start: `docker compose up` ends with an error, `vibe` is not started, and the `postgres` service's log names `POSTGRES_PASSWORD`. Taken away from a Postgres already made, that Postgres runs and is never healthy (its health check's own output, which `docker inspect` shows, says that `POSTGRES_PASSWORD` is empty), so `vibe` is not started with an empty password either. Not needed with `compose.own-postgres.yaml`, and never asked for then |
| `VIBE_BIND` | the address the installation is published on | `127.0.0.1`: reached from this machine only |
| `VIBE_HTTPS_PORT` | the port browsers and the tool reach | `443` |
| `VIBE_IMAGE` | the image | the published image of this release |
| `VIBE_DATABASE_URL` | with `compose.own-postgres.yaml`: the administrator's Postgres 18 and the platform database in it | asked by that file only; Compose refuses then, naming it |
| `VIBE_HTTP_BIND`, `VIBE_HTTP_PORT` | with `compose.own-proxy.yaml`: where the program's own port is published for the administrator's proxy | `127.0.0.1`, `8080` |
| `VIBE_CA_FILE` | a file of `deploy/ca/`, as the container sees it (`/etc/vibe/ca/<file>`): the company's own authority | none: the built-in public authorities alone |

- **The same on every Compose version.** Compose versions differ in whether a value named inside another value's default is looked at when the outer value is set (2.38.2 looks at it always, 5.0.2 only when the outer one is missing; found by the release workflow's first rehearsal). The files do not depend on it: a value Compose is to ask for (`${NAME:?...}`) is never written inside another value's default. This is why Compose itself asks for `VIBE_DOMAIN`, `VIBE_SECRET_KEY` and, with `compose.own-postgres.yaml`, `VIBE_DATABASE_URL`, and the bundled Postgres itself for `POSTGRES_PASSWORD`. The install tests run on two versions of Docker, the machine's (the install gate) and the hosted runner's (the release workflow); `deploy/README.md` names the Engine and Compose versions the release's install tests ran with, and says of the minimum it gives that it is read from Docker's notes and was not run.
- **Services.** `vibe` (the image), `postgres` (the bundled Postgres 18, its data in a named volume, published nowhere), and `proxy` (a reverse proxy that terminates TLS with the administrator's wildcard certificate for `*.<domain>`, read from `deploy/certs/fullchain.pem` and `deploy/certs/privkey.pem`, and passes every request on with its `Host` unchanged and no limit of its own below the platform's on a request's size or time). Each image is named with its version, never `latest`.
- **The bundled Postgres** holds the role `vibe`, which may create databases and roles and is not a superuser, with the password `POSTGRES_PASSWORD`, and the platform database `vibe`; the platform connects as that role and never as a superuser. The superuser `postgres` cannot connect over the network at all, whatever password is given, its own included (the administrator reaches it inside the container: `docker compose exec postgres psql -U postgres`), and `CONNECT` on the databases `postgres` and `template1` is revoked from `PUBLIC`, which a platform that is no superuser cannot do itself ("What this does not close" of the own databases). `deploy/README.md` says the same two things to do on a Postgres the administrator brings. All of this is made at the bundled Postgres's first start, and the `postgres` service is healthy only once that first start has finished whole: one that was interrupted (the container stopped or killed while Postgres was being made) leaves the service unhealthy at every later start, so `vibe` is not started on a Postgres that was half made, and `deploy/README.md` says what to do then (`docker compose down --volumes` and start again: nothing is in it yet).
- **`vibe` as started by the file**: read-only root filesystem, all capabilities dropped, `no-new-privileges`, the image's non-root user, no tmpfs, and two mounts: the folder `deploy/ca/` read-only at `/etc/vibe/ca` (empty as downloaded), and the Storage folder read-write at `/var/lib/vibe/storage` ("Storage: Installing"). `serve --domain <VIBE_DOMAIN> --listen 0.0.0.0:8080 --public-scheme https --public-port <VIBE_HTTPS_PORT>`; never `--stand-in-sign-in`. It is restarted unless stopped. The installation's key and the database's address are in its environment and in no command line.
- **The open files** (ticket: The program may open fewer files than the connections it serves at once): the `vibe` service has `ulimits: nofile` 65536 soft and hard, so the installation does not depend on the Docker daemon's default (Docker Engine 29.2.1 gives a container a soft limit of 1,024); no other Compose file of `deploy/` changes it, and `deploy/README.md` says it where it says how `vibe` is hardened. The install tests show `HostConfig.Ulimits` of the running `vibe` container holding `nofile` 65536 soft and hard, and its program's `open-files-limit` record with soft and hard 65536 and `raised_from` null.
- **Listening.** With the file as downloaded only `VIBE_BIND:VIBE_HTTPS_PORT` is published, on loopback; `VIBE_BIND=0.0.0.0` is the explicit setting that lets other machines in. The program's own port and Postgres's are published nowhere.
- **Behind the administrator's own reverse proxy** instead of the file's: `docker compose -f compose.yaml -f compose.own-proxy.yaml up -d`. There is no `proxy` service then, and the program's own port is published at `VIBE_HTTP_BIND:VIBE_HTTP_PORT` (`127.0.0.1` and `8080` without them), plain HTTP, for that proxy only. That proxy must pass `Host` on unchanged; the addresses the platform writes come from `--public-scheme` and `--public-port`, never from a header of the request.
- **With the administrator's Postgres**: `VIBE_DATABASE_URL` in `.env` and `docker compose -f compose.yaml -f compose.own-postgres.yaml up -d`. There is no `postgres` service and no volume then; without `VIBE_DATABASE_URL` Compose refuses, naming it. The role must be allowed to create databases and roles; a server that is not Postgres 18 is refused as "One Postgres version" says, and the container's log says so. The two other files can be given together.
- **The setup credential** is printed once by `docker compose exec vibe vibe setup`, to the administrator's terminal and to no log. From there on the steps are those of "Connecting OIDC": the redirect address to register at the identity provider is `https://auth.<domain>[:<port>]/callback`, then `vibe admin connect-oidc --domain <domain> ...` with the tool, from any machine that reaches the installation over HTTPS.
- **Upgrading** is a newer `VIBE_IMAGE` and `docker compose pull && docker compose up -d`: the platform database, every own database, the OIDC connection and the sessions are kept (the data is the volume's, the key the `.env`'s). `docker compose down` keeps them too; only `down --volumes` removes the bundled Postgres's data.

### What the install tests show

The installation guide gives a complete backup and isolated restore procedure for bundled and external Postgres 18. Recover the platform and all Application databases, roles, Storage, static files, installation key and deployment configuration together. Check restored sign-in and data before routing traffic. Upgrades check release checksums and configuration changes, preserve local settings, take a fresh backup, verify the platform before replacing tools and explain rollback after a database change.

Against the image `VIBE_INSTALL_IMAGE` names, started by the files of `deploy/` themselves, copied unchanged to a folder of the test's with its `.env`, certificates and authority (a test may add one more `-f` file for what stands in for the outside world, which is name resolution to the identity provider; that file changes nothing else of `vibe`, `postgres` or `proxy`):

- with the file as downloaded and the three required values, the installation comes up; `https://api.<domain>/v1/installation` answers through the proxy with the wildcard certificate, and says no sign-in is connected;
- `docker compose exec vibe vibe setup` prints a setup credential; OIDC is connected with it by the tool outside the container, over HTTPS (`--port`, `--resolve`, `VIBE_CA_FILE` for the proxy's test authority), against an identity provider the container reaches over HTTPS under a private authority given by `VIBE_CA_FILE` in `deploy/ca/`; a person signs in, a Contributor deploys the template's Application with the tool, and a request to `https://<application>.<domain>/` as that person is answered by it (the walking skeleton's request, as installed); sign-out works by its form; every redirect names the public address (`https`, the public port);
- what `docker inspect` says of the running `vibe` container: read-only root filesystem, no capability, `no-new-privileges`, a user that is not root, no mount but `/etc/vibe/ca` read-only and `/var/lib/vibe/storage` read-write ("Storage: Installing"); and nothing but the proxy is published, on loopback;
- in the bundled Postgres the role `vibe` is no superuser and may create databases and roles; `PUBLIC` may not connect to `postgres` or `template1`; the superuser is refused over the network with its right password and let in inside the container; after the deploy, the Application's own database and roles are there;
- a folder with nothing but `compose.yaml`, `.env` and `certs/` comes up and answers; a bundled Postgres whose first start was interrupted before its end stays unhealthy when started again and `vibe` is not started; `vibe logs --follow` through the file's proxy receives an entry made after it started;
- restarting `vibe`, and `down` then `up`, keep the Application and the connection and let the same person in again; with `VIBE_IMAGE` naming a second tag of the image (an upgrade), the same;
- with `compose.own-postgres.yaml` and `VIBE_DATABASE_URL` naming a Postgres 18 outside the files, the installation comes up and takes a sign-in's first step; naming a Postgres 17, the `vibe` container's log has `postgres-version-unsupported` and nothing is served;
- a request body larger than the platform's own limit, sent through the file's proxy, is answered by the platform (`413` `too-large`), not cut short by the proxy;
- with `compose.own-proxy.yaml`, behind another reverse proxy that terminates TLS, the installation answers and its redirects name the public address;
- without `VIBE_DOMAIN` or `VIBE_SECRET_KEY`, `docker compose config` fails naming the missing value; with `compose.own-postgres.yaml`, without `VIBE_DATABASE_URL` it fails naming that one, and with it `config` passes with no `POSTGRES_PASSWORD` anywhere; no file of `deploy/` has a `${NAME:?...}` inside another value's default (read from the files, in the gate);
- with `compose.yaml` and no `POSTGRES_PASSWORD`, `docker compose config` passes, `docker compose up -d` ends other than `0` within three minutes, the `vibe` container was never started, and `docker compose logs postgres` names `POSTGRES_PASSWORD`; with the value taken out of the `.env` of an installation that is up, the `postgres` service started again alone is not healthy and its health check's output names `POSTGRES_PASSWORD` within seconds;
- the image's `THIRD-PARTY-LICENSES` names every crate `cargo tree -p vibe --edges normal,build --prefix none` lists for the image's target with its version (but the workspace's own), and each has a licence stated; its second part names V8, ICU, libc++, abseil, libpg_query and PostgreSQL, each with a licence, where it was taken from and a text; the base's own `/usr/share/doc/*/copyright` files are in the image;
- the image has no shell (`docker run --rm --entrypoint /bin/sh <image>` cannot start) and its user is a number other than `0`.

## The first release (ticket: A first, minimal release: the image, the Compose file, the tool for Linux and macOS)

A release is what an administrator and a Builder take from outside the repository: the image on the registry, and a GitHub release holding the Compose files and the tool for two systems. This says what is in one, how it is made, and what holds in the repository so that it can be made. What the gate can see of it is tested in the gate (`blackbox/tests/release_*.rs`), for the commit that is checked out, whether or not a branch `main` names it (the workflow runs the gate on a tag's commit); what only a hosted run can show is shown by the release workflow's own steps, and a run of it by hand is its rehearsal.

### One version

- The program's version is the version of the package `vibe` (`crates/vibe/Cargo.toml`). The first line of `vibe --version` is `vibe <version>`.
- Everything that names a version names that one: the default of `VIBE_VERSION` in the `Dockerfile`; the image `deploy/compose.yaml` takes without `VIBE_IMAGE`, `ghcr.io/irvingouj/vibe:<version>`, and the same name where `deploy/.env.example` and `deploy/README.md` show it; every address of a release's file in `docs/getting-started.md` (`.../releases/download/v<version>/...`) and every archive's name there; the version the site's page of commands, `site/content/commands.md`, says it was captured from (added 2026-12-01); the file of the release's notes, `docs/releases/v<version>.md`, which exists.
- For this ticket the version was `0.1.0` (published). It was then `0.1.1` (ticket: The program may open fewer files than the connections it serves at once, released with "The program serves TLS itself"). It was then `0.1.2` (ticket: One theme for every page of the platform's own). It was then `0.1.3` (ticket: The pages follow the product owner's four UI/UX rules). It is now `0.1.4` (the product owner's word of 2026-11-29 on "Release v0.1.4 now, or after the administrator's commands for Resources?"); each release changes it as `docs/releasing.md` says.

### The licence

- The program's own licence is the product owner's to state, in a file `LICENSE` at the repository's root (stated on 2026-11-19: the MIT licence, as the manifests say). Nothing is published without it: `scripts/release-check.sh` given a tag fails while it is missing, saying so. A rehearsal goes on without it, saying that it is missing.
- When the repository has it, it is in the image at `/usr/share/doc/vibe/LICENSE` and in each archive of the tool, unchanged; when it has not, neither holds one.

### What a release holds

For the version `<v>`:

- **The image** `ghcr.io/irvingouj/vibe:<v>`, for `linux/amd64`: the image of "Installing: one image and a Compose file", built by `docker build .` from the tagged commit, the same image the install tests of that run passed against.
- **A GitHub release** named and tagged `v<v>`, whose text is `docs/releases/v<v>.md`, with these files and no other:
  - `compose.yaml`, `compose.own-proxy.yaml`, `compose.own-postgres.yaml`: the files of `deploy/`, unchanged;
  - `env.example`: `deploy/.env.example`, unchanged (under this name because a release cannot hold a file whose name begins with a dot);
  - `vibe-<v>-x86_64-unknown-linux-gnu.tar.gz` and `vibe-<v>-aarch64-apple-darwin.tar.gz`: the tool;
  - `SHA256SUMS`: one line for each of the files above, `<64 hex digits>`, two spaces, the file's name, in the names' order: what `sha256sum` writes, so that `sha256sum --check SHA256SUMS` (Linux) and `shasum -a 256 --check SHA256SUMS` (macOS) pass in a folder holding them all, and `--ignore-missing` checks the ones that were downloaded.
- **An archive of the tool** is a gzip'd tar with one folder, `vibe-<v>-<target>/`, holding exactly: `vibe` (the program built `--release --locked` for that target, executable), `THIRD-PARTY-LICENSES`, and `LICENSE` when the repository has one ("The licence") (the notices in the form "Installing" gives the image's, made for that target from the lock file by the same means as the image's: the crates built into the program for that target, then the part for what is built in and is no crate's own).
- The Linux program asks the system's C library for nothing newer than glibc 2.35 (Ubuntu 22.04, Debian 12 and later). The macOS program is not signed with a developer's identity and not notarised: downloaded with `curl` it runs; downloaded with a browser macOS holds it back until its quarantine mark is removed (`xattr -d com.apple.quarantine vibe`), and the page says so.

### The scripts that make it

So that the gate can test the making without a hosted run, each piece is a script of `scripts/` that the workflow calls and does nothing else for:

- `scripts/third-party-licenses.sh [--target <triple>]` writes the notices to standard output, for the given target (without one: the machine's). The image's build uses it: the notices of the image and of an archive for the same target are the same text.
- `scripts/package-tool.sh --binary <file> --target <triple> --out <folder>` makes `<folder>/vibe-<v>-<target>.tar.gz` as said above, `<v>` being what the binary's `--version` says, and prints the archive's path. It refuses (exit code other than 0, saying why, nothing left in the folder) a file that is not there or does not say `vibe <version>` as its first line, and a `<v>` other than the package's version.
- `scripts/release-files.sh --out <folder>` copies the three Compose files and `env.example` into the folder (which may already hold the archives) and writes `SHA256SUMS` over every file then in it.
- `scripts/try-tool.sh --archive <file>` tries a packed tool as a Builder would, on the machine it was built for: it unpacks the archive in a folder of its own, and the unpacked `vibe` must say `vibe <the package's version>` first; it makes a project (`vibe new`), installs its packages (`npm install`), sends it one request on the machine (`vibe request --as outsider /`, which downloads the local run's Postgres), and runs `vibe check` on it, which must pass. `vibe check` needs a signed-in tool, so the script starts an installation on loopback for it (that Postgres, `vibe serve --stand-in-sign-in`), signs the tool in to it, and ends it. Everything is made in one temporary folder, removed at the end with what was started; the tool's own folders are in it too, so nothing of the user's is read or changed. It refuses (exit code other than 0, saying why, before anything is started) an archive that is not there, one that holds no `vibe-<v>-<target>/vibe`, and one whose `vibe` does not say the package's version.
- **Memory limits on test launchers (chosen by the agent).** `scripts/test-capped.sh`, `scripts/gate.sh`, `scripts/gate-hosted.sh` (including retries) and `scripts/install-gate.sh` share one hard limit policy. Each test file runs in its own `systemd-run --user --scope` with `MemoryMax` from `VIBE_TEST_SCOPE_CAP` (default `6G`) and `MemorySwapMax=0`. The workspace gate wraps `cargo test --workspace --locked` itself and uses Cargo's target runner to give each executable a fresh scope. Keep caller arguments intact, including `--no-fail-fast`, and keep unit tests and doctests. Each hosted retry runs the named target alone in a new scope. The install launcher selects only `install_*.rs` targets, one at a time, locked, ignored and single-threaded, forwarding Cargo arguments and `VIBE_INSTALL_IMAGE`; with `--no-fail-fast` it continues after a failure and still fails. The limit covers the Docker client and ordinary descendants; Docker daemon workloads, including builds and containers, require separate limits. Missing `systemd-run` or failure to start the scope must fail clearly before the affected tests execute, with no unscoped fallback. Keep the browser check first and the existing gate failure summaries.
- `scripts/gate.sh` says at its end which of its steps failed, when it went on past one (`--no-fail-fast`): a line `== gate: npm test failed`, a line `== gate: cargo test failed`, each only when that step failed; its exit code is as before (0 only when every step passed).
- `scripts/gate-hosted.sh` is the gate as a hosted runner runs it. The gate's time limits are sized for the machines it is run on every day (12 cores); a hosted runner has 4, and on it a handful of test files that start many programs at once run past those limits when every test file's tests run side by side (the release workflow's rehearsals: six tests of four files, each of which passes when its file runs alone). So the script runs the whole gate once (`scripts/gate.sh --no-fail-fast`), and then each test file that failed once more, alone and one test at a time (`cargo test --locked <what cargo names for that file> -- --test-threads=1`, taken from cargo's own lines "to rerun pass ..." and "N targets failed"). It ends with 0 only when: the gate's steps before the tests passed, npm's tests passed, and every test file passed either the first time or alone. A test file that fails both times fails it, and so does a gate that failed with no test file named. It prints which files it ran again and how each ended, so that a release's log says what did not pass side by side. Nothing is ever skipped or left out.
- `scripts/release-check.sh [<tag>]` checks what must hold before a release is built, and says each thing that does not: the versions of "One version" agree; `docs/releases/v<version>.md` exists; with a tag given, the tag is `v<version>`, its commit is on `main` (`origin/main` itself or an ancestor of it), and `LICENSE` exists. Exit code 0 only when everything asked holds.

### The workflow

- `.github/workflows/` holds one file, `release.yml`, and no other workflow. It starts on a pushed tag of the form `v<digits>.<digits>.<digits>` and by hand (`workflow_dispatch`), and on nothing else: no `push` to a branch, no `pull_request`, no `pull_request_target`, no `schedule`, no other event.
- A run **publishes** only when it runs for a version tag (started by the tag's push, or by hand with that tag chosen). A run by hand for anything else is a **rehearsal**: it builds and checks everything the same way, keeps the files as the run's artefacts, and publishes nothing: no image pushed, no release made.
- **The workflow runs no gate and no install tests** (the product owner's decision of 2026-11-21: nobody uses the product yet, and a release must not wait two hours for the tests; the release gate comes back when the product is in use, which the product owner puts at about milestone 4). Until then no job of it calls `scripts/gate.sh`, `scripts/gate-hosted.sh` or `scripts/install-gate.sh`, and none runs `cargo test`, `npm test` or `cargo clippy`. The two scripts stay in the repository with their own tests ("The scripts that make it"), for that day and for a run by hand. Until this decision the run also had to pass the gate on Linux, as `scripts/gate-hosted.sh` runs it, and `scripts/install-gate.sh --no-fail-fast`, whose image was the one pushed.
- When `scripts/try-tool.sh` refuses an archive, check cleanup against the work directory allocated by that invocation, including when it is outside `TMPDIR`. An unrelated directory created in shared temporary space during the run must survive and must not cause a failure. The test must detect and identify a retained work directory even when the refusal itself is correct.
- On Linux and macOS, `scripts/try-tool.sh` gives the loopback installation 120 seconds from the start of readiness checking. Every probe and retry delay shares that budget. The first successful probe leads directly to sign-in and check. On early exit (`vibe serve ended`) or timeout (`vibe serve did not answer within 120 seconds`) the script shows the server log, fails before sign-in and cleans up as on success. Clock chosen by the agent: Node's monotonic `process.hrtime.bigint()` in milliseconds.
- Before anything is published, in the same run, all of this has passed: `scripts/release-check.sh` (with the tag, when there is one); the image built from the run's commit with `docker build`, which is the one then pushed; on each of the two systems, the tool built there, packed by `scripts/package-tool.sh`, tried by `scripts/try-tool.sh`, and the page's command for checking a download on that system (`sha256sum --check --ignore-missing SHA256SUMS` on Linux, `shasum -a 256 --check --ignore-missing SHA256SUMS` on macOS) passing for the archive against a `SHA256SUMS` that also names a file that was not downloaded; the Linux program's glibc ceiling. These are checks of the release's own files, not tests of the program. The job that publishes needs every one of these jobs.
- **A release's notes say so**: from the first release made this way on, "What was tried" in `docs/releases/v<version>.md` says that the release workflow ran no test of the program, and names what was run before the tag.
- Publishing is last and in this order: the image pushed; the release made as a draft with every file, then published. A run that fails part-way is run again by hand for the same tag.
- Its permissions are `contents: read` for the workflow; only the job that publishes has `contents: write` and `packages: write`. It uses no secret but the run's own token. Every action it uses is one of GitHub's own (`actions/...`), named by a full commit id, not by a tag or a branch.

### The page and the notes

- `docs/getting-started.md` takes someone from nothing to an Application opened in the browser, with the published files only: installing with Compose (the release's `compose.yaml` and `env.example`; `deploy/README.md` is where the detail is), registering the installation at the identity provider and connecting OIDC, installing the tool (download, check against `SHA256SUMS`, unpack, put on the path) on Linux and on macOS, signing in, a project from the template, running it locally, deploying it, sharing it. The repository's `README.md` leads to it. Every command of the program it shows is one the program has (`vibe <command> --help` knows the command and each option shown).
- `docs/releases/v0.1.0.md`, the release's notes: what works; what is missing, in a user's words; that this release is **not for untrusted Applications or real company data** until the work on credentials, limits and the runtime's hardening is done; that the Postgres a local run downloads is a third party's build, pinned by its checksum; which systems the tool is built for and what was not tried on them; that the image is for `linux/amd64` only.

### What this does not close

- The npm package, Windows, and the local run's tests on three systems: the ticket "The tool on Linux, macOS and Windows, installed as an npm package". On macOS this release's tool is built and checked as far as "The workflow" says, and no further.
- An image for `linux/arm64`; a signed and notarised macOS program; signatures or provenance for the release's files beyond `SHA256SUMS`.
- The program serving TLS itself: its own ticket.

## A real browser in the gate (ticket: The gate runs a real browser)

The platform's own pages are walked by a real browser in the gate, as a person walks them: the browser loads them, fills and submits their forms and follows their redirects, and sends its own headers and cookies and keeps to its own policies. Nothing here changes what a page is or what the platform answers: every sentence about a page above holds as it is, and from this ticket on a browser holds the platform to it. What a browser shows that was written wrong above is corrected there, through the loop.

### The browser

- It is **Firefox**, without a window (`--headless`), driven by the harness over the protocol Firefox itself speaks (Marionette): nothing is installed but Firefox, 128 or later. The harness depends on no product crate, as ever.
- It is found as: the program `VIBE_TEST_BROWSER` names (an absolute path, or a name on the path), else `firefox` on the path. Its version is asked (`--version`) before it is used. A `VIBE_TEST_BROWSER` that is a relative path (it holds a `/` and does not begin with one) is refused as no browser, by the tests and by `scripts/gate.sh` alike, in the same words, which say that the path must be absolute: the gate and the tests run in different folders, and a relative path would name a different file to each.
- **No browser, no gate.** When none is found, or the one found is older than 128 or is not Firefox, every browser test **fails** (it is never skipped, and never passes without a browser), and the failure says what was looked for and what to do: install Firefox 128 or later, or set `VIBE_TEST_BROWSER`. `scripts/gate.sh` looks for it first, with its other checks before anything is built, and stops there with the same words, so that a gate without a browser ends in seconds.
- Each test's browser is its own: a fresh profile in a folder of the test's, no history, no cookie of another test, no add-on, no update, no page of the browser's own opened, nothing sent to the browser's maker. Names of the installation's domain reach the program under test on this machine and nothing else is asked of the network.
- **Each browser a test starts is ended by it**, with every process it started and its profile's folder removed: when the test passes, when it fails, and when the test process itself is killed. After the gate no browser of it runs and no profile of it is left.
- The release workflow runs no gate since 2026-11-21 ("The first release: The workflow"). When it runs one again, its browser is the hosted runner's Firefox, whose version the job prints before the gate.

### What it walks

Each as a test of the gate (`blackbox/tests/browser_*.rs`), against the real program with OIDC connected to the harness's identity provider, unless said otherwise. A test finds what it clicks and reads by what the pages are said to hold above (the `data-vm-...` marks, the forms, the words), never by a structure nothing above promises.

1. **Sign-in.** The browser asks for the Dashboard with no session, is sent to the identity provider and back, and is on the Dashboard, which says who is signed in.
2. **Opening an Application from the Dashboard.** A click on an Application's link (`a[data-vm-open]`) shows that Application's page, answered for that person, without the identity provider being asked again.
3. **Sharing and unsharing by the Dashboard's forms.** A Contributor shares the Application with another person by the form of its page; the page then shows it shared with them, and that person's own browser finds it on their Dashboard and opens it. The Contributor takes it back by the form; the page then no longer shows it, and the other person's browser is refused the Application.
4. **A refusal in words.** Sharing with an email address the platform does not know is refused on the page, in words that say why, and nothing is shared.
5. **Sign-out.** By the sign-out page's form; afterwards the Dashboard sends the browser to sign in again, and an Application opened before asks for a sign-in again.
6. **The tool's sign-in.** Both ways of `vibe sign-in`: with `--no-browser`, the address the tool prints is opened, the check code it prints is typed into the page's form, and the tool ends signed in (`vibe whoami` says who); with a browser on the machine (`BROWSER` naming a command of the test's that hands the address to the test's browser), the page's confirmation is submitted and the tool ends signed in. A wrong check code is refused on the page in words and the tool is not signed in.
7. **The local run's test-User page.** With `vibe dev` running in a project made from the template, the browser opens the Application's local address, is shown the page of test Users, chooses one by its form, and is shown the Application's page for that User; choosing another shows it for the other.
8. **No page is wider than a narrow window.** In a window 320 CSS pixels wide (the test first holds the window to that width as the page itself sees it), none of these scrolls sideways (the document is no wider than the window): the Dashboard's list with Applications in it, one Application's page as a Contributor sees it, the sign-out page, the tool's sign-in page, a page of refusal, and the local run's test-User page.

In every one of them the browser's own `Origin`, `Referer` policy, `Sec-Fetch-...` headers and cookies are what the platform gets: no test sets a header.

**Over HTTPS, as an installation is reached.** Every walk of an installation's pages (1 to 6, and the installation's pages of 8) goes over HTTPS: the program is started with `--public-scheme https` and stands behind the harness's TLS front ("The tool reaches an installation over HTTPS"), with a certificate for the installation's names issued by an authority of the test's own. The test's browser trusts that authority (put into its fresh profile by the harness; nothing is trusted on anyone's say-so: the browser does not accept a certificate it cannot check, and a harness test shows it refusing the front when the authority was not given to it). Only so does the browser do what it does at a real installation: it keeps and sends the `__Host-` cookies marked `Secure`, and it sends `Sec-Fetch-Site`, `Sec-Fetch-Mode` and `Sec-Fetch-Dest`, which a browser sends to no plain-HTTP address but the machine's own. A harness test shows the second: a form of an HTTPS page of the installation's names, submitted by the browser, arrives with `Origin` and `Sec-Fetch-Site: same-origin`. The identity provider of these walks is the harness's, as before; whether it stands behind TLS is the harness's choice. The local run (7, and its page of 8) is plain HTTP on a name under `.localhost`, as `vibe dev` serves it.

### What this adds to the gate

- The time the browser tests take is measured and said in the ticket.
- The harness's own small browser (`blackbox/src/browser.rs`) stays for the tests that look at one redirect at a time; it is no longer the only thing that holds a form.

### What this does not close

- Another browser than Firefox (Chromium, Safari), and a browser on Windows or macOS: the pages use nothing one of them lacks, but none of them runs here.
- An Application's own pages: what a Builder writes is theirs to test.

## The program serves TLS itself (ticket: The program serves TLS itself with a supplied wildcard certificate)

For an installation with no reverse proxy before it: `vibe serve` ends TLS itself, with the wildcard certificate and the key the Platform administrator supplies. Without the two values below nothing changes: the program listens in plain HTTP, for a reverse proxy or a test, as before.

### The two files

- `VIBE_TLS_CERT_FILE` and `VIBE_TLS_KEY_FILE`, in the environment of `vibe serve` (as `VIBE_CA_FILE` is; there is no option for them): the certificate file, in PEM, the installation's certificate first and the certificates of its chain after it (one to ten certificates), and its private key, in PEM (`PRIVATE KEY`, `RSA PRIVATE KEY` or `EC PRIVATE KEY`; an RSA key of 2048 to 4096 bits, an ECDSA key on P-256 or P-384, or an Ed25519 key: the kinds the library built in takes). Each file is at most 1 MiB. An empty value counts as not set.
- A key file is taken as the usual tools write it: with lines of text before its PEM section (the `Bag Attributes` lines of an export), with an `EC PARAMETERS` section before an `EC PRIVATE KEY` (as `openssl ecparam -genkey` writes it), with line ends of CR LF, and an Ed25519 key with or without its public key (as `openssl genpkey` writes it).
- `vibe serve --help` names both variables and says in a sentence what they are for, as it names `VIBE_DATABASE_URL` and `VIBE_SECRET_KEY`.
- **Both or neither.** One set without the other is a start-up failure whose message names the one that is missing.
- With both, the listening address serves **HTTPS only**: TLS 1.3 and TLS 1.2, HTTP/1.1 (the one protocol offered by ALPN). Bytes that are not a TLS handshake (a plain-HTTP request to that port) get no HTTP answer: the connection is closed. No client certificate is asked for. The same certificate is presented whatever server name the client asks for; which Application a request is for comes from its `Host`, as ever.
- A handshake that is not finished within 10 seconds is ended, and the connection closed; a connection that has sent nothing yet is in its handshake. A connection in its handshake counts against the same bounds as any other connection of the program: with as many connections held in their handshake as the program serves at once (1,024), one more gets no handshake while they are held, and is served once the program has ended them, so unfinished handshakes never number more than the bound whatever a client opens, and the program is reachable again at most 10 seconds after such a client began.
- `--public-scheme http` together with the two values is a start-up failure whose message names `--public-scheme` (what is served is HTTPS). The public port is as before: `443` unless `--public-port` says otherwise, whatever port the program listens on.
- The listening line says `"tls": true` or `"tls": false`.

### What is checked at start

Each of these is a start-up failure as "Serving" says (exit code not `0`, within 15 seconds, before the listening line and before any connection is taken), with a message that names the variable and the file's path and says why in words; **no message, log line or error ever shows a byte of the key or of the key's file**:

- a file that cannot be read, is empty, is larger than 1 MiB, or holds no certificate (no key);
- a certificate file with more than ten certificates, or whose first certificate cannot be parsed;
- a key file that holds more than one key, a key that is encrypted (a passphrase is not supported; the message says so), a key of a kind not named above (the message names the kinds that are taken, with the two bounds of an RSA key; an RSA key of more than 4096 bits and an ECDSA key whose curve is written out as parameters instead of named are of a kind not taken, not damaged keys), or a key that is damaged: its PEM section is whole but what it holds cannot be read as a key of its label (the message says the key cannot be read, and does not call it a kind that is not supported when its label is one of the three);
- **a key that is not the key of the first certificate** (the message says the two do not belong together and names both files);
- **a first certificate that does not cover `*.<domain>`**: among its DNS names (subject alternative names; the common name is not looked at) there is none that is exactly `*.<domain>` for the `--domain` given. The message names `*.<domain>` and lists the names the certificate does have (at most ten of them).

A certificate that is expired or not valid yet is **not** a start-up failure: it is served (a browser will say what is wrong with it), and the log says so at each load, below. (Decided by the driving session: an installation that comes back after a restart with an expired certificate should say so in its log and to browsers, not refuse to run and take the tool's `vibe logs` with it.)

### Read again when they change

- The program looks at the two files every 5 seconds. When what they hold has changed and the pair passes every check above, connections accepted from then on get the new certificate: **within 10 seconds of the files' change**. Connections already open go on with the certificate they began with.
- A changed pair that does not pass (the certificate replaced a moment before its key; a file half written; a certificate for another domain) changes nothing: the certificate in use goes on being served, and the log says why once for that content, not every 5 seconds, in the words of the start-up failure it would have been (a certificate that does not cover the domain: the reason names `*.<domain>`; a damaged key: the reason says the key cannot be read). When the files change again, they are looked at again.
- The files are found by their path each time, so a replacement by renaming, by writing in place, or by pointing a symbolic link elsewhere (as an orchestrator's mounted secret does) is seen all the same.
- The log: `{"event":"tls-certificate-loaded","names":[...],"not_before":"<RFC 3339>","not_after":"<RFC 3339>","fingerprint_sha256":"<64 hex digits of the first certificate>","valid_now":<bool>}` at start and at each replacement taken; `{"event":"tls-certificate-refused","reason":"<words>"}` for a changed pair that was not taken. Neither holds anything of the key.

### What is the same as behind a proxy

Everything the platform derives from how it is reached is as with `--public-scheme https` behind a reverse proxy, and the tests that show it for that case are run this way too: the sign-in address and the redirect address (`https://auth.<domain>[:<port>]/callback`); every redirect of the sign-in, of an Application's first request and of the sign-out; the cookies (`__Host-`, `Secure`); the `Origin` a form's request is compared with; the address the tool's sign-in prints. The tool reaches such an installation as "The tool reaches an installation over HTTPS" says (`VIBE_CA_FILE` for a certificate of a company's own authority), and `vibe logs --follow` receives entries as they come. A browser walks it: one of the walks of "A real browser in the gate" (sign-in, the Dashboard, an Application opened from it) is run against the program's own TLS, with no front of the harness between them.

### The Compose file

- `deploy/compose.own-tls.yaml`, given after `compose.yaml` with `-f` as the other two: there is no `proxy` service; `vibe` itself is published at `VIBE_BIND:VIBE_HTTPS_PORT` (`127.0.0.1` and `443` without them) and reads `deploy/certs/fullchain.pem` and `deploy/certs/privkey.pem`, mounted read-only (`/etc/vibe/certs`), named by the two variables. The key must be readable by the image's user: `deploy/README.md` says which number that is and the two commands that give it the key. The file sets nothing of `vibe` but what it publishes, the two variables and that mount (no other command, no other key of the service). Everything else of `vibe` as started by the file stays as "Installing" says: read-only root filesystem, no capability, `no-new-privileges`, not root, no tmpfs; its mounts are then `/etc/vibe/ca` and `/etc/vibe/certs`, both read-only.
- It cannot be given together with `compose.own-proxy.yaml` (each replaces the proxy with something else): `deploy/README.md` says so. With `compose.own-postgres.yaml` it can.
- `deploy/README.md` documents it as the alternative to the file's reverse proxy: what it is for, the command, the kinds of key that are taken (as above, with the two bounds of an RSA key), replacing the certificate (copy the new files over the old ones, key last or both by renaming; the program takes them within 10 seconds, no restart; `docker compose logs vibe` shows `tls-certificate-loaded`), and what it lacks beside the proxy (HTTP/2).
- It is a file of a release from the next version on: `scripts/release-files.sh` writes it beside the two other files and `SHA256SUMS` has its line ("What a release holds": the list grows by it; `v0.1.0`, already published, does not have it, and nothing that names `v0.1.0`'s files changes).
- The install tests show it: with `compose.own-tls.yaml` and the three required values, the installation comes up with no `proxy` container; `https://api.<domain>/v1/installation` is answered by `vibe` itself with the wildcard certificate; OIDC is connected, a person signs in, and the template's Application deployed with the tool answers her at `https://<application>.<domain>/`; `docker inspect` shows the same hardening and the two read-only mounts; the certificate files replaced in `deploy/certs/` are served to a new connection within 10 seconds with no container restarted; without the key readable by the image's user, `vibe` does not start and its log names `VIBE_TLS_KEY_FILE` and says the file cannot be read.

### What this does not close

- HTTP/2 and HTTP/3 from the program itself; a listener on port 80 that redirects to HTTPS; `Strict-Transport-Security`.
- Certificates got by the program itself (ACME); a certificate per Application; client certificates.
- TLS older than 1.2 is not offered (the library built in has none); no test of the gate shows a TLS 1.1 client being refused, since the harness's own client cannot speak it.

## How the pages look (ticket: One theme for every page of the platform's own)

Until this ticket each family of pages carried a few lines of style of its own, and the page the tool serves while it signs in had none. From here on every page of the platform's own is dressed by one theme, the same identity as the website. What a page says, its `data-vm-...` marks and its forms are as the sections above say: this section adds what can be seen and measured, and takes nothing away.

**The pages** it speaks of: the Dashboard's pages (the list, one Application's page, their refusals, and the pages for Platform administrators of "The Dashboard for Platform administrators"), the sign-in address's pages (the tool's sign-in page, the sign-out page, the pages of refusal and of failure), the page an Application's address answers in the platform's name, the local run's own pages (the test-User page, the page of a wrong `Host`), and the page the tool itself serves on the loopback address while it signs in.

### One theme, nothing loaded

- Each page has exactly one `<style>` element, in its `<head>`, and `<meta name="color-scheme" content="light dark">`. The style names no address: no `url(`, no `@import`, no `@font-face`. The fonts are the reader's own.
- The `content-security-policy` is as each section above says, with `style-src 'unsafe-inline'` as the one thing added to `default-src 'none'`: no script, no image, no font and no style sheet is fetched. **The tool's own page** on the loopback address has it too from this ticket on: since its port is served by hyper it carries the platform's own policy, `default-src 'none'; style-src 'unsafe-inline'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'` (the page has no form; the last three only forbid more); its `referrer-policy` stays `no-referrer`.
- Each page has `<html lang="en">` and exactly one `<h1>`.

### Light and dark

- A page follows the browser's `prefers-color-scheme`. In a browser set to light the page's background is lighter than its text; in one set to dark it is darker than its text. Neither is pure black on pure white or the reverse.
- **Contrast.** In both, every piece of text a page shows has a contrast of at least 4.5:1 against the colour behind it (WCAG 2's ratio of relative luminances, from the colours the browser computes: the text's `color` against the nearest `background-color` behind it that is not transparent); 3:1 is enough for text of 24 CSS pixels or more, or of 18.66 or more when bold. The theme puts no picture or gradient behind text. The edge of a field (its border against the colour around it) has at least 3:1.
- No text is smaller than 12 CSS pixels, and what a person reads to act (a form's labels, its fields, its buttons, a refusal's words) is 16 or more.

### What can be pressed

- Every button and every field (`<button>`, `<input>` that is not hidden, `<select>`, `<textarea>`) is at least 24 by 24 CSS pixels, and so is every link that is not inside a sentence. A form's submit button and its text fields are at least 44 CSS pixels high.
- **Focus can be seen.** Each link, button and field, when the keyboard brings the focus to it, has an outline at least 2 CSS pixels wide (the computed `outline-style` is not `none`), whose colour has at least 3:1 against the colour of the page behind it. This holds in light and in dark.
- Nothing moves for a reader whose browser says `prefers-reduced-motion: reduce`: no transition and no animation has a duration then.

### Narrow

- As "A real browser in the gate: What it walks" says of 320 CSS pixels: still true of each page, in light and in dark.

### Said once, and without words where that can be done (ticket: The pages follow the product owner's four UI/UX rules)

The product owner's rules for every page: a piece of information is conveyed once; it is conveyed by an icon, by colour, by shape or by layout before it is conveyed by language; information is exposed progressively; hierarchy and padding are watched. Most of this is judged by looking (the project's UI/UX skill). What can be pinned is pinned here and where each page is described above:

- **The Dashboard's list** holds no Contributor and no Resource ("The Dashboard: The list"): no element with `data-vm-contributor`, `data-vm-more-contributors`, `data-vm-resource` or `data-vm-shared` is on it, and the signed-in person's id is on it once, in the header (`data-vm-user`), unless it is part of an Application's name or description.
- **A mark that carries meaning has a name.** Every `<svg>` of a page is either hidden from a screen reader (`aria-hidden="true"`) beside text that says the same (text that may itself be hidden from sight), or has `role="img"` and an `aria-label` that is not empty. No page conveys a state by an `<svg>` with neither.
- **A page of the sign-in address says which installation it is**: its header holds the installation's domain (`<domain>`, as `--domain` gave it), escaped.
- **The local run's test-User page says which Application it is for**: the Application's name is in its text, outside the `<title>`.
- **A disclosure is a `<details>`**: what a page holds back is in a `<details>` with a `<summary>` (no script exists), or on another page a link of the page leads to.

### How it is tested

A walk of the gate (`blackbox/tests/browser_look.rs`) opens, in a browser set to light and again in one set to dark: the Dashboard's list with Applications in it, one Application's page as a Contributor sees it (its sharing form on it), the sign-out page, the tool's sign-in page, a page of refusal, and the local run's test-User page; on each it measures what this section says (the one `<style>`, the `color-scheme`, the one `<h1>`, the background against the text, every text's contrast, the sizes, the focus outline of each thing the keyboard reaches, the width at 320). The tool's own page is read as the tool serves it during a sign-in: its policy, its one `<style>`, its `color-scheme`.

### What this does not close

- Whether a page is pleasant is not a test's to say: the pages are looked at in a real browser, at 320, 768 and 1280 CSS pixels, light and dark, whenever they change, by the method of the project's UI/UX skill (`.claude/skills/ui-ux/`).
- A switch on the page between light and dark (it follows the browser); a language other than English; print.

## What Platform administrators see and stop (ticket: Platform administrators see every Application, disable any, and query the Operation log)

What IT gets in exchange for gating nothing (ADR 0009). A Platform administrator lists every Application with its Declared access, its Contributors, its serving Version and how much it is used; disables any Application at once and enables it again; and reads the Operation log filtered by User, Application, Resource, outcome and time, a page at a time. All of it is on the platform's API and in the tool, under `vibe admin`. The Dashboard's pages for it are the ticket "The Dashboard for Platform administrators".

This section builds on "The platform's API" (the error body, the reasons and their order), "The tool: Every command" (exit codes, `--json`, escaping), "The Operation log" and the sections that added to its entries, "Contributors and sharing" (the Application's object and its two lists), "Versions, going back, and logs" (paging with a cursor, `request` records), "A write whose answer is lost", "The Dashboard" and "The tool signs in through the browser: Who is a Platform administrator".

### Who may

- Everything in this section is for Platform administrators only: a User whose Groups hold the administrators' Group, as last read ("Who is a Platform administrator"; with the stand-in, the Group `--administrators-group` names). The same sign-in as every request of the API.
- Everyone else is refused as "Who is refused" says. Being a Contributor of an Application gives nothing here: a Contributor cannot disable or enable their own Application, and cannot read the Operation log of it.

### Every Application, on the platform's API

`GET /v1/admin/applications`, by a Platform administrator. Answers `200`:

```json
{ "applications": [
    { "name": "incident-board", "description": "..." | null, "address": "incident-board.<domain>",
      "created_by": "<user id>", "created_at": "<RFC 3339>",
      "serving_version": 3 | null, "latest_version": 4 | null,
      "declared_access": { "resources": { "devops": { "kind": "postgres", "access": "read" } } } | null,
      "declared_more": 0,
      "contributors": [ <entry>, ... ],
      "shared_with": { "everyone": false, "groups": 2, "people": 5 },
      "disabled": null | { "since": "<RFC 3339>", "by": "<user id>" },
      "usage": { "days": 30, "from": "<YYYY-MM-DD>", "requests": 1234, "users": 17 } } ],
  "next": "<name>" | null }
```

- **Every Application of the installation**, whoever it is shared with or not: one never shared, one with no Version, one that is disabled. Exactly once each. A Platform administrator's own `GET /v1/applications` is unchanged: their own list, as anyone's ("Contributors and sharing: On the platform's API").
- **Order and paging.** By name, in byte order. `?limit=<n>` (1 to 100, default 100) Applications at most. `?after=<name>`: only Applications whose name comes after that one (it need not be an Application's name now, only one an Application could have). `next` is the name of the last Application answered when an Application comes after it, else null. So reading with `after=<next>` until `next` is null gives every Application once, also when Applications are made meanwhile (one made behind the cursor is in the next reading's answer, not this one's).
- `serving_version` and `latest_version` are those of the Application's object ("Versions, going back, and logs: The latest Version").
- **`declared_access`** is the serving Version's Declared access, as `POST /v1/applications/<name>/versions` took it, with its Resources by name; null when no Version serves. At most 200 Resources are listed for one Application (the first 200 by name); `declared_more` is how many more it declares (0 when none). A Resource declared before a Declaration named its kind is shown with `"kind": "postgres"`, as the serving path reads it; an entry of a stored Declaration that the program cannot read (a kind or a level it does not know) is used by nobody, so it is neither shown nor counted, here and on the Dashboard. The whole is `GET /v1/applications/<name>/versions/<number>`, which a Platform administrator may read ("Contributors and sharing").
- **`contributors`**: every Contributor, each entry as the API answers an entry anywhere ("Contributors and sharing: On the platform's API": a person with `name` and `email`, `added_by`, `added_at`), in the order of the list. There are at most 100.
- **`shared_with`** is counted here, not listed: `everyone` true when it is shared with everyone, `groups` and `people` the number of entries of each kind. The entries themselves are in `GET /v1/applications/<name>`, which shows `shared_with` to a Platform administrator.
- **`disabled`**: null, or since when and by whom it is disabled (below).
- **`usage`**: below.
- **Read from what the platform database holds** (not only from what the program holds in memory): within 10 seconds, else `503` `unavailable`, as every read of the API.
- Malformed: a `limit` outside 1 to 100 or not written plainly (digits, no sign, no leading zero), an `after` that no Application could be named (not a lower-case DNS label of 1 to 63 characters, as `invalid-name` says), either parameter given twice: `400` `malformed`. Other parameters are ignored. Any other method on the path: `405` `method-not-allowed`.

### Usage: requests and Users

Nothing counted requests or Users before this ticket (the program's log has a `request` record for each request, which the platform does not read back; "Logs" keep the newest 5,000 entries of an Application, which is no count). From this ticket on the platform counts them.

- **What is counted.** A request is counted when the Application's code was given it: exactly the requests that have an entry in "Logs" (so a request whose code failed with `500` counts; one refused before the code, `401`, `403` not shared, a disabled Application's answer, `503`, `404`, does not). It is counted for the signed-in User whose request it was. `requests` is the number of such requests; `users` the number of different User ids among them.
- **Over which period.** The last 30 days by UTC calendar day: the day of the reading (UTC) and the 29 before it. `days` is `30`; `from` is the first of those days (`YYYY-MM-DD`). An Application with no counted request in them has `requests` `0` and `users` `0`.
- **Where it is kept.** In the platform database, in the table `application_usage`, one row per Application, day and User:

  | Column | Type | What |
  |---|---|---|
  | `application` | `text` | The Application's name. |
  | `day` | `date` | The UTC day the request was counted on. |
  | `user_id` | `text` | The User's id. |
  | `requests` | `bigint` | How many of their requests were counted that day. |

  `(application, day, user_id)` is unique. Rows older than the period are deleted at least once a day. The tests read and write this table as the Postgres administrator (to count, and to place counts on past days); the rest of how the platform keeps it is its own affair.
- **When it shows.** Counting is never in a request's way: no request waits for it, and a request is answered the same when it cannot be written. With the platform database answering, a counted request is in `usage` within 15 seconds of its response.
- **Bounded.** Counts wait in the program's memory and are written at least every 10 seconds, in one transaction. At most 10,000 different (Application, day, User) wait at once; a request of a pair that does not fit is not counted, and the program's log has `{"event":"usage-dropped","requests":<n>}` at most once every 10 seconds while that lasts. So a count is never more than what happened, and is less only when that record says so. Counts waiting when the process is ended are lost (at most the last 10 seconds').

### Disabling and enabling, on the platform's API

`POST /v1/applications/<name>/disable` and `POST /v1/applications/<name>/enable`, by a Platform administrator, with an empty body or `{}` (any other body, a JSON object with a member included, is `400` `malformed`: "The platform's API: How a request is read"). Each answers `200` with the Application's object as `GET /v1/applications/<name>` answers it to that administrator, and one more member, `"changed": <bool>`.

- **The Application's object gains `"disabled"`** wherever the API answers it (`POST /v1/applications`, `GET /v1/applications/<name>`, the changes of its lists, the two requests here): null when it is not disabled, else `{ "since": "<RFC 3339>", "by": "<user id>" }`, the time the disable was made and the Platform administrator who made it. The same to everyone who may read the object.
- **Disabling** a disabled Application changes nothing: `changed` false, `since` and `by` as they were. **Enabling** one that is not disabled changes nothing: `changed` false. Neither is refused. Two disables sent at once: one has `changed` true, and `by` is its caller's.
- **At once.** Once the `200` of a disable has been received, no request to the Application's address is given to its code ("What a disabled Application answers"), and none in flight goes on ("Requests in flight"). Once the `200` of an enable has been received, every new request is served as before the disable, by the Version that serves now (which a deploy or a go-back made meanwhile may have changed).
- **It is kept.** In the platform database, with the Application: stopping the program and starting it again leaves a disabled Application disabled, with its `since` and `by`. The program holds it in memory, in step with the platform database, like which Version serves ("Who is allowed": "The program decides from what it holds in memory"): a request adds no round trip to the platform database to learn it, and while the platform database cannot be reached a disabled Application stays disabled and an enabled one is served.
- **Recorded.** The program's log gets `{"event":"application-disabled","application","by"}` or `{"event":"application-enabled","application","by"}` when something changed, and nothing when nothing did. The Operation log is not written: it records operations on Resources, and this is none.
- Refusals, after `too-large` and `not-an-administrator` ("Who is refused"): `404` `not-found` for a name that no Application has (or that none could have); `405` `method-not-allowed` for another method; `400` `malformed` as above. A refused request changes nothing.

### What a disabled Application answers

In "Responses the program itself gives", after the `403` of "Contributors and sharing: Opening an Application" and before the `404` of an Application with no serving Version:

| Condition | Status |
|---|---|
| The Application is disabled | 503 |

- So only someone who can open the Application learns that it is disabled; someone who is not signed in, or who cannot open it, is answered as before (`401`, or `403` not shared).
- **None of its code runs**, whatever the path and the method: no `printed`, `uncaught` or `host-call` record carries the request's id. It has no entry in "Logs" and is not counted in `usage`. The `request` record has the Application's name, `version` null and `status` 503.
- The answer has no `retry-after`: unlike every other `503` the program gives, it does not say to try again shortly.
- **A page**, to a `GET` or `HEAD` whose `Accept` has `text/html`: a page of the platform's own, with the headers every such page has ("Contributors and sharing: Opening an Application", `referrer-policy: same-origin` as "The Dashboard" set it) and the theme of "How the pages look". Its `<h1>` says that the Application is disabled. It names the Application, says that a Platform administrator has stopped it, that this is not something the person did or can undo, and to ask the company's IT (its Platform administrators) about it; it says whom the person is signed in as, as the page of an Application not shared with them does, with the same one link to sign out under OIDC and none with the stand-in. It names no administrator and shows neither `since` nor `by`. It has an element with `data-vm-disabled="<the Application's name>"`. Everything it shows of the person is escaped as HTML.
- **Any other request**: `text/plain`, 1 to 200 bytes, the one sentence `The Application <name> has been disabled by a Platform administrator.` and a line end.
- With OIDC the steps of a sign-in come first, as for an Application not shared ("The way through sign-in"): a person without a session is sent to sign in, and `/_vm/session` is answered as ever; the page above comes after.

### Requests in flight

A request is in flight from the moment its Application's code may be given it until its response is sent.

- **Within 1 second of the `200` of a disable, every request in flight to that Application is answered** as a disabled Application answers ("What a disabled Application answers"), whatever its code was doing or had already returned. A response whose body was already being sent is ended early and its connection closed without a clean end, as "What an Application is handed" says. Its code is stopped. Requests waiting to be given to the code are answered the same and are never given to it. This holds whatever the program then knew of the Application: also when a write of its lists or of its serving Version had lost its answer just before ("A write whose answer is lost") and the program was finding it out.
- **Every transaction it left open is rolled back**, as when a request ends ("Transactions: What the host does on its own"), with a `rollback` entry whose `error` is `application-disabled`. A statement still running is cancelled; its Operation log entry is `failed` with `error` `application-disabled`. So nothing such a request had not committed when the `200` was answered is kept.
- **No operation of the Application is allowed after that `200`**: an operation its code still calls (from a request in flight, at any moment after) is refused with the reason `application-disabled`, before every other check but `no-request`, nothing is sent to any database, and it has its Operation log entry like every refusal. `application-disabled` joins "Refusal reasons"; its `fix` says that a Platform administrator has disabled the Application and that nothing in the code is wrong. It is the host's, not the Authorization decision's: the `authz` crate is unchanged. The SDK's `Refusal` type has it: `{ readonly reason: "application-disabled" }`.
- The entry of such a request in "Logs" is made as for any request its code was given: with `status` `503` and what its code printed until it was stopped. A request whose response's head had already been sent (its body was being sent, "What an Application is handed") keeps the entry and the record written then, with the status its head carried. It is counted in `usage` (its code was given it).
- A shipment of the Change history is the platform's own work and goes on ("Shipping"): what was committed before the disable reaches `change_history` as ever.

### What still works on a disabled Application

Disabling stops the Application from serving. It changes nothing else of it, and takes nothing from its Contributors:

- Its own database, its Versions, its two lists, its logs, its Change history and its Operation log entries are kept as they are.
- **Its Contributors still deploy** (`POST /v1/applications/<name>/versions`, `vibe deploy`), **go back** and change its Contributors and whom it is shared with, as before. A Version sent while it is disabled applies its migrations and becomes the serving Version, and is served once the Application is enabled. Reading it (`GET /v1/applications/<name>`, its Versions, its logs) is as before.
- Only a Platform administrator enables it. Deploying, going back and sharing do not.
- The local run (`vibe request`, `vibe dev`) does not ask the installation and is not touched.

### What every surface shows

- **`GET /v1/applications`** (the User's own list): each Application gains `"disabled": <bool>`.
- **`vibe applications`**: in words, a disabled Application's block says that it is disabled by a Platform administrator. With `--json`, the API's object.
- **`vibe show`**: in words, when it is disabled, since when and by whom, and that a Platform administrator enables it again. With `--json`, the API's object (with `disabled`).
- **`vibe deploy`** to a disabled Application: the deploy is made, and its output has `"disabled": { "since", "by" }` (null when it is not disabled) beside `address`, and a warning with reason `application-disabled` whose message says the Version is deployed and will not be served until a Platform administrator enables the Application, and to tell the Builder so. In words, the same; never that the Application is live at its address. Exit code `0`.
- **`vibe go-back`**: its output gains `"disabled"`, always (null when the Application is not disabled, else `{ "since", "by" }`), after `migrations_not_undone`. On a disabled Application it also has `"warnings": [ { "reason": "application-disabled", "message": "..." } ]`, the message as `vibe deploy`'s; when it is not disabled the output has no `warnings` member. In words, the same; exit code `0`.
- **The Dashboard's list** ("The Dashboard: The list"): a disabled Application's element has `data-vm-disabled` (beside `data-vm-serving`, which is unchanged) and no `a[data-vm-open]`; it holds a mark of its own kind whose name, as a screen reader says it, is "Disabled". **One Application's page**: the element has `data-vm-disabled="<since>"`, no `a[data-vm-open]` (the address is still there, as text), and words saying that a Platform administrator disabled it and when. Who disabled it is on the Dashboard's pages for a Platform administrator only ("The Dashboard for Platform administrators"); a Contributor or a User does not learn it there.

### Reading the Operation log

`GET /v1/operation-log`, by a Platform administrator, as "The Operation log" gives it, takes from this ticket on these parameters, each optional and at most once, each percent-decoded (a `+` is read as a space, as a form writes one; a plus is written `%2B`); they are combined: an entry is answered when it matches every one given.

| Parameter | Matches an entry whose | Taken |
|---|---|---|
| `user=<id>` | `user` is exactly this | 1 to 256 bytes, no control characters |
| `application=<name>` | `application` is exactly this | a name an Application could have; it need not have one now |
| `resource=<name>` | `resource` is exactly this (so never an entry of an own database, whose `resource` is null) | a name a Resource could have ("Resources and Grants") |
| `outcome=<outcome>` | `outcome` is this | `allowed`, `refused`, `failed` or `unfinished` |
| `since=<time>` | `time` is at or after this | RFC 3339 with a date, a time and an offset (`Z` or `±hh:mm`; `+` written `%2B`), up to microseconds; the letters `T` and `Z` may be lower case |
| `until=<time>` | `time` is before this | as `since`; when both are given, `since` is before `until` |
| `before=<id>` | `id` is below this | a positive whole number, written plainly |
| `limit=<n>` | (how many) | 1 to 1000, written plainly; 100 without it |

```json
{ "entries": [ <entry>, ... ], "earlier": 17 | null }
```

- **What an entry holds** is unchanged: as "The Operation log" gives it, with what later sections added (`actor`, `own_database`, `transaction`; the entries of pulls and of `history`): `id`, `time`, `request`, `user`, `application`, `version`, `resource`, `actor`, `own_database`, `operation`, `statement` (without values), `outcome`, `reason`, `error`, `rows`, `duration_ms`, `transaction`. `time` is when the entry was written, as RFC 3339 in UTC with microseconds: given back as `since`, it matches that entry.
- **Order and paging.** Entries are in the order of `id`. The answer holds the newest `limit` entries that match (with `before`: the newest `limit` of those whose `id` is below it), **oldest first**, as before. `earlier` is the `id` of the first entry answered when a matching entry is older than it, else null (also when no entry is answered). So reading again with `before=<earlier>` until `earlier` is null gives every matching entry once, newest pages first. `limit` alone, with no other parameter, answers exactly what it answered before this ticket, with `earlier` beside it.
- **An entry answered `unfinished` is completed in place** later (its `outcome`, `rows`, `duration_ms`); reading it again shows it completed. With `outcome=unfinished` it matches only while it runs, or for ever when the program died meanwhile ("The Operation log").
- **Entries of every Application**, also one deleted, disabled or never served; entries with a null `application` (a pull of a structure) match no `application` filter.
- **No range is required**, and none is bounded: a reading is bounded by its page and by its time (below). An answer stops before its body would pass 4 MiB (a statement may be long); it then holds fewer than `limit` entries, always at least one when one matches, and `earlier` goes on from there.
- Malformed, `400` `malformed`, with a message that names the parameter: a value not taken as the table says, an empty value, a parameter given twice, `since` not before `until`. Other parameters are ignored. Any other method: `405`.
- **A reading takes at most 10 seconds** in the platform database. Past that it is ended and answered `503` `unavailable`, whose message says the reading took too long and to narrow it (with `since` and `until`, or another filter).
- What `GET /v1/operation-log` never answers is as before: no value of a statement, a parameter or a row; no row of the Change history ("The Change history in the platform database").

### The tool

```
vibe admin applications [--after <name>] [--limit <n>] [--json]
vibe admin disable <application> [--json]
vibe admin enable <application> [--json]
vibe admin operation-log [--user <id>] [--application <name>] [--resource <name>] [--outcome <outcome>]
                         [--since <time>] [--until <time>] [--before <id>] [--limit <n>] [--json]
```

All four need a sign-in (`4`), are made at the installation the tool is signed in to, and keep "The tool: Every command" (exit codes, `--json`, escaping of what the installation answered, a closed standard output). `vibe admin --help` names them beside `connect-oidc`. The API's refusals keep their reasons: `not-an-administrator` and `not-found` end with `3`, `malformed` with `3`, a `5xx` with `1`.

**What the tool checks before it asks** (each is exit code `2`, the usual usage text on standard error, nothing asked): an `<application>`, `--application` or `--after` that no Application could be named; a `--resource` that no Resource could be named; a `--user` that is empty, longer than 256 bytes or has a control character; an `--outcome` other than the four; a `--since` or `--until` that is not RFC 3339 with an offset (as the API takes them: `T` and `Z` in either case), or a `--since` not before `--until`; a `--before` that is not a positive whole number; a `--limit` outside 1 to 100 (`applications`) or 1 to 1000 (`operation-log`); an option given twice.

**`vibe admin applications`** prints one page of `GET /v1/admin/applications`, exit code `0`. With `--json`, the API's answer as it is. In words, one block per Application: its name and address; `disabled since <time> by <user id>` when it is; the serving Version, or that none serves; its Declared access, each Resource with its level (and how many more when `declared_more` is not 0), or that it declares none; its Contributors, a person by name and email when known and by id, a Group as a Group; whom it is shared with as the counts say (everyone, or how many Groups and people, or nobody); and `<requests> requests by <users> Users in the last 30 days`. When `next` is not null, a last line says that more Applications follow and gives the whole command with `--after <next>`. With none: `{ "applications": [], "next": null }`, and in words that the installation has no Application yet; with `--after <name>` and none after it, that no Application comes after `<name>` (also when the installation has none at all).

**`vibe admin disable`** prints, exit code `0`:

```json
{ "application": "incident-board", "address": "incident-board.<domain>",
  "disabled": { "since": "<RFC 3339>", "by": "<user id>" }, "changed": true }
```

In words: that the Application is disabled and its address answers every request that it is disabled, including those that were in flight; or, with `changed` false, that it was disabled already, since when and by whom. Both say that `vibe admin enable <application>` serves it again. It asks for no confirmation: disabling destroys nothing and is undone by enabling (ADR 0009: IT stops a problem without waiting for anyone).

**`vibe admin enable`** prints, exit code `0`:

```json
{ "application": "incident-board", "address": "incident-board.<domain>",
  "disabled": null, "changed": true, "serving_version": 3 | null }
```

In words: that the Application serves again at its address as Version n, or that it is enabled and has no Version serving; with `changed` false, that it was not disabled.

**`vibe admin operation-log`** prints one page of `GET /v1/operation-log` with the filters given, exit code `0`. With `--json`, the API's answer as it is: `{ "entries": [ ... ], "earlier": <id> | null }`. In words, one line per entry, oldest first: its `id`, its time (RFC 3339, UTC), the outcome, the User (or `-`), the Application and Version (or `-`), the Resource or `own database`, the operation, then `reason` or `error` when there is one, `rows` and `duration_ms` when there are; the statement on the next line, indented. Everything of an entry is escaped as any text of the installation's is. When `earlier` is not null, a last line says that older entries match and gives the whole command with `--before <earlier>`. With no entry: `no entries match` (and, when filters were given, which).

### Who is refused

Everyone who is not a Platform administrator, signed in however (session, tool credential, stand-in):

| Request | Answer |
|---|---|
| `GET /v1/admin/applications` | `403` `not-an-administrator` |
| `POST /v1/applications/<name>/disable`, `POST /v1/applications/<name>/enable` | `403` `not-an-administrator` |
| `GET /v1/operation-log` | `403` `not-an-administrator`, as before |
| `vibe admin applications`, `disable`, `enable`, `operation-log` | exit code `3`, reason `not-an-administrator`, the API's message |

- **Nothing of the contents is in a refusal**, and nothing in it depends on them: the answer is the same, byte for byte, whatever the parameters and the body (well formed or not, a name an Application has, one it has not, one no Application could have), and whatever exists. `not-an-administrator` comes before `not-found`, `method-not-allowed` and `malformed` ("The platform's API": only `too-large` comes before it). The paths `/v1/applications/<name>/disable` and `/enable` are administrators' paths whatever `<name>` is. Nothing is changed by a refused request, and the program's log has no `application-disabled` or `application-enabled` record for it.
- The tool prints nothing of the installation's but the error (with `--json`, the one `{ "error": ... }` object); without `--json`, nothing on standard output.
- Someone not signed in: `401`, the same plain body as everywhere ("Responses the program itself gives"); the tool: exit code `4`.
- A Contributor of the Application is refused as anyone else: `403` `not-an-administrator`.
- A Platform administrator taken out of the administrators' Group at the identity provider is refused from their session's or credential's next renewal on; one put into it may from then on ("Who is a Platform administrator").

### Bounds and costs

- **Every wait has an end.** Each request here reads or writes the platform database within 10 seconds (these requests' own bound, whatever longer bound another request of the API has), else `503` `unavailable` (a disable or an enable answered so may or may not have been made: "A write whose answer is lost", below). Requests in flight are answered within 1 second of a disable's `200`. The tool waits as every command does ("Every command": 5 seconds to connect, 30 for the answer).
- **Pages.** At most 100 Applications to a page, each with at most 100 Contributors and 200 declared Resources listed; at most 1,000 Operation log entries to a page and never more than 4 MiB.
- **Readings at once.** At most 2 readings of `GET /v1/admin/applications` and `GET /v1/operation-log` together, the Dashboard's pages that show them included ("The Dashboard for Platform administrators"), run at once in the program; a third is answered at once `503` `unavailable`, its message saying that readings for Platform administrators are running and to try again shortly. So these readings never hold more than two of the program's connections to the platform database, and requests to Applications and their operations are served meanwhile.
- **Indexes.** The Operation log has an index for each filter that can narrow it: by User, by Application and by Resource (each with `id`, so that the newest come first), and by `time`. `outcome` is not indexed (it changes when an entry is completed, and four values do not narrow); a filter of `outcome` alone is bounded by the 10 seconds. What these indexes cost each entry's write is measured once, with and without them, and written down in the ticket; so is the time of a reading by each filter over an Operation log of 1,000,000 entries. These are not tests of the gate.
- **Usage**: at most 10,000 pairs waiting, one write every 10 seconds, rows for 30 days (above).
- **Disabled state** is a field the program already holds per Application in memory: checking it costs a request no round trip.

### A write whose answer is lost

"A write whose answer is lost: The rule" gains one row: **whether an Application is disabled** (a disable or an enable answered `503` `unavailable`). Meanwhile every request to that Application's address is `503` with `retry-after`, as for lists not known, and none of its code runs; once it is settled, requests are answered as the database says (disabled, or served). Nobody is served, and nobody is told the Application is disabled, on a guess.

### The instruction file

From this ticket on the template's `AGENTS.md` names `application-disabled` beside the other reasons, and says: when a deploy, a go-back or a request answers that the Application is disabled, a Platform administrator has stopped it; nothing in the project is wrong because of that, there is nothing to fix in the code and nothing to code around; tell the Builder, who asks their IT. It names no `vibe admin` command: those are for Platform administrators.

### What this does not close

- A record of every disable and enable beyond the program's log: the Application holds only the disable in force (`since`, `by`); who enabled it and earlier disables are in the program's log alone.
- A reason or a message the Platform administrator writes when disabling, shown to Users or Contributors.
- Disabling or enabling, the list of every Application and the Operation log in the browser: the section "The Dashboard for Platform administrators", below.
- Filtering the list of Applications (by a Resource they declare, by being disabled, by usage): the list is read whole, a page at a time, and `declared_access` is in it, so "which Applications declare the HR database" is answered from it.
- Following the Operation log as it is written (as `vibe logs --follow` follows logs): an entry's `id` is taken when it is written, and entries are written by many operations at once, so one with a lower `id` can become readable after one with a higher; paging by `before` does not miss such an entry once it is written, following by `after` would. A reading of the newest page may lack an entry being written at that moment; the next reading has it.
- Filtering the local Operation log (`vibe local operation-log`): unchanged.
- Usage by the minute or the hour, over another period than 30 days, or kept longer; an installation cannot set the period.
- A retention period of the Operation log: kept until one is set, as the spec says.
- A Platform administrator taking over an Application whose Contributors have all left ("Contributors and sharing: What this does not close").
- Deleting an Application, and what its Operation log entries and usage become then: the ticket "Delete an Application, and restore it within the retention period".

## The Dashboard for Platform administrators (ticket: The Dashboard for Platform administrators)

What "What Platform administrators see and stop" gives a Platform administrator through the API and the tool, in the browser, on the Dashboard's address: every Application with its usage, disabling and enabling one, the Operation log with its filters, the installation, and the Resources with their Grants as they can be read today. These are pages of the Dashboard's own ("The Dashboard"), with links and forms and **no script**, in the one theme ("How the pages look"). The forms that give, change and revoke a Grant come with the ticket "Resources and Grants in full".

**Each page shows what the API answers, and each form changes what the API changes**: the same Applications, entries, Resources and Grants as the request named for each below, from the same reading, with the same refusals and bounds. A page adds no fact of its own and leaves none out but what is said below.

This section builds on "The Dashboard" (its address, its sign-in, its headers, escaping, `HEAD`, the `503` while the platform database cannot be reached, the width of 320 CSS pixels, `data-vm-user`), "Sign-in and sessions: Whose request it is", "How the pages look" (with "Said once, and without words where that can be done"), "The tool signs in through the browser: Who is a Platform administrator", "Resources and Grants", "Listing Resources" and "What Platform administrators see and stop".

### Who may

- A Platform administrator, as "What Platform administrators see and stop: Who may" says: a User whose Groups, as last read, hold the administrators' Group (with the stand-in, the Group `--administrators-group` names). It is decided at each request, from the session's Groups as last read; nothing is remembered between two requests.
- Everyone else is refused as "Who is refused" (below) says, signed in however.

### The way in

- **On every page of the Dashboard** (the list, an Application's page, the pages below, the pages of refusal and of error, a `404` and a `405`), **a Platform administrator's header holds one link `a[data-vm-admin]`** to `/admin/applications`. Its name, as a screen reader says it, is "Administration"; what is seen is a mark of its own kind (a shield) with that word beside it from 40rem up, the mark alone below that.
- **Nobody else's header holds it**: for someone who is not a Platform administrator no page of the Dashboard has an element with `data-vm-admin` or `data-vm-admin-sections`, no link whose `href` begins with `/admin`, and not the word "Administration".
- It follows the person as "Who may" says: a person put into the administrators' Group has the link from their session's next renewal on; one taken out of it no longer has it from then on.
- **The administrator's pages** are under one prefix, `/admin`. Each of them (not the Application's page, not the confirmation of a disable) has, under the header, one `nav[data-vm-admin-sections]` with four links `a[data-vm-section="applications" | "operation-log" | "resources" | "installation"]`; the one of the page itself has `aria-current="page"`. Each link has its mark and its name ("Applications", "Operation log", "Resources", "Installation"), which is its name as a screen reader says it; below 40rem only the page's own link shows its word and the others their mark alone, so that at 320 CSS pixels the four are on one row (the `nav` is at most 64 CSS pixels high).

### What it answers

Added to "The Dashboard: What it answers":

| Request | Answer |
|---|---|
| `GET /admin` | `303` to `/admin/applications` |
| `GET /admin/applications` | `200`, every Application (below) |
| `GET /admin/applications/<name>/disable` | `200`, the page that confirms a disable (below) |
| `POST /admin/applications/<name>/disable` | the disable (below) |
| `POST /admin/applications/<name>/enable` | the enable (below) |
| `GET /admin/operation-log` | `200`, the Operation log (below) |
| `GET /admin/resources` | `200`, the Resources and their Grants (below) |
| `GET /admin/installation` | `200`, the installation (below) |
| One of these paths with another method | `405`, a page, with `allow`: `GET, HEAD` for the `GET` paths, `GET, HEAD, POST` for `/disable`, `POST` for `/enable` |
| Any other path under `/admin` | `404`, a page |

- `HEAD` is answered as `GET`, without a body. Every answer is a page of the platform's own with the headers, the policy (`form-action 'self'` included) and the escaping "The Dashboard: What it answers" gives every page of the Dashboard; `<title>` is the page's own name, then ` — Dashboard`.
- **Order.** Sign-in first ("The Dashboard: Signing in to it": a person with no session is sent to sign in, and comes back to the address asked for through `next`); then the origin rule ("Whose request it is"); then, for every path that is `/admin` or begins with `/admin/`, whether the person is a Platform administrator ("Who is refused"), before `404`, `405`, `400` and everything else. So nobody but a Platform administrator learns which paths, names or parameters these pages have.
- `?changed=` on an Application's page also takes `disabled`, `enabled` and `nothing` (below); any other value is ignored, as before.
- Statements on the platform database: each page is one reading of the request it names below (as many statements as that request makes), beside the session's and the person's name. These readings count against "Bounds and costs: Readings at once" of the section before: at most 2 readings of every Application and of the Operation log run at once, the API's and the Dashboard's together; a third is answered at once (below). A Platform administrator's view of one Application's page and the page that confirms a disable are each such a reading (the Application's usage), so each is `503` at once, with `retry-after`, while two others run. The Resources and the installation pages, which show what the program holds in memory, make one statement that reads no table, so that they too are the `503` of "The Dashboard: What it answers" while the platform database cannot be reached.

### Every Application (`GET /admin/applications`)

- **Exactly what `GET /v1/admin/applications` answers**, one page of it: every Application of the installation, the ones never shared, with no Version or disabled included, each once, by name in byte order, 100 to a page. `?after=<name>` is the API's `after`; without it, the first page.
- **Paging.** When the API's `next` is not null the page has a link `a[data-vm-next]` to `/admin/applications?after=<next>`; when `after` was given, a link `a[data-vm-first]` to `/admin/applications`. There is no link to the page before (the API pages forward only).
- An `after` the API would refuse (not a name an Application could have, empty, given twice): `400`, a page with an element `data-vm-error="malformed"` saying that the address does not name a place in the list, and the link `a[data-vm-first]`. Other parameters are ignored.
- With no Application: words saying that the installation has no Application yet and that a Builder makes one with the `vibe` tool.
- **Each Application is one element** with `data-vm-application="<name>"`, `data-vm-serving="<the serving Version's number>"` or `"none"`, `data-vm-requests="<usage.requests>"` and `data-vm-users="<usage.users>"`, and, when it is disabled, `data-vm-disabled="<disabled.since>"`. It has no `data-vm-relation` and no `data-vm-attention`: they say what the reader can open, which is not what this list is about.
- **What is seen first**, in this order of weight: its name, which is the link `a[data-vm-details]` to `/applications/<name>`; beside the name at most one mark of its state: "Disabled" (a mark of its own kind, `--danger`) when it is disabled, else "Not deployed" (the dashed circle) when no Version serves, else none; its requests and Users in the last 30 days, as two numbers in tabular figures (the words "in the last 30 days" and the day `usage.from` are said once, over the list, not in each element); and its description (`data-vm-description`) when it has one.
- **What is one step away**, in one `<details>` of the element whose `<summary>` names the Application for a reader who hears it:
  - the serving Version's number and, when it is not the same, the latest one's;
  - **its Declared access**: each Resource an element `data-vm-declared-resource="<name>"` with `data-vm-declared="<level>"`, its name and level; when `declared_more` is not 0, an element `data-vm-declared-more="<n>"` saying how many more it declares; words saying that it declares none, or that no Version serves;
  - **its Contributors**: each an element `data-vm-contributor="user" | "group"` with `data-vm-id`, a person by name and email when known and by id, a Group as a Group (as on an Application's page);
  - **whom it is shared with, counted**: an element `data-vm-shared-count` with `data-vm-everyone="true" | "false"`, `data-vm-groups="<n>"`, `data-vm-people="<n>"`, saying "everyone", or how many Groups and people, or that only its Contributors open it;
  - when it is disabled, since when (the time, in UTC) and by whom (the user id), in an element `data-vm-disabled-by="<user id>"`;
  - who made it and when.
- No address as text, and no `a[data-vm-open]`: opening an Application is for those it is shared with, from their own list.

### One Application, as a Platform administrator sees it (`GET /applications/<name>`)

A Platform administrator's view of one Application is **the Application's own page** ("The Dashboard: One Application"), with more on it; there is no second page of an Application under `/admin`. Everything that page shows anyone, it shows them as before (with `data-vm-relation="none"` when it is not shared with them).

To a Platform administrator, and to nobody else, the page has besides:

- **Its usage**: an element `data-vm-usage` with `data-vm-requests` and `data-vm-users`, the numbers of `usage` of that Application as `GET /v1/admin/applications` answers them, saying "in the last 30 days".
- **When it is disabled**: beside the words of "What every surface shows" (that a Platform administrator disabled it, and when), **by whom**: the element with `data-vm-disabled="<since>"` also has `data-vm-disabled-by="<user id>"` and that id in its text.
- **When it is not disabled**: a link `a[data-vm-disable]` to `/admin/applications/<name>/disable`, a destructive button in looks (quiet, `--danger` text), whose name, as a screen reader says it, is "Disable <name>". It is a link and not a form: it leads to the page that confirms it.
- **When it is disabled**: one `form[data-vm-form="enable"]`, `method="post"`, `action="/admin/applications/<name>/enable"`, with one button whose text is "Enable <name>" and no other field.
- A link `a[data-vm-operation-log]` to `/admin/operation-log?application=<name>`: its Operation log, one step away.
- With `?changed=disabled`, `?changed=enabled` or `?changed=nothing`, an element `data-vm-notice` of that value saying so (`nothing`: it was disabled already, or not disabled; the rest of the page says which).

A Contributor who is not a Platform administrator sees none of these, and a Platform administrator's own list (`GET /`) is unchanged: theirs, as anyone's.

### Disabling (`GET` and `POST /admin/applications/<name>/disable`)

- **`GET`: a page of its own that names the Application and asks.** Its `<h1>` names it ("Disable <name>?"). Under it, in a few words: that its address will answer every request that it is disabled, those in flight included, from the moment it is confirmed; that nothing of it is deleted, and its Contributors can still deploy; that "Enable <name>" on its page serves it again. Its usage (requests and Users in the last 30 days) is on the page, so that whoever disables knows how many people it stops. One `form[data-vm-form="disable"]`, `method="post"`, `action="/admin/applications/<name>/disable"`, with one button whose text is "Disable <name>" (the page's one primary action, a `--danger` fill) and no other field; and a quiet link `a[data-vm-back]` to `/applications/<name>`, "Keep it serving". The element that holds it has `data-vm-confirm="<name>"`.
- The same page of an Application that is disabled already says so, since when and by whom, and has no form: its link `a[data-vm-back]` leads to the Application's page, where it is enabled.
- A name no Application has, or that none could have: `404`, a page with `data-vm-error="not-found"` naming it, and a link `a[data-vm-back]` to `/admin/applications`.
- **`POST`: the change `POST /v1/applications/<name>/disable` makes**, by that Platform administrator: the same `disabled` (`since`, and `by` their user id), the same "At once" (no request is given to its code once the answer is sent, those in flight are answered within 1 second), the same program's log record `application-disabled` when something changed and none when nothing did. The Operation log is not written.
- The body is `application/x-www-form-urlencoded`, at most 4 KiB, and nothing in it is looked at (the form has no field). A body over 4 KiB: `400`, `data-vm-error="malformed"`, nothing changed. A body that has not come whole within 10 seconds: `408`, `data-vm-error="timed-out"`, nothing changed.
- **Made**: `303` to `/applications/<name>?changed=disabled`, or `?changed=nothing` when it was disabled already (`changed` false: `since` and `by` as they were).

### Enabling (`POST /admin/applications/<name>/enable`)

- **One button**, on the Application's page: no page confirms it (enabling stops nothing; ADR 0009).
- **The change `POST /v1/applications/<name>/enable` makes**, by that Platform administrator, with the same "At once" (every new request served as before the disable, by the Version that serves now) and the same `application-enabled` record when something changed.
- The body as for a disable. **Made**: `303` to `/applications/<name>?changed=enabled`, or `?changed=nothing` when it was not disabled.

### When a disable or an enable is refused

A page with the status the API gives, an element `data-vm-error="<the API's reason>"` whose words are for a person at a browser (what was refused and what to do; no path of the API, no JSON), and a link `a[data-vm-back]`; nothing is changed:

- `404` `not-found`: no Application of that name (named), link to `/admin/applications`.
- `400` `malformed`, `408` `timed-out`: as above, link to `/applications/<name>`.
- `403` `not-an-administrator`: "Who is refused" (below).
- **`503` `unavailable`** (the platform database did not answer within 10 seconds, or could not be reached), with `retry-after`: the words say that **it cannot be told whether it was made**, and to look at the Application's page, which says what the platform database holds once that is settled ("A write whose answer is lost": meanwhile the Application's address answers `503` with `retry-after` and runs none of its code). Link to `/applications/<name>`.

### The Operation log (`GET /admin/operation-log`)

- **The entries `GET /v1/operation-log` answers to the same filters with `limit=100`**, newest first on the page (the API's page reversed: the newest entry at the top), and nothing else of the Operation log.
- **The filters are one `form[data-vm-form="operation-log"]` with `method="get"`** and `action="/admin/operation-log"`: a filtered view is an address, kept, bookmarked and sent like any other. Its fields, each with a visible label above it, each optional:

  | Field (`name`) | Control | Means the API's |
  |---|---|---|
  | `user` | text input, "User id" | `user` |
  | `application` | text input, "Application" | `application` |
  | `resource` | text input, "Resource" | `resource` |
  | `outcome` | `select`: "Any" (value empty), "Allowed", "Refused", "Failed", "Unfinished" (values `allowed`, `refused`, `failed`, `unfinished`) | `outcome` |
  | `since` | `input type="datetime-local"`, `step="1"`, "From (UTC)" | `since` |
  | `until` | `input type="datetime-local"`, `step="1"`, "Before (UTC)" | `until` |

  One submit button, "Show entries", and a quiet link `a[data-vm-clear]` to `/admin/operation-log` when a filter is given.
- **An empty field is a filter not given** (a form sent with `method="get"` sends every field, the empty ones included; the API refuses an empty value, the page does not send one). White space around a value is dropped. Each field holds, when the page is shown, the filter it was given (a time to the second, in UTC, its fraction of a second cut: the entries shown are those of the time as it was given, and sending the form again asks for the time the field holds). The address a browser makes by sending the form holds every field, the empty ones too, and is answered the same as the address without them; the links the page itself writes (`a[data-vm-older]`, `a[data-vm-newest]`, `a[data-vm-filter]`) leave the empty ones out.
- **A time is entered in UTC.** A page with no script cannot know the reader's time zone, and the times of the entries are shown in UTC: what is read in a row can be typed into a field as it is. `since` and `until` are taken as a browser's `datetime-local` sends them, `YYYY-MM-DDTHH:MM`, `YYYY-MM-DDTHH:MM:SS` or with a fraction of a second of up to six digits, and read as that time in UTC; and, for an address written by hand or by a Coding agent, as RFC 3339 with an offset (`Z` or `±hh:mm`), as the API takes them. The words of the two labels say "UTC".
- **`before=<id>`** is taken from the address as the API takes it; it has no field: it is what the link to older entries carries. Other parameters (`limit` included) are ignored.
- **Paging.** When the API's `earlier` is not null, a link `a[data-vm-older]` at the foot of the entries to the same address with `before=<earlier>` (the filters kept, the empty ones left out). When `before` was given, a link `a[data-vm-newest]` to the same filters without it. So following `a[data-vm-older]` until there is none shows every matching entry once, as the API's paging does.
- **Each entry is one element** with `data-vm-entry="<id>"`, `data-vm-outcome="<outcome>"` and `data-vm-time="<time, as the API gives it>"`. **What is seen first**, in this order: the outcome as a mark of its own kind and colour, whose name, as a screen reader says it, is the outcome's word (allowed: a check; refused: a cross; failed: a triangle; unfinished: three dots); the time, in UTC, to the second (the column's head says "UTC", once); the User (or a dash); the Application and Version (or a dash); the Resource, or the words "own database"; the operation; and for an entry `refused` or `failed`, its `reason` or `error`, in an element `data-vm-reason` or `data-vm-error-code`. **One step away**, in a `<details>` of the entry: the statement (without values, as the API gives it; monospace, broken where the line ends), `rows`, `duration_ms`, the `request`, the `transaction`, the `actor`, and the entry's `id`.
- **The User, the Application and the Resource of an entry are links** `a[data-vm-filter="user" | "application" | "resource"]` to the same address with that filter set to the entry's value (the other filters kept, `before` dropped): narrowing is one click.
- **Nothing matches**: an element `data-vm-empty` in words: with filters, that no entry matches them, naming each filter given and its value (escaped); with none, that the Operation log has no entry yet and that each operation of an Application on a Resource or on its own database writes one.
- **A malformed filter** (what the API would refuse as `malformed`: a value not taken as its table says, a name no Application or Resource could have, an `outcome` other than the four, a time that cannot be read, `since` not before `until`, a field given twice, a `before` that is not a positive whole number): `400`, the page with the form and **no entry**; beside the field, an element `data-vm-field-error="<field>"` whose words say what was wrong and what is taken (for `since` not before `until`: beside `until`; for `before`: over the entries' place, with the link `a[data-vm-newest]`). **What was typed is kept**: each text field holds the value it was given (escaped), the `select` the choice made; a time the browser's field cannot hold is quoted in the error's words. **A filter given twice** is named by the `data-vm-field-error` of its own field, which holds nothing, and every other filter keeps what it was given (a filter given twice loses only itself). **A broken escape** in any parameter of the address, one the page does not name included, is told as a `before` that is no place in the log is, and nothing that was typed is kept.
- **The bounds, as the page shows them.**
  - **10 seconds**: a reading that takes longer is ended and answered `503`, `data-vm-error="unavailable"`, with the form and the filters kept, **no** `retry-after`, and words saying that the reading took too long and to narrow it with a time range or another filter.
  - **Readings at once**: a third reading while two run is answered at once `503`, `data-vm-error="unavailable"`, with `retry-after`, the form and the filters kept, and words saying that other readings for Platform administrators are running and to try again shortly. The same for every page of every Application.
  - **4 MiB**: the entries are those of the API's answer, which stops before its body would pass 4 MiB; a page then holds fewer than 100 entries, always at least one when one matches, and `a[data-vm-older]` goes on from the oldest shown. Nothing on the page says so: nothing is missing.
  - While the platform database cannot be reached: the `503` of "The Dashboard: What it answers", with `retry-after`.
- Every value of an entry is escaped as HTML ("The Dashboard: What it answers"): a statement, a user id, a reason. The page holds nothing the API's entry does not: no value of a statement, a parameter or a row, no row of the Change history.

### The installation (`GET /admin/installation`)

- **What `GET /v1/installation` answers**: the installation's domain, in an element `data-vm-domain`; how people sign in, in an element `data-vm-sign-in="oidc" | "stand-in"` (`none` cannot be seen here: nobody is signed in then); and, with `oidc`, the sign-in address, as text.
- **With `oidc`, the connection, as `GET /v1/oidc` answers it**: first, **the issuer**, in an element `data-vm-issuer`, and the administrators' Group, in an element `data-vm-administrators-group`; one step away, in a `<details>`: the client id, the Groups claim, the scopes, when it was connected and by whom (a user id, or the words "the setup credential" for `setup-credential`). Words say that the connection is changed with the tool, `vibe admin connect-oidc`.
- **With the stand-in**: words saying that sign-in is the stand-in, for tests and the local run, and that OIDC is not connected. No element `data-vm-issuer`.
- **Never a secret**: the page, its source and its headers hold no byte of the OIDC client secret, of the setup credential, of `VIBE_SECRET_KEY`, of a session's cookie or refresh token, or of a tool credential. A test reads the whole answer, headers and body, for each of them.
- What the API does not answer is not shown: the program's version, whether the identity provider answers now, how many people have signed in.

### Resources and Grants, read only (`GET /admin/resources`)

- **Every Resource `GET /v1/resources` answers**, by name, each with **its Grants as `GET /v1/resources/<name>/grants` answers them**, by Group. All on one page: `GET /v1/resources` has no paging.
- **Each Resource is one element** `data-vm-resource="<name>"` with `data-vm-kind="postgres"`. **What is seen first**: its name (monospace, 600), its description, and **its Grants**: each an element `data-vm-grant="<Group>"` with `data-vm-access="structure" | "read" | "write"`, the Group with the mark of a Group and its level beside it; a Resource with no Grant says that no Group holds one, so nobody's request reaches it. **One step away**, in a `<details>` of the element: its owner (`data-vm-owner`), whom to ask (`data-vm-contact`), its kind in words, who registered it and when, and a link `a[data-vm-operation-log]` to `/admin/operation-log?resource=<name>`.
- `your_access` (what the reading Platform administrator holds through their own Groups) is not shown: it is about them as a User, not about the Resource.
- **Never a credential, in the page or its source**: no password, no host, port, database or role of a Resource's connection (none is in any answer of the API: "Resources and Grants"). A test registers a Resource whose passwords, host, database and roles are recognisable strings and finds none of them in the answer, headers and body.
- **No form**: nothing on this page gives, changes or revokes a Grant, or registers a Resource. Words, once, over the list, say that Grants are given and Resources registered on the platform's API for now (the ticket "Resources and Grants in full" brings them to the tool and to this page).
- **What cannot be shown, because the API does not answer it, and is not invented**: when a Grant was given and by whom; whether a Resource's database can be reached or its logins work (registering does not connect); which Applications declare a Resource (that is on the list of every Application, Resource by Resource, in each one's Declared access).
- With no Resource registered: words saying that none is registered yet and that a Platform administrator registers one on the platform's API.
- **While the Grants on a Resource cannot be told** ("A write whose answer is lost": the API answers `GET /v1/resources` and `GET /v1/resources/<name>/grants` `503` `unavailable` then): `503`, `data-vm-error="unavailable"`, with `retry-after`, and words saying that the platform is finding out the Grants on that Resource (named) and to try again shortly. No Grant is shown on a guess.
- Every text of a Resource (description, owner, contact, a Group) is escaped as HTML.

### Who is refused

**Everyone who is not a Platform administrator**, signed in however (an OIDC session, the stand-in):

| Request | Answer |
|---|---|
| `GET` or `HEAD` of any path that is `/admin` or begins with `/admin/` | `403`, the refusal page |
| `POST` (or any other method) to any such path | `403`, the refusal page; nothing changed |

- **The refusal page** is a page of the platform's own with an element `data-vm-error="not-an-administrator"`, an `<h1>` and a sentence saying that these pages are for the installation's Platform administrators, who are the members of a Group of the company's directory, and to ask the company's IT if the person should be one. It names no Platform administrator and no Group, and has a link `a[data-vm-back]` to `/`. Its header is the person's, as on every page, without `a[data-vm-admin]`.
- **Nothing of the contents is in it, and nothing in it depends on them**: for the same person the body is the same, byte for byte, whatever the path under `/admin`, the parameters and the body (well formed or not; a name an Application has, one it has not, one no Application could have), and whatever exists. It comes before `404`, `405`, `400`, `408` and `413`. A body sent with a refused `POST` is not read past what the program reads of any body.
- **Nothing is changed by a refused request**: the Application stays as it was, and the program's log has no `application-disabled` or `application-enabled` record for it.
- **A Contributor of the Application is refused as anyone else**, on its disable and enable.
- **Someone not signed in**: as on every path of the Dashboard ("Signing in to it"): with OIDC, a `GET` or `HEAD` whose `Accept` has `text/html` is `302` to sign in (and, once signed in, they come back to the address asked for and are answered as above), anything else `401`, `text/plain`; with the stand-in and no stand-in headers, `401`. Nothing is changed.
- **A form sent from another origin** (a page of an Application, or of any other site, posting to `/admin/applications/<name>/disable` or `/enable`, or a `GET` of an administrator's page that is not a navigation of the whole page): `403`, `text/plain`, as "Sign-in and sessions: Whose request it is" says with the Dashboard's address in place of the Application's, **also when the person is a Platform administrator**; nothing is changed. An `<iframe>` of these pages is refused the same and is not shown (`frame-ancestors 'none'`).
- **A Platform administrator taken out of the administrators' Group** at the identity provider is refused from their session's next renewal on: every page under `/admin` is the refusal page, the header has no `a[data-vm-admin]`, the Application's page shows them none of what is a Platform administrator's (and refuses it as anyone's when it is not shared with them), and a confirmation page loaded before and submitted after is refused and changes nothing. One put into the Group may from then on.

### How the pages look, and the browser's walks

- **Every page of this section is one of "the pages" of "How the pages look"** and keeps all of it: one `<style>`, `color-scheme`, `lang="en"`, one `<h1>`, contrast in light and in dark, sizes, targets, a visible focus, no motion under `prefers-reduced-motion`, no page wider than 320 CSS pixels, a name for every `<svg>`, and what is held back is in a `<details>` or on a page a link leads to. Long names, user ids, Groups, statements and issuers are broken where the line ends.
- **Said once.** On these pages the signed-in person's id is said once as the person signed in, in the header (`data-vm-user`); where the same id is a fact of something else (who registered a Resource, who disabled an Application, who connected OIDC, a Contributor, an entry's User) it is there as that fact, as anyone else's id would be. The entries, Contributors and Grants carry no `data-vm-user` (an entry's User is in its text and in `a[data-vm-filter="user"]`). "In the last 30 days" is said once on the list of every Application. The administrator's link is in the header only, and the four sections in `nav[data-vm-admin-sections]` only.
- **`browser_look`** walks, besides its pages, in light and in dark: the list of every Application with a disabled one and one that is not deployed on it, one Application's page as a Platform administrator sees it with its enable form, the page that confirms a disable, the Operation log with entries of each outcome and with a `<details>` opened, the Operation log with a malformed filter (its error beside its field), the installation with OIDC connected, the Resources with Grants, and the refusal page of someone who is not a Platform administrator. Each joins the 320-pixel walk.
- **A browser walk of this ticket** (`blackbox/tests/browser_admin.rs`, over HTTPS with OIDC connected to the harness's identity provider, as "A real browser in the gate: What it walks" says), **as a Platform administrator**:
  1. Signs in at the Dashboard, finds `a[data-vm-admin]` in the header, follows it to every Application, and finds there an Application never shared with them, with its usage and, behind its `<details>`, its Contributors and Declared access; follows `a[data-vm-next]` over a second page.
  2. Opens an Application's page from the list, follows `a[data-vm-disable]`, is shown the page that names it, and confirms by its button; is on the Application's page with `data-vm-notice="disabled"`, which says when and by whom; a User's own browser, at the Application's address, is shown the page of a disabled Application; the list of every Application marks it "Disabled".
  3. Enables it by the button of its page; is on the page with `data-vm-notice="enabled"`; the User's browser is served by the Application again.
  4. Opens the Operation log, filters by Application and by outcome with the form; the address in the browser holds the filters, opened again it shows the same entries; a time typed into "From (UTC)" narrows it; follows `a[data-vm-older]`; follows an entry's `a[data-vm-filter="user"]`; a filter that matches nothing says so in words.
  5. Opens the installation, which names the issuer of the harness's identity provider and holds no byte of the client secret.
  6. Opens the Resources, which show a Resource registered by the test with its Grants, and none of its connection.
- **As someone who is not a Platform administrator** (a Contributor of the Application, signed in by OIDC): their header has no `a[data-vm-admin]`; each address of the pages above typed into the browser is refused in words with nothing of its contents; the disable form, sent as a browser sends a form of the Dashboard's (`Origin` and `Sec-Fetch-...` as "Whose request it is" says, by the harness's own browser, since no page of theirs holds the form), is refused and the Application still serves.
- **The Platform administrator taken out of the Group**: with a short `--session-renewal`, the browser holds the page that confirms a disable, the harness's identity provider takes the person out of the administrators' Group, and after the renewal the confirmation is refused, the Application still serves, and the header has no `a[data-vm-admin]`.
- **From another origin**: a page served by an Application's address that posts a form to `/admin/applications/<name>/disable` in the administrator's browser is refused `403`, and the Application still serves.

### What this does not close

- **The forms that give, change and revoke a Grant**, and a revoked Grant stopping within one session renewal: the second part of this ticket, with "Resources and Grants in full".
- Registering a Resource, replacing its logins, checking that they connect: the tool, with "Resources and Grants in full" (as the ticket chose: a credential typed into a page is a larger thing to defend than one read from the tool's environment).
- Connecting OIDC, or changing the connection: the tool (`vibe admin connect-oidc`).
- Changing an Application's Contributors or whom it is shared with as a Platform administrator, and taking over an Application whose Contributors have all left.
- Searching or filtering the list of every Application (by a Resource, by being disabled, by usage), sorting it otherwise than by name, and a link to the page before.
- A reason written when disabling; a record of earlier disables and of who enabled.
- Following the Operation log as it is written, exporting it, and a range over the entries' `id`.
- Showing times in the reader's own time zone (no script: the page cannot know it).
- Counting Applications, Resources or entries over the installation; usage over another period than 30 days.
- A paged list of Resources, and a bound on the number of Resources and of a Resource's Grants: the API answers all of them today; "Resources and Grants in full" sets the bound and the pages follow it.

## Storage (ticket: Storage: a shared, named file Resource, on a mounted directory now and S3 later)

A second kind of Resource: a named place of files (ADR 0019). A Platform administrator registers it on a directory beneath the installation's storage root; Groups are given Grants on it at `read` or `write`; an Application declares it in its Manifest with `kind: "storage"` and reads and writes its files through the SDK, as the User of the request, each operation decided by the Authorization decision and recorded in the Operation log. Everything "Resources and Grants", "Who is allowed", "The Operation log" and "A write whose answer is lost" say of a Resource holds for a Storage Resource unless this section says otherwise. A Resource registered before this ticket is of kind `postgres`, as it always was.

This section builds on "Serving", "The platform's API", "Resources and Grants", "Who is allowed", "The Operation log", "The SDK", "The tool", "Pulling a Resource's structure", "A project", "Deploying", the two sections of the local loop, "The Dashboard", "What Platform administrators see and stop" and "Installing".

### Private files (Application and User Storage, #178)

The product owner chose both scopes. As with `ownDb()`, the SDK exposes
`ctx.app().ownStorage()` and `ctx.user().ownStorage()` without arguments.
Both return the writable Storage interface (`put`, `head`, `get`, `serve`,
`list`, `delete`) described below. No Manifest Resource, pull, registration
or Grant is needed. Existing shared calls and their refusals do not change.

- Application files belong to one Application across Versions. Its code
  decides which Users may use them. User files belong to the pair of that
  Application and the current User, not their session or Group. The host
  selects both identities from the live request or authorized Job, never
  from a guest-supplied owner, path or Resource. An Application handle
  cannot enumerate or address the User namespaces. There is no fallback.
  The same key in two scopes, two Applications, two Users and a shared
  Resource is independent. List cursors are bound to the namespace.
- Reuse the streaming, key, metadata, conditional and ranged read rules,
  atomic replacement, file and operation limits, cancellations and disk
  quota errors below. Account for all scopes on the configured filesystem;
  the 5 GiB bound is per file, not a reservation or a separate disk per User.
  Write the usual Operation log entry before file access, with the actual
  User, Application, `actor` (`application` or `user`), `storage.*` operation,
  null Resource and `own_database` false. No file contents or host paths.
- Provision private namespaces automatically inside a reserved subtree of
  the storage root, outside all registrable directories. No links, traversal
  or collisions with existing Resources. An absent or unusable installation
  root fails the file call (`unavailable`), never silently switches
  to shared Storage or affects unrelated calls. Local runs need no pulls
  and use only project-local state. Do not register private files as Resources.
- A delete removes only that key in that namespace. Disabling, deploying,
  going back and restarting do not delete files. Local reset clears the
  project's private files along with local data, never installed data.
  Back up and restore the whole storage root, including hidden entries and
  extended attributes, together with the databases and installation key.

### The storage root

```
vibe serve ... [--storage-root <directory>]
```

- `--storage-root` names the one directory beneath which every Storage Resource's directory must be. It is an absolute path; one that is not is a start-up failure ("Starting and stopping": non-zero within 15 seconds, a message naming `--storage-root`).
- Without it, nothing else changes, every Storage registration is refused `storage-not-configured`, and a Storage Resource registered before cannot be used (`outside-storage-root`, "When the directory cannot be used").
- With it, when it is not there or is not a directory, `vibe serve` **starts all the same** and writes before `listening` one record `{"event":"storage-root-unusable","problem":"missing" | "not-a-directory"}`; every registration is then refused `directory-missing` or `not-a-directory` (below), and Storage Resources already registered are as "When the directory cannot be used" says. The root itself need not be writable by the program: it writes only inside a Resource's directory, and that is what a registration checks.

### Registering a Storage Resource

`POST /v1/resources`, by a Platform administrator, as for a database, with `kind` `storage` and `location` in place of `connection`:

```json
{ "name": "marketing", "kind": "storage", "description": "...", "owner": "...", "contact": "whom to ask for access",
  "location": { "backend": "directory", "directory": "/var/lib/vibe/storage/marketing" } }
```

- `kind` is `postgres` or `storage`; anything else is `400 malformed`. A `storage` Resource has `location` and no `connection`; a `postgres` one `connection` and no `location`; either the other way, or both, or neither: `400 malformed`. `location.backend` is `directory` (the only one in this ticket; anything else is `400 malformed`); `location.directory` is a string.
- `name`, `description`, `owner`, `contact` and the name's rules are as for a database ("Resources and Grants"): `400 invalid-name`, `409 name-taken`.
- Then the directory is checked, in this order; the first that fails refuses, and nothing is registered or written:

| Status | When | `reason` |
|---|---|---|
| 422 | The program was started without `--storage-root` | `storage-not-configured` |
| 422 | `directory` is not an absolute path, is the storage root itself, or is not beneath it (also by a `..`, an empty segment or a `.` in it, or a segment that is one of the program's own names `.vibe-resource` and `.vibe-staging`, which are not taken; one `/` at its end is dropped first) | `outside-storage-root` |
| 422 | A component of it beneath the storage root, or the directory itself, is a symbolic link | `directory-link` |
| 422 | It is not there | `directory-missing` |
| 422 | It is there and is not a directory | `not-a-directory` |
| 422 | The program cannot create a file in it (shown by creating one and removing it) | `directory-not-writable` |
| 422 | Its file system does not keep extended attributes in the `user.` namespace | `directory-unusable` |
| 409 | It is the directory of another Resource of this installation, is inside one, or holds one; or it holds a `.vibe-resource` file naming another Resource | `directory-in-use` |
| 503 | The checks could not be made now: the file threads are busy, or the checks did not end within 10 seconds | `unavailable` |

  Each message says what to do (make the directory on the host and give it to the program's user; choose a directory of its own; start `vibe serve` with `--storage-root`). **No message, answer or log record holds the directory's path**, as none holds a database's connection.
- **Registrations asked at the same moment are decided one after the other**, each seeing every one decided before it, registered or still being registered: of two for the same directory, or for a directory and one inside it, exactly one is registered and the other is refused `directory-in-use`, however they are timed. So no two Resources ever hold one another's files.
- **A registration that is refused or given up leaves nothing**: no `.vibe-resource`, no `.vibe-staging/`, also when it was answered `503` and its checks ended later; the same directory can be registered afterwards.
- When the checks pass, the program writes in the directory a file `.vibe-resource` (whose contents are the program's own; it names the Resource) and a directory `.vibe-staging/`, then registers the Resource. A `.vibe-resource` naming this same Resource is taken (a registration whose answer was lost, asked again after the Resource was removed from memory).
- Answers `201` with `{ "name", "kind": "storage", "description", "owner", "contact", "created_by", "created_at" }`: nothing of `location`.
- `GET /v1/resources` and `GET /v1/resources/<name>` show it like any Resource, with `"kind": "storage"` and `your_access` (`read`, `write` or null). Nothing of its location.

### Grants on it

`POST /v1/resources/<name>/grants` as for a database, with `access` `read` or `write`. `structure` on a Storage Resource is `400 malformed`, the message saying that a Storage Resource has two levels, `read` and `write`. A User holds the highest level of their Groups' Grants, as ever. `GET /v1/resources/<name>/grants` is unchanged.

### When the directory cannot be used

The program keeps each Storage Resource's directory open from when it loads the Resource (at start, at registration); its `.vibe-resource` is looked at then and each time the directory is opened again, not at each operation. **Each time it opens the directory, at start too, it reaches it as a registration does**: from the storage root it was started with, one component at a time, following no link.

When it cannot open it so, or the directory's `.vibe-resource` is not there or names another Resource (a mount forgotten, another disk), the program's log has `{"event":"storage-unavailable","resource":"<name>","problem":"<problem>"}` at most once a minute while it lasts (and at once when the problem becomes another), and every allowed operation on the Resource fails `{ error: { kind: "unavailable" } }`, its Operation log entry `failed` with `error` `unavailable`. Nothing is written anywhere then. It tries again at most every 10 seconds, at an operation; once the directory can be used, operations work, with no restart, and the log has `{"event":"storage-available","resource":"<name>"}`.

| `problem` | When |
|---|---|
| `outside-storage-root` | The program was started without `--storage-root`, or with one the directory is not beneath |
| `link` | A component of the directory beneath the storage root, or the directory itself, is now a symbolic link |
| `missing` | It is not there |
| `not-a-directory` | It is there and is not a directory |
| `not-marked` | It holds no `.vibe-resource` the program wrote |
| `marked-for-another` | Its `.vibe-resource` names another Resource |
| `no-answer` | Its file system did not answer in time (below) |

- **While the program runs** it also looks, at an operation and at most every 10 seconds, whether the directory's path still names the directory it holds open. When it does not (the directory was moved away or removed, another disk was mounted at its place), it lets go of the one it held and opens the path again as above. So within about 10 seconds nothing more is written into a directory that is no longer at its place, the Resource is `storage-unavailable` when what is at its place cannot be used, and it is in use again, with no restart, once the directory is back.
- **At start** the directories are opened together, and the program waits for them at most 3 seconds in all. One whose file system has not answered by then (a network mount whose server is away) is `storage-unavailable` with `no-answer`: it does not keep the program from starting, holds one of the file threads ("Bounds") until its file system answers, and is in use as soon as it does. (No black-box test can make a file system hang; this is read in the code at review.)

### The Manifest, Declared access and a Version

```ts
resources: {
  devops:    { kind: "postgres", access: "read" },
  marketing: { kind: "storage",  access: "write" },
}
```

- `kind` is `postgres` or `storage`. For `storage`, `access` is `read` or `write`. The SDK's tooling (`manifest`) answers `manifest-invalid` for any other kind or level, its message naming the two kinds.
- `POST /v1/applications/<name>/versions` takes `declared_access.resources.<name>.kind` `storage` with `access` `read` or `write`; `storage` with `structure`, or a kind that is neither: `400 malformed`. `structures` may not name a Resource declared `storage` (`400 malformed`): it has no structure.
- A Version's Declared access is shown as sent wherever it is shown (`GET /v1/applications/<name>/versions/<n>`, `GET /v1/admin/applications`).

### Through the SDK

```ts
import { defineApp, PlatformError } from "@vm/sdk";

export default defineApp(manifest, {
  async fetch(request, ctx) {
    const files = ctx.user().storage("marketing");
    const page = await files.list({ prefix: "reports/", delimiter: "/" });
    const info = await files.head("reports/q3.pdf");                     // FileInfo | null
    const file = await files.get("reports/q3.pdf");                      // StoredFile | null
    const part = await files.get("reports/q3.pdf", { range: { offset: 0, length: 1024 } });   // StoredFile | null: the first KiB
    return files.serve(request, "reports/q3.pdf");                       // a browser's GET or HEAD, with Range and conditions
    await files.put("reports/q4.pdf", request.body, { contentType: "application/pdf" });
    await files.delete("reports/old.pdf");
    return file ? new Response(file.body, { headers: { "content-type": file.contentType } }) : new Response("none", { status: 404 });
  },
});
```

(The two `return`s are alternatives: the last is the plain download, the one before it the answer to a player's `Range`; "Reading part of a file, and reading on a condition" below says what each `get` option and `serve` do.)

The types, exported by `@vm/sdk`:

```ts
export interface StorageDeclaration { readonly kind: "storage"; readonly access: "read" | "write" }
// ResourceDeclaration becomes DatabaseDeclaration ({ kind: "postgres", access }) | StorageDeclaration.

export interface FileInfo {
  readonly key: string;
  readonly size: number;            // bytes
  readonly contentType: string;
  readonly lastModified: Date;      // whole seconds
  readonly etag: string;            // a validator, opaque; "Reading part of a file, and reading on a condition"
  readonly httpEtag: string;        // `"` + etag + `"`
}
export interface StoredFile extends FileInfo {
  readonly body: ReadableStream<Uint8Array>;   // fed by the host as it is read, in chunks of at most 64 KiB; exactly `range.length` bytes
  readonly range: { readonly offset: number; readonly length: number };   // a whole read: { offset: 0, length: size }
  readonly bodyUsed: boolean;                  // true once the body began to be read
  arrayBuffer(): Promise<ArrayBuffer>;         // each of these four reads the stream to its end, so each
  bytes(): Promise<Uint8Array>;                // can be used once, and none after `body` was read: a second
  text(): Promise<string>;                     // use rejects with a TypeError, as a Response's does.
  json(): Promise<unknown>;                    // text() reads the body as UTF-8 (malformed bytes become U+FFFD).
}
export interface ListOptions {
  readonly prefix?: string;         // "" without it
  readonly delimiter?: "/";
  readonly limit?: number;          // 1 to 1000; 100 without it
  readonly cursor?: string;         // a cursor a list answered
}
export interface FileList {
  readonly files: readonly FileInfo[];
  readonly folders: readonly string[];   // with delimiter "/" only; each ends with "/"
  readonly cursor: string | null;        // null when nothing follows
}
export type FileBody = ReadableStream<Uint8Array> | string | ArrayBuffer | ArrayBufferView | Blob | null;   // a string is written as UTF-8; null is an empty file (a request with no body has `request.body` null)
export interface PutOptions { readonly contentType?: string }

export interface ReadOnlyStorage<Name extends string = string> {   // Name: the Resource's name, so that a compile error can say it
  head(key: string): Promise<FileInfo | null>;
  get(key: string, options?: ReadOptions): Promise<StoredFile | null>;                          // ReadOptions, ConditionalReadOptions,
  get(key: string, options: ConditionalReadOptions): Promise<StoredFile | UnservedFile | null>;  // UnservedFile and serve: "Reading part of a file, and reading on a condition"
  serve(request: Request, key: string, init?: ServeInit): Promise<Response>;
  list(options?: ListOptions): Promise<FileList>;
}
export interface Storage<Name extends string = string> extends ReadOnlyStorage<Name> {
  put(key: string, body: FileBody, options?: PutOptions): Promise<FileInfo>;
  delete(key: string): Promise<void>;
}
```

- `ctx.user().storage(name)`: a Storage Resource the Manifest declares, as the User: a `Storage<"<name>">` when declared at `write`, a `ReadOnlyStorage<"<name>">` when declared at `read` (each assignable to `Storage` and `ReadOnlyStorage` written without a name). A handle holds no identity; every call is one host operation decided from the request in flight, as for databases.
- `ctx.user().db(name)` takes only names declared `postgres`, and `storage(name)` only names declared `storage`.
- Besides the members above, `ReadOnlyStorage<Name>` carries `put` and `delete` typed so that no call of them compiles (their `this` is the message of "Compile errors" below, which is how the compiler comes to say it); `Storage<Name>` declares them as above.
- Each call is exactly one host operation (below), and so one Operation log entry. `files`, `folders` and `cursor` are the host's answer; `lastModified` is a `Date` of the host's time. `get` resolves once the file is open (or, on a condition that does not hold, decided) and `put` once the file has landed whole; `serve` is one operation too, a `get` or a `head` (below); a body read afterwards, or one written while the put waits, is not part of the call's answer.
- A refusal and a failure reject with a `PlatformError` (`code` the host's reason or `error.kind`, `refused`, `detail` its whole object), as for databases ("The SDK: Refusals and failures"). A refusal that escapes `fetch` is the `403` with `{ refusal, fix }`; a failure the fixed `500`.
- A `put` whose `body` is none of the six, or whose stream is locked or already read, a `key` that is not a string, `options` of the wrong shape (not an object, or a member of the wrong type, such as `prefix: 5`), and a `get` whose `range` or `onlyIf` is none of the forms of "Reading part of a file, and reading on a condition" (a negative or fractional `offset`, `{}`, `suffix` beside `offset`, ...): a `TypeError`, and nothing is sent to the host. Everything else (the key's rules, the bounds) is the host's to decide, so that it is logged.
- A stream given to a `put` is the put's from the call on, as a body given to `fetch` is: it is locked (`stream.locked` is true as soon as `put` has returned its Promise), so the code can neither read it nor cancel it (`stream.cancel()` rejects with a `TypeError`, and the put goes on). The way a stream of the code's own fails a put is to error (its source's `controller.error(...)`, or a rejection in `pull`): the put then fails `body-failed`. Through the raw interface the same holds of a stream given as `body`. It holds of every function the code can reach, the platform's glue's own included: none of them ends a stream that a call has taken (a cancel of it does nothing and the put, or the `fetch`, goes on), so that an Operation log entry says `request-ended` only of a request that ended.
- A chunk of a stream given to a `put` is bytes (a `Uint8Array`, any other `ArrayBufferView`, an `ArrayBuffer`) or a string, which is written as UTF-8; an empty chunk writes nothing. A chunk that is anything else (a number, an object, `null`) fails the put `body-failed`, as a stream that errors does, and nothing lands: a chunk is never left out of a file that then lands as if whole.
- **Nothing of a file is in the Application's memory until its code reads the stream.** A file of any size the bound allows is got and served as `new Response(file.body)` whatever the Application's own memory, and `put(key, request.body)` writes the request's body to the file the same way. `file.body` is the file as it was when it was opened (a put or a delete of the same key meanwhile changes nothing of it) and ends after exactly `file.range.length` bytes (`file.size` of a read with no range); the host feeds it in chunks of at most 64 KiB as the code reads it. A body given back unread as the response's body is sent by the host itself ("What an Application is handed"). Each of `arrayBuffer()`, `bytes()`, `text()` and `json()` reads the stream to its end, once; a second use, or one after `body` was read, rejects with a `TypeError`.

**Compile errors**, asserted by the type tests in the compiler's words:

- `ctx.user().storage("payroll")` when the Manifest does not declare `payroll` as `storage`: the message lists the names declared `storage` (`... is not assignable to parameter of type '"marketing" | "archive"'`); also when `payroll` is declared `postgres`.
- `ctx.user().db("marketing")` when `marketing` is declared `storage`: the message lists the names declared `postgres`.
- `put` or `delete` through a handle declared at `read`: the message contains `'marketing' is declared at 'read' in manifest.ts. Declare it at 'write' to change files.`
- `ctx.app().storage(...)`: `Property 'storage' does not exist on type 'ActingAsApplication'.`

Forced past the types, each ends at the host: `not-declared`, `declared-lower`, `not-own-database` (`ctx.app().storage(name)` exists at run time for that reason).

`Refusal` gains, for `not-declared` and `not-registered`, the optional details below (`kind`, `declared_kind`, `registered_kind`).

### Keys

A file is named by a **key**, relative to the Resource. There are no directories: `/` separates a key's segments, and a **folder** is the keys that begin with `<folder>/`. It exists exactly while one of them does; it is never made, listed as a file, or deleted on its own.

A key is taken when every one of these holds; otherwise the operation fails `{ error: { kind: "invalid-key", rule: "<rule>", message } }`, after it was allowed (below), and nothing is read or written:

| `rule` | The key must |
|---|---|
| `empty` | not be empty |
| `too-long` | be at most 1,024 bytes of UTF-8 (exactly 1,024 is taken) |
| `too-deep` | have at most 64 segments |
| `empty-segment` | have no empty segment: no `/` at its start or end, no `//` |
| `segment-too-long` | have no segment longer than 255 bytes |
| `dot-segment` | have no segment that is `.` or `..` |
| `character` | hold no control character (U+0000 to U+001F, U+007F to U+009F), no `\`, and none of U+061C, U+200E, U+200F, U+202A to U+202E, U+2066 to U+2069 |
| `not-nfc` | be in Unicode normalisation form C (`café` is refused; `café` is taken) |
| `reserved` | have no segment that begins with `.vibe-`, in any letter case (`.VIBE-resource` and `a/.Vibe-x` are refused: on a disk that does not tell letter case apart they would be the platform's own names) |

- When several rules are broken, the first in the table is named.
- Letter case matters (but for `reserved`): `Report.pdf` and `report.pdf` are two files.
- Everything else is taken: spaces, `#`, `%`, `&`, `[`, `'`, a segment `.hidden`, non-Latin letters (`报告/第三季度.pdf`).
- **A file and a folder of the same name cannot both exist.** A `put` of `a/b` while `a` is a file, or of `a` while a file's key begins with `a/`, fails `{ error: { kind: "key-conflict", message } }` and writes nothing.
- A **prefix** (of `list`) is `""`, or a string `p` such that `p + "x"` is a key that is taken, so of at most 1,023 bytes (`reports/`, `rep`, `报告/`, and also `.`, `..` and `a/` are prefixes; `../`, `/x` and `a//` are not: `invalid-key` with the rule `p + "x"` breaks).

### Through the raw interface

Five operations. Each takes exactly one target and optionally `as`, as `query` does ("Operations on the own database"):

- `resource` (the Resource's name) for shared Storage: `as: "application"` is refused `not-own-database`.
- `own: true` for private files: `as: "user"` (the default) selects the current User's namespace in this Application; `as: "application"` selects this Application's files.
- Both targets, neither, an `own` other than `true`, or any argument the operation does not take (including an owner id) are `malformed`. A shared SDK call with a missing name never becomes a private call.

```js
env.VM.invoke("storage.head",   { resource: "marketing", key: "reports/q3.pdf" })
env.VM.invoke("storage.get",    { resource: "marketing", key: "reports/q3.pdf" })   // and, optionally, `range` and `only_if` ("Reading part of a file, and reading on a condition")
env.VM.invoke("storage.put",    { resource: "marketing", key: "reports/q3.pdf", body: <a ReadableStream, a string, an ArrayBuffer or an ArrayBufferView>, content_type: "application/pdf" })
env.VM.invoke("storage.delete", { resource: "marketing", key: "reports/q3.pdf" })
env.VM.invoke("storage.list",   { resource: "marketing", prefix: "reports/", delimiter: "/", limit: 100, cursor: "<cursor>" })
```

A file's metadata, in every answer: `{ "key", "size": <bytes>, "content_type", "last_modified": "<RFC 3339, UTC, whole seconds, e.g. 2026-11-21T10:15:30Z>", "etag": "<at most 64 characters of [0-9a-f]>" }`. A `storage.get` that read adds `"range": { "offset", "length" }` to it, and one whose condition did not hold `"not_served"` ("Reading part of a file, and reading on a condition").

| Operation | Needs | Answer |
|---|---|---|
| `storage.head` | `read` | `{ ok: <metadata> }`, or `{ ok: null }` when no file has the key |
| `storage.get` | `read` | `{ ok: { ...<metadata>, "range": { "offset", "length" }, "body": <a ReadableStream of the range's bytes, fed by the host as it is read> } }`, or `{ ok: null }`; with `range` or `only_if`, as "Reading part of a file, and reading on a condition" says |
| `storage.put` | `write` | `{ ok: <metadata of the file as written> }` |
| `storage.delete` | `write` | `{ ok: {} }`, the same whether there was a file or not |
| `storage.list` | `read` | `{ ok: { "files": [ <metadata>, ... ], "folders": [ "<prefix + segment + />", ... ], "cursor": "<opaque>" | null } }` |

- **put** creates the file or replaces it whole: the last put to finish wins. A reader sees the file as it was before or as it is after, never in part; a put that fails leaves the file as it was. `body` is the bytes to write: a `ReadableStream`, a string (written as UTF-8), an `ArrayBuffer`, an `ArrayBufferView`, or `null` (an empty file). A stream's chunks may be of any size: the platform's glue passes them on in pieces of at most 64 KiB, and the file has the same bytes. The host writes the body to its staging file as it arrives; **the file lands only when the body has ended cleanly** — a body that fails (`body-failed`, below), a request that ends first (its time, a disable), a body past the bound, a full disk: nothing lands, nothing is left in staging, and a file already at the key is untouched. The landing itself is as ever (fsync, rename, folders). A put is part of its request and ends with it; within that one write and the landing each have 10 seconds of their own, past which `limit` `time`. A source that stalls is bounded by the request's own end, and when the source is the request's body by the 10-seconds-without-a-byte rule of "What an Application is handed". `content_type` is optional: 1 to 255 bytes of printable ASCII (U+0020 to U+007E) holding a `/`, kept as given; anything else is `malformed`. Without it, the type is the one the key's extension gives (below).
- **A body named to a put is one of the request's own, and never another.** A body the host fed (a file's, the request's own) that the code has already read to its end, or cancelled, and names to a put all the same, writes nothing of any other body the request holds (a second file's body still unread beside it is untouched and reads whole afterwards); so does a marker the code writes by hand instead of a stream. The same holds for the body of a `fetch`.
- **get** answers the file's metadata and its body as a `ReadableStream` of bytes. The body is the file as it was when it was opened: a put or a delete of the same key meanwhile changes nothing of it. It ends after exactly `range.length` bytes (`size` when no range was asked); a file found shorter while it is read (someone on the host changed it in place) fails the stream, and it is never ended as if whole. A file larger than the bound is not opened: `limit` `bytes` (its `head` answers, with its `size`).
- **delete** of a file whose folders are then empty removes those folders too: a folder exists only while a file is in it.
- **list** answers the keys that begin with `prefix`, **in the byte order of their UTF-8** (`Z` < `a-b` < `a.b/x` < `a/b` < `a0` < `é`), at most `limit` (an integer from 1 to 1,000; 100 without it). With `delimiter: "/"`, every key that holds a `/` after the prefix is rolled up into its folder (`prefix` up to and with that `/`), listed once in `folders`, folders and files together in byte order and each counting once against `limit`. `cursor` is null when nothing follows, and only then: **a page may hold fewer than `limit`, even nothing, and still have a cursor** (the list had more to look through than one operation should: folders that hold no file, names that are no keys), so a caller goes on with the cursor until it is null. A list spends at most 5 seconds looking, then answers what it has with the cursor of where it got to; names it passes over cost it no more than names it answers, so that a folder of many of them is paged through and never fails by itself (only a folder so large that reading its names once takes longer than the operation's time is `limit` `time`). Given back with the same `prefix` and `delimiter` the cursor answers the next page, also when files were put or deleted meanwhile (a page never repeats a key or a folder a page before it answered, and a key put meanwhile behind the cursor is not answered). A `cursor` that a list of this Resource with this `prefix` and `delimiter` did not answer: `malformed`. A `delimiter` other than `"/"`: `malformed`.
- **Content type without one given**, by the key's last extension, in any letter case: `.txt` `text/plain; charset=utf-8`, `.html` `.htm` `text/html; charset=utf-8`, `.css` `text/css`, `.js` `text/javascript`, `.json` `application/json`, `.csv` `text/csv`, `.md` `text/markdown`, `.xml` `application/xml`, `.pdf` `application/pdf`, `.png` `image/png`, `.jpg` `.jpeg` `image/jpeg`, `.gif` `image/gif`, `.webp` `image/webp`, `.svg` `image/svg+xml`, `.zip` `application/zip`, `.docx` `application/vnd.openxmlformats-officedocument.wordprocessingml.document`, `.xlsx` `application/vnd.openxmlformats-officedocument.spreadsheetml.sheet`, `.pptx` `application/vnd.openxmlformats-officedocument.presentationml.presentation`; any other, `application/octet-stream`. The same table gives the type of a file placed in the directory by hand.
- **Malformed** (`{ error: { kind: "malformed", message } }`, no Operation log entry, nothing touched): arguments that are not an object; `resource` missing or not a string; `own` given; `as` neither `"user"` nor `"application"`; `key` missing or not a string (head, get, put, delete); a put's `body` missing (`undefined`; `null` is an empty file), none of the kinds a put takes (a `ReadableStream`, a string, an `ArrayBuffer`, an `ArrayBufferView`, `null`), or a stream that is locked or already read; `content_type` as above; `prefix` not a string; `delimiter`, `limit` or `cursor` as above; a `range` or an `only_if` that is not one of the forms of "Reading part of a file, and reading on a condition" (including a header text of more than 4 KiB), or on an operation other than `get`; a member the operation does not take (one the block above does not give it, `as` and `own` aside), as "Reading is strict" says: such members were ignored before the host's arguments were read as types.

**Failures** (`{ error: { kind, ... } }`, after the operation was allowed and its entry written):

| `kind` | When | Entry's `error` |
|---|---|---|
| `invalid-key` (`rule`) | The key, or the prefix, breaks a rule of "Keys" | `invalid-key` |
| `limit` (`limit: "bytes"`) | A put's body, or a file to get, is larger than 5 GiB (5,368,709,120 bytes; exactly that is taken) | `bytes` |
| `limit` (`limit: "time"`) | Head, get, delete or list did not end within 10 seconds of its decision; for a put, one write or the landing did not end within its own 10 seconds (a put as a whole ends with its request instead) | `time` |
| `range-not-satisfiable` (`size`) | A `get`'s range starts past the end of the file, is `bytes=-0` or is any range of an empty file ("Reading part of a file, and reading on a condition") | `range-not-satisfiable` |
| `body-failed` | A put's body failed before its end: a stream of the code's own errored, or the request's body failed while the put read it (past the request's bound, no byte for 10 seconds, the client gone) | `body-failed` |
| `key-conflict` | A put where a file is a folder of the key, or a folder is the key | `key-conflict` |
| `not-reachable` (`reason: "link" \| "not-a-file" \| "other-filesystem"`) | The key, or a folder on its way, is a symbolic link; the key is something other than a regular file (a folder, a FIFO, a device); a folder on its way is on another file system than the Resource's directory | `not-reachable` |
| `full` | The disk or the quota of the Resource's directory is full | `full` |
| `unavailable` | The directory cannot be used ("When the directory cannot be used"), any other error of the file system, or the program has no room for the operation now ("Bounds") | `unavailable` |

- Order for every operation: `malformed`; who is allowed (a refusal); `invalid-key`; for a put, `limit` `bytes` in this place for a body whose length is known before it is read (a string, an `ArrayBuffer`, an `ArrayBufferView`, and the request's whole unread body when the request stated a `content-length`); then the staging write, where a stream's `limit` `bytes` and any `body-failed` are met, with nothing landed and nothing left in staging when either fails; then the directory. A `get` of a key that is a folder answers `not-reachable` `not-a-file`, not `null`; a `head` the same.
- A put still running when its request ends is given up, exactly as a statement still running then is cancelled: its Operation log entry is `failed` with `error` `request-ended` ("Transactions: What the host does on its own"), and one still running when its Application is disabled is given up the same, its entry `failed` with `error` `application-disabled` ("Requests in flight"). Nothing lands in either case, and nothing is left in staging: not on the word of a write that was in flight on a file thread (a system call cannot be stopped, but the landing is a step of its own, and it is not taken). What a crash leaves in `.vibe-staging/` is removed when the Resource is next loaded ("What is on the directory").

### Who is allowed

As "Who is allowed", in that order, with the level each operation needs (`read` for head, get and list; `write` for put and delete) and `application-disabled` where "Requests in flight" puts it. A Storage operation and a database operation are each decided only against Resources of their own kind:

- A Storage operation on a name the serving Version declares as `postgres`, or does not declare, is refused `not-declared`; the refusal has `"kind": "storage"` and, when the name is declared as `postgres`, `"declared_kind": "postgres"`. The fix says to declare it with `kind: "storage"`.
- A Storage operation on a name declared `storage` for which no Resource of kind `storage` is registered is refused `not-registered`, with `"kind": "storage"` and, when a Resource of that name has another kind, `"registered_kind": "postgres"`; the fix says the name is registered as a database.
- The same the other way: `query`, `execute` and `tx.begin` on a name declared or registered as `storage` are refused `not-declared` or `not-registered` with `"kind": "postgres"` and `declared_kind` or `registered_kind` `"storage"`. Nothing else of these refusals changes.
- A Version that declared the Resource at `read` is refused `declared-lower` (`declared` `read`, `needed` `write`) for put and delete. A User whose Groups hold `read` is refused `no-grant` (`held` `read`, `needed` `write`) for them, and one whose Groups hold nothing is refused `no-grant` (`held` null) for all five, with the Resource's `contact`.
- A refused operation touches nothing: no file is read, made, changed or removed, and no folder is made.
- The Authorization decision (`authz`) is unchanged: the host asks it with the level needed, after matching kinds.
- A Grant changed while a body is being sent (replaced by another level; withdrawn, once a Grant can be) does not cut it: the decision was taken at the get, as an operation under way is not cut.

### Bounds

- **Chunks**: the host feeds a body in chunks of at most 64 KiB (65,536 bytes); a chunk the Application's code writes to the host is at most 64 KiB (the platform's glue cuts larger writes; the native refuses a larger one).
- **A file**: at most 5 GiB (5,368,709,120 bytes; exactly that is taken) for a put's body and a get's file. Past it, `limit` `bytes`; the program never writes or reads more than the bound and one byte of it. A test can show the bound without writing 5 GiB through the program: a put of a whole unread request body whose stated `content-length` is 5,368,709,121 fails `limit` `bytes` in its place in the order, before a byte is read, and a `get` of a sparse file of that size placed in the directory by hand is refused the same (a file of exactly 5,368,709,120 bytes is opened).
- **Files open at once** (a body being read or written, a body being sent included): 16 for one request, 512 in the program. An operation that would open one and finds none free waits up to 5 seconds, then fails `unavailable` and touches nothing. An open body stops counting when it was read to its end, when it was cancelled (`file.body.cancel()`), when its sending ended, and in any case when its request ends unless it is being sent as the response. What the program held for a body (its descriptor, its buffers, its place in every list the program keeps) is given back when the body stops counting, not only when the request ends: a request that gets a small file and reads it to its end many thousand times holds no more for it at its end than at its start. A put holds its place from its decision on, before its first byte is written. An operation waiting for a place when its request ends or its Application is disabled is given up at once, like one still running (its entry `failed` with `error` `request-ended` or `application-disabled`): it does not wait out the 5 seconds. A call that is refused, or that fails before it takes its body, leaves nothing of that body in the program: a request that names sixteen thousand streams of its own in calls that are refused holds no more of the program's memory at its end than a request that made as many refused calls with no body (within 4 MiB, measured over 8 requests at once).
- **Streams of its own** an Application's code may have open towards the host at once: 16 for one request (a put whose body the code makes holds one while it runs, a response body the code makes as a stream holds one); a put that would need a 17th fails `unavailable` at once, not waited for; code that reaches past the SDK and the raw interface for more gets an error thrown: a hostile Application calling the runtime's own `__responseStreamCreate()` a 17th time in one request, or `__responseStreamWrite(id, chunk)` with a chunk of more than 65,536 bytes, has that call throw. So has `__responseStreamWrite(id, chunk)`, and every other call of the runtime's own that acts on a stream towards the host (`__responseStreamEnd`, `__responseStreamError`, `__nativeScheduleWritable`), with an `id` that is not a stream the code itself made with `__responseStreamCreate()` in this request (the request's body, a file's body, a number it made up): nothing is written, ended or closed. The code cannot add a byte to a body the host feeds: the request's body given back arrives as exactly the bytes the client sent, with the length the platform stated, whatever the code wrote meanwhile.
- **Key**: 1,024 bytes; **prefix**: 1,023 bytes; **segments**: 64 of at most 255 bytes. **A list page**: 1 to 1,000. **Content type**: 255 bytes. **Cursor**: as the program made it (at most 2,048 bytes).
- **Time**: 10 seconds an operation (head, get, delete, list), from the moment it is decided; past it, `limit` `time`. A put is part of its request and ends with it (the request's 30 seconds); within that one write and the landing each have 10 seconds of their own, past which `limit` `time`. A source that stalls is bounded by the request's own end, and when the source is the request's body by the 10-seconds-without-a-byte rule of "What an Application is handed".
- **Memory** (a test may measure the program's resident memory): about 4 MiB for one open body, whatever the Application's code does. A hostile Application that opens every stream it may and writes the largest chunks it can does not make the program's memory grow by more than 128 MiB a request in flight.
- **The file threads and their waits** (no black-box test can provoke these in a test's time; they are read in the code at review, and measured there): file work runs on 8 threads of its own, with at most 64 jobs waiting for them; a job that finds no place among them within 5 seconds fails `unavailable` and touches nothing. A chunk read or written is one job.
- **A request's body**, which a put can take as its own: at most 5,368,774,656 bytes (5 GiB and 64 KiB), under `vibe serve` and in the local run alike ("What an Application is handed"). `vibe request`'s `--data` and `--data-file` stay at most 1 MiB.

### The Operation log

Every Storage operation, allowed, refused or failed, has one entry, written before the directory is touched and completed when the operation ends; one that cannot be written refuses the operation `log-unavailable` and nothing is touched ("The Operation log"). A malformed one has none. **When an operation ends**: a `get` when the file is open (the answer's metadata, the `size` included, is decided then; the entry does not say how much of the body was read afterwards); a `put` when it has landed or failed.

| Field | For a Storage operation |
|---|---|
| `operation` | `storage.head`, `storage.get`, `storage.put`, `storage.delete` or `storage.list` |
| `resource` | the Resource's name; `own_database` false; `actor` `user`; `transaction` null |
| `statement` | the operation's word and its key, the key written as a JSON string: `get "reports/q3.pdf"`, `put "reports/q4.pdf"`, `head "..."`, `delete "..."`; for a list `list "<prefix>"`, and `list "<prefix>" delimiter "/"` with the delimiter. In that JSON string every character the rule `character` names (the controls U+0000 to U+001F and U+007F to U+009F, and the bidirectional marks; not `\`, which JSON writes `\\`) is written `\uXXXX` (four hex digits, lower case), so that an entry is safe to print. A key that breaks a rule is written the same, and one longer than 1,024 bytes is cut after its first 1,024 bytes (at a character's end) and `...` follows the closing quote: `put "<the first 1,024 bytes>"...`. |
| `rows` | head and get: `1` when a file was answered, `0` for `null`; put: `1`; delete: null; list: the number of files and folders answered; null unless it ended |
| `outcome`, `reason`, `error` | as for any operation; `error` as the table of failures says |
| `duration_ms` | from when the operation was handed to the directory (its entry written), to its end — for a `get`, to the file's open; for a `put`, to its landing or its failure — the wait for a file thread included; null when it ended before that (a refusal, `invalid-key`, and a put whose body was over the bound before a byte of it was read) |

- **No field holds a file's contents**, its content type or its size: only its key. The cursor is not recorded. What a `get` read of a range, and that a read was conditional and not served, are said in the statement, as "Reading part of a file, and reading on a condition" says; never a byte of the file.
- The program's `host-call` record names the operation (`storage.get`, ...) as for any call.
- `GET /v1/operation-log?resource=marketing` and `vibe admin operation-log --resource marketing` find these entries like any.

### What is on the directory

For a Resource whose directory is `<dir>`:

- After a put of `key`, the file `<dir>/<key>` (its segments as folders) holds exactly the bytes put, as a regular file with a link count of 1, owned by the program's user, mode `0640`; each folder it needed was made with mode `0750`. Its extended attribute `user.vibe.content-type` holds the content type given (none when none was given). Its time of modification is the time of last change, to the second.
- After a delete, `<dir>/<key>` is gone, and so is every folder of it left empty.
- A put that fails leaves nothing behind: its file in `.vibe-staging/` is removed, and so are the folders it made for its key (those still empty). (No black-box test can make a put fail after it has made a folder; this is read in the code at review.) Only a program killed in the instant between making a put's folders and landing its file can leave an empty folder: it is never listed, the next delete beneath it or `rmdir` on the host removes it, and until then it is as an empty folder made by hand ("Nothing reaches outside": a put of its own name as a key is `key-conflict`).
- A file placed in `<dir>` by hand (by someone on the host) whose path is a key that is taken is a file of the Resource like any other: listed, read, replaced, deleted, with the content type of the table when it has no attribute.
- Besides the files, `<dir>` holds `.vibe-resource` and `.vibe-staging/`, which are never listed or reachable (their names are `reserved`). `.vibe-staging/` is empty when no put is under way; what a crash left there is removed when the Resource is next loaded.
- Names on the disk that are not keys that are taken (a control character, `\`, a name beginning with `.vibe-` in any letter case, a name not in NFC) are never listed and cannot be reached.

### Nothing reaches outside

What a test shows, with a hostile fixture Application of its own that calls the raw interface (and the SDK, forced past its types) as a User holding `write`:

- **Keys.** `../secret`, `a/../../secret`, `/etc/passwd`, `.`, `..`, `a/./b`, `a//b`, `a/`, ``, a key with NUL, with `\u0007`, with `‮`, `..\\secret`, `.vibe-resource`, `.vibe-staging/x`, a key of 1,025 bytes, a segment of 256 bytes, 65 segments, `café`: each fails `invalid-key` with its rule through head, get, put and delete, and as a list's prefix when it is no prefix ("Keys"), and has its `failed` entry; those of them that are prefixes (`.`, `..`, `a/`, the empty one) list what begins with them like any prefix, which is nothing outside the directory. Nothing is made or read anywhere outside the directory, and nothing inside it by a failed operation.
- **Links planted on the host.** The test makes, inside `<dir>`: `etc` → `/etc`; `secret` → a file outside the storage root that holds known bytes; `other` → the directory of another Storage Resource; `inner` → `<dir>/real.txt`; `deep/link` → `..`. Then: `get` and `head` of `etc/passwd`, `secret`, `other/theirs.txt`, `inner`, `deep/link/real.txt` fail `not-reachable` `link`; `put` of `etc/x`, `secret`, `other/x`, `deep/link/x` fail the same, and afterwards `/etc/x` and `<other>/x` do not exist, the outside file and the link `secret` are unchanged; `delete` of `secret` fails the same and the link is still there; `list` with and without a delimiter answers none of them (`deep/` is answered as a folder only if it holds a file that is reachable). None of the known bytes appears in any answer.
- **Other things planted.** A FIFO `<dir>/pipe`: `get` answers `not-reachable` `not-a-file` at once, without waiting on the FIFO. A folder `<dir>/f/`: `get("f")` is `not-a-file`; `put("f")` is `key-conflict`.
- **Two Resources.** Two Storage Resources on sibling directories never see each other's files: what is put through one is not listed, read or deletable through the other under any key, and registering a directory inside the other's, or holding it, is `directory-in-use`.

### Durability

- A put's answer is given only once the file has landed whole (the landing as ever: fsync, rename, folders), so **a put whose answer was received is on the disk**: after the program is stopped (also killed with `SIGKILL`) and started again against the same platform database and storage root, the file has its bytes, its content type and its time of last change, and the Resource answers as before. A put that was given up (its request ended first) has landed nothing and left nothing in staging; what a kill leaves in `.vibe-staging/` is removed when the Resource is next loaded ("What is on the directory").
- The Grants, the Resource and its location are in the platform database like any Resource's.

### Pulling a Storage Resource, checking and deploying

- `GET /v1/resources/<name>/structure` on a Storage Resource, decided as for a database (a Grant at any level; `no-grant` otherwise, with `resource` and `contact`), answers `200` with `{ "resource", "kind": "storage", "your_access", "contact" }`: no `fingerprint`, `schema_ts`, `standin_sql` or `unsupported`. Its Operation log entry is as for a pull (`operation` `structure`, `statement` null). On a database the answer gains `"kind": "postgres"`; nothing else changes.
- `vibe pull <name>` on a Storage Resource writes one file, `resources/<name>/storage.json`, under the rules of the other files a pull writes (whole or not at all, no link followed, not over a file the tool did not write, unchanged when nothing changed): `{ "generated": "vibe pull. Do not edit.", "resource": "<name>", "kind": "storage", "contact": "<the contact>" }`, two spaces a level, and a line end. A file there without that `generated` is `not-generated`. That holds whatever the file's size: a file larger than 64 KiB is not one the tool wrote, whatever it begins with, for every command alike (`not-generated` to a pull, not pulled to `vibe check`, `vibe deploy` and the local run), and is left as it is. What a pull of a database checks of the project before it asks the platform anything ("Pulling a Resource's structure") is checked before for every pull, whatever the Resource turns out to be: a hand-written `schema.ts`, `index.ts` or `storage.json` under `resources/<name>/`, or a link there, ends the pull with its reason and no request made. It copies the Builder's own Grant into `vibe.dev.json` as for a database (`test_users`). Its output is as for a database with `fingerprint` null and `unsupported` empty; in words it says the Resource, its kind and the file written or unchanged, and no fingerprint.
- `vibe check`, check `resources`: a declared Resource must be registered **with the kind the Manifest declares** (else `resource-kind-mismatch`, with `resource`, `declared_kind` and `registered_kind`, the message saying both ways out: to correct `kind` in `manifest.ts`, or to choose another Resource; it is the one problem said of that Resource, whatever is or is not pulled for it) and be pulled: for `storage`, `resources/<name>/storage.json` there with its `generated` (else `resource-not-pulled`, naming `vibe pull <name>`). `own-grant-below-declared` and `pulled-not-declared` hold for Storage as for databases; only a `storage.json` with its `generated` counts as pulled, for both.
- `vibe deploy` pulls each declared Storage Resource again as it does a database (step 5), writes `storage.json` when it changed (with the note `structure-updated`, its `resource` and its `files`, as for a database), and sends no `structures` entry for it. A `storage.json` that is not there is not written by a deploy: it is the checks' `resource-not-pulled`. For a declared Storage Resource the Builder holds no Grant on, the deploy goes on with the `storage.json` of the project and warns as it does for a database: beside `own-grant-below-declared`, a warning of its own with the reason `storage-not-pulled` that it could not be pulled again, which names the Resource and `storage.json` and says nothing of a structure or of `schema.ts`. The rest is unchanged.

### The tool and the Dashboard

- `vibe resources`: the kind is said for each Resource (`marketing (storage)`). For a Storage Resource the access is said in its own words: `read` that files can be listed and read, `write` that they can also be put and deleted; no access, whom to ask, as for any. `--json` is unchanged (`kind` is `storage`).
- `vibe admin applications`: the Declared access says each Resource's kind with its level.
- The Dashboard's page of one Application: each declared Resource's element gains `data-vm-kind="postgres" | "storage"`; `data-vm-declared`, `data-vm-yours`, `data-vm-standing` and `data-vm-ask` are as for a database (`yours` is never `structure` for Storage). The list's `data-vm-attention` counts Storage Resources like any.
- The Platform administrator's pages ("What Platform administrators see and stop"; "Resources and Grants" on the Dashboard): wherever a Resource is shown, its element (`data-vm-resource="<name>"`) has `data-vm-kind="postgres" | "storage"` for what it is registered as, and a Storage Resource is never said or marked to be a database: its mark is the one of files, and the text of its element has neither the word `database` nor `Postgres` (where a Resource's kind is said in words, a Storage Resource's is `Storage`). The same holds where a Resource is named without that element: among the Resources an Application declares on the administrator's page of it, and in a row of the Operation log.
- The API's refusal of a registration or a Version that names the fields it takes (`form`) names both kinds, `"postgres" | "storage"`, and for a registration what each takes: `connection` for `postgres`, `location` with its `backend` and `directory` for `storage`.

### Reading part of a file, and reading on a condition (ticket: Storage: read a file by range, and answer a browser's Range request without reading the whole file)

A browser's player (Safari and iOS above all) plays a recording or a video only from a server that answers a `Range` request with `206`. This section lets an Application read part of a file, read a file only if it is unchanged, and answer a browser's `GET` or `HEAD` of a file in one call, without reading the whole file and without holding it in the Application's memory. The shape of `get(key, options)` follows Cloudflare R2's (product owner, 2026-12-04); every rule below not marked otherwise is chosen by the agent. Nothing here adds a limit or a refusal of its own beyond the one named: a file is still at most 5 GiB, and the bounds of "Bounds" hold as they were.

**The SDK's types** (added to the ones of "Through the SDK"; exported by `@vm/sdk`):

```ts
export interface FileInfo {            // every FileInfo: head, get, list and put's answer
  /* key, size, contentType, lastModified as before */
  readonly etag: string;               // at most 64 characters of [0-9a-f]; opaque
  readonly httpEtag: string;           // `"` + etag + `"`, ready for an ETag header
}
export interface ByteRange { readonly offset: number; readonly length: number }
export interface StoredFile extends FileInfo {
  /* body, bodyUsed, arrayBuffer(), bytes(), text(), json() as before */
  readonly range: ByteRange;           // the bytes the body holds; a whole read: { offset: 0, length: size }
}
export interface UnservedFile extends FileInfo {   // a get whose condition did not hold: no body, no readers
  readonly notServed: "not-modified" | "precondition-failed";
}
export type StorageRange =
  | { readonly offset: number; readonly length?: number }
  | { readonly offset?: number; readonly length: number }
  | { readonly suffix: number }
  | Headers;                           // the request's headers: its `Range` header is read by the platform
export type StorageOnlyIf =
  | { readonly etagMatches?: string; readonly etagDoesNotMatch?: string;
      readonly uploadedBefore?: Date; readonly uploadedAfter?: Date }
  | Headers;                           // If-Match, If-None-Match, If-Modified-Since, If-Unmodified-Since, If-Range
export interface ReadOptions { readonly range?: StorageRange; readonly onlyIf?: undefined }
export interface ConditionalReadOptions { readonly range?: StorageRange; readonly onlyIf: StorageOnlyIf }
export interface ServeInit { readonly headers?: HeadersInit }

export interface ReadOnlyStorage<Name extends string = string> {
  head(key: string): Promise<FileInfo | null>;
  get(key: string, options?: ReadOptions): Promise<StoredFile | null>;
  get(key: string, options: ConditionalReadOptions): Promise<StoredFile | UnservedFile | null>;
  serve(request: Request, key: string, init?: ServeInit): Promise<Response>;
  list(options?: ListOptions): Promise<FileList>;
}
```

`Storage<Name>` extends `ReadOnlyStorage<Name>` as before, so `serve` and the ranged `get` are on a handle declared at `read`. `get(key)` with no options is as it was. `"body" in file` tells a `StoredFile` from an `UnservedFile`. `PlatformError` gains the failure kind `range-not-satisfiable` (below), whose `detail` is `{ kind: "range-not-satisfiable", size: number, message? }`, so `PlatformError.is(e, "range-not-satisfiable")` narrows `e.detail.size` to a number.

**`range`**, one of:

- **`{ offset?, length? }`**, with at least one member. `offset` is 0 without it; without `length` the range runs to the end of the file. `length` past the end is cut to the end. `offset` equal to the file's size is an empty range (`range.length` 0, an empty body); `offset` greater than the size is refused (below).
- **`{ suffix }`**: the last `suffix` bytes. A `suffix` larger than the file is the whole file; `suffix: 0` is an empty range at the end (`range` `{ offset: size, length: 0 }`).
- **The request's `Headers`** (or any `Headers`): its `Range` header is read by the platform, by RFC 9110 section 14. No `Range` header, a unit other than `bytes`, a value that is malformed (`bytes=abc`, `bytes=5-2`, `bytes=`), or more than one range (`bytes=0-1,5-6`): the whole file is read (a server may ignore `Range`; `multipart/byteranges` is not answered). One valid range is that range: `bytes=a-b`, `bytes=a-`, `bytes=-n`, `b` past the end cut to the end, `-n` larger than the file the whole file. A range that cannot be satisfied (its first byte at or past the size; `bytes=-0`; any range of an empty file) is refused (below).
- **Arguments that are not one of these** (`offset`, `length` or `suffix` not a whole non-negative safe integer: negative, a fraction, `NaN`, infinite, 2^53 or more, a string; `{}`; `suffix` beside `offset` or `length`; a member that is none of these; `range` that is none of the three forms, `null` included): a `TypeError`, and nothing is sent to the host. The same holds of `onlyIf` that is neither `Headers` nor an object of its four members (`etagMatches` and `etagDoesNotMatch` strings, `uploadedBefore` and `uploadedAfter` valid `Date`s), and of `serve`'s `request` that is no `Request`, a `key` that is no string or `init` of the wrong shape.
- **The refusal of a range**: a failure of the operation, `{ error: { kind: "range-not-satisfiable", size: <the file's whole size in bytes>, message } }`, in the table of failures below (after the operation was allowed and its key found valid, with its entry written and `failed`; it needs the file, so a key with no file answers `null` first). It rejects as the chapter's other failures do: a `PlatformError`, `refused` false, `code` and `kind` `range-not-satisfiable`, `detail` the host's whole object, so that code can write `Content-Range: bytes */<size>`. A condition that did not hold ("onlyIf") is decided before the range, so a request that is not served is never refused for its range; a failed `If-Range` makes the range ignored, so it is never refused either.

**The answer of a `get` that read** is a `StoredFile` as before, plus `range: { offset, length }`, always there. `size` stays the whole file's size and `contentType`, `lastModified`, `etag` and `httpEtag` are the file's. `body` ends after exactly `range.length` bytes, fed by the host in chunks of at most 64 KiB; `arrayBuffer()`, `bytes()`, `text()` and `json()` read that range and nothing else. **The program reads only the bytes of the range from the file**: a read of a few bytes at the end of a file of hundreds of MiB reads, and takes the time and memory of, a few bytes. The file is the one that was open when `get` resolved, as before: a put or a delete meanwhile changes nothing of the body.

**`etag` and `httpEtag`** are on every `FileInfo`. `etag` is an opaque text of at most 64 characters, each of `[0-9a-f]`; `httpEtag` is the same in double quotes. It is a **strong validator** in HTTP's sense: it is the same for every read of an unchanged file (`head`, `get`, `list` and the `put` that made the file all say the same one); it is different after every `put` of the key, also one of the same bytes, and after a `delete` followed by a `put`; and a file changed in place by another hand on the directory has a new one once its size or its modification time changed. It is **not** a hash of the bytes, and nothing is promised of how it is made, only that it is not shown for another file's bytes: two files of different keys may or may not share one.

**`onlyIf`**, a read on a condition. Either the four members or the request's `Headers`:

| Member | Header | Holds when | If it does not hold |
|---|---|---|---|
| `etagMatches` | `If-Match` | the file's `etag` is this one (the header: `*`, or a list of entity tags, compared strongly; a weak tag `W/"x"` never matches) | `precondition-failed` |
| `uploadedBefore` | `If-Unmodified-Since` | `lastModified` is at or before this time, to the second | `precondition-failed` |
| `etagDoesNotMatch` | `If-None-Match` | the file's `etag` is not this one (the header: `*` never holds for a file that exists; a list is not matched if any of its tags matches; compared weakly, so `W/"x"` matches `"x"`) | `not-modified` |
| `uploadedAfter` | `If-Modified-Since` | `lastModified` is after this time, to the second | `not-modified` |

- **Order and precedence are RFC 9110 section 13.2.2's**, for a `GET`: `If-Match` is evaluated first, and `If-Unmodified-Since` only when there is no `If-Match` (the same for `etagMatches` and `uploadedBefore`); then `If-None-Match`, and `If-Modified-Since` only when there is no `If-None-Match`. The first that does not hold decides: `precondition-failed` for the first pair, `not-modified` for the second. A date header that does not parse as an HTTP date (`Sun, 06 Nov 1994 08:49:37 GMT`) is ignored, as if it were not sent, and so is a header whose text is empty. A member of the explicit form is the same condition under the same precedence. A key with no file answers `null`, whatever the conditions.
- **When the conditions do not hold**, `get` resolves to the file's `FileInfo` as an `UnservedFile`: `notServed` says which, there is no `body` and no `range`, and the file is not opened for reading (no open file is counted). Hence `get` with `onlyIf` is typed `StoredFile | UnservedFile | null`.
- **`If-Range`** is read when both `range` and `onlyIf` are given as `Headers` (the same object or two): when the request has a `Range` that would be read and an `If-Range`, and the `If-Range` validator does not match, the range is ignored and the whole file is read (a `StoredFile` whose `range` is the whole file). The validator is an entity tag in double quotes (matches when it equals `httpEtag`; a weak tag never matches) or an HTTP date (matches when it equals `lastModified` to the second); anything else does not match. `If-Range` without a `Range` is ignored, and so is the explicit form of `onlyIf` (it has no such member). The other four headers are decided first.
- **A file replaced between two reads is never given as a mix.** Each `get` reads one file as it was when opened. Code that reads two ranges and conditions the second on the first's `etag` (`onlyIf: { etagMatches: first.etag }`, or `If-Match`, or `If-Range` with the first's `ETag`) gets no body (`precondition-failed`) for the second after a replacement, or, with `If-Range`, the whole new file.

**`serve(request, key, init?)`** is on every Storage handle (`read` is enough). It answers a browser's `GET` or `HEAD` of a file with a `Response`; its `get` is made with `range: request.headers` and `onlyIf: request.headers`:

| Request | Status | Headers | Body |
|---|---|---|---|
| `GET`, conditions hold, no (usable) range | `200` | `Content-Type` (the file's), `Content-Length` (the file's size), `Accept-Ranges: bytes`, `ETag` (`httpEtag`), `Last-Modified` (HTTP date of `lastModified`) | the file |
| `GET`, one valid range (the whole file by `bytes=0-` included) | `206` | as `200`, `Content-Length` the bytes sent, and `Content-Range: bytes <first>-<last>/<size>` | the range |
| `GET` or `HEAD`, `If-None-Match` or `If-Modified-Since` held back | `304` | `Accept-Ranges`, `ETag`, `Last-Modified`; no `Content-Type`, no `Content-Length` | none |
| `GET` or `HEAD`, `If-Match` or `If-Unmodified-Since` failed | `412` | none of the above is required | none |
| `GET` or `HEAD`, a range that cannot be satisfied | `416` | `Content-Range: bytes */<size>` | none |
| no file has the key | `404` | `Content-Type: text/plain; charset=utf-8` | a short text |
| another method | `405` | `Allow: GET, HEAD`, `Content-Type: text/plain; charset=utf-8` | a short text |

- A range that is no range (none, another unit, malformed, several) is a `200` of the whole file, as `get` reads it. A `206` of the whole file (`bytes=0-` of a file) says `Content-Range: bytes 0-<size - 1>/<size>`; a file of zero bytes is never `206`.
- `init.headers` (any `HeadersInit`) are added to every answer, `404`, `405`, `304`, `412` and `416` too; **they win over none of the headers named in the table**: an `init` header of the same name (`Content-Type`, `Content-Length`, `Content-Range`, `Accept-Ranges`, `ETag`, `Last-Modified`, `Allow`) is not used, and one that names none of them (`Cache-Control`, `X-...`) is.
- **`HEAD`** answers what `GET` would, status and headers, with no body. It is one `head` operation when the request has none of `Range`, `If-Match`, `If-None-Match`, `If-Modified-Since`, `If-Unmodified-Since` and `If-Range`, and otherwise one `get` made as above whose body is never read (and so is given up and counted as `get` is). Either way no byte of the file is read. The answer to a `HEAD` keeps the `Content-Length` the code gave it when that is a number (the length `GET` would send; nothing follows it on the wire), for `serve` and for any answer of the code's own; a `204` and a `304` carry none, as before.
- The body of a `200` or `206` is the host-fed stream of `get`: **it is sent by the host itself, and is not held to the 8 MiB of a body the code generates** ("What an Application is handed"; the platform sets the framing, `Content-Length` the bytes of the range). A file of 100 MiB is answered whole, or by any range, with memory (the program's and the engine process's) that does not grow with the file's size.
- **The operation's refusals and failures reject, as `get`'s do**: no Grant, `declared-lower`, an invalid key, `unavailable`, a `limit` and the rest reject `serve` with a `PlatformError`. `serve` turns into a `Response` only the outcomes in the table.
- `serve` is exactly one host operation (`storage.head` or `storage.get`), and so one Operation log entry.

**Through the raw interface**, `storage.get` takes two more arguments, `range` and `only_if` (snake case, as `content_type` is), and its answer gains members. Header texts are given as the client sent them; **the program parses them, the SDK never does**. A text is at most 4 KiB; a longer one is `malformed`, as the arguments' other faults are.

```js
env.VM.invoke("storage.get", { resource, key, range: { offset: 100, length: 50 } })
env.VM.invoke("storage.get", { resource, key, range: { offset: 100 } })        // or { length: 50 }
env.VM.invoke("storage.get", { resource, key, range: { suffix: 500 } })
env.VM.invoke("storage.get", { resource, key, range: { header: "bytes=100-149" } })
env.VM.invoke("storage.get", { resource, key, only_if: { etag_matches, etag_does_not_match,
                                                          uploaded_before: "2026-12-04T10:15:30Z", uploaded_after: "..." } })
env.VM.invoke("storage.get", { resource, key, only_if: { headers: { if_match, if_none_match,
                                                          if_modified_since, if_unmodified_since, if_range } } })
```

- `range` is exactly one of `{ offset?, length? }` (at least one), `{ suffix }` or `{ header }` (a string); `only_if` is exactly either some of the four members (`etag_matches` and `etag_does_not_match` strings, the times as RFC 3339 in UTC as the metadata writes `last_modified`) or `{ headers }` with some of the five (strings, each a header's text as sent); at least one member of each. Numbers are whole non-negative integers that a JavaScript number holds exactly. A fault in any of these, and a member that is not named here, is `malformed`, with no entry, as "Malformed" says.
- A `storage.get` that read answers `{ ok: { ...<metadata>, "range": { "offset": <n>, "length": <n> }, "body": <a ReadableStream of exactly `length` bytes> } }`; a file's metadata is, in every answer, `{ "key", "size", "content_type", "last_modified", "etag" }` (the SDK makes `httpEtag`).
- A `storage.get` whose `range` was `{ header }` and that read also says how the header was taken, `"taking": "part"` when the range was read (the whole file by `bytes=0-` included) and `"taking": "whole"` when there was no usable range or its `If-Range` did not match, so that the SDK's `serve` tells a `206` from a `200` without parsing the header. No other answer has the member.
- A `storage.get` whose conditions did not hold answers `{ ok: { ...<metadata>, "not_served": "not-modified" | "precondition-failed" } }`: no `body`, no `range`.
- A range that cannot be satisfied answers `{ error: { kind: "range-not-satisfiable", size, message } }`.

**The Operation log.** Each of these is the one entry of its `get`, written and completed as the chapter says (a `get` ends when the file is open or the decision is taken). Only the statement is new; no field holds a byte of the file:

| What the `get` did | `statement` | `outcome`, `rows` |
|---|---|---|
| read, no `range` argument, or a `Range` header that was ignored or an `If-Range` that did not match | `get "<key>"` as before | `allowed`, 1 |
| read a range (every form, the whole file by `bytes=0-` or a `suffix` of the size included) | `get "<key>" range <offset> <length>`, the range actually read, resolved against the size (`get "a.bin" range 100 50`; an empty range `range 1000 0`) | `allowed`, 1 |
| conditions did not hold | `get "<key>" not-modified` or `get "<key>" precondition-failed` (the word of `notServed`), whatever `range` was asked | `allowed`, 1 (the file is there, its metadata answered) |
| a range that cannot be satisfied | `get "<key>"` | `failed`, `error` `range-not-satisfiable`, `rows` null |
| no file | `get "<key>"` | `allowed`, 0 |

`serve` is recorded as the `get` or `head` it made, so a `206` is `get "<key>" range <offset> <length>` and a `304` is `get "<key>" not-modified`. `head` is as before. The program's `host-call` records name `storage.get` or `storage.head`.

**Not in this ticket**: streaming a body the code generates (a `ReadableStream` of its own stays whole and at most 8 MiB, as "What an Application is handed" says; the other half of the ticket that split this one off keeps it), several ranges in one answer (`multipart/byteranges`), ranged or resumable uploads, conditional writes, S3 (ADR 0019), and a trial in a real Safari or iOS player (the product owner tries it on a phone: the tests drive HTTP as a player does, with the requests it sends).

**The local run** (`vibe dev` and `vibe request`) does all of it on `.vibe/local/storage/<name>/`: a ranged `get`, `etag`, `onlyIf` and `serve` answer as an installation does, and `vibe request --header "range: bytes=0-3"` is answered `206` by an Application that calls `serve`.

### The local loop

- **A local Storage for each pulled Storage Resource** (each `resources/<name>/storage.json` the tool wrote): the folder `.vibe/local/storage/<name>/` of the project's local state, made by the first local run after the Resource was pulled (whether or not that run's request touches it; a Resource pulled while `vibe dev` runs has its folder, and its entry in `storages`, from `vibe dev`'s next rebuild on, as if `vibe dev` had been started after the pull), with the same backend, rules and bounds as an installation (a key the rules refuse is refused there too) (its `.vibe-resource` and `.vibe-staging/` included), registered under its name with the contact of `storage.json`. A Storage Resource the Manifest declares and that is not pulled is not registered: its operations are refused `not-registered`, as for a database. One no longer pulled has its folder removed by the next run. No longer pulled means that `resources/<name>/storage.json` is not there: one that is there and cannot be read, is not the tool's, or is a link, is a warning of the run with the reason `storage-file-unusable`, naming the file (the Resource is not registered for that run), and its folder is left as it is, by `vibe local reset` too. A `resources/<name>/` that holds both a `storage.json` and a database's pulled files is taken as the kind the Manifest declares for `<name>`, by the local run and by the page `/_vm/test-user` alike.
- **No link is followed in the local state**: when `.vibe` or `.vibe/local` is a link, or anything directly inside `.vibe/local/` is one (`storage`, `postgres`, `vibe.log`, `postgres.log`, `state.json`, the lock and control files, or any other name), or anything directly inside `.vibe/local/storage/` is one (whether or not a Resource of that name is pulled), to a folder, to a file or to nothing, every local run (`vibe request`, `vibe dev`, `vibe local …`) and `vibe local reset` end with `local-state` (exit code `1`), having removed, emptied, truncated, created and written nothing anywhere: what the link points to is untouched, and a link to nothing has not had its target made. This is checked before the first thing a command does there, and again before a reset started while `vibe dev` runs empties anything. A `.vibe/local/` or a `.vibe/local/storage/` that holds more than 1,000 entries ends the same way, with nothing touched: the tool looks at no more than that, and does not go on past what it has not looked at. Every name directly in the folder counts, hidden ones included; the message names the folder and says that it holds more than the tool looks through, and does not speak of a link when it met none. A reset asked of a running `vibe dev` that is refused for a link leaves that `vibe dev` as it was: it goes on answering requests, with the databases and the local Storage it had. The message names the link and says to remove it; it does not say that the local databases are started anew, which is not what removes a link. One file deeper is read to decide something and is held to the same rule: the private Postgres's `.vibe/local/postgres/postmaster.pid` is read only when it is a regular file, and at most its first 4 KiB; a link there (to a file, to a device, to a pipe nobody writes to) is not followed and not waited on, it is removed as a file that is not believed, and the run goes on as with no such file. (A project is often a clone of someone else's repository, and a repository can carry links.)
- A project with no pulled Storage Resource has no `.vibe/local/storage/` made for it, and its local runs are in everything else as before this section: the same refusals in the same order, the same `warnings` in the same order.
- **The Grants of `vibe.dev.json` decide**, as for databases. A Grant at `structure` on a pulled Storage Resource is a note, `grant-level-not-for-kind` (with `group` and `resource`), and holds nothing.
- The output of `vibe request`, `vibe dev`'s `rebuilt` line and `vibe local reset` gain `"storages": [ { "resource", "directory": ".vibe/local/storage/<name>", "made": <bool> } ]`, every pulled Storage Resource, in the order of their names; `made` is true only when this run made the folder because it was not there (so `vibe local reset`, which empties a folder and keeps it, says `false` for a folder that was there). `operations` holds the Storage operations' entries like any. In words, one line for each.
- What the Application puts there stays from one run to the next and while `vibe dev` runs. A file the Builder or the Coding agent places in the folder by hand is a file of the local Storage (the way to give it test files). `vibe local reset` empties every local Storage folder (but keeps it).
- `vibe dev`'s page `/_vm/test-user` shows, for each pulled Resource, Storage ones included, the access each test User's Groups give.
- **A ranged `get`, `etag`, `onlyIf` and `serve`** are in the local Storage as in an installation ("Reading part of a file, and reading on a condition"): on `.vibe/local/storage/<name>/`, with the same answers, the same Operation log entries (in the output's `operations`) and a body fed by the program, not read whole.
- On a disk that does not tell letter case apart (macOS's default), `Report.pdf` and `report.pdf` are one file locally; they are two in an installation.

### Installing

- `deploy/compose.yaml` gains one value and one mount: `VIBE_STORAGE_DIR` (the host's folder for Storage; `./storage` without it) is mounted **read-write** at `/var/lib/vibe/storage` (a bind, made by Compose when it is not there), and `vibe` is started with `--storage-root /var/lib/vibe/storage`. Everything else of `vibe`'s hardening is as before: read-only root filesystem, no capability, `no-new-privileges`, the image's user `65532:65532`, no tmpfs.
- `deploy/README.md` says, with every command written out: make the folder and give it to the image's user (`mkdir -p storage && sudo chown 65532:65532 storage`), make one folder in it for each Storage Resource (`sudo -u '#65532' mkdir storage/marketing`, or `mkdir` and `chown`), register it as `/var/lib/vibe/storage/<folder>`, and back the folder up with the host's own tools. `deploy/.env.example` lists `VIBE_STORAGE_DIR`.
- A folder holding nothing but `compose.yaml`, `.env` and `certs/` still comes up and answers; Storage registrations are then refused (`directory-missing`, or `directory-not-writable` while `storage/` is not the image user's) until the administrator does the above.
- **What the install tests show**, besides what "What the install tests show" says (whose `docker inspect` line becomes: no mount but `/etc/vibe/ca` read-only and `/var/lib/vibe/storage` read-write):
  - with `storage/` owned by `65532:65532` and `storage/marketing/` made in it, a Platform administrator registers `marketing` over HTTPS; a Contributor deploys a fixture Application declaring it at `write`; a request as a User of a Group granted `write` puts a file; **the file is on the host at `storage/marketing/<key>` with the bytes put**, and the Application's `get` answers it;
  - after restarting `vibe`, after `down` then `up`, and after an upgrade to a second tag of the image, the file is there and `get` answers it;
  - registering a folder that is not there, a file, and a folder owned by root with mode `0755` is refused `directory-missing`, `not-a-directory`, `directory-not-writable`;
  - with `VIBE_STORAGE_DIR` naming another host folder, that folder is the one used.

### The instruction file

From this ticket on the template's `AGENTS.md` names `ctx.user().storage(name)` beside `ctx.user().db(name)`, says that a Storage Resource is declared with `kind: "storage"` and pulled with `vibe pull` like a database, that a file is named by a key (`/` between folders, no `..`, no leading `/`), that a file's body is a stream (`file.body`, or `await file.text()` / `json()` / `arrayBuffer()` for a small one), that a download is `new Response(file.body)`, that a browser's `<audio>`, `<video>` or download with `Range` is answered by `return files.serve(request, key)` (and part of a file is read with `get(key, { range })`), and an upload is `put(key, request.body)`, that a file is at most 5 GiB, that `get` and `head` answer `null` when there is no file, and that in the local run files are in `.vibe/local/storage/<name>/`, where test files may be placed by hand.

### What this does not close

- **S3**, and any backend but a directory: the ADR records what it must keep. `location.backend` takes `directory` only.
- **An Application's own storage** (as its own database is its own): only shared Storage Resources.
- **Serving a stored file from an address without code**: a file reaches a User only through the Application's code ("Static files" is a Version's own files).
- **Rules per folder or per file**: a Grant covers the whole Resource; a company that needs two rules registers two Resources.
- **Ranges of an upload** and **resumable or multipart uploads** (reading part of a file is "Reading part of a file, and reading on a condition"), **an upload that outlives its request** (a put is bounded by the request's 30 seconds), appending, renaming, and conditional writes (create only if absent, replace only if unchanged). A copy is now possible (`put(k2, (await get(k1)).body)`) but is not one atomic server-side operation: the second file can differ from the first if a put lands between the two calls.
- **A response the Application's code generates as a stream** (a `ReadableStream` it makes, a `TransformStream`'s output): it stays whole and at most 8 MiB, as before ("What an Application is handed").
- **Quotas** set by the platform: the disk's own and `full`.
- **A share for each Application** of the program's 512 open files and of its file threads: they are first come, so Applications that hold many bodies open can make another's operations wait and then fail `unavailable` (each request is still held to its 16). The ticket "Resources and Grants in full" is where a platform's limits for each Application belong.
- Versions of a file, a recycle bin, or undoing a put or a delete: a put replaces and a delete removes, at once.
- Showing a Storage Resource's location to a Platform administrator, changing it, or removing a Resource: the ticket "Resources and Grants in full".
- Someone with write access to the host's folder can change or remove files the Applications then read; the platform guarantees only that it reads and writes nothing outside the folder, and that what it writes is whole.
- Hard links planted on the host are read as files (ADR 0019).
- A file someone on the host writes in place while an Application reads it is outside the platform's promise: what the Application reads may be a mix of what was there, and if the file becomes shorter than it was when opened the stream fails — it is never ended as if whole. Files are placed whole by renaming them into the directory, as the platform itself does.
- The local loop on Windows (keys with `:`, `*`, `?`, `"`, `<`, `>`, `|`, or ending with `.` or a space, which Windows cannot name): the ticket on the three systems.

## Static files (ticket: Static files)

An Application serves the files of a folder of its project at their paths, so that a page, a script, a stylesheet, an icon or a recording is a file and not a string in code. The files travel with the Version; Ingress answers for them without running the Application's code; the local run does the same. This section builds on "Serving" (the order in which a request is decided), "The platform's API" and "Contributors and sharing" (who may send), "The SDK: The Manifest" and "The tooling", "A project", "Deploying", "Versions, going back, and logs", "A Version is made only of a bundle that loads", "The local loop" (both sections), "Limits per request", and "Storage: Reading part of a file, and reading on a condition" (whose `Range`, conditions and statuses a file's answer follows). The product owner's direction of 2026-12-04 is enablement: **this section adds no limit and no refusal beyond the ones it names**. Every rule below is chosen by the agent unless the ticket's criteria say it.

### The Manifest

```ts
export default defineManifest({
  name: "voice-notes",
  description: "...",
  resources: {},
  static: { directory: "public", notFound: "single-page-application" },
});
```

- `static` is optional. It is `{ directory: string, notFound?: "handler" | "single-page-application" }`; `notFound` is `"handler"` without it. A `static` of any other shape (not an object, a member that is not named here, `directory` missing or not a string, `notFound` another word) is `manifest-invalid` naming the field, as the Manifest's other faults are, from `node <sdk>/tooling/main.js manifest`, `vibe check`, `vibe deploy`, `vibe request` and `vibe dev`.
- `directory` is a path relative to the project's root and inside the project: not empty, not absolute (no leading `/`, no `\`), no `..` segment, no `.` segment, no empty segment (`a//b`), not the project root itself. A trailing `/` is dropped. Each of these is `manifest-invalid`, naming `static.directory`. (Whether the folder is there is looked at by the check below, not by the tooling.)
- The tooling's `manifest` answer gains `"static": { "directory": "<as written, a trailing / dropped>", "not_found": "handler" | "single-page-application" }`, **present only when the Manifest has `static`** (a Manifest without it prints what it printed before). `declared_access` does not change.
- The SDK's types: `defineManifest` takes `static?: { readonly directory: string; readonly notFound?: "handler" | "single-page-application" }`; a `notFound` of another word, a member of another name and a `directory` that is not a string are compile errors, and `defineManifest` of a Manifest without `static` compiles as before (the type tests, `blackbox/sdk-types/projects/main/cases/manifest-static-*.ts`).

### Building static files at deploy (#176, chosen by the agent)

Only `vibe deploy --build-static` opts into executing a trusted Builder's
frontend build, including the Vite starter as created. It requires
`static.directory` to be `public`. The usual
clean-project check and HEAD selection apply, ignoring Git replacement
objects for both checks and build. An unreadable Manifest keeps its usual
`check-failed` findings without starting npm. Before sending anything, take
only regular Git blobs from the selected commit in a fresh private directory:
preserve owner execute permission on committed executable files. Include
root `package.json` and `package-lock.json` (both required), SDK archives
`.vibe/packages/vm-sdk-*.tgz` and `browser/` sources. Reject links and
submodules in inputs. Exclude hidden browser entries, `node_modules`,
root `public/`, `.npmrc`, server sources, sign-in and Resource files, and
all working-tree files, even ignored ones. Run `npm ci
--ignore-scripts --no-audit --no-fund` then `npm run build` there, under
the deploy deadline. The Builder trusts those sources, dependencies and
local tools as local code. Pass no inherited credentials, user configuration,
stdin, platform data or Resource bindings; use a clean environment, trusted
tool `PATH` (only absolute directories, in order; no usable directory
fails the build) and fresh HOME/cache. The input limits are 4 MiB of Git
listing, 10,000 selected files and 100 MiB of source bytes. This is not a sandbox against deliberate
host access. Never run the build on the installation.

Missing inputs, failed commands or absent/empty output stop deployment
(exit 1, `static-build-failed`, identify the step without echoing child
output). Inspect only the fresh `public/` with the usual static checks and
limits (`check-failed` for invalid files). Never write output back to the
project. Failure cannot create a Version or apply migrations. Without the
flag the usual folder is read and no frontend build runs. Document ignoring
`/public/` and untracking previous output for this workflow. A clean Vite
checkout after `npm ci` and `npm test` needs no prebuilt files: a deployed
page loads its lazy chunk and Worker. Deployment leaves Git clean.

With the flag, also report `static.sha256` in the deploy JSON and the
digest in words. It is the SHA-256 (lowercase hex) of the Version's
persisted static inventory: in bytewise path order concatenate each UTF-8
path, NUL, its lowercase hex file SHA-256 and LF. The Version records
`git_commit` and that exact inventory; going back reuses those bytes
without consulting the project or invoking npm.

### What is carried, and what is refused

The **files of a Version** are every regular file beneath `directory`, at any depth, each by its path relative to `directory` with `/` between segments (`app/main.js`). Paths are case-sensitive: `App.js` and `app.js` are two files.

- **Not carried, and not mentioned**: a file or a folder whose name begins with `.` (and everything beneath a folder so named), except a folder named exactly `.well-known`, which is carried. So `.env`, `.DS_Store`, `.git` and `a/.hidden` are never sent or served; `.well-known/assetlinks.json` is.
- **Refused**, naming the path (relative to `directory`), at `vibe check`, `vibe deploy` and the local run, and nothing is sent: a symbolic link (to a file or to a folder, in the folder or as `directory` itself or a part of its path inside the project), or anything that is neither a regular file nor a folder (a pipe, a socket, a device); a path that is not UTF-8, or holds a control character (U+0000 to U+001F, U+007F to U+009F) or a `\`, or is longer than 1,024 bytes; a file larger than 25 MiB (exactly 25 MiB is taken); more than 2,000 files; more than 100 MiB in all (exactly 100 MiB is taken).
- Nothing is refused that is not named here: a file of any name or content type, an empty file, a deep folder, spaces and non-Latin letters in a path, an `index.html` anywhere.

**The check.** `vibe check` has a sixth check, `static`, after `load`, made only when the Manifest has `static` and was read (left out, like `resources` and `load`, when `manifest` has a problem). It reads the folder and writes nothing in the project. Its problems are `{ "check": "static", "reason", "message", ... }`, each message naming the fix:

| `reason` | When | Members of its own |
|---|---|---|
| `static-directory` | `directory` is not there, is not a folder, or is a link (or a part of its path inside the project is one) | `directory` |
| `static-file-refused` | a path is refused as above; one problem for each path, at most 50 and then one last problem of the same reason with `"more": <how many more>` and no `path` | `path`, `rule`: `link`, `not-a-file`, `not-utf8`, `character`, `path-too-long`, `file-too-large` |
| `static-too-many-files` | more than 2,000 files | `files` (how many were found), `limit` (2000) |
| `static-too-large` | more than 100 MiB in all | `bytes`, `limit` (104857600) |

A `vibe check` of a project with no `static`, or with a good one, has none of these and is as before (no warning, no note, exit code `0`).

### On the platform's API

A Version's files are sent before the Version, each once for an Application's name, and the Version then lists them. Everything here is by **whoever may deploy to that name**: a Contributor of the Application, or, when there is no Application of that name, any signed-in User (the tool creates the Application first, as before). The usual order of refusals holds (`401`, `not-found` for no such path, `method-not-allowed`, `not-a-contributor` for an Application the User does not contribute to, `malformed`, then the rest).

**Which files are missing.** `POST /v1/applications/<name>/static/missing` with `{ "sha256": [ "<64 lower-case hex>", ... ] }` (at most 2,000 entries; more, or an entry that is not 64 lower-case hex digits, is `400 malformed`) answers `200` `{ "missing": [ ... ] }`: the entries the installation does not hold **for this name**, in the order asked, each once. Holding a file for another Application's name does not count.

**Sending a file.** `PUT /v1/applications/<name>/static/files/<sha256>` with the file's bytes as the body (any `content-type` is ignored). `<sha256>` is 64 lower-case hex digits (else `400 malformed`).

- The installation computes the body's SHA-256. When it is not `<sha256>`: `422` `sha256-mismatch`, and nothing is stored. A body whose transfer is cut off (the connection ends before the stated length) stores nothing. A body that is not stated long and ends cleanly is the file.
- Answers `201` `{ "sha256", "size" }` when the file was stored, `200` with the same when the installation already held it for this name (nothing is written again).
- The body is at most 25 MiB (exactly 25 MiB is taken; more is `413` `too-large`, at once from the stated length, and from the bytes when none is stated). It has 30 seconds to go without a byte, not 30 seconds in all (`408` `timed-out`): this route is an exception to "A body is read whole, to a bound and within a time". An empty body is the empty file.
- A stored file is not a Version's yet. **A file no Version of that name lists is removed one hour after it was sent** (and one that a Version lists is kept for as long as any Version lists it). Where files are kept is not promised; no black-box test waits an hour, so this is read in the code at review.
- Versions of one name that list the same file hold it once. A file is held for a name, never for another name's use: a Version names a file only if it was sent for its own name.

**The Version.** `POST /v1/applications/<name>/versions` takes one more member, optional (absent or `null` is no static files):

```json
"static": { "not_found": "handler" | "single-page-application",
            "files": [ { "path": "index.html", "sha256": "<64 hex>", "size": 123 } ] }
```

- Read strictly like the rest of the body: both members required in it, `files` an array of at most 2,000 entries (more is `422` `static-refused`, below), each with exactly these three members, `sha256` 64 lower-case hex digits, `size` a whole number of bytes from 0; the same `path` twice is `400 malformed`. Any other fault is `400 malformed`.
- After `malformed`, `not-a-contributor` and `migrations-diverged`, and before the bundle is loaded and before anything touches the own database, two refusals, each making nothing (no Version, no number used up, nothing served changes, no migration applied):
  - `422` `static-refused`, with `rule` and, for the first two, `path`: `path` (a path that is empty, begins or ends with `/`, has an empty segment, a `.` or `..` segment, a control character, a `\`, or is longer than 1,024 bytes), `file-too-large` (an entry larger than 25 MiB), `too-many-files` (more than 2,000 entries), `too-large` (the sizes add up to more than 100 MiB), `size` (an entry whose `size` is not the size of the file held for that `sha256`; with `path`). The first rule that holds in this order, the first path in the list.
  - `422` `static-file-missing`, with `sha256` and `path` of the first entry (in the list's order) whose file the installation does not hold for this name: the message says to send the file, then the Version. Holding it for another name does not count.
- The Version's record (the answer, `GET .../versions/<n>`, `GET .../versions`) has a member `"static": { "not_found", "files": <count>, "bytes": <total size> }` **only for a Version that has static files**; every other Version's record is as it was. `GET /v1/applications/<name>/versions/<n>/static`, by whoever may read the Version, answers `200` `{ "not_found", "files": [ { "path", "sha256", "size" } ] }` sorted by `path` (bytewise), and `404` `not-found` for a Version that has none.
- The Version's size for the 16 MiB bound of the body is the JSON only: the files are not in it.

### The command

`vibe deploy` reads the folder (step 6, with the checks: a problem of `static` ends the deploy as any other problem of `vibe check` does, exit code `1`, `check-failed`, nothing created or sent), hashes each file, and after creating the Application when there is none and before sending the Version it asks which of the files the installation lacks (`.../static/missing`), sends each of those (`PUT`), then sends the Version with the list. So a second deploy of an unchanged folder sends no file, and one that changed one file sends that one.

- With `--json` the answer of "Deploying: What it prints" has one more member, `"static": { "files": <how many the Version has>, "sent": <how many files were sent by this deploy>, "bytes_sent": <their sizes added> }`, **only when the Manifest has `static`**. In words: a line saying how many static files the Version has and how many were sent.
- A file the installation answers `sha256-mismatch` for (the file changed on disk while the tool read it), `413`, or a Version it answers `static-refused` or `static-file-missing` (a Version written by another hand, or a file removed in between), ends the deploy with the API's reason and message, exit code `1` (`413` `too-large`: `1`; `not-a-contributor`: `3`), as the Version's other refusals do. An Application this deploy created stays, as "Deploying: What the installation may answer" says.
- Files are sent one at a time, each with the time of "Deploying" to send a Version (120 seconds a file; past it `unreachable`, the message saying to look with `vibe applications`).
- `vibe deploy` of a Manifest that has no `static` after one that had it sends a Version with none: the Version serves no file.

### Serving

A `GET` or `HEAD` to an Application whose serving Version has static files is looked at **after everything Ingress decides for any request to that Application, in the order of "Serving", "Responses the program itself gives", "Opening an Application" and "What Platform administrators see and stop"**: the address and its `Host`, the sign-in (the `401` or the sign-in page), sharing (`403`), a disabled Application (`503`), a Version that is not there (`404`), the `413` of a stated length over the bound. Each of these is answered exactly as for a request to the handler: **a person who is not signed in, or not shared with, never gets a file and never learns whether a file is there** (the answer to a path with a file and the answer to one with none are the same, byte for byte but for `x-vm-request-id`).

Then, for a file of the serving Version:

- **Matching.** The request's path (without the query), percent-decoded once, is compared to the files' paths exactly (case-sensitive), after the leading `/`. A path that ends in `/`, the root `/` included, is that path followed by `index.html` (`/docs/` is `docs/index.html`). There is no other rewriting: no `.html` is added, there is no redirect to or from a trailing slash (`/docs` is not `docs/index.html`), and a query is ignored. A path that, decoded once, has an empty segment (`//a`, `/a//b`), a `.` or `..` segment (written or as `%2e`, `%2E`, `%2e%2e`, `..%2f`), a byte that is not UTF-8 (`%ff`), or a NUL (`%00`) names no file. A `%2f` decodes to a `/` and so names the file whose path has it (`/docs%2Findex.html` is `docs/index.html`); a `%25` decodes to a `%` that is not decoded again (`/%252e%252e/x` names no file).
- **Methods.** `GET` and `HEAD` are answered with the file; **any other method reaches the handler** as before, also when a file has the path (a `POST /index.html` is the handler's).
- **No file**: the request reaches the handler exactly as it did before this section (the same Operation, log entry, limits, headers).
- **`notFound: "single-page-application"`**: a `GET` or `HEAD` that matches no file and whose `Sec-Fetch-Mode` is `navigate`, or that has no `Sec-Fetch-Mode` and whose `Accept` names `text/html` (a media range `text/html`, as a browser writes it among others; `*/*` and `text/*` do not name it), is answered with the file `index.html` at the root, status `200` (not `404`), the headers of that file, whatever its path. When the Version has no such file, and for every other request that matches no file (`Sec-Fetch-Mode` `cors`, `no-cors`, `same-origin`, `websocket`; a `fetch` that says `Accept: application/json`; a path no browser navigates to), the request reaches the handler. A file's own path is its file whatever the headers.
- **The handler is not run and no engine process is started for the answer**: none of its code runs (no `printed`, `uncaught` or `host-call` record carries the request's id), none of the "Limits per request" applies and none of the request's limit headers is sent, no log entry is made for "Logs", there is no Operation log entry, and the Application's engine process is neither started nor given anything.

### A file's answer

- **Status.** `200`; or `206`, `304`, `412` or `416`, by the rules of "Storage: Reading part of a file, and reading on a condition" for `serve`: one valid range is `206` with `Content-Range: bytes <first>-<last>/<size>`; no range, another unit, a malformed value and several ranges are read whole; `If-Match` and `If-None-Match` (a `*`, a list, weak and strong tags as there) and `If-Range` are decided as there; a range that cannot be satisfied is `416` with `Content-Range: bytes */<size>`; a file of zero bytes is never `206`. **The file has no `Last-Modified`**: `If-Modified-Since` and `If-Unmodified-Since` are ignored, and so is an `If-Range` that holds a date.
- **Headers.** On `200` and `206`: `Content-Type` (below), `Content-Length` (the bytes sent), `Accept-Ranges: bytes`, `ETag` and `Cache-Control: private, no-cache`. The `ETag` is the file's SHA-256 in double quotes, lower-case: `"<64 hex>"`; so it is the same for the same bytes across Versions and paths. On `304`: `ETag`, `Accept-Ranges` and `Cache-Control`, no body. `HEAD` answers what `GET` would, status and headers (`Content-Length` the length `GET` would send), with no body. No `Last-Modified`, `Content-Disposition`, `Content-Security-Policy`, `Content-Encoding` or `Set-Cookie` is sent.
- **Whatever Ingress adds to or takes from an Application's answer it does for a file's**: every header Ingress puts on an answer of the handler that the handler did not set (`x-vm-request-id` and any other) is on a file's answer too, with the same rules, and the headers "What an Application is handed" says are the platform's (`content-length` and the framing ones) are the platform's.
- **`Content-Type`** is by the file's last extension, in any letter case, from "Storage: Keys"'s table with these changes: text types say `charset=utf-8`; and these are added. A file with no extension, or any other, is `application/octet-stream`:

  | Extension | `Content-Type` |
  |---|---|
  | `.html` `.htm` | `text/html; charset=utf-8` |
  | `.css` | `text/css; charset=utf-8` |
  | `.js` `.mjs` | `text/javascript; charset=utf-8` |
  | `.txt` | `text/plain; charset=utf-8` |
  | `.csv` | `text/csv; charset=utf-8` |
  | `.md` | `text/markdown; charset=utf-8` |
  | `.json` `.map` | `application/json` |
  | `.webmanifest` | `application/manifest+json` |
  | `.xml` | `application/xml` |
  | `.wasm` | `application/wasm` |
  | `.svg` | `image/svg+xml` |
  | `.png` `.gif` `.webp` `.avif` | `image/png`, `image/gif`, `image/webp`, `image/avif` |
  | `.jpg` `.jpeg` | `image/jpeg` |
  | `.ico` | `image/x-icon` |
  | `.mp3` | `audio/mpeg` |
  | `.m4a` | `audio/mp4` |
  | `.wav` `.ogg` | `audio/wav`, `audio/ogg` |
  | `.mp4` | `video/mp4` |
  | `.webm` | `video/webm` |
  | `.woff` `.woff2` `.ttf` `.otf` | `font/woff`, `font/woff2`, `font/ttf`, `font/otf` |
  | `.pdf` `.zip` | `application/pdf`, `application/zip` |
  | `.docx` `.xlsx` `.pptx` | as in "Storage: Keys" |

- **The body is sent as it is read, in pieces**: a file of 25 MiB is answered whole, or by any range, with the program's memory (and no engine process's) not growing with the file's size, and a body cut by the client's leaving, or by a client that takes no byte for 30 seconds, ends as a body the host feeds ends ("What an Application is handed": the connection is closed without a clean end, so a client can tell by `Content-Length`). The disabling of the Application ends a body being sent as it does there.
- **The `request` record** of a file's answer is the record of any request (`request`, `application`, `version`, `user`, `method`, `path`, `status`) with one more member, `"static": true`, and has no member that belongs to code having run (no `limit`). Every other request's record has no `static` member. No other record carries the request's id but a handler-less answer's `request` record.

### Going back

A Version's files and its `not_found` are the Version's own: `POST .../go-back` (and `vibe go-back`) to a Version serves that Version's files and `not_found`, at once, as it serves its bundle ("Going back, on the platform's API"); a path that a later Version's file had and the earlier one does not is the handler's; going back to a Version that has no static files serves none (every request reaches the handler), and a deploy after going back sends a Version of its own. Every Version's files are kept for as long as the Version is (Versions are never removed), so going back always finds them.

### The local run

`vibe dev` and `vibe request` serve the folder from the project's disk **as it is at each request**: a file edited, added or removed shows at the next request without a restart and **without a rebuild** (the change of a file of the static folder alone is not a change of the project in the sense of "The project as it is now": no `rebuilt` line, no new local Version; a change of `manifest.ts` is, as ever, and then the new `static` is read).

- The same matching, statuses, headers and `notFound` as an installation, `Range` and conditions included; `vibe request /app.js --as builder --header "range: bytes=0-3"` is answered `206`. Files are what is on disk: never held whole.
- The local run's rules of "Choosing the test User" come first: a request with no chosen User is answered `303` or `401` as there, and a file is the Application's like any other path (the `/_vm/` paths stay the local run's own and are never a file's).
- The refusals of "What is carried" are the local run's at start, and again at each request that finds the folder changed into one: `vibe request` ends with exit code `1` with the reason and members of the `vibe check` problem (`static-directory`, `static-file-refused`, `static-too-many-files`, `static-too-large`), no request made; `vibe dev` answers the request that found it `500` with the local run's own page giving the reason and the message, and goes on answering so until the folder is corrected ("The project as it is now").
- The request log of the local run and `vibe dev`'s `request` line (`{ "event": "request", "as", "method", "path", "status", "request_id" }`) say a file's answer as they say any answer; `vibe request`'s `printed`, `uncaught` and `operations` are empty for a file, and its `version` is the local Version.
- A local Application whose Manifest has `static` has no more of the deploy than this: nothing is sent anywhere.

### The instruction file

From this ticket on the template's `AGENTS.md` has a passage on static files that says: pages, scripts, styles and images are files in a folder named by `static.directory` in `manifest.ts` (`public`), not strings in code; the files are served at their paths (`/` is `index.html`), after sign-in and sharing, with no code run; a path with no file reaches `fetch`; `notFound: "single-page-application"` serves `index.html` for a navigation to a path with no file and still sends `/api/...` calls to `fetch`; files whose names begin with `.` are not sent (`.well-known` is); a file is at most 25 MiB and a Version has at most 2,000 files and 100 MiB; the code cannot serve a static file itself and cannot make a path win over a file; **a page's `<link rel="manifest">` needs `crossorigin="use-credentials"`**, because every file is behind sign-in; and `vibe deploy` says how many files it sent. It is still at most 120 lines and names only commands `vibe --help` lists.

### What changes in earlier sections

- "The SDK: The Manifest": `static` is a fourth member; "The tooling": the `manifest` answer's `static`.
- "Checking a project": six checks, the sixth `static`; "Deploying": step 6 has it, the Version is sent after the files, the output's `static`; "The platform's API: Versions": the optional `static`, the two refusals, the Version's record; "Versions, going back, and logs": a Version's files go back with it.
- "Serving: What the log records per request": the `request` record's `static`; "Responses the program itself gives": a file's answer comes after those rows; "What an Application is handed": the handler runs only for a request no file answers.
- "The local loop" (both): the static folder is served from disk; "The project as it is now": a change of it alone is no rebuild; "What this does not close": the line "Static files" is this section.
- "Limits per request": a file's answer is not a request the limits apply to (`x-vm-limit` is never on it).

### Not in this ticket

- Paths the handler wins although a file exists (Cloudflare's `run_worker_first`), and code that serves a static file itself (an `ASSETS` binding): a request a file answers never reaches the code.
- Compression (`Content-Encoding`), a file's own headers (`_headers`), redirects, and `Last-Modified`.
- **Public files**: every file is behind sign-in and sharing. A `<link rel="manifest">` is fetched without credentials unless the page says `crossorigin="use-credentials"` (the instruction file says so); the sign-in of an installed home-screen application whose session ended is not looked at.
- Deleting an Application's stored files when the Application is deleted (no deletion exists yet), and a count of the disk the files take.
- A trial in a real browser or phone: the tests drive HTTP as a browser's request does.

## A host call's arguments are bounded (ticket: A host call's arguments are not bounded: 24 requests of large calls take 870 MB before any operation runs)

A host call is `env.VM.invoke(operation, args)` ("The raw host interface"), which everything of the SDK goes through. The host takes a copy of `args` and keeps it until the call is answered. Before this ticket nothing bounded that copy's size, nor how many of them the host kept at once: one string in the Application's memory, given to a thousand calls that wait, was a thousand copies in the program.

### The size of a call's arguments

- It is the number of bytes of `JSON.stringify(args)` as UTF-8; or, when that is more, 32 bytes for each value in `args`: each string, number, boolean, `null`, array and object, and each key of an object. (So `{ "resource": "devops", "sql": "select 1" }` is 38 bytes by its text and 160 by its five values, and counts as 160; arguments made of many small values count for more than their text, as they take more of the program.) Arguments not given (`undefined`) are of size 0.
- **A put's `body` is not arguments.** Whatever kind it is (a stream, bytes, a string), it reaches the host as a body does, in pieces of at most 64 KiB, and counts as a body ("Storage", "Bounds"): a put of a string of 20 MiB writes its 20 MiB as UTF-8, as before this ticket. What the platform's glue hands the host for it counts for at most 128 KiB, whatever the body: a string whose JSON text (its UTF-8 and its escapes, between its quotes) is at most 64 KiB travels with the arguments, and a longer one holds one of its request's 16 streams of its own while its put runs, as a put of bytes does. A put that is refused or fails before its body is taken (no Grant, a call past a bound of this section) holds no stream afterwards: twenty such puts one after another are each answered with their own refusal, never `unavailable` for want of a stream. (Code that replaces the language's own string methods fools only itself, as with the rest of the glue: what its put then hands over counts as arguments do.) A stream of the code's own counts against the 16 while it is open, that is until the host has read it to its end or it is cancelled: a put that ended, whatever its end, has given its stream back, so a request may make any number of puts of bytes or of long strings one after another (forty are tested). A stream the code ended itself (`__responseStreamEnd(id)`) that nothing has read is still open, since what was written to it is still held; the runtime's own `__nativeStreamCancel(id)` closes it. So that what the program remembers of them stays bounded, a request makes at most 16,384 streams of its own in all, open or closed: the next `__responseStreamCreate()` throws, and a put that would need it is `unavailable`. A put whose body is a `ReadableStream` of the code's own that is refused before its body is taken cancels that stream (its `cancel` is called) and reads it no further.

### The bounds

- **One call: at most 8 MiB** (8,388,608; exactly that is taken). A larger one is answered `{ error: { kind: "limit", limit: "arguments" } }`.
- **One request: at most 16 MiB in its calls not yet answered, and at most 1,024 calls not yet answered.** A call that would pass the first is answered `{ error: { kind: "limit", limit: "arguments" } }`; one that would pass the second, `{ error: { kind: "limit", limit: "calls" } }`.
- **The program: at most 256 MiB in the calls not yet answered of all requests.** A call that would pass it is answered `{ error: { kind: "unavailable" } }`.
- A call counts from the moment it is made until the host has let go of its arguments, and then no longer: that is when the call is answered, or, for a call whose request ended first, when the operation under way has ended (it is given up at the request's end: "Limits per request: When a request ends, what it left under way is ended"; until that ticket a statement outside a transaction was not cut and ran for at most its own time). So a request may make any number of calls one after another, each of 8 MiB. Calls made together all count until each is answered, whatever the answer will be: the engine is in a process of its own ("Each Application's code runs in a process of its own") and no call is answered at the moment it is made, so a call made while 1,024 of its request are not yet answered is `limit` `calls` even when the host would refuse it at once (a malformed call, an operation the host does not know). (Chosen by the agent when the engine got its own process. Before, such calls were answered as they were made and never counted; keeping that would put a second copy of the host's decisions into the engine process.)
- Each of the three is answered at once, never waited for, and is decided before anything else about the call: whatever the operation's name, known to the host or not, with or without a request in flight. Nothing of the operation runs, nothing reaches a database or a Storage Resource, and the call has **no Operation log entry** (as a malformed call has none). The program's log has its `host-call` record: `refused`, with the reason `limit` for the first two bounds and `unavailable` for the program's.
- A call past a bound does not end the request and does not count against it afterwards: the code may catch the answer and go on, and its next call within the bounds is served.
- The bounds are the same in the local run (`vibe dev`, `vibe request`).
- Through the SDK such an answer is the error any other `limit` or `unavailable` is ("The SDK"); the SDK adds nothing.

### Memory

A test may measure the program's resident memory.

- **What the host keeps for a request's calls is what is counted, not a multiple of it.** One request that gives the same string of 1 MiB to four hundred calls that wait (a `query` that sleeps; a request's CPU time does not allow many more of that size) has as many of them under way as its 16 MiB take and the others answered `limit`; the program's memory does not grow by more than 128 MiB for that request, where before this ticket it grew by more than 1 GiB.
- **A call too large is not copied.** The call's size is known from the Application's own memory, before any copy of it is made on the host's side; a hostile Application that makes calls of 20 MiB as fast as it can, in every request it is given, makes the program hold nothing for them beyond what the Application's own memory is allowed (64 MiB of heap for each request in flight).
- Many small values are not a way round: arguments of two million `0`s (4 MiB of text, 64 MiB by their values) are refused as too large without the program having built them.

### What this does not close

- **What a request's own memory may hold**: 64 MiB of heap for each request in flight. A request that builds large strings takes that much of the program whether or not it makes a call; the ticket "Limits per request".
- **Other ways the Application's code reaches the host with a value of its own size** (a printed line, a response's headers, timers, the natives of the runtime the platform does not serve): the tickets "Limits per request" and "No argument and no native of the runtime lets an Application stop the program", where what was read of them for this ticket is recorded.
- **A share for each Application of the program's 256 MiB**: it is first come, as the open files of Storage are; the ticket "Resources and Grants in full".
- The bounds are fixed numbers of the program; making them settable is the ticket "Limits per request".

## Outbound calls (ticket: Outbound calls: one platform-wide list of hosts, every call logged)

ADR 0020. An Application's code calls the outside with `fetch`, as code written for Workers does. Every such call is an operation: the host decides it from one list of hosts that the Platform administrators keep, makes the connection itself, and writes an Operation log entry. The list is empty in a new installation, so nothing leaves until an administrator says where to. This section replaces "Outbound `fetch` from Application code is refused (it rejects) until the ticket on outbound calls" ("The raw host interface").

### The list

One list for the installation, kept in the platform database. An entry is a host an Application may call:

| Entry | Means |
|---|---|
| `api.example.com` | that name, on port 443 |
| `api.example.com:8443` | that name, on that port (1 to 65535) |
| `*.example.com` | every name that ends with `.example.com` (one label or more before it; not `example.com` itself), on port 443; `*.example.com:8443` likewise |
| `203.0.113.7`, `[2001:db8::7]`, with or without a port | that address, called by its address |

- A name is given in any case and is kept in lower case; a name with letters outside ASCII is kept and answered in its ASCII form (`xn--`). It is 1 to 253 bytes, of one label or more (`localhost` is a name), each of 1 to 63 letters, digits and `-` (not first or last). A wildcard has at least two labels after `*.` (`*.com` is not taken). An address is written in its usual form only: a name whose last label is a number (all digits, or `0x` and hexadecimal digits: `127.1`, `0x7f.0.0.1`, `2130706433`, `010.0.0.1.8`) is not a name and is not taken, for a resolver may read it as an address the administrator did not mean; an IPv4 address has four parts in decimal with no leading zero. An entry given with `:443` is kept without it (it is the same entry). An entry is compared with a call's host and port exactly as kept: `api.example.com` does not allow `api.example.com:8443`, nor a name beneath it.
- At most 1,000 entries.
- `GET /v1/outbound-hosts`, by **anyone signed in**: `{ "hosts": [ { "host": "api.example.com", "added_by": "<user id>", "added_at": "<RFC 3339>" }, ... ] }`, in the byte order of `host`. The list is no secret inside the company: a Builder's Coding agent reads it to know what may be called.
- `PUT /v1/outbound-hosts/<entry>`, by a Platform administrator (the entry percent-encoded as a path segment; no body is looked at): `200` with `{ "host", "added_by", "added_at", "changed": true }`; an entry already there: the same with `changed` false and who added it first. A 1,001st: `409` `too-many` (an entry already there is answered as above also when the list is full).
- `DELETE /v1/outbound-hosts/<entry>`, by a Platform administrator: `200` with `{ "host", "changed": true | false }` (false when it was not there). The entry is read as `PUT` reads it: in any case, with or without `:443`, in either form of a name outside ASCII.
- Refused: not signed in `401`; not a Platform administrator `403` `not-an-administrator` (for `PUT` and `DELETE`, before anything else is looked at, as "Who is refused" of the administrators' API has it); an entry that is none of the table's, an empty one included (`/v1/outbound-hosts/`), `400` `malformed` for `PUT` and `DELETE` alike, the message saying what an entry is; any other method `405`. `/v1/outbound-hosts/<entry>` is an administrators' path whatever the method and the entry: someone who is not a Platform administrator is answered `403` `not-an-administrator` there before `405` and `400`. `/v1/outbound-hosts` itself takes `GET` only (`405` otherwise, for anyone signed in).
- **A change takes effect for every call decided after its `200`**, in every Application, with nothing deployed again; calls under way are not cut. The program holds the list: a call's decision reads no database and waits for none (with the platform database out of reach a call to a host not on the list is still refused `host-not-listed`, once the program has stopped waiting for its entry, and one to a listed host is refused `log-unavailable`, as a query is). The program's log has `{"event":"outbound-host-added" | "outbound-host-removed","host","by"}` for a change, and none when nothing changed.
- Each of the three is bounded as the administrators' requests are (10 seconds in the platform database, then `503` `unavailable`; "A write whose answer is lost" holds for the two writes: sent again, they answer `changed` false).
- **What the program holds is never more than the table holds.** A `PUT` or `DELETE` answered `503` may or may not have been made. From that moment the entry is not allowed (a call to its host is refused `host-not-listed`, and `GET` does not answer it), whichever of the two it was; the program then reads the list back from the platform database by itself (also when the administrator's request was given up before its answer, its connection closed), again and again until it has an answer, and from then on holds exactly what the table holds: within 5 seconds of the database answering again, with nothing sent again and no restart. So a host an administrator removed is not called after the removal's `503`, and a host whose adding was made is allowed once the program has read it back.
- A row of the table the program cannot read as an entry (written by another hand, or by a program with other rules) is not allowed and not answered; the program starts all the same and its log has `{"event":"outbound-host-unreadable"}` for it, without the row's text.

### What Application code does

```js
const answer = await fetch("https://api.example.com/v1/items?since=5", {
  method: "POST", headers: { authorization: "Bearer ..." }, body: JSON.stringify(item) });
```

- `fetch(input, init)` as the standard has it, with `method`, `headers`, `body` and `redirect` (`"follow"`, `"manual"`, `"error"`); a `Request` given as `input` is read for the same. It resolves with a `Response`: `status`, `statusText`, `headers`, `url` (the last address called), `redirected`, and a `body` that is a stream the host feeds as it comes from the other side, in chunks of at most 64 KiB. Nothing of an answer is in the Application's memory until its code reads it: `return fetch(url)` and `new Response(answer.body, ...)` pass the bytes from the other side to the client natively, as a stored file's body is passed ("Storage", "A file is a handle").
- `body` is a string, bytes (`ArrayBuffer`, a view), a `ReadableStream`, `URLSearchParams`, `FormData`, a `Blob`, or nothing. A stream is sent as it is produced (chunked); `request.body` and a stored file's `body` given as `body` go from their source to the other side natively. See "A call takes the remainder of a body" for the framing after a partial read. The others are sent with their `content-length`.
- **A refusal rejects.** Without the SDK the rejection is an `Error` with a property `refused`: `{ refusal: { reason, host }, fix }`, the same shape `env.VM.invoke` answers. With the SDK (`@vm/sdk` imported, as every Application made by `vibe new` has it) it is a `PlatformError` with `refused` `true`, `code` the reason, `detail` that `refusal` and that `fix`; one that escapes the handler is the `403` with `{ refusal, fix }`, as for any operation.
- **A failure rejects** with an `Error` with a property `failure`: `{ kind, ... }`; with the SDK a `PlatformError` with `refused` `false` (`code` the kind, `detail` the failure). The kinds are below.
- An answer of any status is an answer, not a failure: a `404` or a `500` of the other side resolves.
- Called with no request in flight: refused `no-request`.

### Who may call what

Decided by the host when the call is made, and again for every redirect it follows. Checked in this order; the first that applies refuses:

| Reason | When |
|---|---|
| `no-request` | No request in flight |
| `not-https` | The address is not `https:` (also `http:`), has a user or a password in it, or is not an address at all |
| `platform-itself` | The host is the installation's domain or a name beneath it (an Application calls another, or the API, through the front door of its own platform), whatever port |
| `host-not-listed` | No entry of the list allows the host and port |
| `address-not-allowed` | The host is, or its name resolves to, an address that is not of the public Internet (below) |
| `log-unavailable` | The Operation log entry cannot be written |

- `refusal` holds `reason` and `host` (the host and, when it is not 443, the port, as an entry would be written; for `not-https`, the host of the address as written, in lower case, with its port when one is written, and null when the address has no host); for a redirect also `redirected_from` (the host that sent it). `fix` is a sentence for a Coding agent: for `host-not-listed`, that only a Platform administrator can allow a host, the command they run (`vibe admin outbound add <host>`), and that `vibe outbound` shows what is allowed now; for `address-not-allowed`, that the platform does not call addresses inside the company's network or the machine itself, whatever the list says.
- **A stream given to a call that is refused is the call's all the same** (chosen by the agent, 2026-11-30; it says for a refused call what "Storage" says of a body given to `fetch`). When the refusal has an Operation log entry (`host-not-listed`, `platform-itself`, `address-not-allowed`, a refused redirect), a `ReadableStream` of the code's own given as the body is locked after the call's Promise has rejected, whatever its size: `stream.locked` is true, the code can neither read it nor give it to another call (a second `fetch` with it rejects with a `TypeError`: the body is a stream that was read or is locked), and nothing of it reaches any host. It does not depend on how much of the stream the platform had taken when the refusal came: a stream of 5 chunks and one of 64 chunks of 64 KiB end alike. A refusal that is known before anything is taken (`not-https`, an address that is none) cancels the stream, as it did before this sentence was written: it is not locked, a read of it by the code ends at once with no bytes and no error, and the platform takes nothing more from its source after the refusal, whatever the stream's size.
- **Addresses that are never called**, whatever the list says and also when a listed name resolves to one: loopback (`127.0.0.0/8`, `::1`), private (`10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`, `fc00::/7`), link-local (`169.254.0.0/16`, which holds the cloud's metadata address, and `fe80::/10`), the shared range `100.64.0.0/10`, `0.0.0.0/8` and `::`, multicast and reserved (`224.0.0.0/3`, `ff00::/8`), the ranges for documentation and benchmarks (`192.0.0.0/24`, `192.0.2.0/24`, `198.18.0.0/15`, `198.51.100.0/24`, `203.0.113.0/24`, `2001:db8::/32`), and an IPv6 address that carries an IPv4 one (`::ffff:0:0/96`, `64:ff9b::/96`, `2002::/16`), which is judged by the address it carries.
- **A name is resolved by the host, once for a connection, and the connection is made to an address that was checked**: a name whose answer changes between the check and the connection is not a way round. When any address a name resolves to is one that is never called, the call is refused, even if another of its addresses is not.
- Never called either, each judged whole: the other IPv6 forms made to carry or reach an IPv4 address (`::ffff:0:0:0/96`, `64:ff9b:1::/48`, Teredo's `2001::/32`), the old site-local range `fec0::/10`, and `192.88.99.0/24`. `--outbound-private` opens them as it opens the others: a range of their own form. An address judged by the IPv4 address it carries is opened by a range of its own form that holds it (`::ffff:127.0.0.1/128`) and also when that IPv4 address is in an opened range (`::ffff:127.0.0.1` with `127.0.0.1/32` opened).
- A name written with a trailing dot (`api.example.com.`) is not on the list, whatever the list holds (`host-not-listed`); the installation's own names are `platform-itself` with the dot too. An address whose host is more than 253 bytes is not an address at all: `not-https` with a null `host`, and no entry.
- **What the operator of the machine may open**: `vibe serve --outbound-private <range>` (an address or a range in CIDR form; at most 16 times) names addresses of the kinds above that may be called all the same, when the list allows the host. It is for an installation whose "outside" is partly inside (a gateway of the company's on `10.9.0.0/24`), it is set where the program is started and not by a Platform administrator, and without it nothing of the kinds above is ever called. A range that is not one: the program does not start, and says why. The program's `listening` record gains `"outbound_private": [ ... ]`, the ranges as given, `[]` without the option.
- A redirect (`301`, `302`, `303`, `307`, `308` with a `location`) is followed by the host when `redirect` is `"follow"` (as without it): to an `https:` address, decided as a call of its own, with an Operation log entry of its own. At most 5 are followed, then failure `limit` `redirects`. One that is refused rejects the whole `fetch` with that refusal. `authorization`, `cookie` and `proxy-authorization` are not sent on to another host or port. `303`, and `301` or `302` after a `POST`, go on as `GET` with no body; `307` and `308` send the method and the body again, which only a body that travelled with the call can do (a string whose JSON text is at most 64 KiB: the host keeps no body to send twice): for a stream, bytes or a longer string, failure `body-not-replayable`. A redirect whose `location` is not an address at all is refused `not-https` with `redirected_from` and a null `host`, and has no entry of its own. Every refusal at a redirect holds `redirected_from`, `log-unavailable` too. With `"manual"` the `3xx` is the answer; with `"error"` it is a failure `redirect`.

### What goes over the wire

- HTTP/1.1 over TLS 1.2 or 1.3, to the port of the address (443 without one). The other side's certificate is checked against the public authorities and those of `VIBE_CA_FILE` ("A company's own certificate authority"), for the host's name or address; a certificate that does not hold is failure `unreachable` (`why: "tls"`). No connection is kept for another call.
- The request has the method, the path and the query as given, `host`, the headers the code set, and the body with its framing. The platform adds `user-agent: vibe` when the code set none, and nothing else: nothing of the User, the Application, the request or the installation is sent unless the code sends it. `host`, `connection`, `content-length`, `transfer-encoding`, `upgrade`, `te`, `trailer`, `keep-alive`, `expect` and `proxy-*` are the platform's to set: given by the code, they are dropped. No `accept-encoding` is added, so an answer is as the other side sent it; code that asks for an encoding decodes it.
- Methods: `GET`, `HEAD`, `POST`, `PUT`, `PATCH`, `DELETE`, `OPTIONS`. Another: failure `malformed`.
- An answer's status and headers are given to the code as sent, but for the framing headers (`connection`, `transfer-encoding`, `keep-alive`), which are not. A `101` or any `1xx` as the final answer is failure `unreachable` (`why: "protocol"`).

### Failures

`{ kind, ... }`, after the call was allowed and its entry written:

| `kind` | When | Entry's `error` |
|---|---|---|
| `malformed` | The method is not one of the seven; a header's name or value cannot be sent; the address is longer than 8 KiB; the headers are more than 100 or 64 KiB together | (no entry: decided before the call is) |
| `unreachable` (`why: "dns" \| "connect" \| "tls" \| "protocol"`) | The name does not resolve; no connection within its time or it is refused; the certificate does not hold; the other side does not speak HTTP/1.1 | `unreachable` |
| `limit` (`limit: "time"`) | No answer's headers within 30 seconds of the decision | `time` |
| `limit` (`limit: "redirects"`) | A sixth redirect | `redirects` |
| `limit` (`limit: "headers"`) | The answer's headers are more than 100 or 64 KiB together | `headers` |
| `body-not-replayable` | A `307` or `308` to a call whose body was a stream, bytes, or a string of more than 64 KiB of JSON text | `body-not-replayable` |
| `redirect` | A redirect with `redirect: "error"` | `redirect` |
| `body-failed` | The call's own body failed before its end (a stream of the code's own errored, the request's body failed) | `body-failed` |
| `unavailable` | No place for the call within 5 seconds (below) | `unavailable` |

- An answer's body that stops before its end (the other side went away, sent less than its `content-length`, no byte for 30 seconds, more than the bound) fails the stream the code reads, and a client it was being passed to sees the connection end without a clean end, as for any body ("What an Application is handed"). It is never ended as if whole.
- A call ends with its request: when the request ends (its time, a disable, the client gone when the answer was being passed on), the connection is closed and what the program held for it is given back.

### The Operation log

- Every call, **and every redirect followed**, has one entry, written before a name is resolved or a connection made (so `log-unavailable` refuses, and nothing leaves), and completed when the answer's headers have come or the call has failed: `operation` is `fetch`; `resource` is null and `own_database` false; `actor` is `user`; `statement` is null; `rows` is null; `duration_ms` is the time to the answer's headers. Every entry gains **`host`**: for a `fetch`, the host called and its port when not 443, in lower case, as an entry of the list would be written; null for every other operation. Refused calls have theirs, with the `reason`. A `malformed` call and one with no address at all have none (they have their `host-call` record).
- **Nothing else of the call is recorded, anywhere**: not the path, not the query, not a header, not the body, not the answer's status or body. (A path may hold a secret as well as a query may: the address of an incoming webhook does.) The program's log has the `host-call` record with `operation` `fetch` and the decision, and no more of the address than `host`.
- `GET /v1/operation-log` takes `host=<host>` (an entry whose `host` is exactly this; 1 to 260 bytes, what a call's host with its port could be), combined with the others, and is indexed for it (an index of the entries that have a `host` only: the others pay nothing for it). `vibe admin operation-log --host <host>` passes it. In words, wherever entries are shown (the tool's `admin operation-log` and `local operation-log`, the Dashboard's Operation log), a `fetch` entry shows `→ <host>` where another shows its Resource.

### Bounds

- **Calls under way at once**: 8 for one request; the next waits its turn for as long as its request lasts (64 may wait; a call that waits has its Operation log entry already). A request has at most 72 calls not yet answered, whatever their outcome (a refused call counts until its entry is written and its refusal given): one more is answered `unavailable` at once, with no Operation log entry and one `host-call` record `refused` with reason `limit`, as a host call past its bounds is; nothing is kept for it. 256 under way in the program; a call that finds none free waits up to 5 seconds, then `unavailable`. The program has at most 4,096 calls decided and not yet ended, waiting ones included: one more is answered as the request's 73rd is. A call is under way from its decision until its answer's body has been read to its end, cancelled, or passed to the client and sent, and in any case until its request ends.
- **Time**: 10 seconds to resolve the name and make the connection, TLS included (`unreachable`, `why: "dns"` or `"connect"`); 30 seconds from the decision to the answer's headers, or until one second before the request's own time ends when that is sooner (`limit` `time`: the code is told while it can still answer); a body, in either direction, on which no byte moves for 30 seconds is failed, whoever is not taking it: the other side, the code, or the client an answer's body is passed on to (a call's own body that stalls fails the call `body-failed`); an answer's body the code still holds one second before its request's time ends is failed. An answer whose status and headers arrive while the call's own body is still being sent does not end the sending: the call is answered, and its own body goes on to its end, to its failure or to its request's end, as if the answer had not come yet. Everything ends with the request. A body the platform reads for the code (the request's own, a stored file's) and the code passes on is never ended as whole by its request's end: when the request ends before that body was read to its end, the other side of a call it was given to sees the body cut (the connection closed before the body's end, whatever way the body's length was said), never a clean end of fewer bytes than the body has; and a put it was given to lands nothing. The same holds of a request's body whose client goes away before it has sent it whole, however the client goes (it closes its side, or its connection is reset) and whether or not the body's length was stated: the body is never ended as whole. The code's read of it rejects, a put it was given to answers `body-failed` and lands nothing, and a call it was passed on to fails `body-failed` and its other side sees the body cut. (Until the ticket on limits per request the platform itself could close a connection under a request in flight, when the connection's 60 seconds passed ("What an Application is handed": the limit on one connection's life), and the request then lost its client. From that ticket the limit does not run while an Application's code is answering a request on the connection: "Limits per request: When a request ends, what it left under way is ended". A request in flight when a connection reaches its 60 seconds is served to its end, its body read whole.) At most 64 names are being resolved in the program at once, and at most 16 of them for one Application (so that one Application whose names do not resolve cannot take every place from the others), a lookup given up but not yet ended among them; a call that finds no room within its 10 seconds is `unreachable` with `why` `dns`.
- **Size**: an address of at most 8 KiB; at most 100 headers and 64 KiB of them, each way (of a call, those the code set, before the platform drops or adds any; of an answer, those the other side sent); a body of at most 5 GiB each way (past it the stream fails, `limit` `bytes`), never held whole: about 7 MiB of the program's memory for one request with a call under way, whatever its bodies' length (measured on a release build: 107 MiB for sixteen requests, each with one call passing 48 MiB on; under 10 MiB each is what the tests hold it to).
- **Names**: the host resolves a name with the machine's resolver, within the 10 seconds; at most 16 addresses of a name are looked at.
- The way from the platform's `fetch` to the host is not an interface. Code that reaches it with arguments of its own making (a stream that is not its own or was taken already, a mode that is no mode, the headers the platform sets itself) gets nothing a `fetch` would not have given it: a refusal, `malformed`, or the header dropped; the program goes on.
- The bounds of "A host call's arguments are bounded" do not apply to a `fetch`: its body is a body, and its address and headers have the bounds above. One of them stands behind these all the same: what the platform's glue hands the host for one `fetch` (the address, the headers, a short string body) is at most 8 MiB, and a `fetch` past that fails `limit` `arguments` before anything of it is looked at.

### The tool

```
vibe outbound [--json]
vibe admin outbound add <host> [--json]
vibe admin outbound remove <host> [--json]
```

- All three need a sign-in (`4`) and keep "The tool: Every command". `vibe outbound` prints the list: with `--json` the API's answer; in words one line an entry (`<host>   added by <user id> on <date>`), or, with none, that no host may be called and that a Platform administrator allows one with `vibe admin outbound add <host>`. `vibe --help` names it; `vibe admin --help` names `outbound`.
- `add` and `remove` print the API's answer with `--json`; in words that Applications may now call `<host>` (or might already), or may no longer (or could not before), and that it holds from the next call on. An entry the API would not take is the tool's own exit code `2` before anything is asked. `not-an-administrator`: exit code `3`.
- `add` asks for no confirmation; it says in words, for a wildcard, that every name beneath it is allowed.

### The Dashboard

- `GET /admin/outbound`, for Platform administrators (as every page of "The Dashboard for Platform administrators": who may, the way in, the theme). It is a fifth section of the administrators' navigation: `nav[data-vm-admin-sections]` has from this ticket on five links, the fifth `a[data-vm-section="outbound"]`, named "Outbound", to `/admin/outbound`, after "Resources" and before "Installation", on every page that has the navigation; what "The Dashboard for Platform administrators" says of the four holds for the five: the list, one row an entry (`[data-vm-outbound-host="<host>"]`, with who added it and when), and with none an empty state that says nothing can be called and gives the command. It is read-only: no form; an entry is added and removed with the tool (`vibe admin outbound add`, `remove`).
- The Operation log page shows a `fetch` entry's host as above and takes `host` among its filters.

### The local run

- In `vibe dev` and `vibe request` the list is the project's own: `vibe.dev.json` may hold `"outbound": { "hosts": [ "<entry>", ... ], "private": [ "<range>", ... ] }` (both optional; entries and ranges as above; at most 1,000 and 16). Without it nothing may be called, and the refusal's `fix` says that locally the list is `outbound.hosts` in `vibe.dev.json`, and that in an installation it is the Platform administrators' (`vibe outbound`). A file whose `outbound` is not that shape: `test-users-file`, as any other fault of the file.
- Everything else is the same: the decision and its order (`platform-itself` is the local run's own address), the addresses never called but for `private`, the entries in `vibe local operation-log` with their `host`, the bounds. A local run really calls the hosts its file allows: the file is the Builder's, on the Builder's machine. If the local list cannot be made what the file says (a host that cannot be added or taken out), the run stops with that error and does not run with another list.
- `vibe pull` does not write `outbound`, and `vibe check` and `vibe deploy` say nothing of it: an Application does not declare the hosts it calls (the spec: one list for the platform in Milestone 1).

### The instruction file

`AGENTS.md` of a new project (`vibe new`) says, in one short paragraph: that `fetch` to the outside is allowed only to hosts the Platform administrators listed, over `https`; that `vibe outbound` shows them; that a call elsewhere rejects with a `PlatformError` whose `code` is `host-not-listed`, which the agent reports to the Builder rather than works around; and how to allow a host for the local run.

### What this does not close

- **An egress proxy** (a company that lets nothing out but through one), **client certificates**, HTTP/2, WebSockets to the outside, and connections kept for a next call.
- **Giving a call up from the code** (`signal`, `AbortController`): the runtime has neither. A call ends by its own bounds and with its request.
- **Rules per Application** (this Application may call that host, another may not), **secrets** the platform keeps and adds to a call so that the code never holds them, and named HTTP clients: Milestone 2 (the spec, "Out of Scope"). In Milestone 1 a credential for the outside is in the Application's own code or database, which its Contributors can read.
- **What is sent to a listed host** is the Application's affair: the list says where data may go, not which data. An administrator who lists a host that takes uploads from anyone has opened that door to every Application.
- **A share for each Application** of the program's 256 calls: first come; the ticket "Resources and Grants in full".
- **Several Applications whose names do not resolve**: four of them, each with its 16 lookups hanging, take the program's 64 places, and the calls of the others are `unreachable` `dns` while that lasts. The system's resolver cannot be given up once it was asked; a resolver of the platform's own, with a time of its own for each question, would close this.
- A listed host that itself fetches an address given to it (an open relay) reaches where the platform would not: the list is the administrators' judgement of the host.
- DNS answers are the resolver's: the platform checks the addresses it is given and connects to those, and does not validate DNSSEC.

## Resources and Grants in full

The ticket "Resources and Grants in full: credentials encrypted, revoking, listing". A Platform administrator finishes what they do with Resources: a shared database's logins are kept sealed under the installation's key and are checked when they are supplied; a Resource's logins can be replaced and the Resource removed; Grants are set, changed, revoked and listed.

This section is written in stages, as the ticket is built. **Stage one: what is sealed, and what the program does at start. Stage two: what a Platform administrator does with a Resource** (registering a database with its logins checked, replacing them, changing a Resource, showing and changing a Storage Resource's location, removing one, listing them), on the platform's API and in the tool. **Stage three: Grants in full** (the answer of a Grant set says what it changed, a Grant is revoked, who set a Grant and when, the Grants of a Group, the tool's commands for Grants, and on the Dashboard a page for each Resource where its Grants are given, changed and revoked). **Stage four: a share for each Application of what the program holds** ("An Application's share of what the program holds"). It builds on "Resources and Grants", "Pulling a Resource's structure", "Storage", "The Application's own database", "A write whose answer is lost", "What Platform administrators see and stop", "The tool signs in through the browser, and OIDC is connected from the tool: The installation's key" (ADR 0018) and ADR 0021.

### What is sealed, and under which key

The key is the installation's key of ADR 0018, `VIBE_SECRET_KEY`, in the environment of `vibe serve` and nowhere else; this ticket adds no second key and no other place for it.

- **A shared database's connection** (`connection` of `POST /v1/resources`: host, port, database, and each login's role and password) is kept in the platform database only as a sealed value (AES-256-GCM, a key made from the installation's key for this use alone, as "The installation's key" says of the OIDC client secret). Host, port, database and roles are sealed with the passwords, not only the passwords.
- **The sealed value belongs to its Resource's row.** It does not open when copied to another Resource's row (or when its Resource's name or id is not the one it was sealed for). A person with write access to the platform database cannot make one Resource reach another's database by moving what is stored.
- **An own database's role passwords** (`platform_password`, `runtime_password` of `own_databases`, and the older `owner_password` where a row still has one) are kept the same way, each bound to its Application's row.
- A Storage Resource's `location` is not a credential and is not sealed. It is stored as before.
- What is already sealed (the OIDC client secret, sessions', tool credentials' and tool sign-ins' refresh tokens) is as before.

**A dump of the platform database holds no usable credential.** A test registers a database Resource whose host, port, database, two roles and three passwords are recognisable strings, makes an Application with an own database, reads every column of every table of the platform database as the Postgres administrator (a `bytea` column also as hex), and finds none of the recognisable strings, whole, or as hex or base64 of them, and no run of 64 lower-case hex digits in `own_databases` (the form an own database's password had before this ticket).

**Nor does a statement the program sends to the platform database carry one.** The values are sealed in the program, before the statement is built, so the parameters of `INSERT INTO resources` and `INSERT INTO own_databases` (and of every statement that writes them later) are sealed bytes. With statement logging fully on in the platform database (`log_statement = all`, `log_min_duration_statement = 0`, parameters logged whole, also on error: the harness's `server_log::log_everything`), the server log after a registration and an own database's first Version holds none of the recognisable strings above and no run of 64 lower-case hex digits in a statement that names `own_databases`. (The shared database's own server log sees what Postgres is always sent: SCRAM messages, never a password. The verifiers sent to an own database's Postgres are as before: `docs/research/what-postgres-sees.md`.)

### At start

All of this is read at start, and written to the program's log; none of it stops the program from serving ("Serving: Starting and stopping" keeps its start-up failures: a key that is set to anything but 32 bytes in base64 is still one).

- **With the key, and sealed values that open**: nothing is said; each database Resource is served as before.
- **A platform database from before this ticket** (a Resource whose stored connection is not sealed, an own database with a password in clear): at the first start with the key, the program seals each of them in place, one Resource or Application at a time, in a transaction of its own that holds the row by its lock from reading it to writing it, and writes one record `{"event":"credentials-sealed","resources":<n>,"own_databases":<n>}` when it has done, and `{"event":"credentials-sealed-old-copies","message":"..."}` whose message says that earlier copies of the clear values remain in backups and in the database server's old files, and that logins of shared databases should be changed there and replaced here (`vibe admin resource logins`). Afterwards no column of the platform database holds a clear one (the dump test above, run on a database made by the previous program). The statements of the sealing carry no clear value either, as a parameter or in their text (a row is held by its lock while it is sealed, not compared with what it held): the server log test above holds for a start that seals. Starting again changes nothing and writes neither record. An interrupted sealing leaves each row either sealed or as it was, and the next start finishes it. It is done before `listening` and ends within 15 seconds of the program's first log record for 1,000 Resources and 1,000 own databases; a row that cannot be sealed in time, or whose sealing fails, is left as it was, and the program serves it as below; the others are sealed all the same, and one record `{"event":"credentials-sealing-incomplete","resources":<n>|null,"own_databases":<n>|null}` says how many of each are still in clear (a row whose sealing was being written when the time ran out may be counted there though it was sealed); `credentials-sealed` counts what this start sealed. A row that another session holds (its lock) is not waited for longer than a second at a time: the sealing goes on with the next and comes back to it while its time lasts. A Resource or an own database still in clear though the program has the key is not served, with `"problem":"not-sealed"`, until a later start seals it. The 15 seconds hold everything the sealing does, finding the rows too: when the rows could not be found or counted in that time, the record is written all the same with `null` for a number it does not know, and what is still in clear is served as above.
- **Without the key** (`VIBE_SECRET_KEY` not set): the program serves all the same. Every database Resource, and every own database, is **not served**: the log has one record `{"event":"resource-unusable","resource":"<name>","problem":"no-secret-key"}` for each Resource and `{"event":"own-database-unusable","application":"<name>","problem":"no-secret-key"}` for each own database, at start and then at most once a minute for each while it lasts; no Resource's logins are opened. Storage Resources, Grants, outbound calls, sign-in as the stand-in and everything that holds no sealed login work as before; an Application serves every request that does not use its own database. No own database is made without the key: a first Version, which makes one with or without migrations ("The Application's own database"), is `409` `no-secret-key` and nothing of it is kept, so an Application made without the key has no Version until the program has one. (A Resource whose connection is still in clear is not served either: without the key it cannot be sealed, and the clear value is not used.)
- **With another key than the one the values were sealed under** (or a value that was moved to another row): the same, with `"problem":"does-not-open"`, for the Resources and own databases whose values do not open; those that do open are served.
- What "not served" means, for a database Resource:
  - An operation that is allowed (every refusal before the check of a Grant is given as ever, and the check of the Grant too: `no-grant` for a User without one, `grants-unknown` while the program does not know the Resource's Grants, which it does not while another session holds the Resource's row, "A write whose answer is lost") fails `{ error: { kind: "unavailable" } }`, and its Operation log entry is `failed` with `error` `unavailable`. Nothing is sent to any database. This is what "Storage: When the directory cannot be used" does for a directory that cannot be used. The Coding agent's `fix` is not needed: it is not the Application's fault.
  - `GET /v1/resources/<name>/structure`: `503` `structure-unavailable`, its Operation log entry `failed` with `error` `unavailable`.
  - `GET /v1/resources` and `GET /v1/resources/<name>` still list it (a Resource's existence, description and whom to ask are visible to all); `GET /v1/admin/resources` says why it is not served.
  - **Replacing its logins serves it at once**, with no restart, when the program has the key ("Replacing a Resource's logins").
- **An own database that is not served** (no key): a request that would use it fails as an operation on a Resource does (`unavailable`); a Version sent to it, with or without migrations, is `503` `unavailable` and is not recorded (the platform reads what was applied to an own database before it records a Version). With another key (`does-not-open`) the program does not wait for the right one: the roles' passwords are the platform's to choose ("An Application's own database": it chooses them and sets them on the roles as the platform's own role), so at the next use of that own database (a request that uses it, or a Version sent to it) it chooses new ones, sets them, seals them, and writes `{"event":"own-database-passwords-replaced","application":"<name>","reason":"does-not-open"}`; nothing of the Application's data or Change history is touched. A replacement that fails (the platform database or the roles cannot be written) is tried again at a later use, at most once in 10 seconds for one own database; the use that found it failing is `unavailable`.
- Registering or changing a database Resource without the key: `409` `no-secret-key`, nothing registered or changed; the message says to start the program with `VIBE_SECRET_KEY`. Storage Resources do not need the key.
- `vibe serve --help` says that `VIBE_SECRET_KEY` seals Resources' logins and own databases' passwords.
- **The local run** (`vibe request`, `vibe dev`) keeps a key of its own, made at its first run: 32 random bytes in base64 in `.vibe/local/secret-key`, mode `0600`, never printed, never read from the environment; `.vibe/local/` is the Builder's own state ("The local loop"), a link there is `local-state` as for any other name, and `vibe local reset` leaves the file in place. So the local platform database seals as an installation's does, and no Builder has to set a variable to run. (The local databases hold only test data.)

### Who may

- Everything of stage two that writes a Resource, and every request under `/v1/admin/`, is for Platform administrators only, as "What Platform administrators see and stop: Who may" says. `POST /v1/resources` already is. These are administrators' paths whatever the method, the path's name and the body: `PUT /v1/resources/<name>/connection`, `PUT /v1/resources/<name>/location`, `PATCH /v1/resources/<name>`, `DELETE /v1/resources/<name>`, `GET /v1/admin/resources` and `GET /v1/admin/resources/<name>`. Anyone else is `403` `not-an-administrator`, the same answer for every one of them, before `404`, `405` and `400`; only `too-large` comes before it, as on every path of the API ("The platform's API"; "What Platform administrators see and stop: Who is refused"), and on these paths `too-large` is past 64 KiB for everyone. A `<name>` that no Resource could have is `404` `not-found` on each of them, as a name no Resource has.
- **`/v1/resources/<name>` is one path with two kinds of request**: `GET` is for every signed-in User as before; `PATCH` and `DELETE` are administrators' (someone who is not a Platform administrator is `403`, not `405`); every other method on it is `405` `method-not-allowed` for anyone signed in. `/v1/resources/<name>/connection` and `/v1/resources/<name>/location` take `PUT` only (`405` otherwise, after the administrators' check). `/v1/admin/resources` and `/v1/admin/resources/<name>` take `GET` only.
- A Contributor, and the Resource's `owner`, are refused as anyone else (the owner is recorded only).
- `GET /v1/resources`, `GET /v1/resources/<name>` and `vibe resources` stay for every signed-in User and answer as before. `GET` and `POST /v1/resources/<name>/grants` stay administrators' requests.
- **Stage three's paths** are administrators' paths the same way, whatever the method, the names and the body: `/v1/resources/<name>/grants/<group>` (`DELETE` only) and `/v1/admin/grants` (`GET` only). Anyone else is `403` `not-an-administrator` before `404`, `405` and `400`; `too-large` is past 64 KiB on them, and on `POST /v1/resources/<name>/grants` from this stage on.

### Registering a database, checked

`POST /v1/resources` for `kind` `postgres`, as "Resources and Grants" and "Pulling a Resource's structure: The structure login" give it, with these changes.

- **Every login supplied is connected before anything is stored.** The program connects to the database as the read login, the write login and the structure login that were given (the same way an operation connects: `host`, `port`, `database`, the role and its password, as given), all of them at the same time, and on the read and the structure login sends the probe below. Nothing is stored, and no lock on the platform database is held, while it connects.
- **A login that cannot be used refuses the registration**: `422` `login-failed`, nothing stored, with, beside `reason` and `message`, `"failed": [ { "login": "read" | "write" | "structure", "why": "<why>" }, ... ]` naming **every** login that failed, in the order read, write, structure. `why` is:

  | `why` | When |
  |---|---|
  | `unreachable` | The name does not resolve, or nothing answers at host and port, or the connection is refused or cut |
  | `refused` | The server refused the role or its password, or the role may not connect to that database |
  | `no-such-database` | The server has no database of that name |
  | `timed-out` | No answer within the check's time (below) |

  A server that answers in another way (too many connections, a server that is starting) is `unreachable`. **No way round**: there is no option that stores a Resource whose login failed. The message says which login and what to do (look at the role and its password at the database; look at host and port). **No message, answer or log record holds the host, port, database, role or password**; `login` is one of the three words and nothing else of the login is said.
- **The probe** is one statement of the program's, with values as parameters, on the read login and on the structure login, that reads `pg_catalog` and nothing else, in a read-only transaction, as "Pulling a Resource's structure: What a pull reads" says of every statement of a pull: no table, view or function of the shared database's own, no row, no statistics, no `information_schema`. It reads `pg_roles` (the one row of the login), `pg_class`, `pg_namespace`, and asks Postgres what the login may do with `pg_has_role`, `has_table_privilege`, `has_any_column_privilege`, `has_sequence_privilege`, `has_schema_privilege` and `has_database_privilege`, each a function of `pg_catalog`. Every one of them can be asked by a role that is not a superuser, about itself. With statement logging fully on in the shared database, the server log shows it. Nothing of its answer is kept but what the answer of the API says.
- **A read login that is able to write is a warning, not a refusal.** The answer is `201` and has `"warnings": [ { "reason": "read-login-can-write", "login": "read", "evidence": [ "<kind>", ... ], "message": "..." } ]` (`[]` when there is none). The login is able to write when any of these holds; `evidence` names the kinds that do, each once, in this order, and no table, schema or role's name:

  | Kind | The login |
  |---|---|
  | `superuser` | is a superuser (`pg_roles.rolsuper`) |
  | `membership` | is a member, directly or through other roles, of `pg_write_all_data`, `pg_execute_server_program` or `pg_write_server_files` (`pg_has_role(..., 'MEMBER')`; a role the server does not have is not looked for) |
  | `table` | holds `INSERT`, `UPDATE`, `DELETE` or `TRUNCATE` on a table, partitioned table or view, or `INSERT` or `UPDATE` on a column of one, of a schema that is not Postgres's own (`pg_catalog`, `information_schema`, `pg_toast`, any `pg_*`) |
  | `sequence` | holds `UPDATE` on a sequence of such a schema |
  | `schema` | holds `CREATE` on such a schema, or on the database |

  The message says that `query` runs in a read-only transaction whatever the login may do, so that nothing is written through it, and that a login that cannot write is what "Writing to a shared database: The login is the boundary" asks for. A server that grants `CREATE` on `public` to everyone (Postgres before 15) shows `schema` for every read login: the message is the same.
- **A structure login that is able to read rows is a warning too**: `{ "reason": "structure-login-can-read", "login": "structure", "evidence": [ ... ], "message": "..." }`, with `evidence` from `superuser`; `membership` (`pg_read_all_data`, `pg_read_server_files`, `pg_execute_server_program`); `table` (`SELECT` on a table, partitioned table, view or materialized view of such a schema, or on a column of one). The message says that the structure login is there so that pulls never use a login that can read rows.
- **A read login that reaches no table is a warning too**: `{ "reason": "login-sees-no-table", "login": "read", "message": "..." }` when the database has a table, view or materialized view outside Postgres's own schemas and the read login holds a privilege on none ("A login limited to some tables": nothing is listed in a pull, and no query reaches anything unless the write login does). The structure login holds nothing, by design, and is never warned about it.
- **A probe that does not finish in its time** does not refuse: the login connected, and the warning is `{ "reason": "probe-incomplete", "login": "read" | "structure", "message": "..." }` (the warnings `read-login-can-write`, `login-sees-no-table` and `structure-login-can-read` are then not said for that login).
- Nothing is installed in the shared database and no role is changed there, as ever. The server has seen, from the program, the three connections and the probe, and nothing else.
- **Order of refusals** (after `too-large`, `not-an-administrator` and `method-not-allowed`): `400` `malformed` and `400` `invalid-name`; then `409` `no-secret-key` ("At start": the program has no key); then `409` `name-taken` and `409` `too-many` (a 1,001st Resource); then the checks, `422` `login-failed` or `503` `busy`; then the platform database's `503` `unavailable`. A refused registration leaves nothing.
- **What the fields take** (`400` `malformed`, the message naming the field, as ever never what was sent): `description` at most 2,048 bytes; `owner` and `contact` 1 to 256 bytes; none of the three with a control character other than a line end in `description`; `host` 1 to 253 bytes; `database` and each `role` 1 to 63 bytes; each `password` 1 to 1,024 bytes; none of these with a NUL; `port` 1 to 65535. The request's body is at most 64 KiB (`413` `too-large` past it; every other request of the API keeps the 16 MiB of "The platform's API"). These bounds hold for `PUT .../connection` and `PATCH` below too, and are asked of what is written, not of a Resource registered earlier.
- The answer's members are as before and **`"warnings": [...]` is always there**. A registration of a Storage Resource is as "Storage: Registering a Storage Resource" gives it, with `"warnings": []`. No answer, log record or error message holds a Resource's password, nor its host, port, database or role.
- The program's log gets `{"event":"resource-registered","resource","kind","by"}`; for each login that failed, `{"event":"resource-login-failed","resource","login","why"}`; for each warning, `{"event":"resource-login-warning","resource","login","reason"}`; and never a part of a connection.

### Replacing a Resource's logins

`PUT /v1/resources/<name>/connection`, by a Platform administrator, for a database Resource:

```json
{ "host": "...", "port": 5432, "database": "...",
  "read": { "role": "...", "password": "..." },
  "write": { "role": "...", "password": "..." } | null,
  "structure": { "role": "...", "password": "..." } | null }
```

- **Each member is optional**; one that is left out stays as it is. `write` or `structure` set to `null` removes that login: the Resource then has none, as if it had been registered without. `read` cannot be removed (`null` is `400` `malformed`). A login that is given gives its `role` and its `password`: a new password for the same role is given with the role. At least one member must be given; a member the body does not have (`name` and `kind` included) is `400` `malformed` and nothing is changed; the fields take what "Registering a database, checked" says.
- **What is connected**: every login given and, when `host`, `port` or `database` is given, every login the Resource will have afterwards, those left out included (the program has their passwords). The same refusal `422` `login-failed` and `503` `busy`, the same `failed`, the same warnings in a `200`; nothing is changed when it is refused.
- **A Resource that is not served** ("At start") has no logins the program can read: `no-secret-key` is `409` `no-secret-key` and nothing is changed, as for any change of a database Resource. A Resource whose problem is `does-not-open` or `not-sealed`, when the program has the key, takes **a whole connection and nothing less**: `host`, `port`, `database` and `read` must all be given (`write` and `structure` are what is given, or none); otherwise `409` `connection-incomplete`, naming what is missing, and nothing is changed. A connection that passes the checks is sealed under the key the program has, stored in place of what was there, and the Resource is **served at once, with no restart**: its operations, pulls and listing are as of a Resource that was always served, and the records `resource-unusable` stop.
- Answers `200` with the Resource as `GET /v1/admin/resources/<name>` gives it ("Listing, for administrators") and `"warnings": [ ... ]`. `404` `not-found` for no such Resource, `409` `wrong-kind` for a Storage Resource (the message says its place is changed with `location`).
- **Two replacements at once**: each is made on the logins it found, and if the Resource's logins changed between its finding them and its writing, it is `409` `changed-meanwhile`, nothing is changed, and it can be asked again. The checks never hold a lock; the write is one transaction that takes the Resource's row lock first ("A write whose answer is lost").
- **It takes effect for every operation sent after the `200`, in every Application, with nothing deployed again.** An operation that is sent to the shared database after the `200` is sent with the new logins; none is sent with a login that was replaced or removed. What was sent before finishes as it was, bounded as "Operations on a shared database" and "Transactions" bound it: a statement is ended at 10 seconds, a transaction stays open at most 10 seconds, a request lasts at most 30. **The connections opened under the old logins are closed**: idle ones at once, the others when their operation ends, and none is used again. A test sees it on the shared database: 15 seconds after the `200`, the old role has no session there (`pg_stat_activity`, read by the test as the shared database's administrator); and an operation made after the `200` succeeds although the test changed the old role's password, or dropped the role, before it replaced the logins.
- **Removing the write login ends writes**: after the `200`, `execute` on the Resource is `{ error: { kind: "read-only-resource" } }` ("Writing to a shared database"), and `tx.begin` with `access: "write"` the same, for every Application; a transaction already open with the old write login may finish, within its 10 seconds.
- **Untouched**: the Resource's Grants, the Declared access of Versions, the Operation log's entries. The structure a pull answers follows "A login limited to some tables": another login may see other tables.
- The program's log gets `{"event":"resource-logins-replaced","resource","members":["host","read","write","structure"],"by"}` (the names of the members changed, never what they hold).

### A login limited to some tables

Story 17: the Platform administrator narrows what a Resource exposes with ordinary Postgres privileges on the logins they supply, and the platform installs nothing in the shared database. **One list decides both what a query can touch and what a pull shows: what the Resource's logins can reach.**

- **Queries.** An operation as a login that holds privileges on some tables only reads and writes those: a statement that names another table fails in the database, `{ error: { kind: "database", code: "42501", message } }` (`insufficient_privilege`), and its Operation log entry is `failed` with `error` `42501`. Nothing in the platform adds to this or takes from it. (This is what "Operations on a shared database" and "The login is the boundary" already give; it is listed so that a test holds it.)
- **Pulls.** A pull lists a table, partitioned table, view or materialized view when **the Resource's read login or its write login holds a privilege on it or on one of its columns**: `SELECT`, `INSERT`, `UPDATE`, `DELETE` or `TRUNCATE` on the relation, `SELECT`, `INSERT` or `UPDATE` on a column, whether held directly, through membership of another role or through `PUBLIC`, as Postgres itself answers. The login that pulls (the structure login when the Resource has one, else the read login; never the write login) asks Postgres about those roles **by name**, `has_table_privilege(<role>, <relation>, <privileges>)` and `has_any_column_privilege(<role>, <relation>, <privileges>)`, functions of `pg_catalog` that a role that is not a superuser, and that holds no privilege on any table, may ask about another role (so "What a pull reads" still holds). The roles are looked up in `pg_roles` first: a role the server no longer has holds nothing, and the pull does not fail for it. **The structure login needs no privilege on any table**, as before; what it holds plays no part in what is listed.
  - A relation that neither the read login nor the write login holds a privilege on is not in the definition, the fingerprint or `unsupported`, as if the database did not have it.
  - **All the columns of a listed table are listed**, whichever columns a login holds a privilege on: a column privilege decides that the table is listed, not which columns.
  - **An enum type** is listed when a listed column uses it, as before.
  - **A foreign key to a table that is not listed because no login reaches it** is left out of the definition **and of the fingerprint**, so that nothing of a table the logins do not reach is in either. (A foreign key to a partition keeps what "The definition" says of it.) A primary key and a unique constraint are of their own table and are listed with it.
  - **A database of which the logins reach nothing** gives the module with no table and a fingerprint of its own: not an error.
- **What was hidden is counted.** The answer of `GET /v1/resources/<name>/structure` gains `"hidden": <n>`: how many tables, views and materialized views outside Postgres's own schemas, partitions not counted, are in the database and are not listed because neither login holds a privilege on them (a count from `pg_class`; no name). `vibe pull` prints `"hidden"` with `--json`, and without it, when `n` is not 0, a line saying that `n` relations are not shown because none of the Resource's logins can reach them, that code written against one of them will not type-check, and to ask the Resource's `contact`. `hidden` is not part of the fingerprint. A Storage Resource's pull ("Pulling a Storage Resource, checking and deploying") has no `hidden`.
- **The fingerprint** is of the structure as the Resource's logins reach it, whichever login pulled it: "the same structure gives the same fingerprint, whichever login pulled it" stands as it is. Pulling with the read login, or with a structure login that holds nothing, gives the same definition and the same fingerprint.
- **What follows for a project pulled before, and for an installation that is upgraded** (read in `crates/vibe/src/tool/deploy.rs`, `crates/vibe/src/api/` and `crates/vibe/src/registry/`: the installation makes the fingerprint; the tool copies it from the pull's answer and a deploy sends it with the Version, where it is stored and answered; nothing compares it with another):
  - **Nothing changes for a structure login**, and nothing for a relation that a login of the Resource can reach: the same pull, the same bytes, the same fingerprint.
  - **A relation that no login of the Resource can reach is no longer listed.** Code written against it already failed `42501` when it ran; it now fails the type-check at the next `vibe pull` or `vibe deploy` (a deploy pulls each declared Resource again: "Deploying", step 5; the pulled files change, `changed` true, with the note `structure-updated`, and the checks end the deploy with `check-failed` naming the Resources whose structure changed). A project whose code uses no such relation deploys as before.
  - **A Version that is serving is not touched**: its recorded `structures` stay as they are.
- **A test** makes a shared database with tables `incidents`, `audit` and `payroll`. It registers it with a read login holding `SELECT` on `incidents` only, a write login holding `INSERT` on `audit` only, and a structure login holding nothing. A pull lists `incidents` (all its columns) and `audit` and not `payroll`; `hidden` is 1; a foreign key from `incidents` to `payroll` is in no definition and no fingerprint; a `query` of `payroll` as the read login fails `42501`, and a `query` of `incidents` runs. The same Resource registered without the structure login (the read login pulls) gives the same definition and the same fingerprint. Granting the read login `SELECT` on `payroll` at the shared database makes the next pull list it, with no change to the Resource. A role that is dropped at the shared database holds nothing: the pull lists what the other login reaches and does not fail. A registration whose read login holds a privilege on no table has the warning `login-sees-no-table`.

### Changing a Resource's description, owner and contact

`PATCH /v1/resources/<name>`, by a Platform administrator, with `{ "description"?, "owner"?, "contact"? }`: at least one of the three, each as registration takes it (`400` `malformed` otherwise); another member, `name` and `kind` included, is `400` `malformed` and nothing is changed. Answers `200` with the Resource as `GET /v1/admin/resources/<name>` gives it. `404` `not-found` for no such Resource. From the `200` on, a `no-grant` refusal names the new `contact` ("Who is allowed"), and `GET /v1/resources` shows all three. Works on a Resource that is not served, and on a Storage Resource. The program's log gets `{"event":"resource-changed","resource","fields":["contact"],"by"}`.

### A Storage Resource's location

- `GET /v1/admin/resources` and `GET /v1/admin/resources/<name>` show a Storage Resource's `location` (`{ "backend": "directory", "directory": "<path>" }`) to Platform administrators and to nobody else: it is in no other answer, message or log record ("Storage: Registering a Storage Resource" says none holds the directory's path; this is its one exception).
- `PUT /v1/resources/<name>/location`, by a Platform administrator, with `{ "backend": "directory", "directory": "<path>" }`, for a Storage Resource. The directory is checked as at registration, in the same order and with the same refusals, statuses and reasons (`storage-not-configured`, `outside-storage-root`, `directory-link`, `directory-missing`, `not-a-directory`, `directory-not-writable`, `directory-unusable`, `directory-in-use`, `unavailable`), **except that the Resource's own directory, whatever is inside it, is not "another Resource's"**. Registrations and changes of directories are decided one after the other, each seeing the ones decided before it, as registrations are. A database Resource: `409` `wrong-kind`. The body takes what "Registering a database, checked" says of sizes; a `backend` that is not `directory` or a `directory` that is not a string: `400` `malformed`.
- **The same directory again** is `200` with `"changed": false`, and writes nothing: no row, no file, no log record.
- **Files are not moved.** Answers `200` with `{ "resource": "<name>", "location": { ... }, "changed": true, "files_moved": false, "message": "..." }` (`message` a member of the answer, beside the others), and the message says that the files of the old directory stay where they are, and that the new directory must hold the files the Resource is to have. From the `200` on every operation on the Resource uses the new directory; operations and open bodies of the old one finish there.
- **What is on the directories.** Before it stores the change the program writes `.vibe-resource` and `.vibe-staging/` in the new directory (as a registration does; a `.vibe-resource` naming this same Resource is taken). After the change it removes the old directory's `.vibe-resource` and an empty `.vibe-staging/`, never a file of the Resource, and waits for that at most 5 seconds (past it, or if it fails, it is left, and the next registration of that directory says `directory-in-use` until the file is removed by hand). **A change that is refused or given up leaves nothing in the new directory**, as a registration does, and changes nothing in the old.
- The program's log gets `{"event":"resource-location-changed","resource","by"}`, never the path, once the change is in force: before the old directory is cleaned, and also when the request is given up meanwhile.
- The `directory` is taken as a registration takes it (one `/` at its end is dropped, and no more): the Resource's own directory written with two is refused as any path with an empty segment.

### Removing a Resource

`DELETE /v1/resources/<name>`, by a Platform administrator, no body (a body is not looked at):

```json
{ "name": "marketing", "kind": "storage", "grants_removed": 3,
  "declared_by": [ { "application": "incident-board", "version": 3, "access": "write" } ],
  "declared_by_more": 0, "directory_cleaned": true | false | null }
```

- The Resource and its Grants are removed in one transaction that takes the Resource's row lock first ("A write whose answer is lost"). `404` `not-found` for no such Resource, also when it is asked again after a `200`. It works on a Resource that is not served.
- **From the `200` on, an operation on it is refused `not-registered`**, in every Application ("Who is allowed"), and its pulls are `404` `not-found`. Operations already sent, and Storage bodies open, finish ("Operations on a shared database" and "Storage: Bounds" bound them). Its name is free to register again, as a Resource of its own with no Grant: a Group's old Grant does not come back, and the stored logins of the old one are not used.
- **Nothing of an Application is changed by it.** An Application whose serving Version declares the Resource stays deployed and its operations on it are refused `not-registered`. `declared_by` names the Applications whose **serving** Version declares it, by name, with that Version's number and the level it declares, in the order of their names, at most 100; `declared_by_more` counts the rest. It is read from what the program holds in memory. `vibe check` of a project that declares it says what it says of a name that is not registered.
- **A database's connections are closed** as when logins are replaced (15 seconds); the shared database is not touched.
- **A Storage Resource's files are never touched.** The program removes the directory's `.vibe-resource` and an empty `.vibe-staging/` (`directory_cleaned` true) so that the directory can be registered again under any name; it waits for that at most 5 seconds in all (a directory the program had not opened yet is opened for it within the same 5 seconds), and when it cannot or the time is past they are left (`false`; `null` for a database). `directory_cleaned` is true when the program saw `.vibe-resource` gone (removed by it, or not there); false when it could not look (the directory cannot be opened: it is not waited for, the answer comes at once), could not remove it, or the time was past. A `.vibe-staging/` that holds something is left as it is and does not make it false. The record `resource-removed` is written once the removal is in force, before the cleaning. The same directory registered again under the same name is taken either way; under another name after `false` it is `directory-in-use` until `.vibe-resource` is removed by hand.
- **The Operation log's entries that name the Resource stay**; so does the `resource` filter of `GET /v1/operation-log` for a name that is no longer registered. A Resource registered again under the name shares them.
- The program's log gets `{"event":"resource-removed","resource","by"}`.

### Listing, for administrators

**A stored name that breaks today's rule is shown as written and does nothing.** A Resource's name, a Group of a Grant, a user id or a Group of a list entry, or the address of a pending entry, that breaks the rule of its kind (only possible by editing the platform database by hand: every write of the program checks it) is kept, listed where it is listed, and shown on the Dashboard with a note that it has no effect, in an element `data-vm-no-effect` inside the entry's own element (for an address: that it is no email address, and not that its person has not signed in yet: no `data-vm-pending`). An entry that keeps its rule has no `data-vm-no-effect`. No request reaches it (a request that names it is refused as any name that breaks the rule is), it matches no User or provider Group, no sign-in binds it (a token whose `email` is no email address binds nothing in any list), and no log record is written for it. Where a list is given in an order, such a name is in its place in that order among the names of its kind, not after them.

`GET /v1/admin/resources`, by a Platform administrator. Answers `200`:

```json
{ "resources": [
    { "name": "devops", "kind": "postgres", "description": "...", "owner": "...", "contact": "...",
      "created_by": "<user id>", "created_at": "<RFC 3339>",
      "usable": true, "problem": null,
      "logins": { "read": true, "write": true, "structure": false },
      "location": null,
      "grants": [ { "group": "sre", "access": "write", "granted_by": "<user id>", "granted_at": "<RFC 3339>" } ],
      "grants_more": 0 } ],
  "next": "<name>" | null }
```

- **Every Resource of the installation**, by name in byte order, 100 to a page. `?limit=<n>` (1 to 100, default 100); `?after=<name>` (a name a Resource could have; it need not be a Resource's now); `next` is the name of the last Resource answered when another comes after it, else null, as "What Platform administrators see and stop: Every Application" has it. A `limit` or `after` that is not taken, or given twice: `400` `malformed`. Other parameters are ignored. The answer stops before its body would pass 4 MiB (a Resource holds up to 200 Grants of up to 256 bytes each), at least one Resource when one is due, and `next` goes on from the last one answered.
- `usable` is true when the program serves the Resource now. A database Resource that is not served ("At start") has `"usable": false` and `problem` `"no-secret-key"`, `"does-not-open"` or `"not-sealed"`, and `logins` null (what is sealed cannot be read). A Storage Resource that cannot be used has `"usable": false` and its `problem` is one of "Storage: When the directory cannot be used" as the program last found it (it finds out when an operation uses the directory, as that section says, and not for the listing); one that can has `problem` null. `logins` says which logins a served database has, as booleans and nothing else of them; it is null for a Storage Resource.
- `location` is `{ "backend", "directory" }` for a Storage Resource and null for a database.
- `grants` are the Resource's Grants by Group, each `{ "group", "access", "granted_by", "granted_at" }` (as `GET /v1/resources/<name>/grants` gives them, "Grants in full"), the first 200 by Group; `grants_more` is how many more.
- **Grants are never guessed**: while the program does not know a Resource's Grants ("A write whose answer is lost") the answer is `503` `unavailable`, its message naming the Resource, as `GET /v1/resources` is. The program reads what it does not know back as that section says, within the bounds there.
- **From what the program holds in memory**, in step with the platform database: no read of a table, answered within 1 second.
- `GET /v1/admin/resources/<name>` answers the one object (not wrapped in a list); `404` `not-found` for no such Resource; `503` as above.
- `GET /v1/resources` and `GET /v1/resources/<name>` (every User) are as before and hold none of `logins`, `location`, `usable`, `problem` and `grants`. **At most 1,000 Resources are registered**: a 1,001st is `409` `too-many` (a registration of a name already taken is `409` `name-taken` also when the list is full).
- The Dashboard's `/admin/resources` was not changed by stage two; stage three changes it ("The Dashboard: a Resource's page and its Grants").

### Grants in full

Stage three. It builds on "Resources and Grants" (`POST` and `GET /v1/resources/<name>/grants`), "Who is allowed", "Storage: Grants on it" and "A write whose answer is lost".

**Setting a Grant says what it changed.** `POST /v1/resources/<name>/grants` takes what it took. Its answer gains `changed` and `was`:

```json
{ "resource": "devops", "group": "sre", "access": "write", "changed": true, "was": "read" }
```

- `was` is the level the Group held just before, `null` for none, read in the write's own transaction under the Resource's row lock: it is exact also when two writes of the Grant are made at once (of two that set different levels, one answers the other's level as `was`). `changed` is false when `was` is `access`.
- **The same level again** is `200` with `changed` false and writes nothing: who set the Grant and when stay as they were, and no record is logged.
- **A Grant records who set it last and when**: the user id of the Platform administrator whose write last changed it, and the platform database's time of that write. `GET /v1/resources/<name>/grants` answers them in each entry, by Group in byte order, every Grant of the Resource:

  ```json
  { "grants": [ { "group": "sre", "access": "write", "granted_by": "<user id>", "granted_at": "<RFC 3339, UTC>" } ],
    "grants_more": 0 }
  ```

  Both are `null` for a Grant set before this stage, until it is changed. `grants_more` is how many Grants the Resource holds beyond the first 1,000 answered: 0, unless it held more before this stage. Each entry of `grants` in `GET /v1/admin/resources` and `GET /v1/admin/resources/<name>` has the same four members.
- **At most 1,000 Grants on a Resource** (chosen by the agent): a Grant for a Group that holds none, on a Resource that has 1,000, is `409` `too-many`, nothing written, the message saying how many a Resource holds and to revoke one that is no longer needed. A Group that holds one is changed, and revoked, also when the list is full. A Resource that held more before this stage keeps them: they hold, each is revoked by its Group's name, and the listings answer the first 1,000 by Group and say how many more.
- **Order of refusals**, after `too-large` and `not-an-administrator`: `404` `not-found` (no such Resource), `400` `malformed`, `409` `too-many`, then the platform database's `503` `unavailable`. The `503` of a Resource the program is still finding out ("A write whose answer is lost") comes before `409`: the Grants are counted in the write itself.
- The program's log gets `{"event":"grant-set","resource","group","access","was","by"}` when something changed (`was` null for a Grant that is new), and nothing when nothing did.

**Revoking a Grant.** `DELETE /v1/resources/<name>/grants/<group>`, by a Platform administrator. The Group is percent-encoded as a path segment (a `/` in it is `%2F`; a `+` is a plus) and read as `POST` reads one: 1 to 256 bytes of UTF-8, no control character, compared exactly. No body is looked at. Answers `200`:

```json
{ "resource": "devops", "group": "sre", "changed": true, "was": "write" }
```

- `changed` false and `was` null when the Group held none: also `200`, so that a revoke asked again after a `503` is safe. `404` `not-found` for no such Resource (before the Group is looked at). A Group that is none (empty, over 256 bytes, a control character, bytes that are not UTF-8): `400` `malformed`. The path takes `DELETE` only: another method is `405` `method-not-allowed` for a Platform administrator, `403` for anyone else, like every administrators' path ("Who may").
- **At once.** From the `200` on, every operation on the Resource that is decided is decided without that Grant, in every Application: from the next request at the latest, and also for the later operations of a request already in flight, as "Who is allowed" says of any Grant written. A User whose Groups hold nothing else on it is refused `no-grant` with `held` null; one who holds another Grant through another Group keeps the highest of those (`held` says it when it is below what the operation needs). **It does not wait for a session to be renewed**: a User's Groups wait for a renewal ("Sign-in and sessions: Renewal and the end of a session"), the Grants of those Groups do not. A test starts the program with `--session-renewal 86400` and shows it: the operation made after the `200` is `no-grant`.
- **Under way.** A statement under way is not cut. A transaction already open is not rolled back by the revoke: its next statement is decided again and refused ("Transactions": "a Grant taken away meanwhile refuses it"). A Storage body being sent is not cut ("Storage: Who is allowed").
- **Pulls and listings follow.** After a revoke, `GET /v1/resources/<name>/structure` by a User whose Groups held only that Grant is `403` `no-grant`; `your_access` in `GET /v1/resources` and `GET /v1/resources/<name>` is the highest that is left, or null; the Grant is in no listing.
- **That Resource and that Group alone**: the Group's Grants on other Resources and other Groups' Grants on this one are as they were. A Grant given again after a revoke is a new Grant (`was` null), with who gave it and when.
- The program's log gets `{"event":"grant-revoked","resource","group","was","by"}` when something changed, and nothing when nothing did.

**The Grants of a Group.** `GET /v1/admin/grants?group=<group>`, by a Platform administrator, answers who a Group can reach:

```json
{ "group": "sre",
  "grants": [ { "resource": "devops", "kind": "postgres", "access": "write",
                "granted_by": "<user id>", "granted_at": "<RFC 3339, UTC>" } ] }
```

- Every Grant the Group holds, by Resource's name in byte order: at most one for each Resource, so at most 1,000, in one answer under 4 MiB, with no paging. A Group that holds none: `200` with `"grants": []` (the program does not know which Groups the directory has).
- `group` is percent-decoded as the Operation log's parameters are (a `+` is read as a space, a plus is written `%2B`) and read as a Grant's Group; missing, given twice, or none: `400` `malformed`. Other parameters are ignored. `GET` only.
- **Never guessed**: while the program does not know the Grants of a Resource ("A write whose answer is lost") it reads them back within the bounds of that section, and when it still does not know one the answer is `503` `unavailable`, its message naming that Resource, as `GET /v1/admin/resources` is.
- From what the program holds in memory, no read of a table, answered within 1 second.

**What is recorded of a change.** The Grant in force says who set it last and when; the program's log has `grant-set` and `grant-revoked` with who made each. The Operation log and the Change history are not written (they are about Applications' operations). The same change made on the Dashboard ("The Dashboard: a Resource's page and its Grants") writes the same record with the same `by`.

### A write whose answer is lost

"A write whose answer is lost" holds for everything of stage two that writes a Resource. **Every such write is one transaction whose first statement takes the Resource's row lock** (`FOR NO KEY UPDATE`) **and holds it until the commit is done**, as a write of a Grant does: replacing logins, changing the location, changing description, owner or contact, and removing the Resource. The table of "The rule" gains these rows:

| What was being written | Meanwhile | Once it is settled |
|---|---|---|
| A Resource's logins, location, description, owner or contact replaced or changed | The program treats the Resource as it treats one whose Grants it does not know: an operation that would come to the check of a Grant is refused `grants-unknown` (the refusals before it as ever), whatever level it needs; `GET /v1/resources/<name>/grants`, `GET /v1/admin/resources`, `GET /v1/admin/resources/<name>` and the Resource in `GET /v1/resources` and `GET /v1/resources/<name>` are `503` `unavailable`; a pull of its structure is `503` `unavailable`, as the earlier table has it; nothing is sent to the shared database or the directory. **A login that was being removed is never used on a guess**, nor the old one of a pair being replaced | Operations are decided and sent by what the database has: the new logins, location, description, owner and contact if the write landed, the old if it did not |
| A Resource being removed | The same | If it landed, the Resource is not registered (`not-registered`) and its Grants are gone; if it did not, it is served as before. **A Resource that was removed is never served on a guess** |
| A Grant being revoked (stage three) | As for a Grant being set ("The rule"): every operation on that Resource that would come to the check of a Grant is refused `grants-unknown`, and the listings that show its Grants (`GET /v1/admin/grants` too) are `503` `unavailable`. **A Grant that was being revoked is never used on a guess** | Operations are decided by the Grants the database has: without the Grant if the revoke landed, with it if it did not. **The program always finds out**: a revoke that landed, of whichever Grant of the Resource, does not leave it unknown (a reading is never set aside because the Grant written last is gone) |

- The `fix` of `grants-unknown` says that the platform is finding out the Resource's Grants and logins after a change whose answer was lost, and to try again shortly. The reason, the SDK's `Refusal` type and the template's words are unchanged.
- **What the program reads back is the Resource's row whole** (its Grants and its stored connection or location, description, owner and contact), in the one reading that "The rule" gives (the row's share lock taken without waiting, so never earlier than the write), and takes only if no write of its own reported since. A reading that finds **no row** means the Resource was removed: the program lets it go, and it is not registered. **A write that finds no row** (a Grant, logins, a location, description, owner or contact, a removal, of a Resource whose row is no longer in the platform database, whoever removed it) is `404` `not-found`, and the program lets the Resource go the same: from that answer on its operations are refused `not-registered`. The program does not look for rows that went missing by another hand than its own: it learns of one at the next write or reading of that Resource, and at a start. A reading that finds the row sealed as it was takes it as it is; one that finds another sealed value opens it and serves by it, or, when it does not open, treats it as "At start" does (`does-not-open`).
- A write of a Resource's row **waits for the row's lock like any write** when another session holds it: a request that waits more than the 10 seconds of "What Platform administrators see and stop: Bounds and costs" is `503` `unavailable` and may or may not have been made, as any. When it is the program's own earlier write that is still on its way, the program is finding the Resource out, and the next bullet holds instead: the write is answered `503` at once and nothing was written.
- **A write of a Resource the program is still finding out** (its earlier write's answer was lost) makes the program read the row back first, within the 1 second of "When the program finds out"; when it still does not know, the write is `503` `unavailable`, nothing was written, and it is asked again. The same when the program found out only after the write's own checks were made on what it held before (a replacement of logins whose check of the logins ran meanwhile): `503` `unavailable`, nothing written, asked again. It is never decided on what memory held before the lost write: a replacement asked again is not `changed-meanwhile` because of the program's own earlier one.
- **What the program does after an answer, it does when it finds out**: when a change of location or a removal whose answer was lost is found to have landed, the program writes the record it owes (`resource-location-changed`, `resource-removed`, with who asked) and cleans the old directory (the removed Resource's directory) as it would have after the answer; when a change of location is found not to have landed, it removes from the new directory what that change made there and nothing else (a `.vibe-resource` or `.vibe-staging/` that was there before the change stays). Both are tried once, in the time the reading that found out has left (1 second); what is not done by then is left, and the directory says `directory-in-use` to another name until `.vibe-resource` is removed by hand. A reading that finds the row as it was before a removal that did not land forgets who asked for it.
- **A request its sender gives up** (the connection is closed while the write is on its way) is a write whose answer is lost, and nothing more is left behind than for one: the same records, the same cleaning, and the new directory is not held for the change any longer (another Resource can be registered beside it).
- **A write of a Grant whose outcome the program does not know** (a setting or a revoke answered `503` that may have been made, or given up by its sender while it was on its way) writes one record to the program's log at once: `{"event":"grant-unsettled","resource","group","asked":"set" | "revoke","access","by"}` (`access` null for a revoke), so that a change that landed without an answer is not without a trace of who asked for it. Nothing more is written when the program finds out: the Grant in force says who set it. A `503` answered before anything was sent (the program still finding the Resource out) writes none. The program errs towards writing it: a write that fails once its transaction has begun writes it, also where a closer look could have told that nothing was made.
- **A Grant set or revoked on a Resource the program is still finding out** is a write like the others of this section: the program reads the row back first, within the 1 second, and when it still does not know, the write is `503` `unavailable`, nothing written, asked again. `was` and `changed` are never taken from memory.
- **Asking again is safe**: a Grant set again answers `200` with `changed` false when the first landed; a revoke asked again answers `200` with `changed` false and `was` null when the first landed; logins replaced again with the same members answer `200`; a location asked again is `200` with `"changed": false`; a description changed again is the same; a Resource removed again is `404` `not-found`; a Resource registered again is `409` `name-taken` ("A write whose answer is lost: What can happen").
- "When the program finds out", "The same at a start" and the bounds there (four readings at once in the program, 1 second for the readings of one request) hold for these rows.
- **Tests**, with the harness that holds the platform database's commits (`blackbox::lost_answer`): a replacement that removes the write login, its commit held, then landing: `execute` is refused `grants-unknown` meanwhile and is `read-only-resource` afterwards, and the old write login's connection is never used after the `503`; a replacement of the read login held and **not** landing: the old login serves afterwards; a removal held and landing: `not-registered` afterwards, with no restart; a removal held and not landing: served afterwards; a description change held and landing: the new `contact` in the next `no-grant`. Stage three: a revoke held and landing, of the Grant written last on the Resource: the operation is `grants-unknown` meanwhile and `no-grant` afterwards, with no restart, and the Grant is in no listing; a revoke held and not landing: the operation runs afterwards; each leaves one `grant-unsettled` record and no `grant-revoked`.

### The tool

Before this ticket `vibe admin` had nothing for Resources and Grants: its commands were `connect-oidc`, `applications`, `disable`, `enable`, `operation-log` and `outbound`. Stage two adds the commands for Resources below, stage three the three for Grants.

```
vibe admin resources [<name>] [--after <name>] [--limit <n>] [--json]
vibe admin resource register <name> --kind postgres --description <text> --owner <text> --contact <text>
                             --host <host> --port <port> --database <database>
                             --read-role <role> [--write-role <role>] [--structure-role <role>] [--json]
vibe admin resource register <name> --kind storage --description <text> --owner <text> --contact <text>
                             --directory <absolute path> [--json]
vibe admin resource logins <name> [--host <host>] [--port <port>] [--database <database>]
                           [--read-role <role>] [--write-role <role> | --no-write]
                           [--structure-role <role> | --no-structure] [--json]
vibe admin resource edit <name> [--description <text>] [--owner <text>] [--contact <text>] [--json]
vibe admin resource location <name> --directory <absolute path> [--json]
vibe admin resource remove <name> --yes [--json]
vibe admin grant <resource> --group <group> --access <structure|read|write> [--json]
vibe admin revoke <resource> --group <group> [--json]
vibe admin grants (--resource <name> | --group <group>) [--json]
```

All of them need a sign-in (`4`), are made at the installation the tool is signed in to, and keep "The tool: Every command" (exit codes, `--json`, escaping of what the installation answered, a closed standard output, the waits). `vibe admin --help` names them beside the others. The API's refusals keep their reasons: `not-an-administrator`, `not-found`, `name-taken`, `login-failed`, `no-secret-key`, `connection-incomplete`, `changed-meanwhile`, `wrong-kind`, `too-many`, `malformed`, the storage registration's reasons, and the others, end with `3`; a `503` with `1`.

- **Passwords are never on the command line.** `--read-role` is used with the password in `VIBE_RESOURCE_READ_PASSWORD`, `--write-role` with `VIBE_RESOURCE_WRITE_PASSWORD`, `--structure-role` with `VIBE_RESOURCE_STRUCTURE_PASSWORD`, in the tool's environment. A role given without its variable, or with it empty: exit code `2`, the message naming the variable and never a value. A variable set without its role is not looked at. A password given as an option the tool does not have (`--read-password`) is exit code `2`, like any option it does not have. Neither a password nor a role is printed, or kept on the Builder's machine.
- **What the tool checks before it asks** (exit code `2`, the usual usage text on standard error, nothing asked): a `<name>` or `--after` that no Resource could be named (`is_resource_name`); a `--port` outside 1 to 65535; a `--directory` that is not an absolute path; `--kind` other than `postgres` and `storage`; options of the other kind (`--host`, `--port`, `--database`, a `--*-role` with `--kind storage`; `--directory` with `--kind postgres`); a `register` of a database without `--host`, `--port`, `--database` or `--read-role`; a `register` without `--description`, `--owner` or `--contact`; a `logins` with no option at all, with both `--write-role` and `--no-write`, or both `--structure-role` and `--no-structure`; an `edit` with none of its three options; a `--limit` outside 1 to 100; an option given twice; a `remove` without `--yes`; for the three commands for Grants: a `<resource>` or `--resource` that no Resource could be named; a `--group` that is none (empty, over 256 bytes, a control character); an `--access` that is not one of the three words; a `grant` without `--group` or `--access`; a `revoke` without `--group`; a `grants` with neither or both of `--resource` and `--group`.
- **`vibe admin resources`** prints one page of `GET /v1/admin/resources` (with a `<name>`, `GET /v1/admin/resources/<name>`), exit code `0`. With `--json`, the API's answer as it is. In words, one block a Resource: its name and kind (`marketing (storage)`), description, owner and whom to ask; for a database, which logins it has (`logins: read, write`); for a Storage Resource its location; if it is not usable, that, why and what to do (`no-secret-key`: start the program with `VIBE_SECRET_KEY`; `does-not-open` and `not-sealed`: supply its logins again with `vibe admin resource logins`; a Storage problem: the directory's); its Grants, one line each (`<group>  <access>`), or that no Group holds one, and how many more when `grants_more` is not 0. When `next` is not null a last line gives the whole command with `--after <next>`. With none: `{ "resources": [], "next": null }`, and in words that none is registered and how (`vibe admin resource register`). It never prints a login, a host or a password.
- **`register`** prints with `--json` the API's answer (the Resource and `warnings`). In words: that it is registered and every login connected; each warning in a line of its own (`warning: the read login can write (a table)`, and what to do); and that no Group has access until a Platform administrator gives a Grant, with the command for it (`vibe admin grant <name> --group <group> --access <level>`). A `login-failed` prints, in words, one line for each login that failed and why, and exit code `3`.
- **`logins`** prints the API's answer with `--json`; in words, the same as `register` for the warnings, that the new logins hold from the next operation on, in every Application, and that no Application is deployed again; for a Resource that was not served, that it is served now.
- **`edit`** prints the Resource as the API answers, in words what changed. **`location`** prints the API's answer; in words, the new directory, that files were not moved, and that the old directory's files stay where they are. **`remove`** prints the API's answer; in words, that it is removed, how many Grants went with it, which Applications declare it and are now stopped (`declared_by`, and how many more), and for a Storage Resource that its files were not touched. Neither of the last two asks for a confirmation but `--yes`.
- **`grant`** sends `POST /v1/resources/<resource>/grants` and prints the API's answer with `--json`. In words: that the Group holds `<access>` on the Resource from now on, in every Application (`was` null); or that it held `<was>` before and holds `<access>` now; or that it already held `<access>` and nothing changed. `structure` on a Storage Resource is the API's `malformed`, exit code `3`, the message saying that a Storage Resource has two levels.
- **`revoke`** sends `DELETE /v1/resources/<resource>/grants/<group>` (the Group percent-encoded: every byte but letters, digits, `-`, `.`, `_` and `~`) and prints the API's answer with `--json`. In words: that the Group no longer holds a Grant on the Resource, that it held `<was>`, that this holds from now on in every Application, and that `vibe admin grant` gives it again; or that the Group held none and nothing changed. Neither `grant` nor `revoke` asks for a confirmation: each is undone by the other.
- **`grants --resource <name>`** prints `GET /v1/resources/<name>/grants`; **`grants --group <group>`** prints `GET /v1/admin/grants?group=<group>`. With `--json`, the API's answer as it is. In words, one line a Grant: `<group>  <access>  set by <user id> on <date>` for a Resource, `<resource> (<kind>)  <access>  set by <user id> on <date>` for a Group (the date in UTC, `YYYY-MM-DD`; `set by` and the date left out, with the words `not recorded`, for a Grant from before stage three); with none, that no Group holds a Grant on the Resource, or that the Group holds none, and the command that gives one. Exit code `0` for an empty list.
- A Group is printed as the installation answered it, escaped as "The tool: Every command" escapes what an installation answers.
- `vibe resources` (every User) is unchanged.

### The Dashboard: a Resource's page and its Grants

Stage three. "The Dashboard for Platform administrators: Resources and Grants, read only" becomes two pages: the list, and **a page for each Resource, where its Grants are given, changed and revoked**. Each page shows what the API answers and each form changes what the API changes, by that Platform administrator, with the same refusals, bounds and records ("The Dashboard for Platform administrators"). Registering a Resource, replacing its logins, changing its location and removing it are not on these pages ("What this does not close").

Added to "The Dashboard for Platform administrators: What it answers":

| Request | Answer |
|---|---|
| `GET /admin/resources` | `200`, the list (below) |
| `GET /admin/resources/<name>` | `200`, the Resource's page (below) |
| `POST /admin/resources/<name>/grants` | the setting of a Grant (below) |
| `GET /admin/resources/<name>/revoke?group=<group>` | `200`, the page that confirms a revoke (below) |
| `POST /admin/resources/<name>/revoke` | the revoke (below) |
| One of these paths with another method | `405`, a page, with `allow`: `GET, HEAD` for the list and the Resource's page, `POST` for `/grants`, `GET, HEAD, POST` for `/revoke` |

Sign-in, the origin rule, who is refused (the refusal page, before `404`, `405`, `400`, `408` and `413`, whatever the path, the parameters and the body), headers, escaping, `HEAD` and the `503` while the platform database cannot be reached are those of "The Dashboard for Platform administrators". A form sent from another origin is `403` and changes nothing, also for a Platform administrator. The body of each `POST` is `application/x-www-form-urlencoded`, at most 4 KiB (over it: `400`, `data-vm-error="malformed"`), whole within 10 seconds (else `408`, `data-vm-error="timed-out"`); nothing is changed by either.

**The list (`GET /admin/resources`)** is what it was, with these changes:

- **Exactly what `GET /v1/admin/resources` answers**, one page of it: 100 Resources by name; `?after=<name>` is the API's `after`; when `next` is not null a link `a[data-vm-next]` to `/admin/resources?after=<next>`, and when `after` was given a link `a[data-vm-first]` to `/admin/resources`; an `after` the API would refuse is `400` with `data-vm-error="malformed"` and the link `a[data-vm-first]`, as on the list of every Application. Other parameters are ignored.
- Each Resource's element (`data-vm-resource`, `data-vm-kind="postgres" | "storage"`) keeps what it showed first and one step away. **Its name is the link `a[data-vm-details]` to `/admin/resources/<name>`**. A Resource that is not usable has `data-vm-unusable="<problem>"` on its element and the mark "Not usable" (`--danger`) beside its name. Its Grants are the API's (the first 200, by Group); when `grants_more` is not 0, an element `data-vm-grants-more="<n>"` says how many more and that the Resource's page has them all.
- **No form on the list.** The words over the list say, once, that a Group's access is given, changed and revoked on a Resource's page, and that a Resource is registered with the tool (`vibe admin resource register`). With no Resource registered: that none is registered yet and that a Platform administrator registers one with `vibe admin resource register`.
- While the Grants on a Resource of the page cannot be told: the `503` it was, naming the Resource.

**A Resource's page (`GET /admin/resources/<name>`)** shows what `GET /v1/admin/resources/<name>` answers of the Resource and **every Grant `GET /v1/resources/<name>/grants` answers** (up to 1,000, by Group; when its `grants_more` is not 0, an element `data-vm-grants-more="<n>"` says how many more the Resource holds and that `vibe admin revoke` takes one by its Group's name). It is one of the administrators' pages, with `nav[data-vm-admin-sections]` ("Resources" current), and its `<h1>` is the Resource's name. `<title>`: the name, then ` — Dashboard`.

- The element that holds it has `data-vm-resource="<name>"` and `data-vm-kind`. **Seen first**: the name, its kind in words, its description, and, when it is not usable, an element `data-vm-unusable="<problem>"` saying in words for a person what is wrong and what puts it right (`no-secret-key`: the program was started without its key; `does-not-open`, `not-sealed`: its logins are supplied again with `vibe admin resource logins <name>`; a Storage problem: the directory, as "Storage: When the directory cannot be used" names it).
- **Its Grants**: each an element `data-vm-grant="<Group>"` with `data-vm-access="<level>"`, the Group with the mark of a Group, its level, who set it and when (`data-vm-granted-by="<user id>"` and `data-vm-granted-at="<granted_at, as the API gives it>"` on the element, the time shown in UTC to the minute; for a Grant from before this stage neither attribute, and the words "not recorded"), and **a link `a[data-vm-revoke]`** to `/admin/resources/<name>/revoke?group=<the Group, percent-encoded>`: a destructive button in looks (quiet, `--danger` text) whose name, as a screen reader says it, is "Revoke <Group>". With no Grant: an element `data-vm-empty` saying that no Group holds one, so nobody's request reaches the Resource.
- **One form sets a Grant**: `form[data-vm-form="grant"]`, `method="post"`, `action="/admin/resources/<name>/grants"`, with a text input `name="group"` (label "Group"; neither `maxlength` nor `required` is set: the bound is in bytes, and an empty Group is answered by the page's own error, in the page's words, as every field error of these pages is), a `select name="access"` (label "Access"; `Structure`, `Read`, `Write` with values `structure`, `read`, `write` for a database; `Read`, `Write` for a Storage Resource), and one button, "Set access". Words under the form say that a Group is written exactly as the company's directory names it, that giving a Group that holds a Grant another level changes it, and that it holds at once in every Application. There is no second form for changing.
- **One step away**, in a `<details>`: owner (`data-vm-owner`), whom to ask (`data-vm-contact`), who registered it and when; **for a database the logins it has**, an element `data-vm-login="read" | "write" | "structure"` for each it has (none when `logins` is null); **for a Storage Resource its location**, the directory in an element `data-vm-location` (escaped; this page and `GET /v1/admin/resources` are the places that show it); and the link `a[data-vm-operation-log]` to `/admin/operation-log?resource=<name>`. A quiet link `a[data-vm-back]` to `/admin/resources`.
- **Never a credential**: no host, port, database, role or password of a connection, in the page, its source or its headers. The test of the list (a Resource registered with recognisable strings) is made on this page too.
- `?changed=granted | changed | revoked | nothing` with `&group=<group>` (a Group as a Grant's): an element `data-vm-notice="<value>"` naming the Group (escaped), saying that access was given, changed or revoked, or that nothing changed; the list of Grants under it says what holds now. Another value, or no `group` or one that is none: no notice.
- No such Resource, or a name none could have: `404`, a page with `data-vm-error="not-found"` naming it and a link `a[data-vm-back]` to `/admin/resources`. While its Grants cannot be told: `503`, `data-vm-error="unavailable"`, `retry-after`, as the list.

**Setting (`POST /admin/resources/<name>/grants`)**, fields `group` and `access`: the change `POST /v1/resources/<name>/grants` makes, with its `grant-set` record.

- **Made**: `303` to `/admin/resources/<name>?changed=granted&group=<group>` for a Group that held none, `changed=changed` for one that held another level, `changed=nothing` for one that held this one.
- **A field that is not taken** (the API's checks: a Group of 1 to 256 bytes without a control character; an `access` that is one of the Resource's levels; a field missing or given twice): `400`, the Resource's page with **nothing changed**, an element `data-vm-field-error="group" | "access"` beside the field saying what is taken, and **what was typed kept** (the Group in its field, escaped; the choice in the `select`). **A field given twice is as if the form had not given it, and only it: the other keeps its value.** A Group given twice has its field error, saying that it was given twice, and the choice stays; an `access` given twice has the `access` error and the Group stays. A body with a `%` that is not an escape is not read at all: `400`, a page with `data-vm-error="malformed"`, nothing changed. White space around the Group is not dropped: a Group is compared exactly. A field the form does not have is ignored.
- A 1,001st Grant: `409`, a page with `data-vm-error="too-many"`, words saying how many a Resource holds, and `a[data-vm-back]` to the Resource's page. No such Resource: `404` as above.

**Revoking (`GET` and `POST /admin/resources/<name>/revoke`)**:

- **`GET ...?group=<group>`: a page of its own that names the Group and the Resource and asks**, as the confirmation of a disable does. Its `<h1>`: "Revoke <Group> on <name>?". In a few words: the level the Group holds; that every Application stops reaching the Resource for the Group's members from the moment it is confirmed, unless another of their Groups holds a Grant; that a statement or a file being sent then finishes; that nothing of the Resource is deleted; and that giving the Grant again restores it. One `form[data-vm-form="revoke"]`, `method="post"`, `action="/admin/resources/<name>/revoke"`, with a hidden `group` and one button whose text is "Revoke <Group>" (the page's one primary action, a `--danger` fill), and a quiet link `a[data-vm-back]` to `/admin/resources/<name>`, "Keep the Grant". The element that holds it has `data-vm-confirm="<name>"` and `data-vm-group="<Group>"`. It has no `nav[data-vm-admin-sections]`, like the confirmation of a disable.
- A Group that holds no Grant there: `200`, the page says so and has no form. No such Resource: `404`. A `group` missing, given twice or none: `400`, `data-vm-error="malformed"`, link to the Resource's page.
- **`POST`**, field `group`: the change `DELETE /v1/resources/<name>/grants/<group>` makes, with its `grant-revoked` record. **Made**: `303` to `/admin/resources/<name>?changed=revoked&group=<group>`, or `changed=nothing` when the Group held none. A `group` missing, given twice or none: `400` as above, nothing changed.
- **After a revoke**, the revoking Platform administrator's own next request to the Resource, through an Application, is decided as anyone's: being a Platform administrator is no Grant.

**When the platform database does not answer** a setting or a revoke that was sent to it (`503` `unavailable`, after its 10 seconds): a page with `data-vm-error="unavailable"`, `retry-after`, words saying that **it cannot be told whether it was made** and to look at the Resource's page, which says what holds once the program has found out ("A write whose answer is lost": meanwhile that page is its `503`), and `a[data-vm-back]` to it. Nothing is shown on a guess. **When nothing was sent** (the program is still finding the Resource out after an earlier change whose answer was lost, or another change of the Resource is running): the same `503`, `data-vm-error="unavailable"`, `retry-after` and link, with words saying that **nothing was changed** and to try again shortly; it does not say that it cannot be told.

**How the pages look.** Each page here is one of "the pages" of "How the pages look" and keeps all of it, with no script: a visible label for each field, a visible focus, targets of at least 44 CSS pixels, nothing wider than 320 CSS pixels (a Group of 256 bytes without a space is broken where the line ends), contrast in light and dark, a name for every `<svg>`, `form-action 'self'`. "Said once": the Resource's name is said once on its page as its `<h1>` (the form's button and the revoke links do not repeat it; the confirmation, a page of its own, names both). They are made with the repository's `ui-ux` skill and looked at at 320, 768 and 1280 CSS pixels, light and dark. `browser_look` and the 320-pixel walk gain: the list with a Resource that is not usable, a Resource's page with Grants (one "not recorded") and its form, the same page with a field error, the page with a notice, and the confirmation of a revoke.

**A browser walk** (`blackbox/tests/browser_admin.rs`, its step 6 grows), as a Platform administrator, over HTTPS with OIDC connected: opens the Resources and follows a Resource's `a[data-vm-details]`; gives a Group `read` with the form (`data-vm-notice="granted"`, the Grant is on the page with the administrator's id as who set it, and `GET /v1/resources/<name>/grants` has it); changes it to `write` with the same form (`changed`); a User of that Group, in a browser of their own, reaches the Resource through a fixture Application; follows the Grant's `a[data-vm-revoke]`, is shown the page that names the Group and the Resource, and confirms; is on the Resource's page with `data-vm-notice="revoked"` and no Grant; the User's next request is refused `no-grant`, with no renewal of their session in between; a form sent with an empty Group is `400`, its error beside the field and the chosen level kept. **As someone who is not a Platform administrator**: the Resource's page and the confirmation, typed into the browser, are the refusal page, and the two `POST`s, sent as a browser sends a form of the Dashboard's, are refused and change nothing. **From another origin**: a page served by an Application's address that posts the two forms in the administrator's browser is refused `403`, and the Grant is as it was.

### An Application's share of what the program holds

Four bounds of the program were first come between Applications: one Application that held many bodies open, many calls under way or large arguments could make every other Application's operations wait and then fail. From this stage each Application has a **share** of each. "The Application" is the one whose code makes the operation: all its requests together, whatever Version of it they run. A share is a **cap**: an Application never holds more than its share, however much of the program's bound is free, and what one Application holds never counts against another's share.

| What | The program's bound | One Application's share |
|---|---|---|
| Storage bodies open at once ("Storage: Bounds") | 512 | 128 |
| Storage file jobs waiting for a file thread ("Storage: Bounds") | 64 | 16 |
| Outbound calls under way ("Outbound calls: Bounds") | 256 | 64 |
| Bytes in the arguments of host calls not yet answered ("A host call's arguments are bounded: The bounds") | 256 MiB | 64 MiB (67,108,864; exactly that is taken) |

- **An operation that would pass its Application's share is answered exactly as one that finds the program's bound full is**, and touches nothing:
  - a Storage operation that would open a body waits up to 5 seconds for a place and then fails `unavailable`, its Operation log entry `failed` with `error` `unavailable` (a get and a put alike); one that waits when its request ends or its Application is disabled is given up at once, as before;
  - an outbound call waits up to 5 seconds and is then `unavailable`, as before;
  - a host call whose arguments would pass the share is answered `{ error: { kind: "unavailable" } }` at once, never waited for, with no Operation log entry and its `host-call` record `refused` with the reason `unavailable`. The order of a call's bounds is: the request's calls, the request's bytes, then the Application's share and the program's bound (the two are answered alike);
  - a file job finds no place among its Application's 16 within the 5 seconds and the operation fails `unavailable`.
- **Its own share first.** An operation that waits for a place of its Application's share holds none of the program's meanwhile; an Application at its share therefore takes nothing from the others by asking for more.
- **Given back together.** A place of the share is given back at the moment the program's is ("Storage: Bounds", "Outbound calls: Bounds", "A host call's arguments are bounded: The bounds" say when: a body read to its end, cancelled or sent; a call's answer read, cancelled or passed on; the host letting go of a call's arguments; a thread taking the job; and in any case the request's end, with the exceptions those sections name).
- **A request's own bounds are unchanged** (16 bodies; 8 calls under way and 72 not yet answered; 16 MiB and 1,024 calls), and so are the program's: four Applications at their shares fill the program's bound, and a fifth's operation is answered as it was before this stage.
- **The program's log** gets `{"event":"share-full","application":"<name>","what":"storage-bodies" | "file-jobs" | "outbound-calls" | "call-arguments"}` when an operation is refused because of its Application's share: the first such refusal writes one, and then none for that Application and kind for a minute. It names no User, no Resource and no host. A refusal because the program's bound is full, of an Application that is within its share, writes none; when an Application's share and the program's bound are both full the refusal is the share's (its own place is asked for first) and the record is written.
- **The same in the local run** (`vibe dev`, `vibe request`): the project is one Application and has one share.
- **Fixed numbers** (chosen by the agent: a quarter of each bound, so that an Application alone still has room for several requests that each hold all a request may, eight of them for bodies and for calls and four for arguments, and four Applications can fill the program). They are not settable; the ticket "Limits per request" is where settable limits belong.
- **What the program keeps for the shares** is one small entry for each Application that holds or waits for something, gone when it holds nothing, and for the one-a-minute rule at most 1,024 Applications and kinds remembered (past that no `share-full` record is written until one is a minute old). Finding a share costs an operation no statement and no wait of its own.

**What a test shows** (each with two fixture Applications on one program, A that fills its share and B beside it):

- Bodies: A opens 128 bodies in 8 requests (16 each) and holds them; a `get` of a ninth request of A fails `unavailable` after about 5 seconds, its entry `failed` `unavailable`, and the file is untouched; **at the same time a `get` of B, of a file of the same Resource, is answered at once**; once A's bodies are read to their end a `get` of A is answered. The program's log has one `share-full` record for A with `what` `storage-bodies`, and not a second for A's next refusal within the minute.
- Outbound calls: A has 64 calls under way (8 requests of 8) to a listed host that holds its answers; a 65th of A is `unavailable` after about 5 seconds and never reaches the host; a call of B meanwhile is answered at once; when A's calls end, A's next is served. `share-full` with `outbound-calls`.
- Arguments: A holds 64 MiB less 4 MiB in calls that wait (requests of 16 MiB at most each); a call of A of 4 MiB is taken (exactly 64 MiB) and one of 4 MiB and a byte is `unavailable` at once, with no Operation log entry; a call of B of 8 MiB meanwhile is served. `share-full` with `call-arguments`.
- The program's bounds still hold, now with five Applications: four at their share of bodies (512) and a fifth's `get` fails `unavailable` after about 5 seconds; four with 63 MiB of arguments each (252 MiB) and a fifth's call of 4 MiB is taken and one of 4 MiB and a byte is `unavailable`; four with 64 calls under way and a fifth's call `unavailable` after about 5 seconds. The tests that held these with one Application ("Storage: Bounds", "A host call's arguments are bounded", "Outbound calls: Bounds") are changed to several.
- The file jobs' share cannot be provoked from outside in a test's time, as the program's 64 cannot ("Storage: Bounds"): it is read in the code at review and held by a test beside the code.

### The instruction file

The template's `AGENTS.md` (from `vibe new`) gains, where it speaks of pulling: that `vibe pull` says how many relations are `hidden` when none of the Resource's logins holds a privilege on them; that code written against a hidden table will not type-check; that nothing in the project is wrong, and the agent asks the Builder to ask the Resource's `contact` (named in the same output) whether the Resource's logins should be given a privilege on the table; and, where it speaks of `unavailable`, that a database Resource that is not served because the installation has no key or the wrong one fails `unavailable` and nothing in the project is wrong. It names no `vibe admin` command: those are for Platform administrators.

Stage four adds one paragraph where the template speaks of Storage bodies and of `fetch`: that an Application, all its requests together, has at most **128** file bodies open and **64** outbound calls under way at once, and at most 64 MiB in the arguments of calls not yet answered; that an operation past that waits about 5 seconds and fails `unavailable`; and that the cure is in the code: read a body to its end or `cancel()` it, and do not keep bodies or answers open longer than the work needs.

### Bounds

- **Sealing at start**: 15 seconds in all, before `listening`; what is not sealed by then is left as it was and is not served until a later start seals it.
- The records `resource-unusable` and `own-database-unusable`: one for each at start, then at most one a minute for each while it lasts.
- Nothing here adds a queue, a buffer or a wait: a Resource or an own database that is not served is answered at once.
Appended to "Bounds":

- **Checks of logins** (registration, replacing logins): each login's connection 5 seconds, its probe 5 seconds, the whole check 10 seconds; the three at the same time, so at most 3 connections are open for a check, and all are closed before the answer; **at most 2 checks run at once in the program**, a third is answered at once `503` `busy` (the message says other checks are running and to try again shortly; nothing is stored, nothing is connected); a login that has not answered in the 10 seconds is `timed-out`, a probe that has not is `probe-incomplete`. A check holds no lock on the platform database.
- **Writes of a Resource**: the platform database's 10 seconds ("What Platform administrators see and stop: Bounds and costs"), then `503` `unavailable` and "A write whose answer is lost".
- **Storage location**: the checks as a registration's, 10 seconds in all (`unavailable`); the cleaning of the old directory 5 seconds.
- **Old connections**: closed within 15 seconds of the `200` that replaced or removed their logins (10 seconds of the longest statement or transaction, and the grace the program gives a connection to come back).
- **Lists**: at most 1,000 Resources; at most 1,000 Grants on a Resource (so at most 1,000 for a Group); `GET /v1/admin/resources` 100 to a page, at most 200 Grants shown for a Resource; `GET /v1/resources/<name>/grants` and `GET /v1/admin/grants` at most 1,000 entries each; every answer under 4 MiB; `declared_by` at most 100.
- **Writes of a Grant** (stage three): the platform database's 10 seconds, as every write of a Resource; `GET /v1/admin/grants` from memory, within 1 second. The Dashboard's forms: 4 KiB and 10 seconds for a body. A Resource's page holds at most 1,000 Grants.
- **Text**: `description` 2,048 bytes, `owner` and `contact` 256, `host` 253, `database` and a role 63, a password 1,024; the body of each request here 64 KiB.
- **Platform database**: nothing here adds a statement per operation: operations are decided and sent from memory as before.
- **No unbounded queue or buffer**: a third check is refused, not queued.
- **Shares** (stage four): for one Application 128 open Storage bodies, 16 waiting file jobs, 64 outbound calls under way and 64 MiB of arguments not yet answered; the waits are those of the program's bounds (5 seconds; none for arguments); `share-full` at most once a minute for each Application and kind, 1,024 of them remembered.

### What this does not close

- **Replacing the installation's key** while keeping what is sealed under it: not here.
- **Encryption in transit to the databases.** What the program sends to a shared database, to an own database and to the platform database is not encrypted by the program (it connects without TLS). SCRAM keeps a password off the wire; the rows travel in clear. A company that needs it puts the database behind a tunnel or a proxy that terminates TLS.
- **Old copies.** Clear values of earlier programs remain in backups, in Postgres's write-ahead log and in the table's dead rows until they are vacuumed; logins of shared databases should be changed at the database after an upgrade, and the sealing record says so.
- **The key is in the program's environment**: someone who can read it and the platform database can open every sealed value; and the program's memory holds a login's password while its pool exists. The key is not in a hardware or cloud key store; there is no key file option and no key for each Resource.
- **Who can write the platform database can still change it**: delete a row, or put back an older sealed value of the same Resource. They cannot make one Resource open another's.
- **Own databases' `vm.keys`** are in each own database, as clear bytes, readable by the database's platform role; a dump of the platform database does not hold them, a dump of the whole server does.
- **`storage_cursor_key`** (the key a Storage list's cursor is signed with, in the platform database) is kept in clear: it protects a cursor's integrity and is not a credential. It is named here so that nobody reads "no usable credential in a dump" as covering it.
- **Replacing the key**: an issue of its own.
- **Shares of the program's other bounds, and limits that can be set.** Stage four shares out the four bounds its section names. The database operations under way at once in the program stay first come between Applications, a share is a fixed number, and no Platform administrator can give one Application more than another: the ticket "Limits per request". A share says how much one Application may hold at once, not how much it may use over time (no quota, no rate).
- **A Grant that ends by itself or needs a reason**, a Grant to one User, and **a Resource's owner giving Grants**: no. The owner is recorded only; Grants are for Groups and are a Platform administrator's.
- **A history of a Resource's Grants**: the Grant in force says who set it last and when; earlier settings and every revoke are in the program's log (`grant-set`, `grant-revoked`, `grant-unsettled`) and nowhere else. No page and no command lists them.
- **Whether a Group exists**: a Grant is given to a name; the program does not ask the company's directory whether a Group of that name is there, on the API, in the tool or on the Dashboard. A Group written wrongly holds a Grant nobody uses, and is seen in the listings.
- **Searching or paging a Resource's Grants**, and the Grants of a Group on the Dashboard (`vibe admin grants --group` and the API answer them).
- **Adding or removing an outbound host on the Dashboard**: the tool (`vibe admin outbound add`, `remove`); the Dashboard's list of them stays read-only.
- **Registering, replacing logins, changing a location and removing a Resource on the Dashboard**: not planned. A credential typed into a page is a larger thing to defend than one read from the tool's environment, as "The Dashboard for Platform administrators" chose.
- **A login limited to some tables hides rows and structure, not names**: the catalogs of the shared database name every table (`select relname from pg_class` through `query`; "The statement check" leaves them), and a login limited to some columns of a table still has the whole table's columns in a pull. The program does not make a login limited: the administrator does, at the database.
- **A check connects wherever the administrator says**: a Resource is a database somewhere in the company's network and the check opens a connection to the host and port given, as an operation will. "Outbound calls" is for Applications and does not limit it. It is for Platform administrators only.
- **A login's privileges at the moment of the check** are all it sees: a privilege granted or revoked later at the shared database is seen by the next pull and operation, and not by a warning (nothing looks again).
- **No warning for a Resource registered before this stage** that its read login can write, or that its structure login sees nothing: they come with the next registration or replacement of logins, and `hidden` in each pull.
- **Moving files** when a Storage Resource's location is changed, and **renaming** a Resource (a Resource is removed and registered again).
- **A record of changes to Resources** beyond the program's log: the Resource in force is what the platform database holds.

### What changes in earlier sections

- "The tool signs in through the browser: The installation's key": "Without it the program serves all the same, but OIDC cannot be connected" gains: and no database Resource and no own database is served ("At start", above). What the platform seals with the key gains: a database Resource's connection and an own database's role passwords.
- "The Application's own database: What it looks like in Postgres": "Their passwords are the platform's own and never appear in an answer, a log record or an error message." gains: and they are kept in the platform database sealed.
- "The local loop": `.vibe/local/` holds one file more, `secret-key`.
- "Installing": `deploy/README.md` says that `VIBE_SECRET_KEY` seals Resources' logins and own databases' passwords, and that losing it means supplying every Resource's logins again.
- The black-box tests: every program they start that registers a database Resource or makes an own database is started with a `VIBE_SECRET_KEY`; a test that wants none says so.
- "Resources and Grants": "Registering does not connect to the database (the ticket on Resources in full adds that check)." is struck: registering connects to every login given ("Registering a database, checked"). "`GET /v1/resources/<name>` and `GET /v1/resources` ... for every signed-in User" is unchanged; `PATCH` and `DELETE` on the path are administrators' ("Who may"). "A Resource's name is 1 to 63 characters..." stays. The sentence "`name`, `kind`, `description`, `owner`, `contact` and `connection` with its `read` login are required." gains the bounds of "What the fields take".
- "The platform's API": the table gains `409` `too-many`, `409` `wrong-kind`, `409` `connection-incomplete`, `409` `changed-meanwhile`, `409` `no-secret-key` (stage one gave it for a registration) and `422` `login-failed`, `503` `busy`. The `413` row gains: "(64 KiB for the requests of "Resources and Grants in full")". The order sentence "`not-an-administrator` comes before `not-found`" holds for the new paths.
- "Pulling a Resource's structure: What is in the structure": "Every ordinary table, partitioned table, view and materialized view of every schema except Postgres's own (`pg_catalog`, `information_schema`, `pg_toast`, and any `pg_*`), whatever the pulling login may do with them." becomes: "... that the Resource's read login or its write login holds a privilege on, or on a column of ("A login limited to some tables")". "The fingerprint" stays as it is ("whichever login pulled it" holds). "On the platform's API" (`GET /v1/resources/<name>/structure`) gains `hidden`, and "The tool" (`vibe pull`'s output) gains it. "What a pull reads": "Every statement the puller sends is a fixed text of the program's ... that reads from `pg_catalog` and nothing else" gains: and looks up the Resource's read and write roles in `pg_roles` and asks Postgres what they may do with `has_table_privilege` and `has_any_column_privilege`.
- "Storage: Registering a Storage Resource": "**No message, answer or log record holds the directory's path**" gains: except `location` in `GET /v1/admin/resources` and `GET /v1/admin/resources/<name>`.
- "Storage: What this does not close": "Showing a Storage Resource's location to a Platform administrator, changing it, or removing a Resource: the ticket "Resources and Grants in full"." is struck (closed here). "A share for each Application ..." stays for the next stage.
- "A write whose answer is lost": "It holds for everything the program holds in memory: ... **a Resource's Grants**, and **the Resources**." gains "a Resource's logins, location, description, owner and contact, and its removal"; the `fix` of `grants-unknown` is widened as above; the `grants-unknown` row of "Refusal reasons" is unchanged.
- "The tool signs in through the browser, and OIDC is connected from the tool: What this does not close": "Other commands for Platform administrators: the tickets on Resources and Grants in full and on what Platform administrators see." is closed for Resources, open for Grants. `vibe admin --help` names the new commands.
- "What Platform administrators see and stop": "`/v1/admin/`" gains `resources`. "The Dashboard for Platform administrators: Resources and Grants, read only": its sentence "**No form**: nothing on this page gives, changes or revokes a Grant, or registers a Resource" and its words about the platform's API stay as they are in stage two; "With no Resource registered: words saying that none is registered yet and that a Platform administrator registers one on the platform's API" stays true until the next stage and is then changed to name `vibe admin resource register`.
- "The tool: Listing Resources": `vibe resources` is unchanged.
- Stage three. "Resources and Grants": "`POST /v1/resources/<name>/grants` ... Answers `200` with `{ "resource", "group", "access" }`" gains `changed` and `was`; "`GET /v1/resources/<name>/grants` ... `{ "grants": [ { "group", "access" } ] }`" gains `granted_by` and `granted_at` ("Grants in full"). "The platform's API": `409` `too-many` is also a 1,001st Grant on a Resource.
- Stage three. "Storage: Who is allowed": "(replaced by another level; withdrawn, once a Grant can be)" becomes "(replaced by another level; withdrawn)". "Storage: Grants on it": "`GET /v1/resources/<name>/grants` is unchanged" gains the two members; a Storage Resource's Grant is revoked as a database's.
- Stage three. "The Dashboard for Platform administrators": "Resources and Grants, read only" is replaced by "The Dashboard: a Resource's page and its Grants" where the two differ: its "**No form**" bullet and its words about the platform's API are struck; "What cannot be shown ... when a Grant was given and by whom" is struck (the Resource's page shows it), and "whether a Resource's database can be reached or its logins work" becomes: whether the program serves it (`usable`), not whether its database answers now; "With no Resource registered" names `vibe admin resource register`; "All on one page: `GET /v1/resources` has no paging" becomes the paging of `GET /v1/admin/resources`. Its "What this does not close" bullets "**The forms that give, change and revoke a Grant** ..." and "A paged list of Resources, and a bound on the number of Resources and of a Resource's Grants ..." are closed. The walk's step 6 grows as above. "Outbound calls: The Dashboard" said that this ticket would hold the forms of the outbound list; it does not (the ticket's criteria name Grants only), and that sentence now says that an entry is added and removed with the tool.
- Stage three. "A write whose answer is lost: What can happen": "a Grant set again is the same Grant" gains: and answers `changed` false; a Grant revoked again answers `changed` false. "The tool signs in through the browser, and OIDC is connected from the tool: What this does not close": "Other commands for Platform administrators ..." is closed for Grants too. `vibe admin --help` names `grant`, `revoke` and `grants`.
- Stage three. `deploy/README.md` says that a Group is given access with `vibe admin grant` or on the Dashboard's page of the Resource, that `vibe admin revoke` takes it away at once in every Application, and that `vibe admin grants` lists who can reach what.
- Stage four. "Storage: Bounds": "**Files open at once** ...: 16 for one request, 512 in the program" gains "and 128 for one Application"; "**The file threads and their waits** ...: at most 64 jobs waiting for them" gains "and at most 16 of one Application". "Storage: What this does not close": "**A share for each Application** of the program's 512 open files and of its file threads ..." is struck (closed here).
- Stage four. "A host call's arguments are bounded: The bounds": "**The program: at most 256 MiB** ..." gains "and one Application at most 64 MiB of them", answered the same; "Each of the three is answered at once" holds for the share too. Its "What this does not close": "**A share for each Application of the program's 256 MiB** ..." is struck.
- Stage four. "Outbound calls: Bounds": "256 under way in the program; a call that finds none free waits up to 5 seconds, then `unavailable`" gains "and 64 for one Application, waited for the same". Its "What this does not close": "**A share for each Application** of the program's 256 calls ..." is struck. The lookups' share (16 of 64 for one Application) is unchanged.
- The black-box harness, as a promise to the test agent: **every test that registers a database Resource registers it with logins that connect** (a registration whose login cannot connect is now `422` `login-failed`). A test that registers one to test something else uses a real shared database ("How the tests get a Postgres": `SharedDatabase`) and its roles; a test that needs a Resource nobody can reach (a database that is down) registers it with real logins and then stops or drops what it connects to, or replaces its logins, and does not register it unreachable. The harness gains helpers that make a role limited to some tables and a role that can write, for the probe's warnings and for the limited login's test. The helpers through which tests register a database Resource today, and which of them use logins that cannot connect, are listed in the ticket's notes, not here.
- `deploy/README.md` says how to register a Resource with the tool (`vibe admin resource register`), that passwords are given in the environment, that a Resource's logins are checked when they are supplied, and that a pull lists the tables the read or write login holds a privilege on.

## No argument and no native of the runtime lets an Application stop the program (ticket: No argument and no native of the runtime lets an Application stop the program)

One program serves every Application of an installation (ADR 0015). Whatever the code of one Application does in a request, with whatever function it can reach and whatever it passes to it, **the program goes on serving**: that request ends in the code's own answer, in the fixed `500`, or at one of its limits; every request of another Application, in flight then or sent later, and every later request of this one, is answered as if the first had never been made; so is every other request of this Application in flight then, but where the first ended the Application's engine process ("A failure the code cannot catch: Out of memory"; "Each Application's code runs in a process of its own"), which takes them with it. The program does not exit, is not ended by the system, and its log has no record of a panic.

A test of this section always ends the same way: after the hostile request, **a request of another User to another Application is answered normally by the same program** (the same process: it was not started again), and so is a next request to the hostile Application.

### What Application code can reach

The runtime the platform builds on has natives for kinds of operation the platform does not serve: its own key-value, storage, database and SQL bindings, bindings to other workers and to durable objects, WebSockets, and a `fetch` of its own. **They are not there.** At load and in a request, none of these is a property of `globalThis`, and no object the code can reach has one of them:

`__nativeFetchStreaming`, `__nativeBindingFetch`, `__nativeBindingStorage`, `__nativeBindingKv`, `__nativeBindingDatabase`, `__nativeBindingD1`, `__nativeBindingWorker`, `__nativeBindingDurableObject`, `__nativeDurableObjectId`, `__nativeObjectStorage`, `__nativeObjectSocketId`, `__nativeObjectSocketAccept`, `__nativeObjectSocketSend`, `__nativeObjectSocketClose`, `__nativeObjectSocketAttachment`, `__nativeObjectSockets`, `__nativeWebSocketConnect`, `__nativeWebSocketPair`, `__nativeWebSocketAccept`, `__nativeWebSocketSend`, `__nativeWebSocketClose`, and the classes built on them: `WebSocket`, `WebSocketPair`, `DurableObject`.

- `typeof` each is `"undefined"`; no own property of `globalThis` has a name that begins `__nativeBinding` (but `__nativeBindingInvoke`, which is the platform's own way to its host and is the glue's function, "The raw interface"), `__nativeObject`, `__nativeDurableObject` or `__nativeWebSocket`.
- They are absent, not hidden: nothing the code does (deleting, redefining, a new realm made with what it can reach, a function's `constructor`) brings one back.
- What the platform serves is unchanged and still works without them: the platform's host calls, `fetch` to listed hosts, the request and the response with their streams, timers, `console`, `crypto`, text encoding, `URL`, `URLPattern`, compression streams and the other standard interfaces. An Application that used none of the removed names is served exactly as before.

### Arguments

For **every function the code can reach** — every function that is an own property (enumerable or not, by name or by symbol) of `globalThis`, of an object reachable from it through own properties down to three levels (`crypto.subtle`, `__ow` and its operations, a constructor's static methods, a `prototype`'s methods), the platform's glue included — called as a function and, where it can be, with `new`, with each of these as each of its first four arguments and with none at all:

- nothing, `undefined`, `null`, a number (`0`, `-1`, `NaN`, `Infinity`, `2**53`, `2**64`), a BigInt, a string (empty, short, 16 MiB), a symbol, a boolean, a function, a plain object, an array, a typed array (empty, 1 MiB, one whose buffer was detached), an `ArrayBuffer`, a `Date`, a `RegExp`, a `Promise`;
- an object whose property read throws: a getter that throws for every name the function could read (through a `Proxy` whose `get`, `has`, `ownKeys`, `getOwnPropertyDescriptor` and `getPrototypeOf` each throw), and one whose getter throws only on its second read;
- a `String`, `Number` and `Boolean` object whose `toString`, `valueOf` and `Symbol.toPrimitive` throw; an array whose index getter throws; an object whose `toJSON` throws; an iterable whose iterator throws;
- a value that refers to itself (an object in its own property, an array in itself), a value nested 100,000 levels deep, an array of length `2**32 - 1` with nothing in it, an object with 1,000,000 properties;
- an argument that, when read, calls the same function again (a getter that re-enters), and one that makes the request's answer or ends a stream while it is read.

the program goes on serving. The call itself may return, throw (a getter's own error is thrown as it is, or a `TypeError` takes its place), never return within the request's limits (the request then ends at its limit with the fixed `500`), or end the request; none of that is specified, only that it is this request's affair.

This holds for the standard built-ins too (they are the engine's and are called the same way), so that the test does not depend on a list of the runtime's natives: it finds the functions by walking.

### Bounds decided before the allocation

A native that makes the host allocate, or work without being interrupted, by a size the code chooses decides the bound before it allocates or starts:

- **`crypto.subtle.deriveBits` with PBKDF2**: `length` at most 4,096 bits (a multiple of 8, as the standard asks), and `iterations` times the number of hash blocks derived (`length` in bytes divided by the hash's output length, rounded up) at most 2,000,000. Past either, the promise rejects with an `OperationError` and nothing is allocated or derived. Within them it derives what the standard says (a derivation of 600,000 iterations of SHA-256 for 256 bits is taken). The native of the same name on `crypto.subtle`, called directly, has the same bounds.
- **Compression** (`CompressionStream`, `DecompressionStream`, and the operations of `__ow` under them): **what one chunk becomes is at most 16 MiB** (16,777,216 bytes; chosen by the agent). A chunk whose output would pass it errors the stream (its `readable` fails and its `writable` rejects, with a `TypeError` or `RangeError` whose message names the bound); the host has not built more than the bound. A chunk of 64 KiB of ordinary text or JSON is far within it; a chunk of zeros compressed a thousandfold is the case it stops. **At most 16 codecs open at once for one request** (as it has 16 streams of its own, "Storage: Bounds"). A codec is opened by the first chunk written to its stream; the write that would open a 17th rejects and fails its stream (a `TypeError` or `RangeError` whose message names the bound), and the 16 open ones go on; a codec ended, errored or whose stream was cancelled is given back, and **a stream nothing was written to holds none** (the format is still checked when the stream is made: an unknown one throws there), so code that makes a hundred streams and uses one is served. The failure is the standard's for any `TransformStream` whose `transform` throws or rejects: the error fails its `readable` and rejects the write, for a stream the code made itself as for a codec's (a read on it does not wait for ever).
- **A buffer the host makes for the code counts as one the code makes.** The request's buffers (`ArrayBuffer`s and typed arrays) are bounded together at 64 MiB, as before; from this ticket on that includes the ones a native returns (a `TextEncoder`'s bytes, a codec's output, a digest, a signature, random bytes): the call that would pass the bound throws a `RangeError` and makes nothing, so code that keeps what `TextEncoder.encode` returns for a 8 MiB string ten times over is refused, not served from memory nobody counts. **Only what the code still holds counts**: a buffer nothing refers to any more is given back before a call is refused, as it is for a buffer the code makes itself, so a loop that encodes 1 MiB a hundred times and keeps none is served. **A chunk the host cannot hand over** because the request's buffers are full (of the request's body, a stored file's, an outbound answer's) **fails the stream it belongs to**: the read rejects; a body is never shorter than it was with no error to say so.
- **A native that copies what it is given** (the bytes of a digest, a signature, a key, a codec's chunk, a `TextDecoder`'s input) copies at most the request's 64 MiB of buffers: an argument larger than that, which a view on a `WebAssembly.Memory` can be (its memory is not one of the request's buffers, "What this does not close"), is refused with a `RangeError` (thrown, or the promise's rejection) before a byte is copied. **A string a native reads is bounded the same way**: a text it is to encode or hash is at most the same 64 MiB, and a name (an algorithm, a format, an encoding's label, a key's use) at most 1 KiB (chosen by the agent), whatever value the code put where the name belongs (a 65 MiB typed array there is not turned into a string of its numbers); past it the call throws a `TypeError` or `RangeError` and nothing is copied. What is taken as a name: a string; a `String` object, as the string it holds, read without running a conversion of the code's (`new CompressionStream(new String("gzip"))`, `new TextDecoder(new String("utf-8"))` and `crypto.subtle.digest(new String("SHA-256"), data)` do what the plain string does); and, where an encoding's label belongs, a number or a boolean as its text, `null` as the label `null` (which no encoding has: a `RangeError`) and `undefined` as the default `utf-8`, as the standard has them. Any other object there (one with a `toString` of its own, an array, a view) is a `TypeError`, where the standard would convert it (chosen by the agent: the engine makes a string of any size the conversion asks for, "Out of memory" below, so the platform converts nothing it has not bounded).
- **A string a native makes for the code** (the text a `TextDecoder` gives back) is refused with a `RangeError` before it is made when the request's heap has no room for it, or when the text and its copy on the way would together pass 96 MiB (chosen by the agent: about 48 MiB of plain ASCII, about 19 MiB of anything else); and a native that works through its input for long looks at the request's end as it goes, at least every 64 KiB, so a decode that would run past the request's CPU limit is cut there with the fixed `500`, in whichever turn of the request it runs (the first, or one after an `await`).
- **A value the host reads whole** (what a native turns into a value of its own: the input of a `URLPattern`, the object an operation of `__ow` takes) is read to at most 65,536 values in all, elements, properties and what is nested in them counted together (chosen by the agent); past that the call throws a `TypeError` or `RangeError` and the host keeps nothing of it. The arguments of a host call are not read this way and have their own bounds, in bytes ("A host call's arguments are bounded").
- **The answer is read with a bound too.** What the code answers is the code's: its `status`, its `headers` and its body may be any value at all (a `Proxy` whose traps throw, a `headers` whose inner map the code replaced, a header whose value is an array of length `2**32 - 1`, a million headers, a status that is an object whose conversion throws). An answer has **at most 100 headers and 64 KiB of them together** (names and values, those the code set, before the platform drops or adds any; a name set twice counts as it is sent; the bounds of an outbound call's, chosen by the agent); one past either, and one the host cannot read as an answer, fails the request as code that throws does: the fixed `500`, the reason in the program's log, nothing else.
- A test may measure the program's resident memory: none of these makes it grow by more than 128 MiB for one request, whatever the code asks for.

### A failure the code cannot catch

Each of these ends **that request** with the fixed `500`: the program serves on, requests of other Users in flight at that moment on other Applications are answered normally, and so are those on the same one except where a bullet says the Application's engine process ends; the next request to the same Application starts clean.

- **Out of memory.** Code that fills its heap (64 MiB) in small pieces (an array that grows for ever, strings kept in a list) ends its request and nothing else, and so does a result a native would make that the heap has no room for (the string a `TextDecoder` makes of 32 MiB of bytes that are not UTF-8). The request is ended within its time limit. **An allocation the engine has to make in one piece and cannot** (`new Array(2**27).fill(0)`; `Array.from({ length: 1e8 })`; `Array.from` of a string of 16 MiB; `"a".padEnd(2**28).split("")`; an object given a million properties; a chain of a million promises; a `catch` that goes on allocating large pieces after the first failure) **ends the Application's engine process**: the engine ends its process when its heap is full and gives an embedder no way to refuse the allocation. That request is answered with the fixed `500` at once, and so are the other requests in flight on the same Application at that moment ("Each Application's code runs in a process of its own: A fault ends the Application's requests, and nobody else's"); requests on other Applications are answered normally, the program serves on, and the next request to the Application starts clean in a fresh process. An expression that only looks large and for which the engine needs no such memory (`"x".repeat(2**29 - 24)` is kept as a rule for making the string, not as its characters, until something reads them) may be answered, and so may a string the engine does make past its 64 MiB (a `JSON.stringify` of 80 MB); what is promised either way is that the program serves on, that the program's own memory does not grow by more than 256 MiB for one such request, and that the engine process's is held to its limit (a test may measure both).
- **Stack.** Recursion without end in the code is a `RangeError` the code may catch (then it goes on and its answer is its own) or not (the fixed `500`). Recursion through the engine and the natives does not end the program either: a getter that calls the function reading it, a `toJSON` that stringifies itself, a `Proxy` whose trap reads the proxy, `JSON.parse` of 1,000,000 opening brackets, a regular expression nested 100,000 deep, `structuredClone` of a value nested 100,000 deep, a `Promise` chain of 1,000,000, and recursion that fills the stack and then calls each native once from the deepest frame.
- **Termination.** Code that never yields (a loop; a loop in a microtask; a loop in a timer's callback; a loop in a `finally` and in a `catch` of the error that ended the first loop; a regular expression that backtracks for ever; a comparator of `sort` that loops) is ended at its CPU limit, and code that never answers at its time limit ("What an Application is handed"), each with the fixed `500`. Code cannot catch the end, and nothing it registered (a `finally`, a timer, a promise's reaction, a stream's callback) runs after it.

### Every change to the runtime is listed

`vendor/VENDORED.md` lists every change made to the vendored runtime and to any other crate vendored for this (with the reason, the files, and the test that holds it), as it does for the earlier patches.

### What this does not close

- **A native the code cannot interrupt** still runs to its own end: a derivation within the PBKDF2 bound (about a second), a digest of a 64 MiB buffer. One engine thread serves several requests, and they wait while it runs. The bounds above keep each such call short; a limit on what one request may take of a thread in all is the ticket "Limits per request".
- **Memory the engine does not count**: a `WebAssembly.Memory` (up to what the engine allows for one, and any number of them), what the engine keeps outside its heap for compiled code and regular expressions, and what the host queues for timers a loop sets without yielding. These are bounded by the request's CPU and time limits and, together for an Application, by its engine process's memory limit ("Each Application's code runs in a process of its own: The memory limit"); a bound for one request is the ticket "Limits per request" ("allocates without bound").
- **The limits themselves** (64 MiB of heap, the CPU and time limits) are fixed numbers of the program, as before; setting them is the ticket "Limits per request".
- A bug in the engine itself (V8) that an argument can reach is outside what this section can promise; the walk above would find one that a plain call provokes.

## Each Application's code runs in a process of its own (ticket: Each Application's code runs in a process of its own)

The design is ADR 0024. What follows is what an outsider can observe of it: a request's answer, the program's log, the Application's log entries, and the processes the program starts. Everything an Application's code could do and was answered before, it can do and is answered now: every other section of this contract holds as it stands, but for the sentences "What changes in earlier sections" names.

### The engine process

- **An Application's code never runs in the program itself.** It runs in an engine process: a child of the program (the same executable, found again by the program's own, never by a name on the `PATH`), one for each Application that has been asked for. `vibe serve`, `vibe dev` and `vibe request` all run code this way.
- **Started when first asked for.** The first request to an Application whose engine process is not running starts one, and is answered as any request is. The program's log has `application-process-started` with `application` and `process` (the process's id), written when the process exists, before it has said anything. An Application nobody asks for has no process; a request answered before the code is given (not signed in, not shared, disabled, `405`, `413`) starts none. From "A Version is made only of a bundle that loads" a Version sent starts one too when the Application has none, since its bundle is loaded in it: the same record, and the process is stopped when idle like any other (a load is a request in flight for that count, and for `requests` when a process ends under it).
- **A start that fails is said.** When the program cannot start the process at all, its log has `application-process-not-started` with `application` and `error` (a word: `not-found`, `permission`, `resources` or `other`). A process that was started and does not say its first word to the program within 5 seconds (chosen by the agent), or ends before it does, is ended as any process that falls is: `application-process-ended` with `reason` `fault`, `requests` 0. Either way it counts as an early fall of "An Application that falls again and again", and the requests that were waiting for that start are answered `503` with `retry-after`, as a request in the wait is: no code ran for them, and they have no log entry.
- **One for all its Versions.** A request to a Version sent after the process started is served by the same process; a go-back is too.
- **Stopped when idle.** An engine process with no request in flight for 2 minutes (chosen by the agent) is ended: `application-process-ended` with `application`, `process`, `reason` `idle`, `requests` 0. The next request starts another. A request that arrives while its Application's process is being ended (for `idle`, or for `room` below) waits for that end and starts another, inside its own time limit; it is never answered `503` for that.
- **At most 64 at once** (chosen by the agent). A request that needs a 65th ends the engine process that has been without a request in flight for longest (`reason` `room`) and starts its own; when every one of the 64 has a request in flight, it is answered at once `503` with `retry-after`, as the program answers when it is busy, and no code runs.
- **What it is not given.** The engine process's environment is empty. It has no file of the program's open but its two channels to the program (its standard input and standard output) and standard error: no connection to any database, no listening socket, no file under the Storage directory. Nowhere in its memory is the installation's key (`VIBE_SECRET_KEY`), the password of the platform database, the password of any Resource's login, or the setup credential; a test looks for each of them in the process's environment, its command line, its open files and its memory while requests that use the Resources are in flight (and finds there, by the same search, a marker the Application's own code holds, so that the search is known to find what is there). Each secret is looked for as the text it was given as and, where the program decodes it, as the bytes it stands for.
- **What it writes to standard error is the program's to keep, and bounded.** The program reads it and keeps the last 4 KiB (chosen by the agent); nothing of it reaches the program's own standard error or standard output as it is, so the program's log stays one JSON record a line whatever an engine process writes.
- **A fault the program saw says what it saw.** When the program ends an engine process as a `fault` for something it saw itself, its log has, before that process's `application-process-ended`, one `engine-fault` record with `application`, `process`, `error` and `detail`. `error` is a word: `silent` (no first word within 5 seconds, or no sign of life for 10), `channel-closed` (one of its two channels ended), `channel-failed` (one of them broke: `detail` has what the channel said) or `exchange-failed` (the process answered an exchange otherwise than it must, or not within the request's time). `detail` is a text for a person and may be empty; nothing compares it. A process that ended by itself or was ended from outside has no such record: its `code` or `signal` and its `said` are what there is. (Chosen by the agent: without this a fault in the program's log does not say whether the channel, the wait or the answer was at fault.)
- **An engine process that leaves by itself says why.** When one of its channels ends or breaks and the program has not told it to stop, it writes one line saying which and why to its standard error (so `said` has it) and its exit code is not 0: an engine process never ends with code 0 while the program still counts on it.
- **A process group of its own.** An engine process is not in the program's process group: a signal sent to the program's group (Ctrl-C at a terminal where `vibe serve` or `vibe dev` runs) reaches the program and not its engine processes, which the program then ends itself (`stopping`, below). The program ends an engine process by ending its group.
- **Its only parent.** When the program is stopped (`SIGTERM`, `SIGINT`, the local run ending) every engine process is gone within 5 seconds of the program (`application-process-ended` with `reason` `stopping` for each, before the program's own end). When the program is killed outright (`SIGKILL`), each of its engine processes ends by itself within 5 seconds, a request of code that never yields in flight in it or not.

### A fault ends the Application's requests, and nobody else's

An engine process that ends without being asked to (the engine ending it because its heap is full, any fault of the engine, the memory limit below, a signal from outside, a process that no longer answers the program) takes with it the requests in flight in it, and nothing else:

- **Each request in flight in it** is answered with the fixed `500`, at once (not at its time limit), and its log entry has an `uncaught` whose text says the Application's process ended and why: `the Application's process ended: out of memory` (the engine's own, or the limit below) or `the Application's process ended: a fault` (anything else). The program's log has the same `uncaught` record for each. The transactions it held are rolled back and its open bodies ended, as for any request that fails; an operation of it that the program was carrying out is ended as one of a request that ended is: a put or a statement still running has its entry `failed` with `error` `request-ended`, and a `fetch` under way the entry it has when its request ends by itself. The word never depends on what the program saw first: `body-failed` says that a body itself failed while its request was in flight (the code's stream errored, the request's body failed under its reader, a bound of the body was passed), and a body whose source goes away with its request or with its process is no failed body but an operation given up. This holds however the process ends, its end for the memory its own code took included: 5 seconds after the process's end no entry of a request that was in flight in it is `unfinished`.
- **The program's log** has one `application-process-ended` with `application`, `process`, `reason` (`memory` or `fault`), `requests` (how many were in flight in it), `code` or `signal` as the operating system gave them (neither when the program ended it itself at the limit), and `said`: the last of what the process wrote to its standard error, at most 4 KiB.
- **`memory` or `fault` is what happened, not what was written.** `reason` is `memory` when the engine ended the process itself because it was out of memory (the process ends with an exit code of its own for that) or when the program ended it at the limit below; every other end is `fault`, a signal from outside included (`SIGSEGV`, `SIGKILL`, `SIGABRT`: `signal` 11, 9, 6). What the process wrote to standard error is kept in `said` for a person and decides nothing.
- **A process that no longer answers.** The program asks each engine process for a sign of life every 2 seconds; one that has given none for 10 seconds (chosen by the agent; a process stopped by a signal, or whose side of the channels hangs) is ended as a `fault`, and its requests in flight are answered as above, then and not at their time limit.
- **Every other Application notices nothing**: a request to another Application in flight at that moment, and one sent a moment later, are answered normally, by the same program (the program's own process id is the same before and after) and, for one in flight, by the same engine process as it began in.
- **The next request to the Application that fell**, once the wait of "An Application that falls again and again" is over (there is none when the process had lived 60 seconds), starts a fresh engine process (another `process` in `application-process-started`) and is answered normally.
- **A Platform administrator sees it** where they see any failed request: the Application's log entries (the logs API, the tool, the Application's page) hold each lost request with the text above.

This is what makes the out-of-memory cases of "A failure the code cannot catch" hold, every one of them: `new Array(2**27).fill(0)`, `Array.from({ length: 1e8 })`, `Array.from` of a string of 16 MiB, `"a".padEnd(2**28).split("")`, an object given a million properties, a chain of a million promises, a `catch` that goes on allocating large pieces. Each is answered with the fixed `500` and `reason` `memory`; what differs from the earlier promise is that other requests in flight **on the same Application** at that moment are lost with it.

### The memory limit

- **An engine process may hold 2 GiB** of resident memory and swap together (chosen by the agent; a fixed number of the program until the ticket "Limits per request"). Past it the process is ended, by the operating system where it has a limit that fits, else by the program, which looks at each engine process often enough to hold the bound of the next bullet: `application-process-ended` with `reason` `memory`, and its requests in flight end as in "A fault".
- This bounds what the engine does not count ("No argument and no native of the runtime lets an Application stop the program: What this does not close": a `WebAssembly.Memory`, any number of them; one string larger than the heap, such as a `JSON.stringify` of 80 MB): code that grows and fills `WebAssembly.Memory` without end is ended at about 2 GiB with the fixed `500` (the process and every process it started never hold more than 2 GiB and 256 MiB together, as a test measures them every 50 ms), the program serves on, and the program's own memory does not grow by more than 256 MiB meanwhile.
- **The limit is the process's, not a request's.** Requests in flight on one Application share it: when together they hold more than it, all of them are lost. With a request's own bounds as they are (a heap of 64 MiB, buffers of 64 MiB) that takes sixteen requests each at its bounds at the same moment. **An engine process takes at once what the program took before**: as many engine threads as the machine has cores (at least 2, at most 8), each running 32 requests, so 256 running on a machine of 8 cores or more. That many in flight at once, each doing little (waiting on a timer), hold about 520 MiB (measured before the split: ADR 0024, "Measured") and are all answered `200`, none `503` and with no process ended; a test sends them (32 times the machine's cores, at most 256) and reads the engine process's memory.
- **On macOS**, where only the local run exists, the 2 GiB is not held in this version: the program does not read an engine process's memory there (the engine's own out of memory ends the process as everywhere). With the ticket "The tool on Linux, macOS and Windows, installed as an npm package".
- The rig counts an engine process's memory to the program that started it: its own cap ("A test of hostile code is safe while it is red", `AGENTS.md`) is on the program and its engine processes together.

### An Application that falls again and again

- An engine process that ends by a fault (`memory` or `fault`) 60 seconds or more after it started is started again by the next request, with no wait. One that ends by a fault sooner is not started again at once: the wait is 250 ms after the first such fall and doubles with each one after it, to at most 30 seconds; a process that lives 60 seconds ends the count, and the next early fall waits 250 ms again (chosen by the agent).
- **A request that arrives in the wait** is answered at once with `503` and `retry-after` (the whole seconds left, at least 1) and starts nothing. No code ran for it: it has no log entry and no `printed`, `uncaught` or `host-call` record.
- So an Application whose every request ends its process starts at most 8 processes in 20 seconds however many requests it is sent, and requests to other Applications are answered meanwhile within their usual time; a test sends such requests for 20 seconds beside a healthy Application and measures both.

### A request ended at a limit, and a stack overflow, are as before

A request ended at its CPU limit, its time limit or its heap's limit reached in small pieces, and recursion without end, end **that request** only: other requests in flight on the same Application are answered normally and the engine process lives on (its `process` is the same before and after, and there is no `application-process-ended`).

### The local run

`vibe request` and `vibe dev` run the project's code in an engine process too. A request whose code ends the process (`new Array(2**27).fill(0)`) is answered with the fixed `500` and the reason, as deployed; `vibe dev` serves the next request, and `vibe request` exits as it does for any failed request. Ending `vibe dev` ends its engine process, and so does `vibe request` ending, however it ends.

### What the boundary does not change for a request

- **Waiting for the engine process is inside the request's time limit**, never on top of it: a request that had to wait for its process to start, or for a Version's code to be given to it, is ended at the same moment as one that did not.
- **No line is lost on the way.** Every line the code prints is a `printed` record in the program's log, in the order printed, however fast the code prints and however busy the program is; the bounds on what a log entry keeps ("Logs") are the only cut.
- **A call the code made is decided, awaited or not.** A host call the code made while its request was in flight is decided by the program as it was before this stage, also when the code does not await it and its request ends at the next moment (it answers at once): the call has its `host-call` record and, where its operation has one, its Operation log entry. It is never dropped on the way and never answered as a call made with no request in flight. One that has not finished when its request ends is given up as before: its entry is `failed` with `error` `request-ended`. This costs the request's answer nothing that can be measured ("What it costs").
- **A call the program refuses for its size crosses as a size only.** The engine process says how large a call's arguments are before it sends them; the program decides the Application's share and its own 256 MiB on that, and the arguments of a call it refuses never enter the program.

### What it costs

Measured on the development machine and written into ADR 0024, "Measured": the time of the first request to an Application whose process is not running, the memory of one idle engine process, and what the boundary adds to a request with no host call and to one host call. A test holds the first two to a bound: a first request is answered within 2 seconds, and an engine process that has answered one request and has none in flight holds at most 128 MiB (chosen by the agent; set from the measurements with room).

### What changes in earlier sections

- "No argument and no native of the runtime lets an Application stop the program", its first paragraph and "A failure the code cannot catch": requests in flight on the same Application are no longer promised to be answered normally where the hostile request ends the Application's engine process (out of memory in one piece, the memory limit). They are changed in place.
- "Out of memory" there: the cases that were "not held yet" are held, as said above, and their tests are no longer ignored.
- "A host call's arguments are bounded", "The bounds": calls made together all count towards a request's 1,024 until each is answered, also those the host refuses at once. It is changed in place.
- "What this does not close" there, "Memory the engine does not count": bounded by the engine process's memory limit from now on.

### What this does not close

- Within one Application, requests of different Users share an engine process: code that breaks out of the engine reaches the other requests in flight in that process, and can ask operations as their Users. It reaches no credential and no other Application. A process for each request would close it (ADR 0024, "Considered options").
- The engine process is not yet denied the rest of the system (the network, the file system, system calls it does not need); it is given nothing of them, and nothing stops code that breaks out of the engine from asking the system for them with the program's own rights. Roadmap.
- **Code that breaks out of the engine itself** (a fault of V8 that lets an Application's code run as the engine process, outside everything the platform gives it). The program trusts what its engine process says (the size of a call, the time a request has left, which request a call is for): the part of that process that speaks to the program is the platform's own code, and an Application's code can make it say only what it lets it. Code that has taken the process over can say anything, and what the program does then (a message past its bound, a call given a false size, a request named that is not its own) is not held in this version; nor is that process denied the rest of the system, as the bullet above says. The product owner's decision of 2026-11-29: both come together, with the confinement of the engine process, when the platform is to run code of people it does not trust (ADR 0024, "What the program trusts").
- Windows: the ticket "The tool on Linux, macOS and Windows, installed as an npm package".
- Setting the limits (the 2 GiB, the 2 minutes, the 64 processes): the ticket "Limits per request".

## The administrators' list, and Group information that is missing (ticket: The administrators are a list of people and Groups, and missing Group information is said)

The first ticket of ADR 0025 (the product owner's decisions of 2026-11-29). Until it, the Platform administrators were the members of one Group the identity provider reported, and a token that brought no Groups was read as "no Groups" without a word. What is marked "chosen by the agent" is technical and stands until somebody finds a reason against it.

### The list

- **The platform keeps one list of administrators**, in the platform database. An entry names a person or a Group: `{ "user": "<user id>" }`, `{ "group": "<Group>" }`, or **`{ "email": "<address>" }`: a person who has not signed in here yet** (below). A user id, a Group and an address are each 1 to 256 bytes with no control character; an address has exactly one `@`, with something on each side of it. At most 100 entries. There is no `{ "everyone": true }`.
- **A User is a Platform administrator** when their id is on the list or one of their Groups, as last read, is. It is decided at each request; nothing else makes one. Being on the list by name needs no Group at all.
- **The list is empty until its first entry, and never again after**: a change that would leave it empty is refused (`last-administrator`).
- **An entry, wherever it is answered** (the API, the tool, the page): `{ "user", "name", "email", "added_by", "added_at" }` (`name` and `email` as the platform last read them at a sign-in, null when never or with the stand-in), `{ "group", "added_by", "added_at" }`, or `{ "email", "pending": true, "added_by", "added_at" }`. `added_by` is a user id, or one of three words: `setup-credential` (added while OIDC was connected with it), `host` (added with the command on the installation's host) or `upgrade` (the Group of an installation connected before this ticket). The list is in the order the entries were added.
- **Naming a person by their email address.** `{ "email": "<address>" }` in a change (letter case ignored, as in sharing):
  - exactly one person who signed in here has that address: the entry kept is that person's `{ "user": ... }`, as sharing keeps it;
  - more than one has it: `409` `ambiguous-email`, with `error.entry`, as sharing;
  - nobody has it: **the entry is kept as it is, pending**. (Sharing and the Contributors' list still answer `unknown-email` there until the next ticket.)
  - **Someone whose provider said it did not check their address is known by no address.** A person whose last sign-in or renewal had `email_verified` `false` is not the "one person" above and is not counted among the "more than one": their address named in `add` is kept pending, as nobody's (and their own sign-in does not bind it, below), and named in `remove` it takes away the pending entry only, never their own. Otherwise the rule below could be walked round: a person who signs in first with an address they only claim would be given the entry an administrator later means for its owner. It holds wherever a person is named by an address: sharing and the Contributors' list answer `unknown-email` for such an address. From the sign-in or renewal at which the provider no longer says `false`, they are known by their address again.
- **A pending entry becomes a person at the sign-in that first brings its address.** When someone signs in (or their session is renewed) with an ID token whose `email` is the address, letter case ignored, the entry becomes that person's `{ "user": ... }` in the same place, with the same `added_by` and `added_at`, in the same act as their record is written: **the session that sign-in makes is a Platform administrator's from its first request.** When that person is on the list already, the pending entry goes. The program's log has `{"event":"pending-email-bound","list":"administrators","user","email"}`.
  - **Not when the provider says it did not check the address**: a token with `email_verified` `false` binds nothing; the entry stays pending and the log has `{"event":"pending-email-not-bound","list":"administrators","user","email","reason":"not-verified"}`, once a sign-in. A token without `email_verified` binds (some providers never send it; chosen by the agent, and whether such an address may be named at all is the next ticket's question for the product owner).
  - The address decides once. Afterwards the entry is the person's id: a changed address at the provider changes nothing, and somebody else who later signs in with the old address gets nothing.
  - Two people with one address: the first to sign in with it is the one. With the stand-in, which keeps no record of people, a pending entry stays pending.
- **With the stand-in** a User is also a Platform administrator when one of their stated Groups is the one `--administrators-group` names, as before: that option is the stand-in's own way to state one, for tests and the local run. The list works with the stand-in as with OIDC (stated ids and Groups are compared with its entries).

### On the platform's API

- `GET /v1/administrators`, by a Platform administrator: `200`, `{ "administrators": [ <entry>, ... ] }`.
- `POST /v1/administrators`, by a Platform administrator, with `{ "add": [ <entry>, ... ], "remove": [ <entry>, ... ] }` (each optional, together 1 to 100 entries; an entry is one of the three forms): the change is made whole or not at all. `200`, `{ "administrators": [...], "added": [...], "removed": [...] }`: the list as it is after, the entries this request added and those it removed, as kept, as "Contributors and sharing: On the platform's API" says of its `added` and `removed`.
  - Adding an entry that is there and removing one that is not change nothing and are not refused. `{ "email": ... }` in `remove` takes away the one person's entry whom the platform knows by that address, or else the pending entry of that address.
  - `400` `malformed`: as for the Contributors (the same entry in `add` and `remove`, an entry that names two things or none, `everyone`, no entry in all, more than 100, a value that is no user id, Group or address).
  - After those: `409` `ambiguous-email`; `409` `last-administrator` (the list would be empty; `error.entries` has the entries the request would have removed); `409` `too-many` (more than 100 after the whole change; `error.entries` has those it would have added). Each changes nothing.
  - **An administrator may take themselves off** when an entry is left. Nothing checks that what is left can sign in: the way back is the command on the host (below).
  - The log gets `{"event":"administrators-changed","by","added":[...],"removed":[...]}` with the entries as kept, when something changed.
  - It holds from the next request on, for every session and tool credential, with no new sign-in.
- Everyone else: `401` without a sign-in, `403` `not-an-administrator`, in the order every administrators' request has.
- `vibe whoami`'s and `GET /v1/me`'s `platform_administrator` say what this section decides.
- **A change of the list whose answer is lost.** The list is among what the program holds in memory ("A write whose answer is lost"). A change answered `503` `unavailable` may or may not have been made, and may still be made after that answer. From that answer on, until the program has read the list back in a way that cannot be earlier than the write, **nobody is decided a Platform administrator, or not one, by what it held**: every administrators' request of the API is `503` `unavailable` with `retry-after`, and every administrators' page of the Dashboard (`/admin/...`) is the Dashboard's `503` page with `retry-after`; never `403` `not-an-administrator` to someone the list may still name, and never an administrators' answer to someone it may no longer name. Once it is settled, the list the program decides by is the database's: the change made whole or not at all. Where being a Platform administrator only adds to what a person is told or may open (`platform_administrator` of `GET /v1/me` and `vibe whoami`, an Application not shared with them, the Dashboard's list), they are taken as not one meanwhile (chosen by the agent). With the stand-in, the Group `--administrators-group` names decides throughout: it is no part of the list.

### Connecting OIDC names the first

- `PUT /v1/oidc` has no member `administrators_group` any more (it is `400` `malformed`, as any member the request does not have). It takes **`"administrators": [ <entry>, ... ]`** (optional; 1 to 100 entries of the three forms): they are added to the list, in the order the body gives them, in the same act as the connection is taken, by the asker (`added_by` the User's id, or `setup-credential`); one that is there stays as it was. Connecting never removes an entry.
- **A connection that would leave the list empty is refused**: `409` `no-administrator`, after the body's `400` and before the provider is asked; the message says to name one with `--administrator-email`, `--administrator-user` or `--administrator-group`. Nothing is changed and the setup credential stays good.
- The connection, wherever it is answered (`PUT` and `GET /v1/oidc`, the tool), has no `administrators_group`; `PUT`'s answer has `"administrators"`, the list as it is after. The `oidc-connected` record has no `administrators_group`; `administrators-changed` is written beside it when entries were added.
- A connection to another issuer or client id ends the sessions as before and **leaves the list as it is**: its people's ids were the earlier provider's ("What this does not close").
- The tool:

  ```
  vibe admin connect-oidc ... --issuer <URL> --client-id <id> \
      (--administrator-email <address> | --administrator-user <id> | --administrator-group <Group>)... \
      [--groups-claim <name>] [--scopes "..."] [--json]
  ```

  Each of the three may be given several times, and none at all when the list has an entry already. `--administrators-group` is no option of it any more (exit code `2`). `no-administrator` ends with exit code `3`. What it prints is the connection with `administrators`. It sends the addresses, then the ids, then the Groups, each in the order of the command line (chosen by the agent).
- **An installation connected before this ticket keeps its administrators**: at the first start of this program its connection's Group is the list's first entry, `{ "group": ... }`, with `added_by` `upgrade` and `added_at` the time of the connection.

### The tool

```
vibe admin administrators [--json]
vibe admin administrators add (--user <id> | --email <address> | --group <Group>)... [--json]
vibe admin administrators remove (--user <id> | --email <address> | --group <Group>)... [--json]
```

- All need a sign-in (`4`) and keep "The tool: Every command". The first prints `{ "administrators": [...] }`; the two that change print what `POST /v1/administrators` answers. In words: each entry on a line (a person by name, address and id; a Group; a pending address with the words "has not signed in yet"), who added it and when; after a change, what was added and what was removed, or that nothing changed.
- None of the three options given, for `add` and `remove`: exit code `2`. A value that could be no user id, Group or address: exit code `2`, nothing asked.
- The API's refusals keep their reasons: exit code `3` for `not-an-administrator`, `ambiguous-email` and `last-administrator`, `1` for the rest.

### On the installation's host

```
VIBE_DATABASE_URL=postgres://... vibe setup administrator (--user <id> | --email <address> | --group <Group>)... [--json]
```

- Run beside the platform database by whoever has a shell on the installation's host, as `vibe setup` is: it needs no sign-in, no setup credential and no identity provider, and works whether the program runs or not (it brings the platform database's structure up to date first). It is the way back when nobody on the list can sign in. (Who can run it can already read the installation's key and the platform database.)
- **It adds, and never removes.** Each entry as `POST /v1/administrators` would add it (an address one person is known by is that person's entry; an unknown one is pending), with `added_by` `host`. It prints `{ "administrators": [...], "added": [...] }`; in words, the entries added, or that each was there already.
- `ambiguous-email` and `too-many` end it with exit code `1` and nothing added, the reason in `error.reason` with `--json`. None of the three options, or a value that is none of its kind (empty, over 256 bytes, a control character, an address without exactly one `@`): exit code `2`, nothing added, and the platform database is not opened. Its other failures are `vibe setup`'s.
- **A running program follows within 5 seconds**, with no restart (chosen by the agent): the person or Group added is a Platform administrator from then on.
- `vibe setup` with no more words is what it was.

### The Dashboard

- **The installation's page (`GET /admin/installation`) shows the list**, with OIDC and with the stand-in: an element `data-vm-administrators` holding one element for each entry, `data-vm-administrator="user" | "group" | "email"`, in the list's order. Each has `data-vm-id="<the user id, the Group or the address>"` (as a Contributor's element has; `data-vm-user` stays the header's alone, "Said once"). A person: their name, their address and their id. A Group: its name with the mark of a Group. A pending address: the address and the words "has not signed in yet". Each with who added it (`data-vm-added-by`) and when (`data-vm-added-at`, shown in UTC to the minute); for the three words, "the setup credential", "a command on the host", "the upgrade". The element `data-vm-administrators-group` is gone.
- **One form adds an entry**: `form[data-vm-form="administrator"]`, `method="post"`, `action="/admin/administrators"`, with a `select name="kind"` (label "Add"; `Email address`, `User id`, `Group` with values `email`, `user`, `group`), a text input `name="who"` (label "Who") and one button, "Add administrator". Words under it say that an address of someone who has not signed in yet is kept until they do.
- **Each entry has a link `a[data-vm-remove]`** to `/admin/administrators/remove?<kind>=<value, percent-encoded>`, destructive in looks, named "Remove <who>" for a screen reader. That page asks, naming the entry: its `<h1>` is "Remove <who> from the administrators?"; words say that they stop being a Platform administrator at once unless a Group on the list still makes them one; one `form[data-vm-form="remove-administrator"]`, `method="post"`, the same action path, hidden `kind` and `who`, one button "Remove", and a quiet link `a[data-vm-back]` to `/admin/installation`. An entry that is not on the list: `200`, the page says so and has no form.
- `POST /admin/administrators` makes the change `POST /v1/administrators` makes with one entry in `add`; `POST /admin/administrators/remove` with one in `remove`. **Made**: `303` to `/admin/installation?changed=added | removed | nothing`, where an element `data-vm-notice="<value>"` says so. **Not taken** (a `kind` that is none, a `who` that is no id, Group or address, a field missing or given twice): `400`, the installation's page with nothing changed, `data-vm-field-error="kind" | "who"` beside the field and what was typed kept. A body that cannot be read as a form (a broken `%` escape or bytes that are not UTF-8, in any field) is not a field error: it is the Dashboard's `400` for a form that could not be read, as the Grant form answers it: a page with `data-vm-error="malformed"` and `a[data-vm-back]` to the installation's page, no `data-vm-field-error`, nothing changed. `ambiguous-email`, `last-administrator` and `too-many`: `409`, a page with `data-vm-error="<reason>"` in words and `a[data-vm-back]` to the installation's page.
- **An administrator who removed themselves** is answered the `303`, and the page it leads to is the refusal every other person gets there.
- Another method is `405` with `allow`: `POST` for `/admin/administrators`, `GET, HEAD, POST` for `/admin/administrators/remove`.
- Sign-in, the origin rule, who is refused, the bounds of a form's body, headers, escaping, the `503` while the platform database cannot be reached and "How the pages look" are those of "The Dashboard for Platform administrators" and of "The Dashboard: a Resource's page and its Grants". The pages are made with the repository's `ui-ux` skill.

### Group information that is missing is said

- **Each sign-in and each renewal reads the person's Groups to one of four states** (chosen by the agent):
  - `read`: the Groups claim is there and is an array of strings or one string (an empty array is `read`, with no Groups);
  - `elsewhere`: the token says its Groups are not in it: it has `_claim_names` with a member of the claim's name, or `hasgroups` `true` (what Microsoft Entra ID sends past its limit), and no claim that can be read;
  - `unreadable`: the claim is there in another shape (an array with a member that is no string, a number, an object, `true`);
  - `absent`: none of these. A claim whose value is `null` is as no claim.
- **In every state but `read` the person signs in, with no Groups.** Nobody is refused for it. (More than 1,000 Groups, or one longer than 256 bytes, fails the sign-in as before.)
- **The person is told.** `GET <sign-in address>/me`, `GET /v1/me` and `vibe whoami` have `"groups_read": "read" | "elsewhere" | "unreadable" | "absent"` (with the stand-in: `read`). `vibe whoami` in words says, for `elsewhere` and `unreadable`, that the company's sign-in has Groups for them that the platform could not read, and that what a Group would give them is not theirs here. On the Dashboard's list (`GET /`) a person whose state is `elsewhere` or `unreadable` has an element `data-vm-groups-notice="<state>"` saying the same and to ask a Platform administrator; with `read` and `absent` there is none.
- **The Platform administrators are told.** `GET /v1/oidc` (and not `PUT`'s answer) has `"groups_read": { "read": <n>, "elsewhere": <n>, "unreadable": <n>, "absent": <n> }`: the people who have signed in, counted by the state of their last sign-in or renewal. The installation's page shows the four in an element `data-vm-groups-read` (`data-vm-count-read`, `-elsewhere`, `-unreadable`, `-absent` on it), and under it, in words: when any is `elsewhere` or `unreadable`, that the provider has Groups for those people that were not read, and that a Grant or a sharing given to a Group does not reach them; when nobody is `read` and somebody is `absent`, that no sign-in has carried Groups, that this provider may not send them, and that people can be named one by one.
- **The log is told.** `{"event":"groups-not-read","user","state":"elsewhere"|"unreadable"|"absent","claim":"<the claim's name>"}`, level `warn`: at each sign-in whose state is not `read`, and at a renewal only when the state differs from the person's last.

### What changes in earlier sections

- "The tool signs in through the browser, and OIDC is connected from the tool: Connecting OIDC" and "Who is a Platform administrator"; "What Platform administrators see and stop: Who may"; "The Dashboard for Platform administrators: Who may", "The way in" and "The installation": who is a Platform administrator is this chapter's, wherever those say "the administrators' Group".
- "Sign-in and sessions: Starting with OIDC": "Absent, or of another shape: no Groups" is "no Groups, and said" (above).
- "Serving": `--administrators-group` stays the stand-in's.

### What this does not close

- Whether an address the identity provider does not vouch for may be named before a first sign-in (the next ticket; the default here binds unless the token says `email_verified` `false`).
- User ids on the list across a connection to another provider: they stay as written and match whoever that provider gives the same id.
- Sharing and the Contributors' list do not keep a pending address yet, and a Grant names a Group only (the next ticket). Groups of the platform, and asking a directory for a person's Groups, are the two after.
- The command on the host is not in the program's log (the entry's `added_by` `host` and its time are the record).

## A Grant is given to a person, a Group or everyone (ticket: A Grant is given to a person, a Group or everyone signed in)

The second ticket of ADR 0025 (decisions 2 and 5). Until it, a Grant named a Group and nothing else, and sharing and the Contributors' list refused an address nobody had signed in with. It builds on "Resources and Grants", "Who is allowed", "The Operation log", "Lower seam: the Authorization decision", "Grants in full", "The Dashboard: a Resource's page and its Grants", "Contributors and sharing" and "The administrators' list, and Group information that is missing". What is marked "chosen by the agent" is technical and stands until somebody finds a reason against it.

### Who holds a Grant

- **A Grant on a Resource is held by one of four**: a Group, `{ "group": "<Group>" }`; a person, `{ "user": "<user id>" }`; **everyone signed in**, `{ "everyone": true }`; or an address nobody has signed in with yet, `{ "email": "<address>" }`, **pending** until that person's first sign-in ("Naming a person by their address, in every list", below). A user id, a Group and an address are read as the administrators' list reads them (1 to 256 bytes, no control character, an address with exactly one `@` and something on each side).
- One holder holds at most one Grant on one Resource. A Group and a person of the same text are two holders, and so are a Group named `everyone` and everyone.
- **A User holds on a Resource the highest level of the Grants that reach them**: the Grant held by them, the Grants held by their Groups as last read, and the Grant held by everyone. Everyone is every User who can sign in to the installation, as in sharing. A pending address reaches nobody.
- **The Grant that decides** for a User, wherever this contract names one (`through`, below), is the one that gives them their highest level; when several give it, the person's own before a Group's, the Group first in byte order before another, a Group's before everyone's.
- **At most 1,000 Grants on a Resource**, of the four kinds together ("Grants in full": `too-many`).
- **A holder, wherever a Grant is answered** (the API, the tool's `--json`, a log record): `"group": "<Group>"`; or `"user": "<user id>"` (in an answer of the API also `"name"` and `"email"`, as the platform last read them at a sign-in, null when never or with the stand-in); or `"email": "<address>", "pending": true`; or `"everyone": true`. Exactly one of the four is there, and the other three members are left out, not null.
- A Grant holds in every Application, covers the whole Resource, and is written by Platform administrators only, as before. Being a Platform administrator is still no Grant.

### Naming a person by their address, in every list

What "The administrators' list" says of `{ "email": "<address>" }` holds from this ticket on for **a Resource's Grants, whom an Application is shared with, and its Contributors**:

- exactly one person the platform knows by that address: the entry (the Grant) kept is that person's, by their user id;
- more than one: `409` `ambiguous-email`, with `error.entry`, nothing changed;
- nobody: **it is kept pending**. `422` `unknown-email` is answered by nothing any more: "Contributors and sharing: On the platform's API" loses it, and `vibe share`, `vibe contributors add` and the Dashboard's sharing forms take such an address.
- **A pending entry is answered** `{ "email": "<address>", "pending": true, "added_by", "added_at" }` in the two lists of an Application, and as a holder (above) in a Grant. The address is kept as it was first given; two addresses that differ only in letter case are one entry.
- **A pending entry gives nothing until it is bound.** The Application is not opened by it, nobody is a Contributor by it, no operation is allowed by it. It counts like any entry: towards the 100 Contributors, the 1,000 entries of whom an Application is shared with and the 1,000 Grants of a Resource, and as an entry that is left (`last-contributor` is answered when no entry at all would be left, as before: so the last person may leave while a pending address stays, and until its person signs in nobody can change the Application; whether that should be refused is the product owner's, "May the last person leave an Application's Contributors while only an address nobody has signed in with is left?", and this is the default meanwhile). A repeat of an entry that is there, typed in another letter case, answers the address as it is kept, not as it was typed.
- **Removing by address**: `{ "email": "<address>" }` in a `remove`, or in a revoke, names the person the platform knows by it (their entry goes), and when nobody is known by it, the pending entry of that address. More than one person: `ambiguous-email`.
- **Binding.** At the sign-in or renewal whose ID token first brings the address (letter case ignored; not with `email_verified` `false`; with the stand-in never: all as "The administrators' list" says), **every pending entry of that address, in every list, becomes that person's in the same act as their record is written**: the session that sign-in makes opens what was shared with the address, changes what the address was a Contributor of, and holds its Grants, from its first request, with no restart and no second sign-in. Each entry keeps its place, its `added_by` and `added_at` (a Grant its level, `granted_by` and `granted_at`).
  - When the person is in that list already, the pending entry goes and theirs stays. For a Grant: afterwards they hold **the higher of the two levels**, with the `granted_by` and `granted_at` of the Grant that gave it (nothing an administrator gave is lost, and nothing is given that none gave).
  - The program's log has one record for each entry bound: `{"event":"pending-email-bound","list":"grants","resource":"<name>","user","email"}`, `{"event":"pending-email-bound","list":"sharing","application":"<name>","user","email"}`, `{"event":"pending-email-bound","list":"contributors","application":"<name>","user","email"}`, beside the administrators' one. `pending-email-not-bound` (reason `not-verified`) is written once a sign-in, whatever the number of entries, with `"list"` left out when the address is pending in more than one list.
  - **Never on a guess.** When the platform database does not answer the binding, the sign-in fails as a sign-in fails when the person's record cannot be written, nothing is bound, and the next sign-in binds. The program never serves by a binding the database does not have.
- **An address the provider says it did not check is not an address the platform knows a person by.** A person whose last sign-in or renewal brought `email_verified` `false` is not found by their address, in any list: naming it keeps a pending entry, which a later sign-in of theirs with the address vouched for binds. Their `email` is still shown where a person's entry is answered. (Chosen by the agent, so that naming an address before and after a person's first sign-in give the same; "The administrators' list" says it first, and it holds here for every list. Whether an unvouched address may be named at all is the product owner's: the issue "May a person be named by an email address the identity provider does not vouch for?".)

### On the platform's API

**Setting.** `POST /v1/resources/<name>/grants`, by a Platform administrator, with one holder and a level:

```json
{ "group": "sre", "access": "read" }
{ "user": "<user id>", "access": "write" }
{ "email": "ana@example.com", "access": "read" }
{ "everyone": true, "access": "read" }
```

- Exactly one of `group`, `user`, `email`, `everyone` (`true` and nothing else); none, two, or another member: `400` `malformed`. `{ "group", "access" }` is what it was.
- The answer is what it was, with the holder as answered in place of `group`: `{ "resource", "user", "name", "email", "access", "changed", "was" }`, `{ "resource", "email", "pending": true, "access", "changed", "was" }`, `{ "resource", "everyone": true, "access", "changed", "was" }`. An `email` the platform knows one person by is answered as that person's `user`. `was`, `changed`, the same level again, who set it and when, `too-many` and the order of refusals are those of "Grants in full"; `409` `ambiguous-email` comes after `malformed` and before `too-many`.
- **`write` to everyone needs a person's confirmation.** `{ "everyone": true, "access": "write" }` changes nothing: `409` `confirmation-needed`, with `error.resource`, `error.confirm` (the text to type: the Resource's name) and `error.page` (the whole address of the Dashboard's page that asks for it, `https://dashboard.<domain>[:port]/admin/resources/<name>/everyone-write`), the message saying that every person who can sign in would be able to change what is in the Resource through any Application that declares it for writing, and that a person confirms it at a terminal (`vibe admin grant <name> --everyone --access write`) or on that page. It is made only by `{ "everyone": true, "access": "write", "confirm": "<the Resource's name>" }`; a `confirm` that is not the name exactly is the same `409`. This is asked every time, also when everyone holds `write` already. `confirmation-needed` comes after `not-found` and `malformed` and before anything is read or written.
  - `confirm` with any other holder or level is `400` `malformed`, so that no caller sends it by habit.
  - **What this holds**: no request, command or form makes this Grant without the Resource's name being said a second time on purpose; the tool has no option that supplies it and reads it from a terminal only, and the Dashboard reads it from a field a person types in. The API cannot tell who typed: a program that holds a Platform administrator's credential and writes `confirm` itself is not stopped by this, and is on record (`grant-set`, with who).
  - `read` and `structure` to everyone are ordinary Grants and need none. A revoke needs none.
- The program's log: `grant-set`, `grant-revoked` and `grant-unsettled` are what they were with the holder in place of `group`: `"group": "<Group>"`, `"user": "<user id>"`, `"email": "<address>"` (a pending one) or `"everyone": true`. `grant-set` for `write` to everyone has `"confirmed": true` and level `warn`.

**Reading.** `GET /v1/resources/<name>/grants`: each entry is `{ <holder>, "access", "granted_by", "granted_at" }`. Order: everyone's Grant first, then Groups by Group in byte order, then people by user id in byte order, then pending addresses by address in byte order. `grants_more` and the 1,000 are what they were. The `grants` of `GET /v1/admin/resources` and `GET /v1/admin/resources/<name>` have the same entries in the same order (the first 200).

**Revoking.** `DELETE /v1/resources/<name>/grants/<group>` is what it was (a Group). **`DELETE /v1/resources/<name>/grants?<who>`** revokes any holder's: exactly one of `group=<Group>`, `user=<user id>`, `email=<address>`, `everyone=true`, given once, percent-decoded as the `group` of `GET /v1/admin/grants` is. None, two, one given twice, a value that is none of its kind, or `everyone` with another value than `true`: `400` `malformed`. Another parameter is ignored. Answers `200` with `{ "resource", <holder>, "changed", "was" }`, with everything "Grants in full: Revoking a Grant" says (at once, under way, a revoke asked again, `not-found` first). `email=` names the person known by the address, else the pending Grant of that address; `409` `ambiguous-email` for more than one. The collection's path takes `GET`, `POST` and `DELETE` from this ticket on (`allow` of its `405` says the three).

- **Revoking one holder's Grant leaves the others**: a person whose own Grant is revoked keeps what their Groups and everyone hold; when everyone's is revoked, each person keeps their own and their Groups'. The next operation is decided by what is left, with no renewal.

**The Grants of one holder.** `GET /v1/admin/grants?<who>`, with exactly one of `group=`, `user=`, `email=`, `everyone=true` (read as the revoke reads them; `400` `malformed` otherwise). `?group=` is what it was. The others answer the holder in place of `"group"`:

```json
{ "user": "<user id>", "name": "...", "email": "...", "grants": [ { "resource", "kind", "access", "granted_by", "granted_at" } ] }
{ "email": "ana@example.com", "pending": true, "grants": [ ... ] }
{ "everyone": true, "grants": [ ... ] }
```

- `?user=` answers the Grants that person holds themselves: not those of their Groups (asked for by Group) nor everyone's (asked for with `everyone=true`). A user id nobody signed in with: `200`, `name` and `email` null, as a Group the directory may not have. `?email=` answers as the person's `?user=` when one person is known by the address, `409` `ambiguous-email` for more than one, else the pending Grants of the address (none: `"grants": []`).
- Bounds, order (by Resource's name), "never guessed" and "from what the program holds in memory" are those of "Grants in full: The Grants of a Group".

**What a User is told.** `your_access` in `GET /v1/resources` and `GET /v1/resources/<name>` is the highest level of the Grants that reach the asker (their own, their Groups', everyone's). `GET /v1/resources/<name>/structure` and `vibe pull` are decided by it.

### Who is allowed

"Operations on a shared database: Who is allowed" and its like for Storage keep their order and their reasons. What changes:

- `no-grant` is answered when **no Grant that reaches the User is at the level needed**. `held` is the highest level the Grants that reach them give, or null. **The refusal gains `through`**: the Grant that decides (`{ "user": "<user id>" }`, `{ "group": "<Group>" }` or `{ "everyone": true }`) when `held` is not null, else null. Its `fix` names the Resource's contact, as before, and says that a Platform administrator can give access to the person, to a Group they are in, or to everyone.
- **An Operation log entry gains `"through"`**: for an operation that came to the check of a Grant, the Grant that decided: the one that let it through, or for `no-grant` the one that gives `held` (null when `held` is null). Null for an operation refused before that check, for an operation on the Application's own database, and for every entry written before this ticket. `GET /v1/operation-log`, the Operation log's entries wherever else the API answers them, `vibe admin operation-log --json` and the Dashboard's page have it; the page's entry element has `data-vm-through="user" | "group" | "everyone"` when it is not null, and names the Group in its text, one step away.
- **At once**, as "Who is allowed" says of any Grant written: a Grant given to a person or to everyone, and its revoke, hold for every operation decided after the `200`, also in a request already in flight.
- The SDK: the `no-grant` refusal's type gains `readonly through: { readonly user: string } | { readonly group: string } | { readonly everyone: true } | null`, read from the wire as strictly as its other members (a type test and `sdk_*` hold it). The template's words for `no-grant` are unchanged.

### Lower seam: the Authorization decision

The crate `authz` keeps its interface with these changes; its tests in `crates/authz/tests/` are the test agent's.

```rust
/// Who holds a Grant.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Holder<'a> { User(&'a str), Group(&'a str), Everyone }

#[derive(Clone, Copy, Debug)]
pub struct Grant<'a> { pub holder: Holder<'a>, pub level: AccessLevel }

pub struct Question<'a> {
    // as before, and:
    /// The id of the User whose request it is. Looked at only where `groups` is.
    pub user: &'a str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision<'a> {
    /// `through` is the Grant that decided; `None` on the Application's own database.
    Allow { through: Option<Holder<'a>> },
    Refuse(Reason<'a>),
}

// Reason<'a> as before, with:
//   NoGrant { held: Option<AccessLevel>, through: Option<Holder<'a>>, needed: AccessLevel }

pub fn decide<'a>(question: &Question<'a>) -> Decision<'a>;
```

- A Grant reaches the User when its holder is `User` of exactly `question.user`, `Group` of exactly one of `question.groups`, or `Everyone`. The order of the checks is unchanged. `through` is the Grant that decides, by the order of "Who holds a Grant" (the person's own, the Group first in byte order, everyone); it is `Some` exactly when a Grant reaches the User on a path that came to that check.
- Its tests are a table over: each kind alone at each level against each level needed; two and three kinds together with each being the highest; equal levels (which is named); a `User` Grant of another id and a `Group` Grant of no Group of theirs reach nothing; a Group whose text is the User's id is not their own Grant; an empty `user`; the own database (`through` `None`).

### The tool

```
vibe admin grant <resource> (--group <Group> | --user <id> | --email <address> | --everyone) --access <structure|read|write> [--json]
vibe admin revoke <resource> (--group <Group> | --user <id> | --email <address> | --everyone) [--json]
vibe admin grants (--resource <name> | --group <Group> | --user <id> | --email <address> | --everyone) [--json]
```

- Exactly one of the four says who (for `grants`, one of the five); none or two is exit code `2`, as is a value none of its kind could be. `--group` alone is what it was. The API's `ambiguous-email` and `confirmation-needed` end with `3`.
- With `--json` each prints the API's answer. In words, `grant` and `revoke` say what they said, of the person (by name when the platform knows it, and by id), of the address (that the person will hold it from their first sign-in with that address, and that nobody holds it until then), or of everyone (that every person who can sign in holds it). `grants` prints one line a Grant, the holder marked with its kind (`group sre`, `user <id> (<name>)`, `pending ana@example.com`, `everyone`).
- **`vibe admin grant <resource> --everyone --access write` asks a person.** The tool sends the Grant without `confirm` and is answered `confirmation-needed`. Then:
  - **when its standard input and its standard error are both a terminal**, it writes to standard error what the Grant means (the API's message) and a line asking for the Resource's name to be typed, and reads one line from standard input. The name exactly (the line end and nothing else dropped): it sends the Grant with `confirm` and prints the answer as any `grant`, exit code `0`. Anything else, or the input's end: nothing is sent, the message says that nothing was changed, exit code `3`;
  - **otherwise** it asks nothing and reads nothing: exit code `3`, the message (and, with `--json`, the API's refusal as it is, `error.reason` `confirmation-needed`) saying that this Grant is confirmed by a person, at a terminal with the same command or on the Dashboard's page, whose address it prints (`error.page`).
  - The tool has no option, variable or file that supplies the name: `--yes`, `--confirm` and the like are exit code `2`, like any option it does not have.
- `vibe share`, `vibe unshare`, `vibe contributors add` and `remove` take an address nobody signed in with: their answers show the pending entry, and in words say that the person will open (or be a Contributor of) the Application from their first sign-in with that address. `vibe show` marks a pending entry as one.

### The Dashboard

**A Resource's page (`GET /admin/resources/<name>`)** and the list (`GET /admin/resources`) show every kind of Grant. Each Grant's element has **`data-vm-holder="group" | "user" | "email" | "everyone"`** and `data-vm-grant="<the Group, the user id, the address, or everyone>"`, with `data-vm-access`, `data-vm-granted-by` and `data-vm-granted-at` as before, in the API's order. A Group has the mark of a Group; a person is shown by name when the platform knows it, with their address and their id; a pending address has an element `data-vm-pending` saying that nobody holds this until the person signs in with that address; everyone's says "Everyone who can sign in", and at `write` has the mark of a danger (`--danger`) and the words that every person who can sign in can change what is in the Resource. The empty state says that nobody holds a Grant.

- **The form that sets a Grant** (`form[data-vm-form="grant"]`, `action="/admin/resources/<name>/grants"`) has: a `select name="kind"` (label "Give access to"; `A Group`, `A person, by email address`, `A person, by user id`, `Everyone who can sign in`, with values `group`, `email`, `user`, `everyone`; `group` chosen first), a text input `name="who"` (label "Group, address or id"; words under it say that it is left empty for everyone), the `select name="access"` and the button, as before. The field `group` is no longer the form's.
- **Setting (`POST /admin/resources/<name>/grants`)**, fields `kind`, `who`, `access`: the change the API makes. Made: `303` to `/admin/resources/<name>?changed=granted | changed | nothing&<kind>=<who>` (`&everyone=true` for everyone; an address the platform knew a person by is answered as `user=<their id>`). A field that is not taken is `400` with `data-vm-field-error="kind" | "who" | "access"` beside it and what was typed and chosen kept: a `kind` that is none of the four, missing or given twice; a `who` that is none of its kind, missing for the three that need one, **not empty for `everyone`**, or given twice; `access` as before. `409` pages for `too-many` and `ambiguous-email` (`data-vm-error`, a link back).
- **`write` to everyone is asked for on a page of its own.** The form sent with `kind=everyone` and `access=write` and no field `confirm` changes nothing and is answered `303` to **`GET /admin/resources/<name>/everyone-write`**: a page with no `nav[data-vm-admin-sections]`, its `<h1>` "Give everyone write access to <name>?", an element `data-vm-confirm="<name>"` and `data-vm-holder="everyone"`, saying in a few words that every person who can sign in to the installation will be able to change what is in the Resource, through any Application that declares it for writing; that this holds at once; and that revoking it takes it back. One `form[data-vm-form="everyone-write"]`, `method="post"`, `action="/admin/resources/<name>/grants"`, with hidden `kind=everyone` and `access=write`, **a text input `name="confirm"`** (label: "Type the Resource's name to confirm"; never filled in by the page; `autocomplete="off"`), and one button, "Give everyone write access" (a `--danger` fill), and a quiet link `a[data-vm-back]` to the Resource's page, "Do not give it".
  - `POST` with `confirm` equal to the name: made, `303` to the Resource's page with `changed=granted | changed | nothing&everyone=true`, the `grant-set` record with `"confirmed": true` and the administrator's id.
  - `POST` with a `confirm` that is not the name (empty too), or given twice: `400`, the same page with `data-vm-field-error="confirm"`, what was typed kept, nothing changed.
  - `confirm` sent with another kind or level is not looked at (a field that form does not have).
  - No such Resource: `404`. Another method on the page's path: `405`, `allow: GET, HEAD`. From another origin, or by someone who is not a Platform administrator: refused as every form of these pages, nothing changed.
- **Revoking**: each Grant's `a[data-vm-revoke]` goes to `/admin/resources/<name>/revoke?<kind>=<value>` (`group=`, `user=`, `email=`, `everyone=true`: exactly one, else the page's `400`); the confirming page names the holder in its words (`data-vm-holder` and `data-vm-grant` on its element beside `data-vm-confirm`; `data-vm-group` stays for a Group), its form has the same one hidden field, and the `POST` answers `303` with `changed=revoked | nothing&<kind>=<value>`. `?group=` is what it was.
- The notice (`data-vm-notice`) is shown for `changed` with exactly one of `group`, `user`, `email`, `everyone=true`, and names the holder.
- **An Application's page**: a pending address among its Contributors or whom it is shared with is an element `data-vm-contributor="email"` or `data-vm-shared="email"` with `data-vm-id="<address>"` and `data-vm-pending`, saying that the person is not signed in here yet. The sharing form takes such an address (`303`, as any added entry); no page says `unknown-email`. (The Contributors are shown there and changed with the tool: "Sharing from the Dashboard".)
- **How the pages look**: all of "How the pages look" holds; the new page and the form are made with the repository's `ui-ux` skill; `browser_look` and the 320-pixel walk gain the Resource's page with the four kinds of Grant and the page that asks for the name, with and without its field error.

**A browser walk** (`browser_admin.rs`, one more step, over HTTPS with OIDC): the administrator gives a person who has never signed in `read` by their address (the Grant is on the page, pending); that person signs in in a browser of their own and their first request through a fixture Application reads the Resource; the page then shows the Grant as theirs. The administrator chooses everyone and `write`, is shown the page that asks, types a wrong name (the field error, nothing given), types the name (the Grant is on the page with its danger mark); a third person in no Group writes through the Application; the administrator revokes everyone's Grant through its confirmation and that person's next write is `no-grant`.

### What changes in earlier sections

- "Resources and Grants": "`POST /v1/resources/<name>/grants` ... with `{ "group": "<Group>", "access" }`" takes one of four holders; "A User holds the highest level any of their Groups is granted" becomes the highest of the Grants that reach them. "Who is allowed": "`no-grant`: No Group of the User holds a Grant at the level needed" becomes "no Grant that reaches the User"; the refusal gains `through`. "The Operation log": the entry gains `through`. "Lower seam: the Authorization decision": the interface above.
- "Storage: Grants on it" and "Storage: Who is allowed": the same four holders, the same decision; `structure` to anyone on a Storage Resource is still `malformed`; `write` to everyone on a Storage Resource needs the same confirmation.
- "Grants in full": the answers and records name a holder; `DELETE` on the collection; `GET /v1/admin/grants` takes one of four; "at most 1,000 Grants" counts all kinds; "The tool" and "The Dashboard: a Resource's page and its Grants" as above (the form's field `group` becomes `kind` and `who`; the notice's and the revoke's `group=` stays for a Group).
- "Contributors and sharing": `unknown-email` is gone; an entry may be pending; "Nothing checks that such a person or Group exists" stays true of a user id and a Group.
- "The administrators' list": "(Sharing and the Contributors' list still answer `unknown-email` there until the next ticket.)" is done, and "sharing and the Contributors' list answer `unknown-email` for such an address" becomes: they keep it pending, as the administrators' list does.
- "What else the log records": the records above.

### What this does not close

- **Groups of the platform** and what they change in every list: the next ticket. **Asking the directory**: the one after.
- **What a person reaches, in one answer** (their own Grants, their Groups' and everyone's together): the platform holds a person's Groups in their sessions, as last read, and has no one list of them; `?user=`, `?group=` and `?everyone=true` are asked for separately until the ticket on asking the directory says what the platform knows of a person's Groups.
- **The local run's test Users file** (`vibe.dev.json`) names Groups only: a Grant to one test User is written there as a Group of one, as `vibe pull` writes the Builder's own.
- **A Grant that ends by itself, a reason for a Grant, the Resource's owner writing Grants**: as ADR 0023 and ADR 0025 leave them.
- **Whether an address the identity provider does not vouch for may be named**: the product owner's issue; the default here is above.

## Groups of the platform (ticket: Groups of the platform)

The third ticket of ADR 0025 (decisions 1, 2 and 4). Until it, a Group was a name the identity provider reported at a sign-in and nothing else, so a company whose provider reports none could name people one by one only. It builds on "The administrators' list, and Group information that is missing", "A Grant is given to a person, a Group or everyone" and "Contributors and sharing". What is marked "chosen by the agent" is technical and stands until somebody finds a reason against it.

### A Group has a source

- **A Group is from the directory or of the platform.** A Group **from the directory** is what it was: a name the identity provider reports for a person at their sign-in and renewal (with the stand-in: a name the request states); the platform keeps no list of them and cannot change who is in one. A Group **of the platform** is made in the platform by a Platform administrator, and its members are kept there by hand.
- **The two are two Groups, also when they have one name.** Wherever a Group is named (a Grant, whom an Application is shared with, its Contributors, the administrators' list) the entry says which:
  - in a request: `{ "group": "<name>" }` names the Group from the directory, as ever; `{ "group": "<name>", "source": "platform" }` the Group of the platform (`"source": "directory"` may be said; another word is `400` `malformed`);
  - **in every answer and every log record a Group has `"source": "directory" | "platform"` beside `"group"`**, from this ticket on, for both kinds. The one exception is the four `group-*` records of a Group of the platform's own life (below), whose Group is always the platform's.
- **A User is in** the Groups from the directory their sign-in holds, as last read, **and in the Groups of the platform they are a member of now**. Every rule that says "one of their Groups" means both: who is a Platform administrator, who is a Contributor, who can open an Application, which Grants reach a User, and `through` in a refusal and in the Operation log (`{ "group", "source" }`).
- **A change of a Group of the platform's members holds at once**: from the next request at the latest, and for the later operations of a request already in flight, with no renewal and no sign-in again, as a Grant written does. A person taken out loses at once what only that Group gave them.
- Naming a Group of the platform **that does not exist** is refused: `422` `unknown-group`, with `error.entry`, nothing changed, wherever an entry is taken: where one is added and where one is taken away alike (a Grant set and a Grant revoked, by the API, the tool and the Dashboard; `add` and `remove` of the administrators' list, of whom an Application is shared with and of its Contributors), so that a revoke or a removal that names a Group that is not there is told so, not answered as nothing to do. (A Group from the directory is still not checked: the platform cannot know it.)
- **Order where Groups are in order** (a Resource's Grants, `through` among Groups that give the same level): by name in byte order, and of two of one name the one from the directory first.

### A Group of the platform

- Its **name** is a Group's: 1 to 256 bytes, no control character, compared exactly. Its **description**: optional text, at most 1,024 bytes, no control character but a line end.
- Its **members** are people: `{ "user": "<user id>" }`, or `{ "email": "<address>" }`, resolved, kept pending and bound at a sign-in exactly as in every list ("Naming a person by their address, in every list": the log's `pending-email-bound` has `"list":"group-members","group":"<name>","source":"platform"`). A pending address is a member of nothing until it is bound. A Group is not a member of a Group, and there is no `everyone`.
- **Bounds** (chosen by the agent): at most 1,000 Groups of the platform; at most 1,000 members in one, pending addresses counted; `409` `too-many` beyond either, with what would have been added, as elsewhere.
- **What a decision costs**: the program holds the Groups of the platform and their members in memory, in step with the platform database it alone writes ("The program decides from what it holds in memory", "A write whose answer is lost"): a request adds no read of the platform database for them, and whether a User is in a Group named by an entry is one look-up, whatever the number of Groups they are in. A change whose answer is lost is never decided on a guess: while the program does not know a Group's members, an operation or a page that would be decided by an entry naming that Group is answered as one whose Grants it does not know is (`grants-unknown` for an operation; `503` with `retry-after` for opening an Application, an administrators' route or a listing), until it has read the Group back, within the bounds of that section. A listing of Applications (`GET /v1/applications`, the Dashboard's list) is decided by the entries of every Application, so in that window it is `503` for everyone who asks, whatever makes them a Contributor (chosen by the agent: the program does not first look for which Applications name a Group). A decision about one Application for a person its own entry names (not a Group) is not held back. What a User is told of their own Groups of the platform is not guessed either: meanwhile `GET /v1/me` is `503` `unavailable` with `retry-after` (its `error.message` says that the Groups of the platform are being read again after a change whose answer was lost), `<sign-in address>/me` is the plain `503` page with `retry-after`, and `vibe whoami` ends as it does on any `503` of the API.

### On the platform's API

| Request | By | Answer |
|---|---|---|
| `GET /v1/groups` | every signed-in User | `200` `{ "groups": [ { "name", "description", "source": "platform" } ] }`, by name: every Group of the platform, so that someone sharing an Application can name one. Nothing of the members |
| `POST /v1/groups` with `{ "name", "description" }` (`description` optional) | a Platform administrator | `201`, the Group as below, with no member. `409` `name-taken`; `400` `malformed`; `409` `too-many` |
| `GET /v1/groups/<name>` | a Platform administrator | `200`, the Group as below. `404` `not-found` |
| `POST /v1/groups/<name>` with `{ "description" }` | a Platform administrator | `200`, the Group as below |
| `POST /v1/groups/<name>/members` with `{ "add": [...], "remove": [...] }` | a Platform administrator | `200`, the Group as below with `added` and `removed` |
| `DELETE /v1/groups/<name>` | a Platform administrator | `200` (below) |

The name in a path is percent-encoded as a Grant's Group is. Everyone else on an administrators' request: `403` `not-an-administrator` (`401` without a sign-in); another method: `405` with `allow` (`GET, POST` for `/v1/groups`; `GET, POST, DELETE` for `/v1/groups/<name>`; `POST` for its `/members`). A Group made without `description` has `"description": ""`. `too-many` for members has `error.entries`, those it would have added; for a Group too many it has nothing more.

```json
{ "name": "sre", "source": "platform", "description": "...", "created_by": "<user id>", "created_at": "<RFC 3339, UTC>",
  "members": [ { "user": "<id>", "name": "...", "email": "...", "added_by": "<user id>", "added_at": "..." },
               { "email": "ana@example.com", "pending": true, "added_by": "...", "added_at": "..." } ],
  "named_by": { "administrators": false,
                "grants": [ { "resource": "devops", "access": "read" } ],
                "shared_with": [ "incident-board" ], "contributors": [ "incident-board" ] } }
```

- `members` are in the order they were added; `named_by` says every entry that names this Group: whether the administrators' list does, its Grants by Resource, and the Applications it is shared with and is a Contributor of, by name.
- **Members** change as the Contributors do: `add` and `remove` together 1 to 100 entries, whole or not at all; one that is there added, or one that is not removed, changes nothing; `added` and `removed` as there; `400` `malformed` for an entry that is no person's, the same person in both, neither or none; `409` `ambiguous-email`; `409` `too-many`. A Group may be left with no member, also one the administrators' list names: the list still has its entry, a Group from the directory can be as empty without the platform knowing, and the host's command is the way back (chosen by the agent). The tool and the page say so, in words, when a change leaves a Group on the administrators' list with no member.
- **Removing a Group** removes with it, in the same act, every entry that names it, and answers what went: `{ "removed": { the Group as above, with its members and `named_by` as they were } }`. It is refused, with nothing changed: `409` `last-administrator` when the administrators' list would be left with no entry (`error.entries` has the one entry that would have gone, the Group's, as the list's own refusal has); `409` `last-contributor`, with `error.applications`, when an Application's Contributors would be left with no entry. A Group removed and made again under the same name is a new Group: no entry names it and it has no member.
- The program's log: `{"event":"group-created","group","by"}`, `{"event":"group-changed","group","by"}` (its description), `{"event":"group-members-changed","group","by","added","removed"}`, `{"event":"group-removed","group","by","named_by"}`; each when something changed and never otherwise. Every other record that names a Group has `source` beside it.
- **What a User is told**: `GET /v1/me`, `<sign-in address>/me` and `vibe whoami` gain `"platform_groups": [ "<name>", ... ]`, by name, the Groups of the platform they are a member of now; `groups` stays what the directory said at their last sign-in.
- **With the stand-in** Groups of the platform work as with OIDC, with members by user id (an address stays pending, as in every list there); the Groups a request states are Groups from the directory.

### The lower seam

`authz::Holder` gains `PlatformGroup(&'a str)`, and `Question` gains `pub platform_groups: &'a [&'a str]` (the Groups of the platform the User is a member of now). A `PlatformGroup` Grant reaches the User when its name is exactly one of `platform_groups`, and never through `groups`; a `Group` Grant never through `platform_groups`. Among Grants that give the same level: the person's own, then Groups by name with the directory's first of two of one name, then everyone. Its tests gain the rows for it.

### The tool

```
vibe groups [--json]
vibe admin group create <name> [--description <text>] [--json]
vibe admin group show <name> [--json]
vibe admin group describe <name> --description <text> [--json]
vibe admin group members add <name> (--user <id> | --email <address>)... [--json]
vibe admin group members remove <name> (--user <id> | --email <address>)... [--json]
vibe admin group remove <name> --yes [--json]
```

- `vibe groups` is every User's; the rest need a Platform administrator. Exit codes as "The tool: Every command"; the API's refusals end with `3`. With `--json` each prints the API's answer as it is.
- `remove` without `--yes` is exit code `2`. In words it says what went with the Group: its members, and every Grant, sharing, Contributors' entry and the administrators' entry that named it.
- **Every command that names a Group takes `--platform-group <name>` beside `--group <Group>`**: `vibe admin grant`, `revoke`, `grants`; `vibe admin administrators add` and `remove`; `vibe admin connect-oidc --administrator-platform-group <name>`; `vibe share`, `unshare`, `vibe contributors add` and `remove`; `vibe setup administrator --platform-group <name>` (which is refused, exit code `1`, `unknown-group`, for a Group that is not there). In words, a Group is printed with its source wherever both could be meant, which is every listing of entries (a Resource's Grants, the Grants of a Group, the administrators' list, whom an Application is shared with, its Contributors, `through`): `group sre (directory)`, `group sre (platform)`.
- In a query (`GET /v1/admin/grants`, `DELETE /v1/resources/<name>/grants`), a Group of the platform is `group=<name>&source=platform`; the answer of `GET /v1/admin/grants?group=` says the Group with its `source`, as every answer does.

### The Dashboard

- **`GET /admin/groups`**, a section of the administrators' pages ("Groups" in `nav[data-vm-admin-sections]`, `data-vm-section="groups"`, after "Resources"): every Group of the platform, each an element `data-vm-group="<name>"` with its description, how many members it has (`data-vm-members="<n>"`) and its name as the link `a[data-vm-details]` to its page; words saying that these are the platform's own Groups, kept here by hand, and that Groups from the company's directory are named where access is given and are not listed here. One `form[data-vm-form="group"]` (`action="/admin/groups"`; `input name="name"`, `textarea name="description"`, since a description may have line ends; button "Make Group") makes one: `303` to its page with `?changed=created`; a field not taken: `400` with `data-vm-field-error="name" | "description"` and what was typed kept; `409` pages for `name-taken` and `too-many`. With none: an empty state saying what a Group of the platform is for.
- **`GET /admin/groups/<name>`**: its `<h1>` the name; its description, in one `form[data-vm-form="describe"]` (`action="/admin/groups/<name>"`; `textarea name="description"` holding it; button "Save description": `303` to the Group's page with `?changed=described`, or `nothing` when it was the same; over the bound or with a control character: `400` with `data-vm-field-error="description"` and what was typed kept); **its members**, each an element `data-vm-member="user" | "email"` with `data-vm-id`, shown as a person is everywhere, with who added them and when, and a link `a[data-vm-remove]` to `/admin/groups/<name>/members/remove?<kind>=<value>` (a page that asks, then `POST`, as an administrator is removed); one `form[data-vm-form="member"]` (`action="/admin/groups/<name>/members"`; `select name="kind"` with `email`, `user`; `input name="who"`; button "Add member"); **what names it** (`data-vm-named-by`: the administrators' list, each Grant with a link to the Resource's page, each Application); and one step away, a link `a[data-vm-remove-group]` to **`GET /admin/groups/<name>/remove`**, the page that asks: its `<h1>` "Remove the Group <name>?", what goes with it (the members, and each entry that names it, listed), one `form[data-vm-form="remove-group"]` with one `--danger` button "Remove <name>", and a quiet link back. `POST /admin/groups/<name>/remove`: `303` to `/admin/groups?changed=removed&group=<name>`; `409` pages for `last-administrator` and `last-contributor` naming what would be left empty.
- **Wherever a page takes a Group** (the Grant form and the revoke beside a Grant, the administrators' form, the sharing form of an Application's page; the Contributors have no form on the Dashboard: "Sharing from the Dashboard"), the `select name="kind"` gains `A Group of the platform` with the value `platform-group`, and `A Group` reads "A Group from the directory"; an unknown one is refused with the API's status, `422`, and its reason `unknown-group`, in each page's own form of a refusal: on the Grant form and the administrators' form, the form's page again with `data-vm-field-error="who"` beside the field and what was typed kept; on an Application's page (sharing), the refusal page of "Sharing from the Dashboard" with `data-vm-error="unknown-group"`; a revoke that names a Group of the platform that does not exist (no page offers one: a request written by hand) is the Grants' refusal page with `422` and `data-vm-error="unknown-group"`, not a redirect that says nothing changed. Its words say that no Group of the platform has that name and where they are made (for a Platform administrator, the link). Wherever a page shows a Group, a Group of the platform has `data-vm-holder="platform-group"` (a Grant), `data-vm-administrator="platform-group"`, `data-vm-contributor="platform-group"`, `data-vm-shared="platform-group"`, and a mark of its own that says, also to a screen reader, that it is the platform's; links and redirects name it `platform-group=<name>`.
- After a member is added or removed: `303` to the Group's page with `?changed=added | removed | nothing`, where an element `data-vm-notice="<value>"` says so (as it does for `created` and `described`). Each `409` page has `data-vm-error="<reason>"` in words and a link `a[data-vm-back]`: to the Group's page, or to `/admin/groups` when the Group was not made. Another method is `405` with `allow`: `GET, HEAD, POST` for `/admin/groups`, for a Group's page and for a Group's remove pages, `POST` for `/admin/groups/<name>/members`.
- The pages keep everything of "The Dashboard for Platform administrators" (who is refused, the origin rule, bounds, headers, escaping, `405`, the `503`) and of "How the pages look"; they are made with the repository's `ui-ux` skill; `browser_look` and the 320-pixel walk gain the list, a Group's page with members and what names it, and the page that asks before a Group is removed.
- **A browser walk**, over HTTPS with OIDC, with a provider that reports no Group at all: the administrator makes a Group, adds two people (one by an address that has not signed in yet), gives the Group `read` on a Resource and shares an Application with it; both people, each in a browser of their own, open the Application and read the Resource; the administrator takes one out and that person's next request is refused, with no sign-in again; the administrator removes the Group through its page, which lists the Grant and the sharing, and the other person's next request is refused.

### What changes in earlier sections

- Every answered entry and record that names a Group gains `source` ("Contributors and sharing", "Grants in full", "The administrators' list", "A Grant is given to a person, a Group or everyone": the holder `"group"` has `"source"` beside it). An entry in a request without `source` means the directory's, so every earlier request means what it meant.
- "Who is a Platform administrator", "A User is a Contributor", "A User can open", "A User holds on a Resource": "their Groups" are both kinds. "It does not wait for a session to be renewed" is true of a Group of the platform's members too.
- "The administrators' list": `last-administrator` counts a Group of the platform as an entry, also one with no member; `vibe setup administrator` is the way back.
- `GET /v1/me` and its like gain `platform_groups`.
- "Who is allowed" and the SDK: `through` naming a Group is `{ "group": "<name>", "source": "directory" | "platform" }`, in the `no-grant` refusal, the Operation log entry (a Group that decided before this ticket reads `directory`) and the SDK's type, whose Group member gains `readonly source: "directory" | "platform"` (its type test and `sdk_*` hold it).
- "Naming a person by their address, in every list": a Group of the platform's members are one more list. A pending member is bound at the sign-in that brings the address, in the same act as the others, and `pending-email-not-bound` counts it among the lists.

### What this does not close

- **A Group of the platform whose members come from the directory** (a rule, a sync, SCIM): ADR 0025, "What was considered and not taken". **Asking the directory** for a person's Groups: the next ticket.
- **The local run** has no Groups of the platform: the Groups of its test Users file (`vibe.dev.json`) are Groups from the directory, as the stand-in's are, and `through` says `directory` there.
- **A Group that is a member of a Group.** Not built: who is in a Group is one list of people.
- **Who else may keep a Group's members** (a Group's own owner): only Platform administrators, by decision 4.
- **A page for a person** ("everything this person is in and reaches"): with the ticket on asking the directory, which says what the platform knows of a person's Groups from the directory.

## Asking the directory for a person's Groups (ticket: Where the directory can be asked, it is asked)

The fourth ticket of ADR 0025 (decision 6). Until it, a person's Groups from the directory were whatever one claim of the ID token held, and a token that said "elsewhere" (Microsoft Entra ID past its limit) or a provider that sends none (Google) left the person with none. It builds on "Signing in with OIDC", "The administrators' list, and Group information that is missing", "A Grant is given to a person, a Group or everyone" and "Groups of the platform". What is marked "chosen by the agent" is technical and stands until somebody finds a reason against it. **Nothing here was run against a real Entra or Google tenant**: the two directories are stand-ins in the test rig, made from Microsoft's and Google's documentation as `docs/research/enterprise-access-without-idp-groups.md` cites it.

### A connection says where a person's Groups come from

- A connection has **`directory`**, one of:
  - absent (or `null`): **the claim alone**, as before. What the token does not hold is said ("Group information that is missing is said") and nothing is asked.
  - `{ "kind": "entra", "ask": "when-elsewhere" | "always" }`: **Microsoft Entra ID**. `when-elsewhere` (what is meant without `ask`): the claim is read, and Microsoft Graph is asked only for a person whose token says its Groups are elsewhere. `always`: Graph is asked for every person and the claim is not read.
  - `{ "kind": "google", "key": { <the service account's key, as Google gives the file> }, "subject": "<an administrator's address>" }`: **Google Workspace**, asked with the company's key. `subject` is optional: the administrator the key acts for, when the company set the key up with domain-wide delegation; without it the key asks as itself.
- `PUT /v1/oidc` takes `directory` (optional); a connection over an earlier one that does not say `directory` has none (a connection is put whole, as its other members are). `400` `malformed`: another `kind`, another `ask`, a member the kind does not have, a `key` that is no service account's key (`type` `service_account`, `client_email`, `private_key` a PEM of an RSA private key, `token_uri`), a `subject` that is no address, a key over 16 KiB. The directories' addresses are Microsoft's and Google's; **for tests and for a national cloud** each kind takes `"endpoint": "<URL>"` (Graph's root, the Directory API's root), and a Google key's own `token_uri` is where its token is asked: each `https`, or `http` on a loopback address, by the issuer's rule (`400` `invalid-endpoint` otherwise).
- **The key is a secret.** It is kept sealed under the installation's key as the client secret is, is never answered, printed or logged, and is replaced by connecting again. `GET /v1/oidc` and `PUT`'s answer have `"directory": { "kind": "google", "client_email": "<the key's>", "key_id": "<the key's private_key_id>", "subject" }` (or `{ "kind": "entra", "ask" }`, or `null`): what an administrator needs to tell which key is in use, and nothing that signs. Without the installation's key no connection is stored at all, as before. The key is used for one thing: a token of the scope `https://www.googleapis.com/auth/admin.directory.group.readonly`, to read the Groups of a person who signs in.
- The tool: `vibe admin connect-oidc ... [--directory entra [--directory-ask when-elsewhere|always] | --directory google --google-key-file <path> [--google-subject <address>]] [--directory-endpoint <URL>]`. The key's file is read by the tool and sent over the connection the command already uses (the setup credential's loopback rule, or HTTPS); it is never an argument. The file missing, unreadable, over 16 KiB, or not the JSON text of a key file: exit code `1` before anything is sent.
- The installation's page shows the directory's kind, `ask` or the key's `client_email` and `key_id`, and never the key.

### How each directory is asked

- **When.** At each sign-in and at each renewal, after the ID token holds and before the session is written or renewed: where a person's Groups were read from the token until now. Nothing is asked at any other time, and never for a person who is not signing in or being renewed.
- **Microsoft Entra ID** is asked with **the person's own access token**, which the token endpoint gave with the ID token: the platform holds no key that reads the company's directory. `GET <Graph>/v1.0/me/transitiveMemberOf?$select=id,displayName&$top=999`, following `@odata.nextLink` (which must be under the same root), and of what is answered the members whose `@odata.type` is `#microsoft.graph.group` are the person's Groups (directory roles and the like are left out; the request is not cast to Groups, which Graph answers only as an advanced query; chosen by the agent). A Group is known by its **object id** (`id`); `displayName` is its name, null when Graph does not give it: Microsoft's page says that an object of a type the application may not read is answered with its type and id alone, so the id needs `User.Read` only and the name a permission the company's administrator consents to (which one was not read on Microsoft's pages: not verified). Memberships through nested Groups are counted, as in the token's own claim. A token endpoint that gives no access token leaves nothing to ask with: the directory did not answer (`unreadable`; chosen by the agent). The connection's scopes must let the access token ask this (`User.Read`); the tool adds `User.Read` to the scopes when `--directory entra` is given and `--scopes` does not have it.
- **Google Workspace** is asked with a token the platform gets for the key: a JWT signed with the key (`RS256`; `iss` the key's `client_email`, `scope` as above, `aud` the key's `token_uri` (Google's own is `https://oauth2.googleapis.com/token`), `iat` now, `exp` 60 seconds later, `sub` the `subject` when there is one), exchanged at `token_uri` (`grant_type` `urn:ietf:params:oauth:grant-type:jwt-bearer`); the token is kept in memory until 60 seconds before it ends and asked again then, never stored. Then `GET <Directory API>/admin/directory/v1/groups?userKey=<the address of the person's ID token>&maxResults=200`, and again with `pageToken` while the answer has a `nextPageToken`. `userKey` is the token's `email` (Google's page: "Email or immutable ID of the user"; that the ID token's `sub` is that ID is not said on the pages read, so the address is used; a token without `email` is asked with its `sub`; chosen by the agent). A Group is known by its **`id`**; its name is `name`, and its address (`email`) is kept beside it. **The Groups counted are those this request answers**: Google's page does not say whether memberships through nested Groups are among them, and another product's documentation says they are not; the API that answers nested ones is not in every edition and is not asked (chosen by the agent).
- **Bounds** (chosen by the agent): the whole question, with the key's token when one must be asked, ends within the 10 seconds a renewal has; each answer is read to at most 1 MiB; at most 20 pages (a twenty-first is the directory not answering, with the reason `too-large`); more than 1,000 Groups, or a Group's id longer than 256 bytes, fails the sign-in as it does from a claim. The calls are made as the provider's are (`crate::client`: TLS with the trust the installation has, no redirect followed).
- **A directory Group in an entry is its id.** With a directory that is asked, `{ "group": "<id>" }` (source `directory`) names the Group by the id the directory gives, wherever a Group is named. With the claim alone a Group stays the claim's text, as before. **A connection's Groups are not translated**: changing a connection's `directory` (or its claim) leaves every entry as it is, naming what it named; an entry that names no Group the new way gives reaches nobody until it is changed (the installation's page says so beside the directory, in an element `data-vm-directory-entries`, when entries of the source `directory` exist).

### Names of directory Groups

- The platform keeps **what it was told of each directory Group** a sign-in or renewal brought: its id, its name and, for Google, its address, with when it was last seen. At most 50,000, the longest unseen dropped first (chosen by the agent). It is what was seen, not the directory: a Group nobody who signed in is in is not there, and a name is as old as its last sight. `seen_at` is good to the hour: a Group seen again with the same name within an hour of its `seen_at` is not written again (chosen by the agent, so that a renewal does not rewrite a person's every Group). A connection that changes its directory empties it: the kind, or, the kind staying, the directory behind it (another `issuer`, another `endpoint` of the directory, for Google another key's `client_email` or another `subject`); the ids of one directory mean nothing in another, and a Group of the old one must not be offered for a Grant that would reach nobody. A new client id or client secret alone, or the same key put again, empties nothing (chosen by the agent). A name or an address the directory gives is kept when it is not empty and at most 1,024 bytes; an empty or longer one is as if none was given (`display_name` null; chosen by the agent).
- **Wherever an entry or `through` naming a directory Group is answered**, it has `"display_name": "<name>" | null` beside `"group"` and `"source": "directory"` (null when the platform was never told a name; always null with the claim alone): a Grant's holder, an entry of sharing, of the Contributors and of the administrators' list, `GET /v1/admin/grants?group=`, and `through` of an Operation log entry as the API answers it (the name as the platform knows it when the entry is read). **What Application code is handed does not gain it**: `through` of the `no-grant` refusal and the SDK's type stay `{ "group", "source" }`, since code compares the id. The Dashboard shows the name with the id under it in an element `data-vm-group-id="<id>"`, and the id alone when there is no name. The tool's words show `<name> (<id>)`.
- `GET /v1/directory-groups`, by a Platform administrator: `200`, `{ "groups": [ { "group": "<id>", "display_name", "email" (Google), "seen_at" } ], "more": <bool> }`, by name then id, at most 1,000; `?q=<text>` (at most 256 bytes, `400` `malformed` past it) keeps those whose name, address or id holds the text, letter case ignored. So that an administrator can find the id of a Group by its name. `vibe admin directory-groups [--query <text>] [--json]` prints it; the Dashboard's Groups section (`/admin/groups`) lists them under the platform's own, each with its id to copy, and says that these are the Groups the directory has told the platform of so far.
- `GET /v1/me`, `<sign-in address>/me` and `vibe whoami --json` gain `"directory_groups": [ { "group": "<id>", "display_name" } ]`, the person's Groups from the directory with their names, in the order of `groups` (which stays the ids alone, as Application code sees them).

### A directory that refuses or does not answer

A person's Groups from the directory are read to one of the states of "Group information that is missing is said", which gains three:

- **`asked`**: the directory answered; the Groups are its answer (an empty answer is `asked`, with no Groups).
- **`refused`**: the directory said no (`401`, `403`, or any other `4xx` but `408` and `429`; for Google also when the key's token is refused): the platform is not allowed to ask, which is a matter of how the connection or the company's directory is set up, and asking again changes nothing. **The person signs in, or is renewed, with no Groups from the directory**, as in every state where the token's Groups could not be read: nobody is refused for it, and what a directory Group would give them is not theirs. Their own Grants, entries by their id and Groups of the platform are untouched.
- A directory that **does not answer** (not reached, late, `408`, `429`, `5xx`, an answer that cannot be read, is over a bound, or follows to another root) is **not a state a person is left in**. At a renewal it is the provider that does not answer: the request is answered `503` with `Retry-After`, the code is not run, the session stays, and the Groups read before are never used past their time. At a sign-in the sign-in does not complete, exactly as when the provider itself does not answer ("Signing in with OIDC", step 3): the platform's own page, `502`, saying that the company's directory did not answer and which of these it was, with the link to try again; no session begins and nothing is written. The platform never goes on as if the person had no Groups, and never as if they had the ones read before.
- With `when-elsewhere`, a person whose token holds its Groups is `read` and nobody is asked; `elsewhere` is then the state of nobody (it becomes `asked` or `refused`).
- **Said**, as the other states are: `groups_read` of `GET /v1/me`, `/me` and `vibe whoami` (`asked` says nothing more; `refused` says, in `whoami`'s words and in the Dashboard's `data-vm-groups-notice="refused"`, that the company's directory would not tell the platform their Groups, and to ask a Platform administrator); the counts of `GET /v1/oidc` and of the installation's page gain `asked` and `refused`, and the page says under them, when anybody is `refused`, what the directory answered last (an element `data-vm-directory-refused="<status>"` with the code in words) and that the connection or the directory's consent needs a look; the log has `{"event":"directory-refused","user","kind","status":<n>,"error":"<the directory's code, at most 256 bytes>"}` (the code: Graph's `error.code`; Google's `error.errors[0].reason`, else `error.status`; for a refused token the token endpoint's `error`; empty when the answer has none; chosen by the agent from the vendors' pages, not seen from a real tenant) (level `warn`) at each sign-in and at a renewal when the state changed, and `{"event":"directory-not-answered","user","kind","reason":"timeout"|"unreachable"|"status"|"unreadable"|"too-large"|"another-root","status"}` (level `error`), at most once in 60 seconds for each reason.
- **A renewal that was not answered is not tried again at once.** After a renewal that the provider or the directory did not answer, that session's requests are answered `503` with `Retry-After` **without the provider or the directory being asked again** until the time that `Retry-After` said has passed; the first request after it begins the next renewal. So a session in use asks the provider at most once in that time while either does not answer, whatever the number of its requests (before this ticket each request after an unanswered renewal began another; with a directory to ask, each of those would also have taken a new token from the provider). It holds for the provider not answering as well, and for a tool credential's renewal. Chosen by the agent.
- **No directory**: with the claim alone nothing is asked and nothing changes: a Google company without a key signs in with the state `absent`, nobody is refused, and it works with Grants to people and Groups of the platform.

### How fresh a directory Group's members are

- **A person's directory Groups are those their last sign-in or renewal read**: at most `--session-renewal` old (600 seconds without the option) for a session in use, plus what the directory itself takes to show a change (Google says a change of a Group can take up to 24 hours to show through its API; not measured). A person taken out of a Group in the directory keeps what it gave until their next renewal; one put in has it from theirs.
- A Group of the platform is the way to a change that holds at once.

### What changes in earlier sections

- "Signing in with OIDC: Connecting": the connection gains `directory`; `connect-oidc` its options.
- "Signing in with OIDC: Groups are read again at each renewal": a renewal that was not answered is not tried again before its `Retry-After` has passed (above).
- "Group information that is missing is said": the states gain `asked` and `refused`; with a directory that is asked, `elsewhere` (Entra, `when-elsewhere`) is no longer where a person is left.
- "Groups of the platform": an entry of the source `directory` gains `display_name` in answers.
- "What else the log records": `directory-refused`, `directory-not-answered`.

### What this does not close

- **Run against a real tenant**: not done; the stand-ins follow the documentation.
- **Nested Groups with Google**, through the API that answers them (Cloud Identity, not in every edition); **Google's SAML Groups**; **SCIM** (ADR 0025, "What was considered and not taken").
- **More than 1,000 Groups for one person** fails their sign-in, as from a claim.
- **Asking between renewals**, or for somebody who is not signing in ("who is in this directory Group?"): the platform knows a directory Group's members only as each signs in.
- **Translating entries** when a connection changes the way its Groups are named.

## A project is type-checked against what the platform serves (ticket: A project is type-checked against what the platform serves, not against a browser)

From the product owner's principle of 2026-11-24: the platform never offers a Builder something that does not work; what is not served fails when the code is checked, not in a request. Until this ticket a new project's `tsconfig.json` said `"lib": ["ES2022", "DOM", "DOM.Iterable"]`, so `WebSocket`, `localStorage`, `document` and the rest of a browser passed `vibe check` and failed in a request. It builds on "The SDK", "A new project", "`vibe check`" and "What Application code can reach". What is marked "chosen by the agent" is technical and stands until somebody finds a reason against it.

### The declarations

- **The SDK ships the declarations of the globals an Application's code has when it runs**, in one file of the package, `globals.d.ts` (in the package's `files`, reached as `@vm/sdk/globals`): the standard interfaces the runtime serves (`fetch`, `Request`, `Response`, `Headers`, the streams, `URL`, `URLSearchParams`, `URLPattern`, `TextEncoder` and `TextDecoder` and their streams, `crypto` with `crypto.subtle`, the timers, `console`, the compression streams, `AbortController` and `AbortSignal`, `Blob`, `FormData`, `structuredClone`, `queueMicrotask`, `atob` and `btoa`, the events they need, and whatever else the running program has), each as the web standard types it. The exact set is what a running Application has: the two-way rule below decides it, not this list.
- **What is not served is not declared.** `WebSocket`, `localStorage`, `sessionStorage`, `document`, `window`, `navigator`, `XMLHttpRequest`, `indexedDB`, `Worker`, `alert` and the like do not exist in a project's types.
- **The template's `tsconfig.json`** has `"lib": ["ES2022"]` and `"types": ["@vm/sdk/globals"]` in place of `DOM` and `DOM.Iterable` (the names as the implementation makes them work with the template's module resolution; the test reads the file and holds that `DOM` and `WebWorker` are in no `lib` and that the SDK's declarations are the only ambient ones beside ES2022; chosen by the agent).
- **Where the declarations come from** (chosen by the agent): they are taken from TypeScript's own library files (the version the template pins) for the names served, with what those declarations need, by a script of the SDK's tooling (`node <sdk>/tooling/main.js globals --declarations` prints the file's text on standard output, exit code 0), and checked in; a test makes them again and fails when the file in the repository differs, so a change of TypeScript's version or of the list shows as a difference. Nothing is typed by hand where TypeScript has the type; a name the runtime serves that TypeScript's library does not know (`URLPattern` in the pinned version, if so) is declared by hand in a second part of the file, each with the standard it follows.

### What `vibe check` says

- **A new project still installs and passes the check untouched**, with no problem, no warning and no note, and so do the fixture projects of the tests.
- In a new project, code that names `WebSocket`, `localStorage`, `document`, `window`, `XMLHttpRequest` or `indexedDB` **fails `vibe check`**: exit code `1`, the check `types`, with the compiler's own error at that file and line (`Cannot find name '...'`), as any type error is reported. Code that uses `fetch`, `Request`, `Response`, `Headers`, `ReadableStream`, `TransformStream`, `crypto.subtle`, `crypto.randomUUID`, `URL`, `URLSearchParams`, `TextEncoder`, `setTimeout`, `AbortController`, `structuredClone` and `console` passes.
- `vibe deploy` runs the same checks, so it refuses the same code with the same words and gives the same note. (`vibe dev` builds the project and does not type-check it, as before.)
- **An existing project** (made by an earlier `vibe new`, its `tsconfig.json` still naming `DOM`) is not broken: it checks as it did. `vibe check` prints one note for it, not a problem and not a change of the exit code: that the project is checked against a browser's types, that the code does not run in one, and the two lines to change in `tsconfig.json`; in `--json`, `notes` has `{ "reason": "browser-types", "message": "<the words>", "file": "tsconfig.json", "declarations": "in-sdk" | "not-in-sdk" }`, a note's shape as everywhere with one member of its own (chosen by the agent: silence would leave the project where this ticket found it).
- **The note is given from what the type check itself loaded**, not from a reading of `tsconfig.json`: when a library file of a browser (TypeScript's `lib.dom*.d.ts` or `lib.webworker*.d.ts`) is among the files of the project's own type check, however it came there: `lib` naming `DOM` or `WebWorker`, no `lib` at all (TypeScript's default library has the DOM), a `tsconfig.json` that `extends` one that does, or `/// <reference lib="dom" />` in a source file. A project with `"lib": ["ES2022"]` and the SDK's declarations, and one with `noLib`, gets none. It is given whether the code type-checks or not, once, and by `vibe deploy` as by `vibe check`.
- **It does not depend on the project's SDK.** An SDK from before the declarations gets the note too, with `"declarations": "not-in-sdk"`. Say first that `vibe sdk update` installs the SDK with declarations from `.vibe/packages/`, then give the two lines. A project whose SDK has `globals.d.ts` gets `"declarations": "in-sdk"` and the two lines only. Nothing in the project is changed by the check.

### The declarations and the running program cannot drift apart unseen

- **Every global declared for a project exists in a running Application**: for each name `globals.d.ts` declares at the top level (a `var`, `function`, `class` or `const`; interfaces and types alone are not globals), `typeof globalThis[name]` is not `"undefined"` in a deployed Application, at load and in a request.
- **Every global a running Application has is declared**, or is on the list of names kept out on purpose: `globals-kept-out.json` beside `globals.d.ts` (`sdk/globals-kept-out.json` in the repository, and in the package's `files`), `[ { "name", "reason" } ]`, each with its reason (the platform's own glue, `__nativeBindingInvoke` among it; the handler's slot `default`; a name the runtime has and the platform does not promise). "Has" means an own property of `globalThis`, enumerable or not, by name. The standard built-ins of the language (`Object`, `Array`, `Promise`, `Intl`, `WebAssembly` if present, and the rest ES2022 declares) are held the same way against `lib.es2022`: one the program lacks, or has beyond it, is on the list with its reason.
- One black-box test holds both directions, with a deployed fixture Application that answers the own property names of its `globalThis` and the `typeof` of each declared name; the names declared are printed by the SDK's tooling (`node <sdk>/tooling/main.js globals`, a JSON array on standard output, exit code 0), which reads them from the file with TypeScript's own parser. A name kept out that the program has neither at load nor in a request (`default` is there only once the code has run), or one listed that is also declared, fails it too: the list only says what is true.

### Members

- **No member is declared that the running program lacks.** For each declared global, the members its declaration gives (of the object itself for a namespace such as `console`, `crypto`, `crypto.subtle` and `performance`; static and of the prototype for a class; of an instance where a member is the instance's own and the test can make one) exist in a running Application. The standard's members the program lacks are **left out of the declarations**, by the script that makes them, from one list, `sdk/tooling/globals-members-omitted.json` (`[ { "of", "member", "reason" } ]`): so `console.table(...)`, `crypto.subtle.deriveKey(...)` or `performance.mark(...)` is an error of `vibe check` (`Property '...' does not exist on type '...'`) while the program does not have it, and not a request that fails. When the program gains one, the list loses it. A member a declared global has from the language's own library, declared by `lib` and not by these declarations (an `Error`'s optional `cause` on a `DOMException`), is the language's and is not compared, and the declarations do not cut the language's types (no `Omit<Error, ..>`).
- The black-box test of the two directions holds this too, both ways: a declared member that is not there fails it, and so does a member on the list that is there. A class whose members cannot be seen from outside (no instance can be made and its prototype does not show them) is named in the test with its reason, counted, and the count only shrinks.
- **A union the standard writes over things the platform does not serve is narrowed**: where a declaration the served names need (`Transferable` is one) names types of what is not served (a canvas, a service worker, a media frame), the script declares it over the served ones only, from a list with a reason each, so that the types of what is not served do not come into a project by that door. What stays in `Transferable` is what the running program does transfer (`structuredClone(x, { transfer: [x] })` gives a value of the same class and leaves the original detached): today an `ArrayBuffer` and no stream, and the black-box test transfers each member that is declared. The declarations hold no interface of WebGL, of a canvas, of a service worker or of a window.

### The template's instructions

The template's `AGENTS.md` says in one sentence that the code does not run in a browser and that what does not type-check is not there.

### What changes in earlier sections

- "A new project": the template's `tsconfig.json` (above); "A new project installs and passes the check untouched" still holds.
- "`vibe check`": the note `browser-types`.
- "The SDK": the package has `globals.d.ts` and `globals-kept-out.json`; the tooling has `globals`.

### What this does not close

- **A member behind a type no global gives** (what a method returns, an event's detail) is not compared: the member rule above holds what is reached from a declared global itself, its prototype, and an instance where the test can make one.
- **A project that sets its own `lib`** can still name a browser: the note says so, and nothing stops it. A browser's types brought by a package (`@types/web`) are not a library file and are not seen.

## Updating an existing project's SDK (ticket: An existing project cannot take a newer SDK except by hand)

`vibe sdk update [--project <directory>] [--timeout <seconds>] [--json]` in a project (default: here) needs npm, not sign-in. It writes the same bundled tarball as `vibe new`, sets `dependencies["@vm/sdk"]` to its `file:` path and installs it, including updating npm's lock. Keep other project settings, code and old tarballs. Do not run npm lifecycle scripts. Repeating it is safe and repairs a missing install. Report the version and a link to the release notes (`--json`: `ok: true`, `version`, `release_notes`). Never report success if npm fails; say how to retry. Refuse a non-project (`not-a-project`), invalid package metadata or links in the tarball destination inside the project before writing through them.

The same timeout range, default and process-group cleanup as `vibe check` apply. As with running npm by hand, an interrupted installation may need another run. Success means the installed package and the dependency in `package.json` both name this SDK, even when npm was configured differently.

Chosen by the agent: the bundled package version is the SDK workspace version followed by `-sdk.h` and a SHA-256 in lower-case hex. Hash `package.json` (as in the repository) and every packaged file in sorted relative path order, each as UTF-8 path, NUL, then the 32 raw bytes of the file's SHA-256. Thus different contents have different versions and filenames even between releases. The workspace version is now `0.1.0`; `0.0.0` denotes legacy projects.

`vibe check` reports a different installed SDK once as a note `sdk-version` naming `vibe sdk update` (describe a mismatch, not which hash is newer). All shipped SDKs remain compatible. The unbundled workspace of the same base version is current. A different major version is unsupported: fail before using its tooling, with `sdk-incompatible` and the command. Missing packages keep the installation guidance. An update leaves a compatible project passing `vibe check` without the mismatch note.

## A Version is made only of a bundle that loads (ticket: A bundle that does not load is refused at deploy, and makes no Version)

From the product owner's principle of 2026-11-24: an Application that cannot run should not start; the failure belongs to the deploy, where the Contributor is looking, not to the Users' requests. Until this ticket a bundle with a syntax error, one that threw while it loaded or one with no handler was deployed with a `201`, became the serving Version, and every User got the fixed `500` until somebody read the logs. It builds on "The platform's API: Versions", "What happens when a Version is sent", "Checking a project", "Deploying", "The local loop" and "No argument and no native of the runtime lets an Application stop the program". What is marked "chosen by the agent" is technical and stands until somebody finds a reason against it.

### The load

- **When a Version is sent, the program loads its bundle once**, in an engine process, with no request, before anything is kept: the script is compiled and its top level run to its end, and then the handler is looked for exactly as a request looks for it (`globalThis.default` is there and its `fetch` is a function). Nothing of this load is used afterwards: a request loads the script again, as before ("The script's top level runs again for each request").
- **The load has the limits a request has**, and no others: the request's 30 seconds in all (the wait for an engine process and for the code to be given to it are inside them, as for a request), its CPU limit, which is 2 seconds (said here for the first time; a script's load is given at least 400 milliseconds of it, as before), the 64 MiB of heap and the 64 MiB of buffers. A classic script cannot wait, so a load that "never finishes" is one that ends at the CPU limit.
- **The load can reach nothing a request could not, and less**: there is no request in flight, so every host call is refused `no-request` and so is `fetch`, exactly as at the top level of any load ("What Application code can reach"); the records those refusals make are made as at any load. For a load the program decides this itself: whatever the engine process says of a call, a call of a load is one with no request. What the load prints goes to the program's log as `printed` records with a null `request`, as any line printed while a script loads, to the refusal's answer when the load is refused (below), and nowhere else: it is in no entry of the Application's logs, and no User sees it.
- **A load is one of the Versions being applied**: it counts in the "at most 8 at once" of "What happens when a Version is sent", and the ninth is `503` `unavailable` at once, as before. An engine process is started for the load when the Application has none (so a process is started by a request or by a Version sent), and it counts among the engine processes like any other.
- **When the program cannot load** (no engine process can be had: the processes' bound, a back-off after a fall, the code not given within its wait), the Version is not made: `503` `unavailable` with `retry-after`, nothing changed. A Version is never made unchecked.

### The refusal

A bundle that does not load is refused with `422`, nothing changed: no Version is recorded and no number used up, no own database is made, no migration is applied or compared, the Version that was serving goes on serving and its requests are as before, with the one exception said below for a load ended at the memory limit or by a fault. In the order of refusals it comes after `malformed`, `not-a-contributor` and `migrations-diverged`, and before everything that touches the own database (`migration-refused`, `migration-failed`, the capture's comparison, an own database that is not served).

```json
{ "error": { "reason": "load-threw", "message": "<a sentence>",
             "error": "<the error's message and stack, as an Application's log shows an uncaught error>",
             "line": 12, "column": 7,
             "printed": [ { "level": "log", "message": "..." } ] } }
```

| `reason` | when | members of its own |
| --- | --- | --- |
| `load-syntax-error` | the bundle is not a script the runtime can compile (text that is not JavaScript, an `import` or `export` statement: a bundle is a classic script) | `error`, `line`, `column` |
| `load-not-defined` | the top level threw a `ReferenceError` for a name that is not defined: a global the platform does not have (`WebSocket`, `localStorage`, `document`), or a name the code never declared | `error`, `name` (the name, when the error's message gives it and it is at most 256 bytes; null otherwise: chosen by the agent), `line`, `column` |
| `load-threw` | the top level threw anything else (or rejected nothing: a classic script's top level cannot await) | `error`, `line`, `column` |
| `load-not-finished` | the load was ended at a limit | `limit`: `cpu`, `time`, `memory`, or `fault` when the engine process ended otherwise while loading |
| `load-no-handler` | the top level ran to its end and a request would find no handler: `globalThis.default` is not there, or its `fetch` is not a function. The empty bundle is this. | none |

- `error` is the thrown value as an Application's log shows an uncaught one (its message and stack; the stack's lines are the bundle's, and so are the columns of a frame on the bundle's first line; a frame in the platform's own code around the bundle, the script it is wrapped in, names no position and says `platform code` where a frame of the bundle says `<anonymous>:<line>:<column>` (`at start (platform code)`): chosen by the agent, so that no frame shows a place the bundle does not have), at most 16,384 bytes. An Application's log and the program's `uncaught` record show an error of a request the same way from this ticket: until it, a frame on the bundle's first line had the column of the script the platform wraps the bundle in, tens of thousands too many. `line` and `column` (from 1) are where in the bundle the error is: for a syntax error where the compiler stopped, for a thrown error the first frame of its stack that is in the bundle; null when the runtime cannot say.
- `printed` is what the load printed before it failed, in every refusal (an empty list when it printed nothing): at most 200 lines and 64 KiB, each message at most 8,192 bytes, cut as an entry of the logs cuts them.
- The check looks for the handler as a request does, inside the load's limits: a `default` defined by a getter runs that getter under them, and a getter that throws is `load-threw`.
- **A bundle that loads is deployed as before**: the same `201`, the same Version. The load adds the time of the bundle's top level, and the start of an engine process when the Application has none; what it adds for the template's bundle on the development machine, measured by the implementation agent on 2026-12-03 (five runs each): the load itself takes about 17 ms when the Application has no engine process and about 9 ms when it has one, and a `POST .../versions` went from 320 to 343 ms before to 337 to 359 ms with no process, and from about 100 ms to 109 to 114 ms with one. `vibe check` on the template project went from 0.95 s to 1.2 to 1.36 s, most of it the build it now makes (it built nothing before), the load about 17 ms.
- **Going back is not refused by this**: it sends no bundle, and the Version it goes back to loaded when it was made, or was made before this ticket. A Version made before this ticket is not checked again; its requests are as they were (a load that fails in a request is still the fixed `500` with its `uncaught` record: "What the log records per request").
- **A load runs in the Application's own engine process**, the one its requests run in (chosen by the agent: a process of its own for each load would cost a start for every deploy and a place of the processes' bound). A load ended at the `cpu` or `time` limit ends only itself, and so does one ended at the engine's own heap limit (`memory`). A load under which the engine process itself ends (the program's memory limit for the process, which is `memory` too, or a `fault`) takes that process with it, exactly as a request does: the requests of the Application in flight in it end as they do then, the next request starts a process again, and the fall counts like any other (after enough of them the Application waits, and a Version sent meanwhile is `503`, above). `vibe check` loads the bundle on the Builder's machine first, so a deploy made with the tool finds such a bundle before the installation does.
- A disabled Application still takes Versions, and its bundle is loaded like any other.
- **The program's log**: a refused load has `{"event":"version-not-loaded","application","user","reason"}` (`info`; `limit` beside `reason` for `load-not-finished`), and the thrown error is an `uncaught` record with a null `request`, as a load that fails in a request has one with its request. A load that succeeds has no record of its own.
- **A hostile bundle gains nothing by the load**: it runs under the limits and the boundary of a request ("No argument and no native of the runtime lets an Application stop the program": a fault ends that Application's engine process and nobody else's; the memory limit; the processes' bound), and it is started only by a Contributor of the Application, at most 8 loads at once on the installation.

### `vibe deploy`

- The refusals above end `vibe deploy` with **exit code `1`** (a project that does not run is a failure of the project, like `build-failed` and `migration-failed`, not a refusal of a right), with the API's `reason` and members, and where the error is **in the project**: `file`, `line` and `column` of the source the bundle was built from (`src/index.ts` and what it imports), beside the bundle's `line` and `column` kept as `bundle_line` and `bundle_column`; the stack in `error` is shown with the project's files and lines where a frame is in the project's code. A frame in a package's code names the package's file. When a position cannot be mapped, `file` is null and the bundle's position is said.
- In words: the reason's sentence, the error's message, `file:line:column`, and the lines the load printed.
- **The deploy finds it before it sends anything**: the checks of `vibe check` now include `load` (below), so a project that does not load ends `check-failed` at step 6, on the Builder's machine, with nothing created on the installation. The installation loads the bundle all the same when the Version is sent (a request written by hand, or a bundle that loads on one machine and not on the other): its refusal ends the deploy as said above, and an Application the deploy created stays, `"created": true`, as for any Version not taken. (A bundle whose top level goes by chance, `Math.random()`, is the one honest way to see it from outside: it loads at the check and not at the installation one time in four.)

### `vibe check`

- **A fifth check, `load`**, after `types`: the project is built with the SDK's tooling as `vibe deploy` builds it, and the bundle is loaded once in an engine process on the Builder's machine, under the same limits, exactly as the installation loads it. It needs no installation (the check as a whole still needs the sign-in, for `resources`).
- Its problems: `{ "check": "load", "reason": "build-failed" | "load-syntax-error" | "load-not-defined" | "load-threw" | "load-not-finished" | "load-no-handler", "message", "file", "line", "column", ... }` with the members of the refusal (`error`, `name`, `limit`, `printed`, `bundle_line`, `bundle_column`) and, for `build-failed`, one problem for each of the tooling's `errors`. `file`, `line` and `column` are always there, null when the problem has no position (`load-not-finished`, `load-no-handler`, a position that cannot be mapped); `bundle_line` and `bundle_column` are there when the bundle's position is known. The `reason` and the `message` are the same words the installation's refusal of the same bundle has, and so is the first line of `error` (the error's own message); the stack below it names the project's files in the tool and the bundle's lines in the API's answer.
- It is left out when `manifest` has a problem (the project cannot be built without its Manifest), like `resources`. It is run whether or not `types` has problems.
- "Checking a project" said that the check does not run `src/index.ts`: from this ticket the `load` check runs its top level, and nothing more: no request is made, no handler is called, and with no request every host call and every `fetch` is refused. It still writes nothing in the project.
- `vibe deploy` builds the bundle once: the bundle the `load` check loaded is the bundle it sends.

### The SDK

- A project's bundle registers its handler while it loads (`globalThis.default`, by the tooling's entry). **A `src/index.ts` whose default export is not what `defineApp` returns** (a number, a plain object, a function) registers none: `load-no-handler`, and the tool's message for a project says that `src/index.ts` must `export default defineApp(manifest, { fetch })`. Until this ticket that was found by the first request.
- A `src/index.ts` with no default export at all does not build (`build-failed`, the bundler's own error), as before.
- **Positions are mapped by a source map the tooling makes with the bundle** and the tool keeps on the Builder's machine; it is not sent, and the installation knows the bundle's lines only (so an Application's logs name the bundle's lines, as before).
- **A project whose SDK is from before this ticket** (one made by an earlier `vibe new`) is checked, built, deployed and run locally all the same, by every command: its tooling makes no source map and maps no position, which the tool sees from the SDK's files (it has no `tooling/positions.js`) and does not ask of it. Its `load` problems and refusals then say the bundle's place only: `file`, `line` and `column` are null, `bundle_line` and `bundle_column` are there, the stack in `error` names the bundle's lines, and the words say the bundle's line and column and that the project's SDK is from before the places in the project (with `.vibe/packages/` named, as the note `browser-types` names it). Its `serve` still registers a handler for any default export, so a default export that is not what `defineApp` returns loads there and fails in the request, as before this ticket.

### The local run

- `vibe request` and `vibe dev` make a local Version of the project as it is ("The local loop": step 6), and a local Version is made only of a bundle that loads, by the same load: a project that does not load is refused with the same `reason` and members as `vibe check`'s problem. **`vibe request`** ends with exit code `1` and that reason, no request made (as for `build-failed`). **`vibe dev`** answers the request that found it `500` with the local run's own page giving the reason, the message, the error and `file:line:column` (escaped), prints its `rebuild-failed` line, and serves no earlier Version meanwhile, as for a project that does not build.

### What changes in earlier sections

- "The platform's API: Versions": `bundle` is any text, and a Version is made only of one that loads; "A bundle that fails when it runs is still a Version" is now said of a bundle that loads and fails in a request.
- "What the log records per request": the row "failed while loading | 500" stays: a load can still fail in a request (code that depends on the time or on chance, a Version made before this ticket).
- "Checking a project": five checks; the `load` check runs the top level of `src/index.ts`.
- "Deploying": step 6 has five checks; the new refusals and their exit code.
- "The local loop": a project that does not load is refused like one that does not build.
- "The engine process: Started when first asked for": a Version sent starts the Application's engine process too.
- The tests that deployed a bundle that does not load on purpose, to see the fixed `500`, deploy one that loads and fails in a request (throws in `fetch`, or registers a handler whose `fetch` throws); the tests of a load that fails in a request keep a way to have one: a bundle whose top level fails only after a moment written into it (it loads at the deploy and throws at load a few seconds later: a load has no request, so the time is all it can go by).

### What this does not close

- **A bundle that loads at the deploy and not in a request** (it reads the time, or what a request alone has) is still the fixed `500` then.
- **A handler that fails for every request** is a Version: the load calls no handler.
- **The installation shows the bundle's lines**, not the project's: the source map stays on the Builder's machine.

## Limits per request (ticket: Limits per request)

What one request may use has a number, each number has a default, and a Platform administrator changes it while the installation runs. A request that passes a limit is ended, or the call that passed it is refused, the User is told which limit it was, and the Application's logs say so. This chapter is built in stages; "Still to come in this ticket" at its end lists what the later stages add, and the ticket is closed when that list is empty.

It builds on "What the log records per request" (the fixed `500`), "What an Application is handed", "Operations on a shared database" (a statement's limits), "A host call's arguments are bounded: The bounds", "Logs, on the platform's API", "Outbound calls: The list" (a list an administrator writes while the program runs) and "A write whose answer is lost".

### The limits

One set for the installation (ADR 0042), kept in the platform database. Each is a whole number in its unit:

| `name` | Bounds | `unit` | Default | Least | Most |
|---|---|---|---|---|---|
| `request-time` | how long a request may take from the moment its code is given it, work it left with `waitUntil` included | `seconds` | 30 | 1 | 300 |
| `request-cpu` | the CPU time a request's code may use | `milliseconds` | 2,000 | 50 | 60,000 |
| `request-memory` | the heap of a request's code, and, counted apart, its buffers (`ArrayBuffer`s, typed arrays, what a native answers): each may hold this much ("No argument and no native of the runtime lets an Application stop the program" says what happens at the buffers' bound: a buffer the code makes past it ends the request, a native's answer that would pass it throws a `RangeError`) | `mebibytes` | 64 | 16 | 512 |
| `request-operations` | how many calls a request may make to the host, in all ("One request's calls, in all", below) | `calls` | 10,000 | 1 | 1,000,000 |
| `response-size` | a response body the code makes or has begun to read ("What an Application is handed": not a body the host itself sends) | `mebibytes` | 8 | 1 | 64 |
| `statement-time` | how long one statement may run | `seconds` | 10 | 1 | 300 |
| `statement-rows` | the rows one statement may answer | `rows` | 10,000 | 1 | 1,000,000 |
| `statement-size` | the bytes of one statement's result, counted as they arrive | `mebibytes` | 8 | 1 | 64 |

- The defaults are the numbers the earlier sections state, and with nothing set everything is as they say. Where an earlier section says one of these numbers (30 seconds, 2 seconds of CPU, 64 MiB, 8 MiB of a response, 10 seconds, 10,000 rows, 8 MiB of a result), it now means the limit as it is set.
- The least and the most are chosen by the agent: the least is what a request that does nothing still needs, the most what one engine process (2 GiB) and one program can carry. They are the same for every installation and nobody sets them.
- **The heap may pass `request-memory` by up to 32 MiB while the request is being ended** (chosen by the agent): the engine needs room to stop code that has filled its heap, and code that goes on allocating while it is stopped ends its engine process once that room is used ("Each Application's code runs in a process of its own": the Application's requests under way are answered `500` with `x-vm-limit: memory`, the next one starts a new process). With less room a heap filled in small pieces ended the whole engine process, and the next request waited for a new one (`503`): so it was before this ticket.
- **A limit bounds what it names and nothing else.** A statement inside a transaction is still cut at what is left of the transaction's 10 seconds, whatever `statement-time` is. A response body larger than the request's buffers may hold ends the request at `request-memory` before `response-size` is looked at. A load at a deploy ("A Version is made only of a bundle that loads") runs under `request-time`, `request-cpu` and `request-memory` as they are set at that moment. The time of a Storage operation, of an outbound call, of a `history` read, and every bound on what is under way at once are not limits of this table and stay fixed.
- **No SQL changes a statement's limit**, as before ("Operations on a shared database"): the three are the host's, counted and timed by the program, whatever the limit is set to and whatever settings Application SQL changes.

### Reading and setting them

- `GET /v1/limits`, by **anyone signed in** (a Builder's Coding agent reads it to know what an Application may use here): `200` with every limit, in the table's order:

```json
{ "limits": [
    { "name": "request-time", "value": 60, "default": 30, "unit": "seconds", "least": 1, "most": 300,
      "set_by": "<user id>", "set_at": "<RFC 3339>" },
    { "name": "request-cpu", "value": 2000, "default": 2000, "unit": "milliseconds", "least": 50, "most": 60000,
      "set_by": null, "set_at": null } ] }
```

  `value` is what holds now. `set_by` and `set_at` are null for a limit nobody set (or that was put back): its `value` is its `default`.
- `PUT /v1/limits/<name>`, by a Platform administrator, with the body `{ "value": <whole number> }`: `200` with that limit's object and `"changed": true`; the value it already had: the same with `"changed": false`, `set_by` and `set_at` as they were. A limit set to the number that is its default is set (it has a `set_by`), not put back.
- `DELETE /v1/limits/<name>`, by a Platform administrator: the limit is put back to its default. `200` with the limit's object (`set_by` and `set_at` null) and `"changed": true`, or false when nobody had set it.
- Refused: not signed in `401`; not a Platform administrator `403` `not-an-administrator`, for `PUT` and `DELETE` and for any other method on `/v1/limits/<name>`, before anything else is looked at (the path is an administrators' path, as `/v1/outbound-hosts/<entry>` is); a `<name>` that is no limit's, the empty one included, `404` `not-found`; a body that is not that object (another member, no `value`, a `value` that is no whole number: a fraction, a text, a number written with an exponent or a sign) or a `value` under the limit's least or over its most, `400` `malformed`, the message saying the limit's range and unit; any other method `405`. `/v1/limits` itself takes `GET` only.
- The program's log has `{"event":"limit-set","limit":"<name>","value":<n>,"by":"<user id>"}` and `{"event":"limit-put-back","limit":"<name>","by":"<user id>"}` for a change, and none when nothing changed.
- **A change holds for every request whose code is given it after the change's `200`**, in every Application, with nothing deployed again and no restart: its time, its CPU, its memory, its count of calls and its response. A request under way keeps what held when it began: a lowered limit does not cut it and a raised one gives it nothing. A statement takes the three statement limits as they are when it begins, in a request under way too.
- **The program holds the limits**: a request and a statement read no database for them and wait for none (a plain request to the template's Application took the same time before and after this ticket, a median of 8.6 ms in a debug build over five runs of 200 requests each: measured by the implementation agent, `impl47a/logs/measure-*.log`). With the platform database out of reach the limits are what they were, and `GET /v1/limits` still answers.
- Each of the three requests is bounded as the administrators' requests are (10 seconds in the platform database, then `503` `unavailable`), and "A write whose answer is lost" holds for the two writes: one answered `503` may or may not have been made. Until the program has read the limits back from the platform database (by itself, again and again until it has an answer; within 5 seconds of the database answering again, with nothing sent again and no restart), the limit is what it was before that write, never a third number; from then on it is what the table holds. A write sent again after it was made answers `changed` false.
- A row of the table the program cannot read as a limit (a name that is no limit's, a value outside the range: written by another hand, or by a program with other limits) sets nothing: that limit is its default, the program starts all the same, and its log has `{"event":"limit-unreadable"}` for the row, without the row's text.

### The tool

```
vibe limits [--json]
vibe admin limits set <name> <value> [--json]
vibe admin limits reset <name> [--json]
```

- All three need a sign-in (`4`) and keep "The tool: Every command". `vibe limits` prints the limits: with `--json` the API's answer; in words one line a limit (its name, its value with the unit, and either that it is the default or what the default is and who set it when). `vibe --help` names it; `vibe admin --help` names `limits`.
- `set` and `reset` print the API's answer with `--json`; in words what the limit is now (or already was) and that it holds from the next request on. A `<name>` that is no limit's and a `<value>` that is no whole number are the tool's own exit code `2` before anything is asked, the message naming the limits; a value outside the range is the API's refusal, shown as every refusal is. `not-an-administrator`: exit code `3`.

### The Dashboard

- The installation's page (`GET /admin/installation`) shows the limits, with OIDC and with the stand-in: an element `data-vm-limits` holding one element for each limit, in the table's order, `data-vm-limit="<name>"` with `data-vm-value="<the number>"` and `data-vm-default="<the number>"`; its text says the value with its unit, and, for a limit that is set, who set it and when. Words say that a limit is changed with the tool, `vibe admin limits set`. It is read-only: no form.

### A request ended at a limit: what the User is answered

A request the platform ends at a limit is still answered `500`, `text/plain`, between 1 and 200 bytes, holding neither an error's message nor a stack. From this ticket on that answer says which limit:

| The request | `x-vm-limit` |
|---|---|
| used more CPU time than `request-cpu` | `cpu` |
| took longer than `request-time` | `time` |
| filled its heap (in small pieces: that request alone is ended), made a buffer past what its buffers may hold, or was under way in an engine process that ended for memory (a heap filled in one piece, the process's own 2 GiB: every request under way in it) | `memory` |
| answered a body larger than `response-size` | `response-size` |
| answered more than 100 headers or more than 64 KiB of them | `response-headers` |

- The response carries the header `x-vm-limit` with that word, and its body is a sentence for a person that names the same limit and says that the Application was stopped by the platform, and that the people who build it find the request in its logs by the id in `x-vm-request-id`. The body's words are not promised; the header's are. The body never holds a limit's number.
- A request that failed for anything else (the code threw, rejected, answered what is no `Response`, failed while loading; its engine process ended with a fault) is answered the fixed `500` as before, with no `x-vm-limit`, and so is every response the Application's own code made, whatever header it set: `x-vm-limit` set by the code is not sent.
- The `request` record of the program's log has, for such a request, a member `limit` with the same word, and no such member otherwise. Its `uncaught` record is written as before.
- The next request to the same Application, and one to another, is served as before ("No argument and no native of the runtime lets an Application stop the program").
- The same in the local run (`vibe dev`, `vibe request`).

### One request's calls, in all

- **Every call a request's code makes to the host counts**, awaited or not, from the moment it is made, whatever it is answered (a refusal, a `limit`, an operation the host does not know): `request-operations`, 10,000 unless set. The call that would be one more than the limit, and every later call of that request, is answered `{ error: { kind: "limit", limit: "operations" } }`.
- It is decided where the three bounds of "A host call's arguments are bounded: The bounds" are, after them (a call past one of those is answered as that section says, and counts), at once and before anything else about the call: nothing of the operation runs, the call has **no Operation log entry**, and the program's log has its `host-call` record, `refused` with the reason `limit`. The Operation log is the record of what was decided about a Resource; a call refused for the request's own bound reached none, and a request could otherwise write an entry for each of a million calls.
- **It does not end the request** (the default until the product owner answers the issue "Limits per request: who sets them, and what a User sees"): the code may catch the answer and go on; it makes no further call. So "a request may make any number of calls one after another" ("The bounds") now ends at this limit.
- A load makes no call and has no count. Calls made by what a request left behind after it ended are refused as before, with no request in flight.
- Through the SDK the answer is the error any other `limit` is, its `limit` `"operations"` (a word the SDK's types list from this ticket on; a project built with an SDK from before reads it as an answer it does not know, an error all the same).

### What the logs say

- **An entry of the Application's logs ("Logs, on the platform's API") has a member `limits`**: the limits the request reached, an array that is empty for most requests:

```json
"limits": [ { "limit": "rows", "operation": "query", "times": 3 },
            { "limit": "operations", "operation": null, "times": 41 },
            { "limit": "cpu", "operation": null, "times": 1 } ]
```

  - One record for each answer `{ error: { kind: "limit", limit } }` the host gave the request's code while the request was under way, and one for the request's own end at a limit. Records with the same `limit` and `operation` are one, `times` saying how many; they are in the order each was first reached.
  - `limit` is the answer's word (`time`, `rows`, `bytes`, `transactions`, `redirects`, `headers`, `arguments`, `calls`, `operations`), or, for the request's own end, the word of `x-vm-limit`. `operation` is the operation's name as its Operation log entry has it (`query`, `execute`, `begin`, `fetch`, a Storage operation's name), and null for the request's own end and for a bound of the request's calls (`arguments`, `calls`, `operations`: the bound is the request's, whatever was called, and a name the code made up is never kept).
  - At most 32 records; what comes after is not kept and the entry's `truncated` is true. (Through what the platform serves today a request reaches fewer pairs than that: the bound is there for the operations to come, and is tested below the seam.)
  - A limit reached by what the request left behind after it ended is in no entry, as what it prints is in none.
- `vibe logs` in words says each record in a line of its entry (the limit, the operation when there is one, how many times); with `--json` it is the API's answer.
- **An operation that reached a limit has its Operation log entry as before** (`failed`, with the limit's word as `error`: "Operations on a shared database", "Transactions", "Outbound calls", "Storage"); the bounds of a request's calls have none (above).
- An `unavailable` answer (the program's or an Application's share was full) is not a limit of the request and is not in `limits`; the program's log has its `share-full` record as before.

### When a request ends, what it left under way is ended

- **Every operation of a request that is still under way when the request ends is given up**, whatever it is and whether the code awaited it: a statement inside a transaction (as "Transactions" has it) and, from this ticket on, **a statement outside one** (`query`, `execute`, `sql`) and a read of `history`. The statement is cancelled in the database; its Operation log entry is `failed` with `error` `request-ended`; a write that had not finished is rolled back and nothing of it is kept. A Storage operation and an outbound call were given up at the request's end already ("Storage", "Outbound calls").
- **Within 3 seconds of the request's end nothing of the request runs in a shared database or in the Application's own database**: the cancel is sent at the end, and a statement that has not ended 2 seconds after its cancel is ended from outside (below). A test may look at the database's own list of what runs (`pg_stat_activity`): a `pg_sleep(20)` a request fired and did not await is gone from it 3 seconds after the request's response. A read of `history` is given up the same way where it runs the Application's own database (the table's present shape, the key as captured); its part in the platform database is one bounded statement of the program's own, which is let go of and ends by itself.
- So a write an Application's code needs must be awaited before it answers: a write fired and left behind is rolled back when it had not finished, and its Operation log entry says so. (Until this ticket such a statement ran on for at most its own time limit, which let a request leave work behind that nothing bounded but that limit.)
- What the program held for such a call (its arguments, its place among the calls not yet answered and among the database operations under way) is given back when the operation has ended: within the same 3 seconds.
- **A call that is still waiting when its request ends stops waiting at once**, whatever it waits for: a place among the database operations under way (all 256 taken), a connection of the pool, a connection being opened, a transaction's connection. It does not wait out the 5 seconds such a wait may take. One that waited for a place among the 256 is as one that found none in its 5 seconds: not run, no Operation log entry, and the program's log has `operations-busy` for it (`{"event":"operations-busy","application","resource","own_database"}`: `resource` the shared database's name or null, `own_database` true for the Application's own), within a second of the request's end. One that had its place has its entry, `failed` `request-ended`. A call that finds a place free takes it even when its request is just over, so that every call the program can serve has its entry.
- The answer of an operation given up reaches no code: the request is over. A statement fired so late that its request ended before it was sent is never sent: its entry is `failed` `request-ended` all the same.
- **A request is served up to its `request-time`, and a statement the code awaits up to its `statement-time`, whatever the two are set to**: nothing else of the program's cuts either first. The limit on one connection's life (60 seconds while no body is being sent: "What an Application is handed") does not run while an Application's code is answering a request on it, which the request's own limits bound (so a kept connection that is 50 seconds old serves a request of 20 seconds whole, where until this stage it was closed under it with no answer; after the answer the connection is a kept connection as after any answer: the platform closes it when no next request comes, at the latest 60 seconds after the answer); and no wait of the program's own answers `unavailable` to a statement its limits still allow. (Until this stage a request whose `request-time` was set above 60 seconds had its connection closed at 60 with no answer, and a wait of 60 seconds stood over an awaited statement.) With `statement-time` 90 and `request-time` 120, a request that awaits `pg_sleep(65)` is answered its row.
- A request that is ended at a limit (`request-time`, `request-cpu`, `request-memory`) ends as any other does: what it left under way is given up the same way.

### A statement that does not end when it is cancelled

- A statement is cancelled when it reaches `statement-time`, `statement-rows` or `statement-size` (each decided while the statement runs: `statement-rows` when the first row past it has reached the program, `statement-size` when the bytes past it have, not when the statement has ended), when its transaction reaches its 10 seconds, when its request ends, and when its Application is disabled ("Requests in flight": the request itself is answered as a disabled Application answers, within its 1 second, whatever its statement does). **A statement that is still running 2 seconds after its cancel** (the grace: chosen by the agent, not a limit of the table) **is ended from outside**: the program ends that connection in the database (`pg_terminate_backend`, from a connection of its own), never by a setting of the session, which Application SQL could change.
- The code is answered when the statement has ended, cancelled or ended from outside: at most the grace after the cancel and the time the ending from outside takes (a moment; at most the 5 seconds below), with the answer of the reason it was cancelled for (`{ error: { kind: "limit", limit: "time" } }` for `statement-time`, and so on); the Operation log entry says the same word. Nothing says to the code whether the cancel was enough.
- The connection is not used again. The next operation, of this request or another, is served on another connection, and the pool is as large as before.
- The program's log has `{"event":"statement-terminated","application","resource","reason","how"}` for each statement ended from outside, and none for one its cancel ended: `application` is the Application whose statement it was, or null for a statement of the program's own (reading a shared database's structure); `resource` is the shared database's name, or null for the Application's own database; `reason` is why it was cancelled, one of `time`, `rows`, `bytes`, `transaction-time` (a statement cut at its transaction's 10 seconds: the code is still answered `limit` `time`), `request-ended`, `application-disabled`; `how` is `ended` (the database ended the connection).
- If the statement cannot be ended from outside either (the database does not answer the program within 5 seconds), the connection is closed from the program's side and dropped from the pool; the code is answered as above, and the record's `how` is `dropped`. What the database then does with the statement is the database's.

### The races between a request's end and what it left under way

From outside the order of two moments cannot be chosen. So what depends on an order is tested twice: below the seam, where a test drives the order by hand, and from outside, by many tries, through the real engine process. (Chosen by the agent. The ticket names "the Request runner with a scripted Application" as the lower seam. Since each Application's code runs in a process of its own, the host of a request cannot be built in a test without the platform database, so the lower seam is the Request runner's end of a request, the one signal every operation of the request is given up by, and the pool and the transaction that run a statement, against a scripted database that says each moment it sees; what lies between the engine process and that signal is held from outside.)

**Below the seam** (tests inside the program, `runner/race_tests.rs`; a wait there is for a moment the scripted database says, never for a time, and a moment that must follow another at once is given 1 second, far below any timer of the program that could have caused it):

- **A statement under way when its request's end is said is cancelled at that moment**, outside a transaction and inside one: the cancel reaches the database at once, the answer is the reason `request-ended`, the connection is not used again and its place in the pool is free.
- **A statement of a request already over never reaches the database**: the end is a state, not an event that can be missed.
- **A statement under way when its Application is disabled** is given up the same way, with the reason `application-disabled`.
- **A statement that ignores its cancel** is ended from outside after the grace and not before it, with one `statement-terminated` record; **one the database does not end either** is dropped within 5 seconds more, `how` `dropped`; a statement cut at its transaction's 10 seconds says `transaction-time`.
- **After many requests that ended with statements under way** (100 requests, 8 statements each) every place of the pool is free and no connection of theirs is kept.

**From outside** (black-box, by many tries):

- **A call made in the same turn as the response, a thousand times** (some requests at once): each call is either decided and then ended with its request or answered (its Operation log entry is `allowed`, or `failed` with `error` `request-ended`; none is `unfinished` 3 seconds after the last response), or refused `no-request` as any call with no request in flight is (the program's `host-call` record says so); none runs in the database 3 seconds after; and a request that awaits a statement of its own meanwhile is answered its own rows, never another request's.
- **What the program held is given back**: after 100 requests that each left 64 calls behind (a statement on a shared database and on the own database, a statement in a transaction, a read of `history`; a Storage operation and an outbound call left behind give back what they held by their own chapters' tests: "Storage: Files open at once", "Outbound calls"), one request makes 1,024 calls at once and none is refused `calls`, makes calls of 16 MiB in all at once and none is refused `arguments`, and 256 statements of other requests at once that each end at once (`select 1`), half on a shared database and half on the own database, are all answered their row (a statement that takes time may wait past the 5 seconds a statement waits for a connection, a bound of its own: the own database has 5 connections).
- **A read of `history` left behind is given up**: the read runs the Application's own code in the own database ("Reading: the operation `history`": a domain's check, a type's input), so a key column whose type is a domain with a check that sleeps makes one slow; 3 seconds after the response it is gone from the database's list of what runs, and its entry is `failed` `request-ended`.

### When the program has no room for one more request

- **The program serves a bounded number of Applications' requests at once**: 97 for each of its engine threads, and it has as many engine threads as the machine has cores, at least 2 and at most 8: from 194 to 776 requests. A request counts from the moment it is to be given to an Application's code (after sign-in, sharing and every other check) until its code has ended; one waiting for its Application's engine process to start, for a Version to load, or for its turn in the engine process (which runs 32 requests a thread at once: the others of its share wait in it) counts.
- **One Application's share of that room is a half** (from 97 to 388: the bound divided by 2), a cap as the other shares are ("An Application's share of what the program holds"): all its requests together, whatever Version they run. (Chosen by the agent: a half and not the quarter of the other shares, because an Application's engine process runs 32 requests a thread at once ("Each Application's code runs in a process of its own": that many at once are all served), which a quarter of the room, 24 a thread, would refuse; and because a request refused is a person refused, where an operation that finds its share full waits. With a half, one Application never takes the room another needs to be served at all, and two at their share fill the program.)
- **A request that finds no room is answered at once**, never waited for: `503`, `retry-after: 1`, `content-type: text/plain; charset=utf-8`, the body `Busy: try again shortly.` and a line end. None of its code runs. It is the same answer whether its Application's share or the program's room was full, and the same the program gives when an Application's engine process has no place for one more request. (Until this stage that answer had no `retry-after`, against "every `503` but one carries `retry-after`".)
- Such a request has its `request` record (status `503`) and, as every request answered before the code is given it, no log entry ("Logs") and no `x-vm-limit`: it reached no limit of its own.
- **The program's log** has `share-full` with `what` `requests` when a request is refused for its Application's share: one, then none for that Application for a minute, as for the other shares. A refusal because the program's room is full, of an Application within its share, writes none.
- Its own share first: when an Application's share and the program's room are both full, the refusal is the share's.
- A request to the platform's own surfaces (the API, the Dashboard, the sign-in address) is not one of these and is never refused for them.
- What a test shows, with N the share on the machine it runs on: one Application with N requests held in its code (a wait of a few seconds) is refused its next (`503`, `retry-after: 1`, the record `share-full` `requests`), while a request to another Application is served at once; when its requests have ended its next is served. And two Applications at their share fill the program: a third Application's request is answered the same `503`, with no `share-full` for it. As many requests at once to one Application as its engine process runs at once (32 a thread) are all served, as before.

### An Application's share of the operations under way

- **The program runs at most 256 operations at once** on databases and Storage Resources (a statement outside a transaction, a read of `history`, a Storage operation; from the moment it is decided until its Operation log entry is complete). An operation that finds no place waits up to 5 seconds, then is not run: `{ error: { kind: "unavailable" } }`, no Operation log entry, and the program's log has `operations-busy` ("When a request ends, what it left under way is ended" has its members). A statement in a transaction holds no place of these: its transaction's connection bounds it. (This bound was the program's from the first operation on a shared database and was stated nowhere.)
- **One Application's share of them is 64**, a cap as the other shares are. An operation that would pass its Application's share waits up to 5 seconds for a place of the share, holding none of the program's meanwhile, and is then answered as above, `unavailable` with no entry; the program's log has `share-full` with `what` `operations` (one, then none for a minute) and no `operations-busy` for it. One that waits for a place of the share when its request ends stops waiting at once, as for the program's places, and is as one that found none: not run, no entry, `share-full`. The entry of a refused call, which the program writes beside the answer ("The Operation log"), takes a place of the 256 for its write and none of the share: a refusal's entry is not lost because its Application is busy.
- What a test shows: Application A has 64 statements under way (each waiting in the database: on its shared databases and its own database, as many as their connections take, the others waiting for a connection); its 65th, a statement that would end at once, is `unavailable` after about 5 seconds with no entry, and `share-full` `operations` is in the log; a statement of Application B meanwhile is answered at once. Four Applications at their share fill the 256, and a fifth's statement is `unavailable` after about 5 seconds with `operations-busy`.

### What the program holds of results at once

- **A statement's result is held by the program** from its first row until the answer has been handed to the Application's engine process (or the operation is given up). **The program holds at most 256 MiB of results at once, and one Application at most 64 MiB of them** (its share; exactly that is taken), counted as `statement-size` counts: the bytes of the rows as they arrive. A statement in a transaction counts as one outside does.
- **A statement whose next row would pass its Application's share or the program's bound is ended there**, cancelled as at a limit, and answered `{ error: { kind: "unavailable" } }`: its Operation log entry is `failed` with `error` `unavailable`, in a transaction the transaction is rolled back as for a limit, and the program's log has `share-full` with `what` `results` when it was the share (one, then none for a minute; none when it was the program's bound). It is not a limit of the request and is not in the entry's `limits`. A result within the bounds is never refused for them.
- So `statement-size` may be set to its most (64 MiB): one such result is an Application's whole share, and whatever the limits are set to the program holds no more than the 256 MiB. (Until this stage the program could hold a result of that size for each of its 256 operations and for every statement in a transaction.)
- **A result's answer is one message to the engine process, of at most 64 MiB as JSON** (the boundary's bound on a message). A result whose JSON form would pass it is answered `{ error: { kind: "limit", limit: "bytes" } }`, its entry `failed` `bytes`, as a result past `statement-size`; writing it takes the program no more than that bound, and the Application's next call is served. (JSON writes a control character as six bytes: with the default `statement-size` a result of 8 MiB of them is 48 MiB and is answered whole; with `statement-size` 16, a result of 16 MiB of them is `bytes`. Until this stage such a result was written whole first, then the call's exchange was broken off.)
- **Measured** (chosen by the agent; the test says the worst case while red): while one Application holds its whole share of results (eight statements at once, each holding 8 MiB of text it has already sent and still running), the program's memory is no more than 512 MiB above what it was before; and after they have ended it is back within 64 MiB of that.
- What a test shows: A has statements that each send 7 MiB and then wait in the database; the tenth at once (70 MiB) is `unavailable`, its entry `failed` `unavailable`, `share-full` `results`; the nine are answered their rows when they end; a statement of B of 7 MiB meanwhile is answered. Then A's next statement is served.

### One line of the program's log is bounded

- **A `printed` record's `message` is at most 65,536 bytes** of UTF-8, cut at a character's boundary; a line the code printed that is longer has its first 65,536 bytes and the member `"truncated": true` (the member is there only when the text was cut, so every other record is as it was). **An `uncaught` record's `error` is at most 16,384 bytes**, the same way.
- The log entry of the request ("Logs") keeps what it kept: the first 8,192 bytes of a printed line and 16,384 of an uncaught error, its own `truncated` as before.
- Every line still has its record, in the order printed ("No line is lost on the way"): the cut is of one line's text, never of a line.
- The text is cut before it leaves the Application's engine process: a line of 32 MiB costs the program a record of 64 KiB, not a message of 32 MiB. A request that prints such a line a hundred times is served, has its hundred records, and the program's memory is within 64 MiB of what it was before.
- The same in the local run: the records of `vibe dev` and what `vibe request` prints (`printed`, `uncaught`).

### A response's body is refused before it is copied

- A response whose body the code made whole (a string, a buffer) and that is larger than `response-size` is refused where the platform would take it, before it is copied: the request is answered `500` with `x-vm-limit: response-size` as before, and answering it costs the engine process no memory beyond what the code itself made. (Until this stage the body was copied whole, up to what the request's buffers may hold, and then found too large.)
- **A response within `response-size` is served whole whatever the limit is set to**, made whole or streamed: with `response-size` 64 (its most) and `request-memory` 128, a body of exactly 64 MiB the code made whole is answered `200` with every byte, and one of a byte more is `response-size`. (The boundary's bound on one message, 64 MiB, is not a second bound on a response.)
- What a test shows, under `request-memory` 512 and `response-size` 1: three requests at once that each make a buffer of 510 MiB, fill it, and answer it whole are each answered `500` `response-size`, and their engine process is the same process afterwards (with the copy, a fourth 510 MiB passed the process's 2 GiB and ended it: `application-process-ended`, `memory`).

### The local run

- `vibe dev` and `vibe request` run with the defaults, or with what the project's `vibe.dev.json` says: `"limits": { "<name>": <value>, ... }` (optional; the names, ranges and units of the table), so that a Builder runs the project under the limits of the installation it is for (`vibe limits` prints them). A file whose `limits` is not that shape, names no limit or gives a value outside the range: `test-users-file`, as any other fault of the file.
- Everything else is the same: `x-vm-limit`, the count of calls, and what the logs say: `vibe request` prints the request's `limits` beside `printed` and `uncaught` ("What it prints": with `--json` a member `limits`, the array an entry of the Application's logs has; in words a line for each record, after the uncaught errors).
- `vibe pull` does not write `limits`, and `vibe check` and `vibe deploy` say nothing of them, but for the `load` check, which runs under the defaults.

### The instruction file

- The template's `AGENTS.md` says in a few lines: that a request has limits, that `vibe limits` prints them for the installation, what an Application's code sees at each (`kind: "limit"` with its word for a call; the request ended for CPU, time, memory or the response's size), and that the logs' `limits` say which was reached.

### What changes in earlier sections

- "What the log records per request": the fixed `500` has `x-vm-limit` when the platform ended the request at a limit; the `request` record may have `limit`.
- "What an Application is handed": the response body's 8 MiB is `response-size`.
- "Operations on a shared database": the three limits of a statement are `statement-time`, `statement-rows` and `statement-size`.
- "A host call's arguments are bounded: The bounds": a request's calls one after another end at `request-operations`.
- "Logs, on the platform's API": an entry has `limits`; `truncated` is also true when `limits` was cut.
- "A host call's arguments are bounded: The bounds" and "Transactions: The request ends": a statement outside a transaction is given up at its request's end.
- "What else the log records": `statement-terminated`.
- "An Application's share of what the program holds": three more shares (`requests`, `operations`, `results`); `share-full`'s `what` has those three words too.
- "Each Application's code runs in a process of its own": the program's busy answer has `retry-after: 1`.
- "What an Application is handed" (what the code prints), "Logs" ("the program's log still has every record", "as it was", "every record, unchanged") and "What the boundary does not change for a request" ("No line is lost on the way"): a `printed` record's `message` and an `uncaught` record's `error` are cut at their bounds, with `truncated`.
- "The Dashboard for Platform administrators: The installation": the limits.
- "The platform's API": `/v1/limits` and `/v1/limits/<name>`.

### Still to come in this ticket

Each is a later stage of this chapter, written here before it is built:

- The runtime's own queues (timers, cleared timers, stream reads, the scheduler's channels) and the memory the engine does not count: `WebAssembly.Memory`, and a text that is copied out of the engine before it is cut (an uncaught error's message, and a line the code hands the console's native itself instead of `console`: one copy of the text in the Application's own engine process, which "One line of the program's log is bounded" does not promise away).

## Application Secrets: use a named credential on an approved outbound call

ADR 0043. A Secret is a write-only credential a Platform administrator binds to one existing Application, one name and one HTTPS destination. It authorizes no access to a shared Resource. A Version can ask for it by name. The program supplies the credential to the service; the SDK cannot read it. A Platform administrator must trust the service (including all its paths, any tenant it can reach and what it may echo back) and the Application's Contributors with the use of that credential.

### Keeping Secrets

Chosen by the agent: a Secret name follows the Resource name rules, in a separate namespace per Application. At most 32 per Application. The `host` is one exact entry of the outbound list syntax, never a wildcard, kept and compared in the same canonical form, including the port. Registration does not add an outbound permission. The `kind` is `bearer` (`Authorization: Bearer <value>`) or `api-key` (`X-Api-Key: <value>`). The `value` is 1 to 4096 visible ASCII bytes (0x21 through 0x7e).

- `PUT /v1/applications/<application>/secrets/<name>` takes exactly `{"host":"api.example.com","kind":"bearer","value":"..."}`. `200` gives just `{"name","host","kind"}`. Set again replaces it, even at capacity. Adding past the bound: `409 too-many`. No installation key: `409 no-secret-key`. `DELETE` on the same path forgets the Secret, `200 {"name","changed":true|false}` even when already absent. Only Platform administrators may write (`403 not-an-administrator`, before disclosing an Application or validating a body).
- `GET /v1/applications/<application>/secrets` returns `200 {"secrets":[{"name","host","kind"},...]}` ordered by name. Only a Platform administrator or a Contributor of this Application (`403 not-a-contributor` otherwise). No read of a value, even for the writer. The API's usual `401`, `404 not-found` for an absent Application, `405`, `400 malformed` and `503 unavailable` apply. No part of a credential in a response, refusal, log or statement sent to Postgres, even for malformed input. Changes take effect from the next call after success, without redeploy. Bound database work to 10 seconds.
- `vibe admin secret set <application> <name> --host <host> --kind bearer|api-key`, `vibe admin secret remove <application> <name>`, `vibe secrets <application>`; `--json` gives the API answer. Set reads the value from a pipe or redirected standard input only, discarding a single final LF or CRLF. Refuse an interactive terminal, an empty value, a second line or excess input without sending it. No value on the command line, in output, or saved by the tool.
- Use the installation key, distinct purpose and authenticated row binding (Application identity, name, host and kind). Store only the sealed value and metadata. A different key, unreadable row, or ciphertext moved between rows never makes a usable credential. A failure of one Secret does not disable other Secrets. The program's log records `secret-set` and `secret-removed` at `info` for a successful set or removal, with `by`, `application` and `name` only; no value or fragment. Removing an absent binding makes no record.

### Calling a service

`secrets: ["speech"]` is optional in `defineManifest`, a literal list of up to 32 unique names. Carry those names in the Version's `declared_access.secrets` (absent means none), checked on the server too. Undeclared names are a type error and refused at execution even for code bypassing the SDK. Deployment can precede registration; a first Version needs no credential to be present. Going back restores the Version's declarations, never an old value.

`ctx.user().secret("speech").fetch("https://api.example.com/transcribe", { method: "POST", body })` works like outbound `fetch` with an absolute URL string and optional `RequestInit`. The platform checks the actual request's User, Application and Version. The destination must match the binding exactly and pass every ordinary outbound rule. Do not follow any redirect: answer the first response as with `redirect: "manual"`. Refuse conflicting authentication headers. An ordinary `fetch` never acquires a Secret, even if it forwards the headers of an incoming request. Local runs cannot reach installed Secrets.

No declaration, registration, matching destination or valid credential: no request leaves. Refuse `secret-unavailable` without distinguishing those cases; no fallback to plain `fetch`. The ordinary rules of disabling, outbound host checks, address checks, bounds, streams and Operation log still apply. Log the operation as `fetch` for this User and host, never the credential, headers or path.

## Scheduled and background work: every run belongs to one User

ADR 0044. The product owner requires both kinds of work, including every retry, to run as a specific User. There is no system User. The signed-in person can schedule work and ask for one-off work. Application code can enqueue one-off work only as the User in the current Trusted context. It cannot supply a User, Groups, an Application or credentials.

### Execution and identity

- An Application declares `jobs: ["transcribe", "digest"]` in its Manifest, an optional literal array of at most 32 distinct names with the Resource name syntax. The names travel with the Version in `declared_access.jobs`. Server and tooling validate them independently. A job never forwards a request to any other Application or to a URL chosen by the caller.
- `defineApp(manifest, { fetch, async job(event, ctx) { ... } })` receives a fresh Trusted context and an event `{ id, name, payload, attempt, scheduledAt }`. `id` is the stable run id, `attempt` starts at 1, `scheduledAt` is a UTC timestamp string. The name is one of those declared. Fulfil to finish, throw to fail. Only the platform dispatches this handler. No incoming HTTP request, header or body can trigger a job handler directly. A Version that has no handler must not receive a job as an ordinary page request.
- `await ctx.user().enqueue("transcribe", {key})` persists a one-off job and returns its id as text before the request ends. Payloads are JSON with a 16 KiB encoded bound; use a Storage key for a recording. Undeclared names are a type error and refused by the host. Background work cannot itself enqueue work. No recursive or anonymous execution. A local run never submits work to the installation; refuse enqueue there with an explanation.
- Each dispatch uses the serving Version at the time of the attempt. Recheck sign-in authority and User id, Groups, Application sharing, enabled state and declaration before execution. An expired or revoked authorization, a revoked share, disabling the Application or removing the declaration blocks execution. If the identity provider cannot be reached, do not run with stale Groups. No substitution by a Contributor or Platform administrator. Check Grants as for an ordinary operation. User identity in the SDK, own database, Change history and Operation log is that of the person bound to the job. Every attempt uses ordinary runtime isolation and Limits and has a distinct request id.
- A person explicitly starts a schedule or one-off job with a signed-in tool. Bind it to that independent authorization, never the browser cookie. It remains valid after closing the browser or signing out there. Use only a reference to the existing tool credential, never its value. Validate it, including provider renewal and revocation, before each attempt. `vibe sign-out` or expiry ends that authority. For work enqueued inside a browser request, use its live platform session and stop when it ends. In stand-in mode only, the stand-in itself supplies the authenticated identity; do not accept a stand-in after switching to OIDC.

### Management

`vibe jobs run <application> <name>` for a one-off and `vibe jobs schedule <application> <name> --every <seconds>` for recurring work. Both accept optional `--payload <JSON>` (default `null`). `vibe jobs list <application>`, `vibe jobs pause <application> <id>`, `vibe jobs resume <application> <id>` and `vibe jobs cancel <application> <id>` show or change only the signed-in User's own work. Resume binds fresh authority from that same User. An administrator cannot run a job as somebody else. `--json` as everywhere.

- `POST /v1/applications/<application>/jobs` takes `{"name":"digest","payload_json":"{\"team\":\"ops\"}","every_seconds":3600}` (omit `every_seconds` for a one-off, omit `payload_json` for null; it is text containing JSON). `201` returns the job. Interval 1 to 31536000 whole seconds; first occurrence after one interval. An immediate job is due now. Require the caller's access to the Application now and a declared job; malformed input including a caller-supplied User, extra fields and an invalid interval is `400 malformed`. With no usable authorization never create a job.
- `GET` there gives `200 {"jobs":[...]}` newest first. `POST /v1/applications/<application>/jobs/<id>` takes exactly `{"action":"pause"|"resume"|"cancel"}` and returns the updated job (`200`); another User's or Application's id is `404 not-found`. A paused or blocked job may be resumed. Pause and cancel stop future dispatch, including retries, without promising to undo a running attempt. The owner can cancel even after losing access. Missing authentication is always `401`.
- The job: `{id, name, user, state, every_seconds, next_at, last_run, reason}`. The id is opaque text; state is `queued`, `running`, `paused`, `blocked`, `succeeded`, `failed` or `cancelled`. Interval and next due time are null when absent; `reason` is a short fixed code when blocked or failed, or `authorization-unavailable` while queued for another check after a transient identity failure, otherwise null. `last_run` is null before first dispatch, then `{id,attempt,request,state}` (the run id, positive attempt number, request id if dispatched and outcome). No payload or credentials in metadata.
- Pausing a **running one-off** must not let a later resume duplicate a successful effect. Refuse that pause with a 4xx; cancel remains available. Pause for a running recurring Job stops future ticks as usual.

### Delivery

Persist work in the platform database. A due occurrence may be repeated after a crash, so make effects idempotent using the run id. At most one attempt of a job at a time. Coalesce missed ticks to one, never replay a backlog. Chosen by the agent: at most 4 executions at once per installation; at most 100 live jobs per User per Application, 1000 per Application and 10000 for the installation (`409 too-many`). Keep at most 100 terminal jobs per User per Application for up to 7 days. Recover interrupted attempts after a bounded lease. No more than 3 attempts of an occurrence; retry failure after 1 and 5 seconds. A definitive loss of authority blocks the job without automatic retry. Successful recurring work queues the next occurrence. Application code and all effects stay within the same ordinary operation limits. The User can see the state and reason without the payload, provider response, exception text or credentials.

## Functional Rust architecture

The module order and exceptions in [the module map](../docs/architecture/module-map.md) are checked for each product crate. Each exception names **one directed dependency** from an earlier module to a later module, written as `source` → `target` with a reason. The complete set must equal the observed backward dependencies. A group of modules grants no blanket exception. Missing, duplicate, reversed, unknown and obsolete exceptions fail the check.

Count production references on both sides of test-only items, including scoped imports, grouped paths and macro arguments. Comments and literals do not introduce dependencies. Exclude only demonstrably test-only items and modules, including their separate source files. Resolve conventional module declarations under both `parent.rs` and `parent/mod.rs`, including nested modules. A filename alone, an ambiguous declaration or an unknown parent cannot exempt a file. The module and HTTP checks share this rule.

The comparison workload uses real requests. Record cold and warm latency, idle engine resident memory plus swap, and elapsed time from an administrator's disable response to the replies to held requests. Keep the existing limits, bounded fixtures and assertions. Measurements describe a particular run and impose no new timing thresholds.

### Job, Secret and Resource names

These three namespaces share one grammar. A name consists of 1 to 63 ASCII lower-case letters, digits and underscores, starting with a letter. The same spelling may occur once in each namespace in a Version. Declaring it in one grants nothing in another. Keep the order and distinction between omitted and empty lists, the 32-name bounds for Jobs and Secrets, and the refusals for duplicate names, null and malformed names.

Chosen by the agent for ADR 0036, Rust callers use `vibe::resource_name::{JobName, SecretName, ResourceName}`. Each has a checked `new(&str)` and an `as_str()`. Neither assigning a name to another type nor using a Secret or Resource name as `vibe::boundary::JobEvent::name` compiles. A Job name read from a row is checked before dispatch, carried through admission and encoded as the same JSON string in the event. A malformed name cannot be used to dispatch work or retrieve a credential. Preserve the Job and Secret management commands, response shapes, Secret sealing bytes and all valid existing rows.

A damaged Job name in the queue must not hold up valid due work behind it. Refuse that occurrence before entering Application code and release its queue slot just as for an undeclared Job. This also applies when recovering a worker after its lease expires.

### Job schedules and event time

A recurring interval is an exact whole-second duration in the inclusive range 1 through 31536000 seconds. The API takes a JSON integer and the command takes a whole number of seconds. Omitting the API member requests a one-off. An explicit null, fraction, negative, zero or excess is malformed. The listing always includes `every_seconds`, null for a one-off. These rules also apply to stored intervals. If a damaged database contains an out-of-range value, refuse to list that invalid schedule as valid work, never dispatch it, and let other due work proceed. A damaged Job blocks with `application-unavailable` and releases its worker slot, including during recovery.

Chosen by the agent under ADRs 0024 and 0039, the program keeps the due and scheduled instants as `Timestamp` and takes them from Postgres. Preserve the existing wire member `scheduled` and the event's `scheduledAt` as UTC text with six fractional digits and a trailing Z. This instant identifies when the occurrence was scheduled, even when a worker runs late. The engine treats it as Application data. Execution deadlines across the process boundary remain relative durations.

### Job identity and counters

A Job id names durable work. A run id identifies one occurrence. The request id names one dispatched attempt. A lease id identifies the worker reservation. A revision fences a management change and starts at zero. They have distinct checked Rust types. Callers cannot assign a run id to a Job id or vice versa, or put a Job id into an event's run id. An attempt number denotes exactly 1, 2 or 3. The absence of a run before dispatch has no attempt number.

Preserve the opaque text of accepted Job ids and the existing UUID spelling on storage, API and protocol boundaries. The management path still matches the exact stored text for this Application and User. A malformed or unknown id is not found. Keep attempt numbers as integers and the command's output and exit codes unchanged.

Refuse invalid stored identifiers and counters at the boundary. Do not construct an event, overwrite a newer lease or spend an attempt on damaged work. Do not let it prevent another User's due work from running. A worker recovering a final attempt must be able to settle it without manufacturing attempt four.

Chosen by the agent under ADR 0036, `vibe::job_id::{JobId, RunId}` provide checked `TryFrom<String>` and `as_str()`. These two public types distinguish queue handles from the run ids exposed to Application code. The wire shape remains a string in both cases. A valid noncanonical spelling does not alias another spelling on lookup. Keep request, lease and revision types internal where possible.

As with a damaged schedule, malformed identities or counters required for a due or interrupted occurrence block the damaged row and release its lease under the current lock without incrementing the attempt. Invalid metadata must not be returned as valid work. A valid third attempt interrupted by lease expiry is exhausted. It settles as failed, with no further dispatch, payload or sign-in binding.

### Interrupting a one-off Job

When an Application is disabled after a one-off attempt has started, its Job blocks if attempts remain. Enabling the Application alone cannot dispatch it. Only a successful resume by the original User can retry it. The next attempt keeps the occurrence's run id, scheduled instant and payload, advances the attempt number and uses a new request id and current authority. This includes a blocked one-off stored by v0.1.8. Never grant a new occurrence to a one-off that has already started.

Disabling an Application before dispatch does not spend an attempt. If a third attempt is still pending it remains eligible after resume. An interruption after the third attempt has started exhausts the one-off Job. Settle it as failed with no payload, sign-in binding, lease or next due time. A previously stored exhausted blocked one-off cannot be resumed into new work. Preserve cancellation, at-least-once effects and the refusal of pause while a one-off is running.

Chosen by the agent, the usual invalid-action response (400) also applies to resume of a legacy blocked one-off that has already spent its third attempt. The owner can still cancel it. A pending one-off saved by the previous version just after resume also retains its prior occurrence, even if the old retry flag was cleared. No pending one-off with a run history is a first dispatch.

### Pausing while a retry is pending

A pause removes the visible next due time. Resume of a pending retry keeps the retry's original earliest start, whether the Job is a one-off or recurring. This holds after restart and repeated management actions. An immediate resume cannot shorten the one- or five-second backoff. When the deadline has passed the retry is due immediately. Do not wait another backoff or a new schedule interval. The original scheduledAt, run id and spent attempt count survive. The User may still cancel at any point.

Chosen by the agent for compatibility, a paused retry from v0.1.8 with no surviving deadline becomes eligible immediately upon successful resume. The scheduled instant alone cannot establish when the attempt failed. Cancelling a paused retry removes its saved deadline along with its payload and authorization.

### Temporary failure to check a Job's authority

When the scheduler cannot read the Job's original tool authorization or browser session, or cannot renew the User's Groups at the provider, it must leave that occurrence queued without dispatch. If the platform database can record this decision, release the reservation and expose `authorization-unavailable` until the next check. Keep the due instant and any prior attempt unchanged. No Application code or effects are allowed on the strength of stale Groups. Check again after the existing bounded delay. A recovered authorization must still identify the original User, with current Groups and access. A definitively expired or revoked sign-in blocks the Job.

A transient failure to persist a start is a different outcome. If no start committed, leave the occurrence eligible for a later check, release the reservation where possible and do not report the failure as an authorization outage. If the result of the write is unknown, recover from durable state. No provider message, credential or database error text enters the Job's metadata.

A reservation made obsolete by management while the final authority check is waiting is a refused start. Preserve the existing 401 status in its request record. It has no right to dispatch, spend an attempt or overwrite the newer decision. This refusal says nothing about whether the User's sign-in is still valid.

### A worker's reservation during Job management

A worker holds one of four installation-wide places until the attempt ends or its lease expires. A reservation before dispatch also counts. Pausing or cancelling changes eligibility immediately. Neither action promises to undo committed effects. A paused recurring Job may be resumed while a worker is still occupied. The next tick must wait for that worker. A one-off cannot be paused while running.

Only the current unexpired lease and the matching management revision allow a worker to start an attempt or choose what to schedule next. A worker whose revision changed may settle only its own outstanding attempt's outcome and release its own reservation. It cannot replace a management decision or reset its due time. Neither an expired worker nor its completion can renew, change or release a replacement's lease. After a restart recover expired occupancy without reviving cancelled work or scheduling a paused Job. Keep the original attempt budget.

Terminal history trimming must preserve the same occupancy bound. While a cancelled Job still holds a reservation, count it among the 100 retained terminal rows and discard the oldest eligible result in preference to dropping the reservation. Payload and authority are still removed at cancellation. Preserve the seven-day limit on visible history.

The installation uses 20-second reservations, renewed at five-second intervals while the worker still owns the work. Check expiry against the database clock after obtaining the row lock. This applies to starting, renewing and settling. A lock wait cannot give an expired worker more time.

### Job transitions and persistence

The Job's schedule, a single occurrence and a dispatched attempt are distinct. The first dispatch of a one-off is due at submission. The first occurrence of a recurring Job is due one interval after submission. A late worker uses the original due instant. A success queues at most one new recurring occurrence, an interval from settlement. No backlog is replayed. A failed attempt preserves its run id and scheduled instant for a retry due one second after the first failure and five seconds after the second. The third failure is terminal. Dispatch is permitted at the exact due instant. The database supplies the clock for every decision. Deferrals leave the original due instant unchanged and make the next check eligible five seconds later.

Pause and resume keep a pending retry's continuation as above. A paused recurring Job with no pending retry gets its next tick one interval from resume. Terminal work admits no further decisions. A cancelled or paused Job can still have a worker, whose outcome cannot undo the owner's decision. All scheduled work still requires current authorization, declaration and access before every attempt. Only that same User can supply refreshed authority.

Reject inconsistent stored work before dispatch. A malformed binding, missing live payload, or inconsistent occurrence or attempt history must neither reach an Application nor prevent unrelated due work from running. Never guess a User or an alternative credential when decoding a damaged binding. Preserve the supported v0.1.8 representations and existing queue bounds.

The direct test seam under ADR 0045 is the private pure Jobs model. Given a schedule, observed database time, generated ids and a sequence of management or worker events, observe the phase, next due instant and each dispatched attempt's number, scheduled instant and ids. Generated histories must be bounded, reproducible and show the event sequence on failure. Keep worker reservation, atomic writes and authority lookup in the real Postgres tests.

A tool credential or browser session can expire while the worker waits for a database lock. At the final start decision, check its expiry against the database clock after obtaining the necessary locks, including the lock on the Job. An expired authorization blocks dispatch with `sign-in-ended`. No attempt or Application effect may be produced. The same expiry rule applies before submission or resume persists a binding.

### Jobs and HTTP share admission

Only a held Job reservation checked against the original User can reach internal Job dispatch. An HTTP request always follows the HTTP path, even when its route, method, body or headers resemble a Job. Before starting, check current authorization, sharing, enabled state, serving Version and declaration. Only the final durable start spends an attempt. Use the same Trusted context, Limits and Request runner as for an Application request. The Scheduler supplies typed work and receives a typed outcome. It never manufactures an HTTP request or interprets a status, header or extension as a delivery decision.

Keep the existing request observations. For an attempt given to Application code, retain the request id, Application, Version and User in the request record, Usage, Operation log and Change history wherever those facts are currently recorded. The existing log method and path remain `POST` and `/`, with 204 on success, 500 for a thrown handler and the current refusal and interruption statuses. A Job that fails and succeeds on retry counts twice for Usage with the same User. A refusal before Application code receives work does not add Usage. No credential or private payload appears in these records. These compatibility fields do not authorize dispatch.

The durable start precedes the Request runner's capacity check. When there is no room for a started Job, the attempt spends its number, follows the normal retry policy and records 503. It has no Application log entry or Usage. A Job stopped by the request time limit has run code. Its request record has 500 and the time limit, and it counts for Usage.

### Preparing an Application request

Ingress can hand the Request runner only work prepared for this User, Application, serving Version and request id. Preparation is consumed once. The installation checks sign-in and origin before lookup, sharing before disabled state, and disabled state before the serving Version. Keep the method refusal ahead of the stated body bound, and that bound ahead of a static file. The local run keeps its test User and local file rules.

A refusal or static answer has no right to execute code. It starts no engine, reads no request body and spends no execution capacity. The request record still names what was known at the point of the answer. A static stream keeps its own stop signal. For a handler, keep the existing body demand, stream, disable, cancellation, Usage and log rules. A Job reaches execution only after its durable start.

### What a request owns

Each request keeps its identity and the selected Version for its lifetime, including across a change of the serving Version. Its request id, Application, User and Version identify its log entry. The Logs writer receives those facts and the collected observations without authority over any transaction, body, stream, deadline or cancellation signal. A later request gets its own resources and observations.

A disable and the ordinary end of a request keep their existing effects on unfinished operations and responses. A request ending releases only its own resources. A response body that still needs a stream keeps its reader and stop signal until it finishes or is dropped. Preserve the existing rules for Jobs, load checks, static files and local requests.

### Calls within a request

Logs and Gateway operations work independently of how the Request runner drives the engine. A call retains the original User, Application, Version, declaration and request id through completion. The Gateway borrows the facts and holds the resources it needs for the call. It has no access to the Application's printed lines or to the engine. Ending a request still cancels unfinished calls and rolls back open transactions. The host continues to report Limits, Logs and Operation log entries under the same request id, including when the request ends before a call.

The Request runner measures the request time limit from the moment it takes the request. Starting an engine process, loading a Version and submitting again all spend that time. After `NotLoaded`, only the remaining time goes to the engine, in the existing wire format. For a warm or retried request, the runner waits until that original deadline plus one second for the engine to report the end (chosen by the agent to preserve the existing delivery grace). This second gives no extra time to Application code. If the end is missing, the runner cancels once and reports the time Limit.

At a tie the runner reads a ready engine event first, then handles a stop before the watchdog. A stop cancels once and replaces the watchdog with a wait of up to 500 ms from handling the stop for the engine to finish. The request keeps its place throughout either wait and releases it on completion.

### Gateway admission and accounting

A host call has one operation kind throughout admission, body reservation, dispatch and accounting. The Gateway takes a typed command at its boundary. An unknown word retains its original spelling for the existing refusal. A call to the outbound binding keeps its own protocol and destination rules.

Keep the current priority of refusals, request and Application shares, argument and result byte bounds, waits, and independent per-operation Grants. A shared budget is the same budget even when two calls use different kinds of Resources. A body returned on an immediate refusal stays with its caller. A pending call owns the places and arguments it still uses. The result's reservation lasts through delivery to the engine. Preserve the existing reasons and attribution in the Operation log and the Application's Logs, including cancellation and the cases with no entry.

A refusal cannot lose its Operation log entry solely because 64 operations of its own Application are running. An audit of a refused database or Storage operation needs a program place only. A refusal during a request still waits for the write. A refusal with no request in flight still answers immediately. Preserve the existing behavior when the program itself is full or the Operation log fails. Only a call authorized to run may reach the Resource, and it still needs its Application's share.

### Which requests may create Jobs

Only a signed-in foreground request admitted to the Application can enqueue a one-off through Application code. Its authority belongs to that User and Application. A load, a local test User and a running Job have no enqueue authority. The API's management authority and the Application's browser session remain independent. Existing refusal priority, messages and stand-in rules still apply.

If renewal changes the original sign-in's Groups while an attempt waits for the final authorization check, no code may start with the previous Groups. Leave the occurrence eligible for a fresh check without spending an attempt. The next decision uses the new Groups, including for sharing and each operation's Grant. Submission and resume must also check the live binding before admitting work. A sign-out, an expired authorization or loss of access cannot be repaired by finding another sign-in.

Likewise, a committed change to Application access or the serving Version while a worker waits for its final lock cannot leave it free to start on the earlier decision. Recheck eligibility after the wait and before committing the attempt. A lost declaration prevents execution. The replacement Version may still run a declared Job through fresh admission.

For an otherwise valid submission or resume through the API, losing Application access during this wait gets the same `404 not-found` as missing access at the start. It cannot create work or replace the paused Job's authority. Where the renewed Groups still allow access, the same live sign-in can still submit or resume.

Disabling an Application ends the authority of its current foreground requests and interrupts dispatch. Re-enabling it before the authorization lock is released cannot restore a stopped request's right to enqueue. A worker already waiting at that lock is blocked without consuming an attempt, even if the same Version serves again. The owner can resume through a fresh admission.

A Rust caller may select the platform's existing sign-in methods. It cannot supply a new implementation that labels local test identities as verified stand-in Users. This restriction applies to the unpublished platform crate. Header names and accepted sign-in methods on the wire are unchanged.

Compare the cost of this check with the same User signing in through OIDC on both builds. Measure successful submissions through the tool credential and ordinary browser requests to an Application that declares a Job. Use future schedules so execution does not compete with the measurement. These timings carry no threshold.

### A caller goes away during an authorization write

A request that disappears during a commit can lose the database reply just as a request that times out can. A change to a Group's membership, removal of a Group and its entries, a change of Platform administrators or a change to Application access must leave the affected decisions either up to date or unavailable until the existing read-back can establish the outcome. A concurrent read cannot restore a value from before the write. Once the database settles, the program uses the committed state without a restart.

When a write is known to have been refused, the previous decision still applies. Keep the same limits, audit records, failure responses, Grant checks and independent access of unaffected Users and Applications.

The same holds for a go-back that changes which Version serves and which Declared access applies. Once its commit settles, the first new request uses the serving Version in the database. A lost creation still follows the existing rule for a missing Application.

### A connection or sign-in that loses its caller

A change of the OIDC connection has the same effects on sign-in when its client disconnects as when the answer arrives. After a lost reply, the running program must recover the connection and its Platform administrator additions from the platform database. While the outcome is unknown, starting a sign-in returns `503` until the connection is known again. A known refusal keeps the previous connection and its setup credential rules. A confirmed replacement takes effect without restart.

In particular, a callback already exchanging its code with the old provider cannot create a browser session, an awaiting tool sign-in or a binding after a replacement invalidates it. Treat a callback that can no longer establish current authority as unavailable, with no credential issued. Keep independent browser and tool sessions when the issuer and client id stay the same, with renewal under the new settings.

A browser or tool callback that binds pending addresses and then loses its caller during commit still changes every affected list if it commits. No authority is inferred from a pending entry alone. The next decision uses settled membership, Platform administrators, Grants and Application lists, with the usual temporary unavailability during read-back. Recovery is bounded and does not add database reads to ordinary requests that have no sign-in or renewal to do.

If a tool is exchanging an already confirmed sign-in while the provider changes, that exchange can finish first. Any credential it created under the old provider has ended by the time the replacement commits. If the replacement wins, the old sign-in can no longer be exchanged.

A refresh token stays with the provider that issued it. Renewal racing a replacement cannot send that token to a different issuer or client, revive an ended session or restore a revoked credential.

While a connection commit is uncertain, a first connection leaves the sign-in method unknown. In that case `GET /v1/installation` returns `503` `unavailable`. During a replacement it still answers `200` with `oidc` and the same sign-in address, since either possible result uses OIDC. A valid attempt to exchange a confirmed tool sign-in during recovery returns `503` `unavailable` without consuming the confirmation. Once settings are known, a confirmation that survived a same-provider update still works. A rejected or unconfigured installation keeps its normal responses.

### Sending an approved Application Secret

The host may use a Secret only on the outbound call it checked. The serving Version of that Application must declare the name. The exact normalized HTTPS host and port must match the binding and pass the ordinary outbound checks. Only an address checked for this call may receive it. A checked destination cannot be edited, exchanged or used for a second request. A conflict, a missing binding, a bad sealed value or a local run still fails before contacting the destination.

A successful lookup gives no caller a readable value or a reusable authentication header. The platform adds authentication privately when it sends the request over the checked connection. Redirects of a call with a Secret stop at the first response. An ordinary fetch never inherits authentication from another call. Rotation and removal apply to subsequent lookups with no redeployment. Preserve the Operation log, refusal priority, limits and the stored sealed form.

A running request keeps its Version's declaration across a deploy. A later call in that request reads the current binding, including any rotation. New requests see the new Version's declaration. Each Job attempt uses the Version selected for that attempt and the Job owner's identity, with the same Secret and outbound checks as a foreground request.

### Preparing a migration commit

Before any migration runs, validate the entire pending suffix of the Version's list. A plan belongs to that list. Recheck the recorded prefix under the migration lock before using the plan. A competing deployment cannot silently select a different migration with the same position. Each run has a single transaction owner and observes the migration deadline, including waits for locks. A learning run rolls back before a new run starts.

A run can request commit only after applying and checking each migration, checking the record read back, preserving the pending structure and disabling the migration role's password in the transaction. Errors and cancellation keep the existing bounded cleanup, refusal text, Change history and previous serving Version guarantees. The separate timeout for closing the role still applies.

The parser has an owner even when a migration exhausts its deadline. Bound outstanding parses to the same eight places as deployments. Do not start a ninth parse or let a late result apply any SQL.

### A migration commit whose answer is lost

A missing commit reply cannot establish rollback. Compare the durable record of migrations with the expected record before reapplying anything or promoting pending structure. A committed suffix cannot run again. A suffix that rolled back may be applied on the next deployment. A conflicting record still fails the existing continuation check. If the outcome cannot yet be established, keep pending evidence for recovery and preserve the serving Version. The next successful deployment or restart must agree with the database, including structure, Change history and migration order.

When the platform loses the migration transaction's reply it preserves the existing refusal and does not publish a Version on that basis. While time remains, try to resolve the result from a fresh session after the transaction has ended, still holding the turn for comparing structure. A matching record settles the pending structure. If the read cannot finish in time the durable evidence is still there on the next comparison. Failure of the settlement itself keeps the existing log and recovery behavior. No successful commit incurs an extra round trip to establish its outcome.

Settlement can promote only the pending structure for the migration record that was confirmed. If the pending record changed before settlement, leave it untouched and report `own-database-structure-not-kept` for the missing promotion.

On an ordinary deployment, a successful structure comparison and the following read of the migration record use one platform-role session to that own database. The record is read afresh after comparison. An unsuccessful comparison retains the existing fallback. Never reuse a migration role's session or the session whose commit reply was lost. Each run rechecks the record under the advisory lock.

### Ownership of an engine call

The process serving one Application owns its registered requests. Its exit ends the requests still attached to it. A late completion, cancellation or idle timer from that process cannot end requests in its replacement. A cancelled start cannot leave a permanent reservation. Retain the existing restart delay, capacity rules, timeouts, per-Application isolation and shutdown bounds.

An accepted call head reserves arguments before the program asks for them. A refusal at the head takes no body. A single owner keeps each accepted reservation through argument delivery or releases it on interruption. A reply keeps its result reservation until written or abandoned. When the engine gives up a call, the program still ends the operation with its request and accounts for it under the same request id. No abandoned call may hold up the next one indefinitely.

A large argument that has left the async worker for parsing stays charged to its reservation until parsing ends. Shutdown and process replacement cannot leave an unbounded queue of work or detached requests. An expired loan of an engine process cannot reserve it for another Application or a later request.

Both directions of the engine connection count handlers that still own work after the peer resets a stream. Each direction admits at most its configured concurrent stream limit in live handlers, including cleanup. At capacity the peer gets an immediate busy response and the connection continues carrying the calls already accepted. This limit and the use of the existing 503 response were chosen by the agent.

### A call takes the remainder of a body

After Application code reads part of a request body or a Storage file and releases its reader, a `fetch` with that stream sends exactly the unread bytes. The platform sends them without a stated length, using chunked transfer (chosen by the agent). The original length belongs to the whole body. An untouched body keeps its existing framing. The Operation log records the actual outcome. A refusal preserves the existing ownership rules for that stream, including what the code can read after the refusal.

A Storage put with such a remainder counts the bytes it actually receives, applying the existing streaming bound. The early known-length check still applies to a whole request body whose length the client stated. Keep the existing error order, no replay of streamed bodies on redirect, and the same cleanup on cancellation or failure.

### When the response outlives Application code

A response carrying an unread stream keeps that stream's reader, source and cancellation until the response ends or the connection goes away. Finishing Application code releases its execution places and ends its other operations. A delayed client must not hold unrelated bodies, a transaction, a User's enqueue authority or an engine request open. A bodiless reply drops any offered stream. Disabling the Application or losing the source after the head still cuts a partial response short. A complete final chunk followed by failure is a failure.

Transferring the reader also transfers responsibility for ending its pumps. No other operation can take that reader, cancel another response or turn a missing terminal message into a clean end. Existing body sizes, framing, idle bounds, record attribution and refusal priorities apply.

A streaming answer uses only the length of its own body. In particular, when a POST with a stated length returns the unread chunked answer from an outbound call, send that answer chunked. The POST's length is applicable only if the answer actually returns the unread request body. This applies to both returning the outbound answer and constructing a new response from its body.

### Two whole repairs of a database Resource

The rule for two replacements at once also covers a Resource that is not served. If two checked whole connections would both repair the same unreadable row, the first write succeeds. The later write on the stale observation is refused with `409` `changed-meanwhile`. It cannot change the first repair's logins, pools or audit. The winning login is still the one in use after restart.

### Resource changes behind the API

A check of a database login authorizes only the candidate connection it checked. An edit that races another change cannot overwrite a newer login with one copied from an older connection. A Resource removed and registered again under the same name does not inherit permission to finish a write to the old row. Registration and replacement keep the same probe limit, warnings, response fields and refusal order.

A Storage directory claim belongs to that change until publication or abandonment. A move or removal keeps the same recovery information through an uncertain commit. A refusal never cleans the serving directory. Closing an old pool allows the work it already owns to finish. Never print a credential or return a directory where the existing contract withholds it. The same domain checks apply independently of which client sent the command.

While a Storage registration may still commit, an absent row seen by another session does not prove it failed. Keep the directory reserved against a competing registration, including a parent or child, through that uncertainty. If the registration lands, keep its marker and staging directory and serve it after read-back and restart. Otherwise remove only what that attempt made and allow the directory to be used again. Losing the caller cannot turn a committed registration into an unmarked directory.

A Storage location change with an unknown outcome protects both the old and the intended directory from overlapping registrations until the row settles. A committed move remains in force through recovery. A rejected move does not remove the marker or staging directory of a live Resource.

### Resource discovery, Grants and pulls

Every signed-in User can discover a Resource. The answer shows the highest Access level the User holds, or null, with the existing treatment of unknown Grants. A pull needs a Grant. Its Access level and the holder named in its Operation log entry come from the same Authorization decision. The next request sees a completed revocation or removal from a Group of the platform. The API and Dashboard keep the same holder rules, including the confirmation needed to give everyone write access.

When two database pulls for a Resource are running, a third authorized pull is busy. A User without a Grant still receives the existing `403 no-grant`. Neither request sends a query to the shared database. Each has its own Operation log entry. Database work needs both a place and a started entry. Storage pulls keep their metadata and Grant answer without running database or file work on the Resource. Preserve all existing refusal priorities, limits and audit fields.

Confirmation of write access for everyone applies to one command, the exact Resource whose name the administrator confirmed and the chosen holder and Access level. It cannot be reused to write another Grant. The local run still applies only its own stand-in Grants.

### Contributor changes during an Application write

If a request to change Contributors or sharing, go back or record a Version has waited for the Application write lock, the program checks the User's standing again after the wait. A completed removal from the Contributors or from the only Group of the platform granting that standing leaves the User unable to make the change. The response is the existing 403 `not-a-contributor`. Remaining a Contributor in another way still suffices. An earlier check for the route keeps the same refusal order, including before reading the body.

Recording also checks the latest Version's migrations after the wait. A later send cannot truncate a list that was extended while it waited. The existing `migrations-diverged` refusal applies. An own database migration committed before a refusal stays committed and the next send must still match it. An accepted change may finish after a later change of standing.

### Shared Application commands

The API and the tool decide a go-back from one rule. The source Version must be positive. An explicit target must be positive and earlier than the source. By default the immediately preceding Version is requested. Version 1 has no previous Version. Keep the distinct reactions to a first Version, a missing Version, a later or equal target, a zero and a changed serving Version, including tool exit codes, JSON and messages. A go-back to a specific earlier Version keeps the same migration warning.

A change of Contributors or sharing uses the same admission, domain command and outcome on the API and Dashboard, including when someone removes themselves. Authorization is checked before details of an invalid change are revealed. Keep the existing distinct form rules, response fields, nulls, entry order, confirmation, log records and tool presentation.

The API and Dashboard make the same disable or enable change under the approval of the signed-in Platform administrator. Preserve the request's actor, deadlines, refusals and record of an actual change. A Version submission still reports a failure of the own database with the existing fields and no connection details.

### Project checks before a deployment

For the same project state, `vibe check` and the checks inside `vibe deploy` apply the same manifest, Resource, migration, type, load and static file rules in their existing order. Keep each command's own sign-in, SDK note, Git, pull, interruption and reporting rules. Deployment sends the bundle its load check built. A changed migration name, content or missing suffix gives the existing migration refusal both through the API and through the tool, also after a go-back. Preserve the tool's more specific explanation of the first difference.

### The command the tool runs

The command named by the arguments selects one operation and the output rules for its outcome. The help, option placement and order of commands stay as in v0.1.8, including the commands below `admin`, `local` and `contributors`. The engine entry stays hidden. Keep the exact usage, progress, JSON, ordering of go-back fields, stderr, stdout and exit codes, including for local failures before the first API request. The runtime still ends within its existing shutdown bound.

### Installed and local assembly

An installation checks sharing before Application execution, follows changes of Platform administrators and counts Usage. The installed Scheduler has the installation's sign-in and database. A local run uses the chosen test User. It can open its project without sharing and keeps the local Grants, Limits, outbound hosts, sign-in and storage rules. It cannot start the installation's Scheduler or use the installation as a fallback for missing authority. A local run cannot change live installation settings. The request body bound applies to both.

A failed startup releases any tasks, engine processes and file workers already started. Shutdown stops accepting work, ends the owned services in order and retains the documented time bounds, including local log and Change history handling. A local project can start again after an interrupted attempt.

Only local startup can populate the stand-ins and Group Grants from the project's local configuration. That authority applies only to the project's own platform database.

### Blocking work and cancellation

Every first-party submission to a blocking worker has an owner. Cancellation stops queued work or leaves it with a bounded owner. A timeout or a disconnected caller does not free a running worker's place early. A database pull keeps both its Resource place and its started entry while building the definition. Deriving own-database verifiers also stays bounded after cancellation. Existing deadlines, saturation responses and resolver limits still apply. Local cancellation cleans up its download and staging directory even if unpacking never started.

Certificate and key paths may be symbolic links to regular files. A non-regular target, including a FIFO with no writer, fails startup within the existing startup bound. On reload it leaves the current certificate serving; replacing it with a valid pair restores reload within the usual ten seconds. At most one look runs at a time. Neither server nor tool shutdown waits indefinitely for an operating-system call in the blocking pool. Existing process and file worker shutdown bounds still apply.

## Header reflow

At 320 CSS pixels, the website, documentation and local run's test-User
chooser fit without horizontal page scrolling at normal and double text
size (chosen by the agent: set the root font size to 200% without changing
the viewport). The brand and location stay visible. Header links and
controls remain keyboard reachable with visible focus, as do the chooser's
bookmark and User buttons. Documentation search results fit the viewport
and long code samples scroll horizontally within their own blocks. Keep
normal sizing and check both colour schemes at 320, 768 and 1280 CSS pixels.

## Public documentation search

On `/docs/` under either `/` or `/vm-manager/`, `/` focuses search. Clearing
(including whitespace), Escape and an outside click collapse the popup,
clear selection and invalidate pending results. Escape clears and blurs;
an outside click keeps the text. Refocusing alone leaves dismissed links
inactive. Arrows and Enter act only on visible results for the current
query. The combobox exposes expansion and its active option; Enter opens
that option (default: first) under the site's base path.

Search loads `docs/search-index.json` under that base on the first nonblank
query. Concurrent queries share one attempt. Only a successful HTTP response
with a valid index (an array of entries with string page, heading, local
documentation path and text) is cached. Only a successful search with zero
matches says “Nothing found”. Network, HTTP, JSON and index format failures
announce “Search unavailable” and explain how to retry in a visible status
outside the collapsed listbox. Enter while that message is visible retries
once for the current query. Editing after failure keeps the retry prompt;
there are no automatic retries. Dismissal hides the status, too. Only the
latest undismissed query can publish results or errors. Chosen by the agent:
a ten-second timeout per attempt and Enter as the retry action.
An explicit retry must reach the server even when the browser cached an
invalid index with a fresh HTTP cache lifetime.

## Administrator guide links on the website

When the website splits `deploy/README.md`, a fragment link still leads to
the same section. Keep local fragments on the current page and link across
pages to the generated destination under the configured base path, including
`/` and `/vm-manager/`. Keep the repository guide's Markdown URLs unchanged.
