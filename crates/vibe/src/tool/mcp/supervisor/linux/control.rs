//! The Linux supervisor's private control input: strict side-effect-free
//! validation, a close-on-exec nonblocking duplicate, direct Tokio Unix stream
//! reads, and the bounded terminal-record send.

use std::io;
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream as StdUnixStream;
use std::time::Duration;

use rustix::io::fcntl_dupfd_cloexec;
use rustix::net::sockopt::{socket_domain, socket_type};
use rustix::net::{AddressFamily, SocketType, getpeername};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};

use super::super::record::{STOP_BYTE, TerminalRecord};

/// Child-side standalone backstop for sending the one fixed 11-byte terminal
/// record after cleanup. The normal private control socket is empty when the
/// record is sent, so the bounded `write_all` normally completes immediately.
/// The parent MCP's stop deadline (`stop_limit`, including `REPORT_MARGIN`)
/// remains authoritative and may force-stop the supervisor without extending
/// its wait; a send timeout or error never confirms success.
const SEND_RECORD_WAIT: Duration = Duration::from_secs(5);

/// What the one control read returned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ControlRead {
    Stop,
    Closed,
    Error,
}

fn invalid_control() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        "control input is not a connected Unix stream socket",
    )
}

/// Validates stdin as a connected Unix stream socket without reading, writing,
/// or changing its flags, then duplicates it atomically with close-on-exec.
/// Only after that validation succeeds is `set_nonblocking(true)` called on
/// the validated duplicate; `O_NONBLOCK` is shared through the duplicated open
/// file description with fd 0, and invalid inputs never reach dup or a flag
/// change. Pipes, regular files, terminals, and unconnected/listening/non-Unix/
/// non-stream sockets fail here before the supervisor has any side effect.
pub(super) fn validated_control_stdin() -> io::Result<StdUnixStream> {
    let stdin = std::io::stdin();
    let fd = stdin.as_fd();
    if socket_type(fd).map_err(io::Error::from)? != SocketType::STREAM
        || socket_domain(fd).map_err(io::Error::from)? != AddressFamily::UNIX
        || getpeername(fd).map_err(io::Error::from)?.is_none()
    {
        return Err(invalid_control());
    }
    let duplicate = fcntl_dupfd_cloexec(fd, 0).map_err(io::Error::from)?;
    let stream = StdUnixStream::from(duplicate);
    stream.set_nonblocking(true)?;
    Ok(stream)
}

/// Reads the one stop byte/EOF/error from the control read half. Reads are
/// cancellation-safe: a dropped read consumes no bytes; `Interrupted` retries.
pub(super) async fn read_control(reader: &mut OwnedReadHalf) -> ControlRead {
    let mut bytes = [0u8; 8];
    loop {
        match reader.read(&mut bytes).await {
            Ok(0) => return ControlRead::Closed,
            Ok(1) if bytes.first() == Some(&STOP_BYTE) => return ControlRead::Stop,
            Ok(_) => return ControlRead::Error,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => return ControlRead::Error,
        }
    }
}

/// Sends the fixed terminal record within `SEND_RECORD_WAIT`. The private
/// control socket is normally empty, so `write_all` completes immediately;
/// the parent's stop deadline remains authoritative and may force-stop this
/// process without extending its wait. Any timeout or write error returns
/// false, so the supervisor exits nonzero and MCP sees a missing/incomplete
/// record rather than a confirmed cleanup.
pub(super) async fn send_terminal(writer: &mut OwnedWriteHalf, record: TerminalRecord) -> bool {
    let bytes = record.encode();
    matches!(
        tokio::time::timeout(SEND_RECORD_WAIT, writer.write_all(&bytes)).await,
        Ok(Ok(()))
    )
}
