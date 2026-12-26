# Windows engine channels: parent server plus prelaunch client handle

2026-12-26 · [The tool on Linux, macOS and Windows, installed as an npm package](https://github.com/Irvingouj/vm-manager/issues/40) · assessment of the engine IPC design for [ADR 0024](../adr/0024-each-applications-code-runs-in-a-process-of-its-own.md). Read against local commit `3f410d97`; the later scratch compile check is recorded below. No code, build, download or dependency change was made for the original assessment.

**Read from source:** the [parent](../../crates/vibe/src/engine_processes/spawn.rs)
and [engine](../../crates/engine/src/child.rs) currently use Unix socket pairs.
**Not verified:** the Windows design below. It needs a new dependency and
native tests before it can be adopted.

**Verified by type checking on Linux:** a scratch Rust 1.99.1 library with
`#![forbid(unsafe_code)]` and Tokio 1.54.1 (`net`, `time`) passed
`cargo check --offline --locked --target x86_64-pc-windows-msvc`.
It checked the server options below, a timed `connect`, opening an
overlapped client with `SECURITY_IDENTIFICATION`, passing two owned handles
as standard input and output, and cloning both inherited handles. These
were separate functions. The check excluded `interprocess`, the H2
handshake and the engine. It neither opened a pipe nor started a process.

## Design assessed

For each of the two engine channels, the parent creates a Tokio named pipe server with an unpredictable name, `first_pipe_instance(true)`, `max_instances(1)` and `reject_remote_clients(true)`. Before starting the child, the parent opens the client end by name with the safe standard-library Windows `OpenOptionsExt` API, passing `FILE_FLAG_OVERLAPPED` and `security_qos_flags`. The client end is converted to an `OwnedHandle` and attached to the child's standard input or output with `Stdio`. The parent awaits `NamedPipeServer::connect` under a timeout. The child inherits the client handle, duplicates it safely with `AsHandle::try_clone_to_owned`, and adopts it only inside the child through `interprocess`'s Tokio `PipeStream` for the existing H2 wire.

The intention is that another client winning the prelaunch race makes the parent's `OpenOptions::open` fail, so that start is discarded before any H2 data, child start or retry by name.

## What the sources support

- **Server exclusivity and remote rejection.** `Tokio::net::windows::named_pipe::ServerOptions::new` defaults to `first_pipe_instance: false` and `max_instances: PIPE_UNLIMITED_INSTANCES`; the design explicitly overrides both. `reject_remote_clients` sets `PIPE_REJECT_REMOTE_CLIENTS`. `CreateNamedPipeW` documents `FILE_FLAG_FIRST_PIPE_INSTANCE` as failing later flagged instances with `ERROR_ACCESS_DENIED`, and `nMaxInstances` as the maximum instance count, with all instances required to agree on count and mode. **Read from docs/source** ([Tokio `ServerOptions`](https://docs.rs/tokio/1.54.1/x86_64-pc-windows-msvc/tokio/net/windows/named_pipe/struct.ServerOptions.html), [Microsoft `CreateNamedPipeW`](https://learn.microsoft.com/en-us/windows/win32/api/namedpipeapi/nf-namedpipeapi-createnamedpipew)).
- **Prelaunch open failure.** Microsoft documents that a client `CreateFile` uses any listening pipe instance and, once connected, that instance cannot be opened by another client; when active instances exist but none is listening, `CreateFile` fails with `ERROR_PIPE_BUSY`. Thus if another client is connected before the parent's open, our prelaunch open fails rather than replacing it. The parent must still treat open failure as terminal for that start: drop the server and its `connect` future, open no child, write no H2 bytes and do not call `WaitNamedPipe` or retry the name. **Read from docs** ([Microsoft `CreateFileW`, Pipes](https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-createfilew)).
- **Safe client open.** In the installed Rust 1.99.1 standard library, `OpenOptionsExt::custom_flags` and `security_qos_flags` are safe; `security_qos_flags` ORs `SECURITY_SQOS_PRESENT` automatically. `security_qos_flags` with `SECURITY_IDENTIFICATION` (or `SECURITY_ANONYMOUS`) limits how the server may impersonate the client; it does not authenticate the server or tighten its DACL. `File -> OwnedHandle` and `OwnedHandle -> Stdio` are safe conversions; standard-library process spawning duplicates the stdio handle as inheritable under its process-creation lock and closes its temporary copy after `CreateProcessW`. **Read from source/docs** ([`OpenOptionsExt`](https://doc.rust-lang.org/std/os/windows/fs/trait.OpenOptionsExt.html), [`Stdio`](https://doc.rust-lang.org/std/process/struct.Stdio.html), [`OwnedHandle`](https://doc.rust-lang.org/std/os/windows/io/struct.OwnedHandle.html), [std process Windows source](https://doc.rust-lang.org/src/std/sys/process/windows.rs.html)).
- **IOCP ownership.** A Tokio `NamedPipeServer` is associated with the parent's IOCP when created. The child endpoint opened by `std::fs::OpenOptions` with `FILE_FLAG_OVERLAPPED` is overlapped but has no IOCP association yet; only the child's adoption through `interprocess` registers it with the child's Tokio IOCP. This is the right side of the boundary: Microsoft says an IOCP is associated with the creating process and is not shareable between processes, a handle remains associated with one IOCP until closed, and sharing an IOCP-associated handle by inheritance or `DuplicateHandle` is discouraged because duplicates generate completion notifications; a child cannot re-associate an already associated handle. **Read from docs/source** ([Microsoft `CreateIoCompletionPort`](https://learn.microsoft.com/en-us/windows/win32/api/ioapiset/nf-ioapiset-createiocompletionport), [Tokio named pipes source](https://docs.rs/tokio/1.54.1/x86_64-pc-windows-msvc/src/tokio/net/windows/named_pipe.rs.html)).
- **Child adoption and H2 transport.** `interprocess` 2.4.11 provides safe `TryFrom<OwnedHandle>` for its Tokio `PipeStream` and `DuplexPipeStream<Bytes>`, which implements async full-duplex `AsyncRead + AsyncWrite`; its conversion calls Tokio's named-pipe adoption internally, keeping unsafe out of our crate. Its handles require overlapped mode, which the prelaunch `FILE_FLAG_OVERLAPPED` open supplies. The existing bounded H2 builders/windows can remain unchanged. **Read from docs/source** ([`interprocess::os::windows::named_pipe::tokio::PipeStream`](https://docs.rs/interprocess/2.4.11/x86_64-pc-windows-msvc/interprocess/os/windows/named_pipe/tokio/struct.PipeStream.html), [Tokio adoption source](https://docs.rs/interprocess/latest/x86_64-pc-windows-msvc/src/interprocess/os/windows/named_pipe/tokio/stream/impl/handle.rs.html)). This still adds a dependency not in the lockfile (`interprocess`, with `widestring` and `recvmsg`; MSRV 1.75, 0BSD OR Apache-2.0).

## Windows handle conversion and H2 type checks (2026-12-26)

**Verified by cross-compilation on Linux at `4dbef426`:** a standalone
library with `#![forbid(unsafe_code)]` passed
`cargo check --offline --locked --target x86_64-pc-windows-msvc` with Rust
1.99.1. No repository dependency or lockfile changed. We fetched public
crates from crates.io into an isolated `CARGO_HOME`, then verified the
downloaded `interprocess-2.4.11.crate` SHA-256
`3224ab05fe77e9d2dc7bb73963d0f6fdcac2df6cbc2f40d4fae55920193a7e3b` against
the sparse-index entry (<https://index.crates.io/in/te/interprocess>) and all
34 cached `.crate` checksums against the standalone library's `Cargo.lock`.

The library used workspace versions `bytes 1.12.1`, `h2 0.4.21`, `tokio
1.54.1` and `windows-sys 0.61.2`, plus `interprocess 2.4.11` with its
`tokio` feature. The standalone lock resolved Mio 1.2.6; the workspace
uses Mio 1.2.4. The compiler checked these interfaces:

- safe `OpenOptionsExt` open with `FILE_FLAG_OVERLAPPED` and
  `SECURITY_IDENTIFICATION` → `File → OwnedHandle → Stdio::from`;
- Tokio `ServerOptions::new().first_pipe_instance(true).max_instances(1)
  .reject_remote_clients(true).create(..)`, the `NamedPipeServer::connect`
  future, and child `Stdin`/`Stdout` `AsHandle::try_clone_to_owned`;
- actual `interprocess` safe `TryFrom<OwnedHandle>` for
  `DuplexPipeStream<pipe_mode::Bytes>` (`PipeStream<Bytes, Bytes>`) with
  error type `FromHandleError`;
- `AsyncRead + AsyncWrite + Send + Unpin` and boxing behind the product's
  `Channel` trait shape (`engine_processes/spawn.rs`);
- public `flush().await`, `poll_flush`, `assume_flushed`, `evade_limbo`,
  `split`/`reunite`; source confirms `TryFrom<OwnedHandle>` starts
  `NeedsFlushVal::Once` and adopted-stream `Drop` routes a dirty stream to
  `linger_pool::linger_boxed`;
- `h2 0.4.21` `handshake::<Adopted, Bytes>` on both client and server builders
  using the exact bounded chain/constants from `crates/protocol/src/wire.rs`
  at `4dbef426` (`STREAM_WINDOW`, `CONNECTION_WINDOW`, `DATA_FRAME_BUDGET`,
  `REQUEST_STREAMS`, `PENDING_ACCEPT_RESETS`);
- the child runtime builder shape `new_current_thread().enable_io()
  .enable_time()` (the product currently enables time only).

**Verified with the workspace protocol at `6440b6b3`.** A second clean,
offline Windows target check used `crates/protocol` as a path dependency.
The [public builders](../../crates/protocol/src/wire.rs) `client_builder()`,
`requests_server_builder()` and `operations_server_builder(&config)` each
accepted `handshake::<Adopted, bytes::Bytes>(io)` with `Adopted` defined as
`DuplexPipeStream<pipe_mode::Bytes>`. The compiler checked the calls; the
handshake futures were never polled. All 71 registry packages matched the
standalone lockfile checksums. Of these, 67 matched workspace versions and
checksums, including Mio 1.2.4. The four additions were `interprocess 2.4.11`,
`doctest-file 1.1.1`, `recvmsg 1.0.0` and `widestring 1.2.1`.

**Read from source — ownership on error remains unresolved.** The
[conversion](https://docs.rs/interprocess/2.4.11/x86_64-pc-windows-msvc/src/interprocess/os/windows/named_pipe/tokio/stream/impl/handle.rs.html)
returns an `OwnedHandle` in the error even if Tokio registration fails.
[Tokio's constructor](https://docs.rs/tokio/1.54.1/x86_64-pc-windows-msvc/src/tokio/net/windows/named_pipe.rs.html)
transfers ownership to Mio before registering the pipe. The error type
alone cannot establish that the returned handle is still valid. Confirm
single ownership on this failure path before adopting the dependency.

**Not verified.** The checks did not link or execute a Windows
binary, open a pipe, perform H2 or child-spawn integration, or test native
EOF/linger cleanup, IOCP registration, DACLs or standard-user behavior.
`interprocess` contains internal `unsafe` (including Tokio's raw-handle
adoption); the scratch libraries forbid `unsafe` in their own code.
All native Windows and process-integration limitations listed below remain.

## Residual limitations and blockers

1. **Server DACL is not least privilege (read from docs).** Tokio's safe `ServerOptions::create` passes `NULL` security attributes to `CreateNamedPipeW`; its raw security-attributes constructor is unsafe. Microsoft documents that a `NULL` descriptor gives a named pipe full control to LocalSystem, Administrators and the creator owner, and **read access to Everyone and anonymous**. Thus a local process that learns the unpredictable name may be able to connect first and cause a failed start (a denial of service), even though it cannot replace our first instance or read anything if no data is written before the prelaunch open succeeds. `reject_remote_clients(true)` blocks remote connections, but does not tighten the local DACL; safe Tokio has no way to supply an SDDL/DACL. Native testing must confirm actual access and that failed starts disclose nothing.
2. **Race around a client that connects and disconnects before our open (not verified).** The documented `ERROR_PIPE_BUSY` case covers an already-connected other client. What Windows returns after another client connects, writes, and disconnects before the server calls `ConnectNamedPipe`, and whether a later successful open could see stale bytes or a dead instance, is not established by the primary pages read here. The parent must not start H2, write data, or launch the child before our own open **and** `connect` both succeed, and must discard the server on open failure regardless of whether `connect` already completed. This needs a native Windows test.
3. **Handle lifetime and extra child reference (read from source; not verified on Windows).** The parent's server handle is not inheritable (`NULL` security attributes). `Stdio::from(OwnedHandle)` consumes the parent's child-end handle, but the parent must drop the `Command`/`Stdio` holder right after spawn so no parent copy keeps the client end open and masks EOF. In the child, the inherited standard handle itself remains open for process lifetime; `AsHandle::try_clone_to_owned` creates a second handle to the same pipe endpoint for adoption. Dropping the adopted `PipeStream` alone therefore does not close the child endpoint until the process exits or the standard handle is closed. That is compatible with the engine's process-ends-on-channel-end model, but EOF and cancellation/cleanup timing need native verification; a failed spawn or timeout before spawn must drop all owned handles.
4. **Interprocess drop/flush behavior (read from source; not verified).** An adopted `interprocess` Tokio stream starts in its `NeedsFlushVal::Once` state. Its `Drop` hands a dirty stream to a `linger_pool` thread pool that flushes before closing, rather than closing synchronously. This can delay EOF/channel closure and outlive the task/runtime that dropped it unless the channel wrapper arranges `assume_flushed`/`evade_limbo` or the engine exits promptly; startup cleanup/cancellation and parent EOF observation need native tests.
5. **Runtime and dependency details.** The engine runtime currently enables time only; Tokio named pipes and `interprocess` Tokio types require a Tokio runtime context with I/O enabled, and `interprocess` documents that its Tokio types panic outside a runtime context. The child adoption must stay inside the child runtime. The parent's synchronous `OpenOptions::open` must not run on an async worker if it can block, and `NamedPipeServer::connect` is cancel-safe; on timeout or cancellation drop both the server and any opened child handle before spawning, with no retry by name.
6. **Concurrent startup.** Each start uses a fresh unpredictable name, so starts share nothing by name; a name collision fails server creation closed. Standard-library process spawning serializes inheritable stdio duplication and `CreateProcessW` under a process-wide lock, and the parent server handle is not inheritable, so handles do not leak across concurrent std/tokio spawns. Raw `CreateProcessW` callers outside std/Tokio could still inherit a transient inheritable stdio handle; native concurrent-start tests are needed.
7. **Out of scope here.** This assesses the channel transport only. Windows process-group/termination handling, engine runtime signal setup, and native Windows tests of the H2 wire remain separate gaps.

## Primary links

- [Microsoft: `CreateNamedPipeW`](https://learn.microsoft.com/en-us/windows/win32/api/namedpipeapi/nf-namedpipeapi-createnamedpipew)
- [Microsoft: `CreateFileW`](https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-createfilew)
- [Microsoft: Named Pipe Security and Access Rights](https://learn.microsoft.com/en-us/windows/win32/ipc/named-pipe-security-and-access-rights)
- [Microsoft: `CreateIoCompletionPort`](https://learn.microsoft.com/en-us/windows/win32/api/ioapiset/nf-ioapiset-createiocompletionport)
- [Tokio `ServerOptions`](https://docs.rs/tokio/1.54.1/x86_64-pc-windows-msvc/tokio/net/windows/named_pipe/struct.ServerOptions.html), [`NamedPipeServer`](https://docs.rs/tokio/1.54.1/x86_64-pc-windows-msvc/tokio/net/windows/named_pipe/struct.NamedPipeServer.html), [named pipe source](https://docs.rs/tokio/1.54.1/x86_64-pc-windows-msvc/src/tokio/net/windows/named_pipe.rs.html)
- [Rust std `OpenOptionsExt`](https://doc.rust-lang.org/std/os/windows/fs/trait.OpenOptionsExt.html), [`AsHandle`](https://doc.rust-lang.org/std/os/windows/io/trait.AsHandle.html), [`BorrowedHandle::try_clone_to_owned`](https://doc.rust-lang.org/std/os/windows/io/struct.BorrowedHandle.html#method.try_clone_to_owned)
- [interprocess 2.4.11 Tokio `PipeStream`](https://docs.rs/interprocess/2.4.11/x86_64-pc-windows-msvc/interprocess/os/windows/named_pipe/tokio/struct.PipeStream.html), [`TryFrom<OwnedHandle>` source](https://docs.rs/interprocess/2.4.11/x86_64-pc-windows-msvc/src/interprocess/os/windows/named_pipe/tokio/stream/impl/handle.rs.html), [upstream stream drop](https://github.com/kotauskas/interprocess/blob/main/src/os/windows/named_pipe/tokio/stream.rs)
