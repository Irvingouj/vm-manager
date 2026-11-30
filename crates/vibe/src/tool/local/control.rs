//! How the tool's own local commands find a running `vibe dev` and are
//! answered by it (blackbox/CONTRACT.md, "The tool's own commands while it
//! runs").
//!
//! **The file.** `vibe dev` writes `.vibe/local/dev.json` (mode `0600`, made
//! whole under another name then renamed, so that it is never read half
//! written): its port, the Application's name, and a secret of its own run
//! ([`ControlSecret`]: 32 bytes of the system's randomness, 64 lower-case
//! hex digits). It removes the file when it ends.
//!
//! **Believed only while `vibe dev` lives.** `vibe dev` holds the project's lock
//! (`.vibe/local/lock`) as long as it runs, and the kernel lets go of it when
//! the process ends, however it ends. A command believes the file only if
//! the lock is held at that moment ([`running`]); otherwise the file is a
//! killed `vibe dev`'s, the command runs alone, and the first command that
//! takes the lock removes the file ([`remove_left`]).
//!
//! **Found while waiting.** A command that waits for the project's lock
//! reads the file at each try that finds the lock held
//! ([`found_while_waiting`]), without looking at the lock again: a `vibe dev`
//! that was starting writes it once it listens, and the command is then
//! handed to it. So the only look at the lock is the one a command makes
//! before it waits (a shared lock for a moment, never while it holds the
//! lock itself).
//!
//! **The exchange.** The command connects to `127.0.0.1:<port>` only,
//! names the Application in `Host`, and sends `POST /_vm/control/<what>`
//! with the secret in the header [`SECRET_HEADER`] (never in the address)
//! and what it asks as JSON ([`Sent`]). `vibe dev` answers `200` with `{
//! "code", "json", "text" }`: what the command prints and its exit code.
//! Any other answer is not the command's: `404` and `421` (not that
//! process's secret, or the Application renamed since the file was read)
//! leave the command to go on alone, which finds the file again while it
//! waits for the lock; the rest (`503`: stopping, or busy) end it,
//! `failed`.
//! What it sends is at most [`MAX_SENT_BYTES`], what it reads at most
//! [`MAX_ANSWER_BYTES`]; the caller bounds the time.

use std::fs::{self, OpenOptions};
use std::os::unix::fs::OpenOptionsExt;
use std::time::Duration;

use bytes::Bytes;
use http_body_util::Full;
use hyper::header::{CONTENT_TYPE, HOST, HeaderValue};
use hyper::{Method, Request, StatusCode};
use rustix::fs::{FlockOperation, flock};
use serde::{Deserialize, Serialize};
use tokio::net::TcpStream;

use super::super::project_tools::Who;
use super::super::{Done, Ending, Exit};
use super::NoRandomness;
use super::postgres::Local;
use super::{Reading, Wanted};
use crate::hidden::HiddenText;
use crate::open::Open;
use crate::origin::{Address, Host, Scheme};
use crate::registry::ApplicationName;
use crate::structure::TableName;

/// The file, in `.vibe/local/`.
const FILE: &str = "dev.json";

/// The header the secret is sent in.
pub(super) const SECRET_HEADER: &str = "x-vm-control";

/// The most a command sends: everything of `vibe request` given on its
/// command line (the path, the headers, a body given with `--data`) and a
/// body read from a file, the headers' values and the body in hex (twice
/// their bytes), with the JSON around them. A command line holds at most 6
/// MiB: Linux gives a program's arguments and environment together at most
/// a quarter of the stack's limit and never more than three quarters of
/// `_STK_LIM` (8 MiB), whatever the limit (`bprm_stack_limits` in
/// `fs/exec.c`). So: 6 MiB of the command line in hex (12 MiB), a body of
/// [`super::MAX_BODY_BYTES`] in hex (2 MiB), and 1 MiB for the rest.
pub(super) const MAX_SENT_BYTES: usize = (6 * 2 + 2 + 1) * 1024 * 1024;

/// The most of an answer read: what `vibe request` prints of a response
/// (of whose body 1 MiB is printed, its headers bounded by the
/// installation's limits on a response), twice (its JSON and its words),
/// escaped as JSON strings, and the rest.
const MAX_ANSWER_BYTES: usize = 32 * 1024 * 1024;

/// The most of the file read.
const MAX_FILE_BYTES: u64 = 64 * 1024;

/// The longest a connection to `vibe dev` may take.
const CONNECT_WAIT: Duration = Duration::from_secs(5);

/// The secret of one `vibe dev`. It does not print: no `Debug`, no
/// `Display`; it leaves only through [`ControlSecret::matches`] and the
/// file.
pub(super) struct ControlSecret(HiddenText);

impl ControlSecret {
    /// 32 bytes of the system's randomness, as 64 lower-case hex digits.
    pub(super) fn generate() -> Result<Self, NoRandomness> {
        crate::random::hex::<32>()
            .map(|text| Self(HiddenText::new(text)))
            .map_err(|_| NoRandomness::System)
    }

    /// Whether `given` is the secret, in a time that does not depend on
    /// where they differ.
    pub(super) fn matches(&self, given: &[u8]) -> bool {
        crate::hidden::same(self.0.as_str().as_bytes(), given)
    }
}

/// A `vibe dev` found running: where it listens and its secret.
pub(super) struct Found {
    port: u16,
    application: ApplicationName,
    secret: ControlSecret,
}

/// `http://<application>.localhost:<port><path>`: an address of the local
/// run's own, `path` empty for its origin. Written by `origin::Address`, the
/// one writer of an address.
pub(super) fn local_address(application: &ApplicationName, port: u16, path: &str) -> String {
    Address {
        scheme: Scheme::Http,
        host: Host::Under {
            label: application.as_str(),
            domain: "localhost",
        },
        port: Some(port),
        path,
    }
    .text()
}

impl Found {
    /// Its address: `http://<application>.localhost:<port>/`.
    pub(super) fn address(&self) -> String {
        local_address(&self.application, self.port, "/")
    }

    /// Whether `other` is the same file of the same `vibe dev`: a rename
    /// writes it again with another name.
    pub(super) fn same(&self, other: &Self) -> bool {
        self.port == other.port
            && self.application == other.application
            && self.secret.0.same(&other.secret.0)
    }
}

/// Why the file that finds `vibe dev` was not written.
#[derive(Debug, thiserror::Error)]
pub(super) enum WriteFailed {
    #[error("{0}")]
    NoRandomness(NoRandomness),
    #[error("the file that finds vibe dev cannot be written ({0})")]
    Io(std::io::Error),
    /// The thread that writes it was lost.
    #[error("the file that finds vibe dev could not be written")]
    Lost,
}

/// What is sent to `vibe dev` could not be written as JSON.
#[derive(Debug, thiserror::Error)]
enum SendFailed {
    #[error("the request to vibe dev could not be written as JSON ({0})")]
    NotWritten(#[from] serde_json::Error),
}

/// A `vibe dev` that did not answer: it could not be reached, or its answer
/// could not be read.
#[derive(Debug, thiserror::Error)]
#[error("the running vibe dev could not be reached, or its answer could not be read")]
struct Unreached;

/// Writes the file of the `vibe dev` that holds the project's lock.
pub(super) fn write(
    local: &Local,
    port: u16,
    application: &ApplicationName,
    secret: &ControlSecret,
) -> Result<(), WriteFailed> {
    let partial = local.dir.join(format!(
        "{FILE}.{}",
        crate::random::hex::<8>().map_err(|_| WriteFailed::NoRandomness(NoRandomness::System))?
    ));
    let text = serde_json::to_string(&ControlFile {
        // An `Arc`'s count raised, no copy.
        application: ApplicationName::clone(application),
        port,
        // A copy made on purpose, once, to be written to the file.
        secret: secret.0.clone(),
    })
    .map_err(|e| WriteFailed::Io(std::io::Error::other(e)))?;
    crate::disk::write_atomic(
        &local.dir.join(FILE),
        text.as_bytes(),
        &crate::disk::Atomic {
            temporary: &partial,
            mode: Some(crate::disk::PRIVATE_FILE),
        },
    )
    .map_err(WriteFailed::Io)
}

/// Removes the file: `vibe dev` ends, or a command that took the project's
/// lock found one a killed `vibe dev` left.
pub(super) fn remove_left(local: &Local) {
    fs::remove_file(local.dir.join(FILE)).ok();
}

/// The `vibe dev` running in the project of `local`, if one does: its file,
/// believed only while the project's lock is held.
pub(super) fn running(local: &Local) -> Option<Found> {
    let found = read(local)?;
    let lock = OpenOptions::new()
        .read(true)
        // A link at the lock is not followed.
        .custom_flags(super::nofollow()?)
        .open(local.dir.join("lock"))
        .ok()?;
    match flock(&lock, FlockOperation::NonBlockingLockShared) {
        // Nobody holds it: the file is a killed `vibe dev`'s.
        Ok(()) => None,
        Err(rustix::io::Errno::WOULDBLOCK) => Some(found),
        Err(_) => None,
    }
}

/// The address of a running `vibe dev`, as its file gives it.
pub(super) fn address_of(local: &Local) -> Option<String> {
    running(local).map(|found| found.address())
}

/// The `vibe dev` of the file, for a command that waits for the project's
/// lock and has just found it held: no look at the lock (what holds it
/// removed any file a killed `vibe dev` left when it took it, and a `vibe dev`
/// writes its own only once it listens). Not one `tried` already, which
/// did not answer.
pub(super) fn found_while_waiting(local: &Local, tried: Option<&Found>) -> Option<Found> {
    let found = read(local)?;
    match tried {
        Some(tried) if tried.same(&found) => None,
        _ => Some(found),
    }
}

fn read(local: &Local) -> Option<Found> {
    // A link at the control file is not followed, even if it replaced the
    // file after the command's check; a pipe or a device is not waited on;
    // only a regular file is read, at most its first `MAX_FILE_BYTES`.
    let bytes = super::read_plain_file(&local.dir.join(FILE), MAX_FILE_BYTES).ok()??;
    let file: ControlFile = crate::open::read(&bytes).ok()?;
    let secret = file.secret;
    if secret.as_str().len() != 64 || !secret.as_str().bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some(Found {
        port: file.port,
        application: file.application,
        secret: ControlSecret(secret),
    })
}

/// `.vibe/local/dev.json`: where `vibe dev` listens and its secret. A file
/// the tool writes and the tool reads, so it is read strictly (no member
/// the tool does not write); every file v0.1.4 wrote reads
/// (`old_bytes_of_v0_1_4_read`).
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ControlFile {
    /// The local run's Application, which the tool takes from the project
    /// with `ApplicationName::shaped`: read with the same rule.
    #[serde(deserialize_with = "crate::application_name::shaped_member")]
    application: ApplicationName,
    port: u16,
    #[serde(serialize_with = "crate::hidden::store")]
    secret: HiddenText,
}

/// A header `vibe request` sends: its name and its value in hex. On the wire
/// it is the list `[name, value]`. No `Debug`: a value may be an `Authorization`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "[String; 2]", into = "[String; 2]")]
pub(super) struct SentHeader {
    pub name: String,
    pub value_hex: String,
}

impl From<[String; 2]> for SentHeader {
    fn from([name, value_hex]: [String; 2]) -> Self {
        Self { name, value_hex }
    }
}

impl From<SentHeader> for [String; 2] {
    fn from(header: SentHeader) -> Self {
        [header.name, header.value_hex]
    }
}

/// What `vibe request` sends `vibe dev`: the request, its headers' values
/// and its body in hex (they are bytes).
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RequestBody {
    #[serde(rename = "as")]
    pub as_user: String,
    pub body: String,
    /// Each header's name and its value in hex.
    pub headers: Vec<SentHeader>,
    pub method: String,
    pub path: String,
}

/// What `vibe local operation-log` and `change-history` send `vibe dev`.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ReadingBody {
    pub limit: u16,
    pub read: WhatToRead,
    /// The `schema` and `name` of the table whose changes are read; null for
    /// the Operation log and for every table (absent as null).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub table: Option<TableName>,
}

/// What a [`ReadingBody`] reads.
#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(super) enum WhatToRead {
    OperationLog,
    ChangeHistory,
}

/// What `vibe dev` answers a command: its exit code, and what it prints.
#[derive(Serialize, Deserialize)]
pub(super) struct ControlAnswer {
    pub code: u8,
    pub json: Open,
    pub text: String,
}

/// What a command asks `vibe dev`.
pub(super) enum Sent {
    Request(RequestBody),
    Reading(ReadingBody),
    Reset,
}

words! {
    /// The commands `vibe dev` takes: the last segment of the path under
    /// [`CONTROL_PATH`].
    Command {
        Request => "request",
        Read => "read",
        Reset => "reset",
    }
}

/// The path a command is sent to, before its [`Command`] word.
pub(super) const CONTROL_PATH: &str = super::path::LocalPath::Control.word();

impl Sent {
    fn path(&self) -> String {
        let command = match self {
            Self::Request(_) => Command::Request,
            Self::Reading(_) => Command::Read,
            Self::Reset => Command::Reset,
        };
        format!("{CONTROL_PATH}{}", command.word())
    }

    fn body(&self) -> Result<String, SendFailed> {
        Ok(match self {
            Self::Request(body) => serde_json::to_string(body)?,
            Self::Reading(body) => serde_json::to_string(body)?,
            Self::Reset => "{}".to_owned(),
        })
    }
}

/// What `vibe request` sends: the request, its headers' values and its body
/// in hex (they are bytes).
pub(super) fn request_body(wanted: &Wanted<'_>) -> RequestBody {
    RequestBody {
        as_user: wanted.user.as_str().to_owned(),
        body: crate::hex::encode(&wanted.body),
        headers: wanted
            .headers
            .iter()
            .map(|(name, value)| SentHeader {
                name: name.as_str().to_owned(),
                value_hex: crate::hex::encode(value.as_bytes()),
            })
            .collect(),
        method: wanted.method.as_str().to_owned(),
        path: wanted.path.to_owned(),
    }
}

/// What `vibe local operation-log` and `change-history` send.
pub(super) fn reading_body(reading: &Reading) -> ReadingBody {
    match reading {
        Reading::OperationLog { limit } => ReadingBody {
            limit: *limit,
            read: WhatToRead::OperationLog,
            table: None,
        },
        Reading::ChangeHistory { limit, table } => ReadingBody {
            limit: *limit,
            read: WhatToRead::ChangeHistory,
            // Copied: once a command.
            table: table.clone(),
        },
    }
}

/// Hands the command to the `vibe dev` `found`, and answers what it printed:
/// `None` when it did not answer it (the caller runs the command alone,
/// which hands it over again should it find a `vibe dev` while it waits for
/// the project's lock): it could not be reached; `404`, the secret of the
/// file is not that process's; `421`, the Application's name in the file
/// is no longer its own (renamed since the file was read).
pub(super) async fn forward(found: &Found, sent: &Sent, who: &Who) -> Option<Result<Done, Ending>> {
    match exchange(found, sent).await {
        Ok((StatusCode::OK, body)) => Some(answered(&body, who)),
        Ok((StatusCode::NOT_FOUND | StatusCode::MISDIRECTED_REQUEST, _)) | Err(Unreached) => None,
        Ok((status, _)) => Some(Err(not_now(status, who))),
    }
}

/// An answer of `vibe dev` that is not the command's: it is stopping, or busy
/// for longer than the command may wait.
fn not_now(status: StatusCode, who: &Who) -> Ending {
    let command = who.command;
    Ending::new(
        Exit::Failed,
        "failed",
        format!(
            "vibe dev runs in this project and could not do {command} now (it answered {status}: it is stopping, or busy for longer than {command} may wait). Run {command} again"
        ),
    )
}

/// What `vibe dev` sent back, as the command's result.
fn answered(body: &[u8], who: &Who) -> Result<Done, Ending> {
    let answer: ControlAnswer = crate::open::read(body).map_err(|_| {
        Ending::new(
            Exit::Failed,
            "failed",
            format!(
                "vibe dev runs in this project and answered {} with what is not the command's output. Run {} again",
                who.command, who.command
            ),
        )
    })?;
    let code = answer.code;
    let done = Done {
        json: answer.json,
        text: answer.text,
    };
    if code == 0 {
        Ok(done)
    } else {
        Err(Ending::from_printed(code, done))
    }
}

/// One `POST` to the `vibe dev` `found`; its status and body. `Err` when it
/// could not be reached or its answer could not be read.
async fn exchange(found: &Found, sent: &Sent) -> Result<(StatusCode, Bytes), Unreached> {
    let stream = tokio::time::timeout(
        CONNECT_WAIT,
        TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, found.port)),
    )
    .await
    .map_err(|_| Unreached)?
    .map_err(|_| Unreached)?;
    let mut secret = HeaderValue::from_str(found.secret.0.as_str()).map_err(|_| Unreached)?;
    // Never shown, should the request ever be printed.
    secret.set_sensitive(true);
    let request = Request::builder()
        .method(Method::POST)
        .uri(sent.path().as_str())
        .header(
            HOST,
            format!("{}.localhost:{}", found.application.as_str(), found.port),
        )
        .header(SECRET_HEADER, secret)
        .header(CONTENT_TYPE, "application/json")
        .body(Full::new(Bytes::from(sent.body().map_err(|_| Unreached)?)))
        .map_err(|_| Unreached)?;
    // The connection is driven beside the exchange and dropped with it: no
    // task of its own.
    let answered = crate::client::exchange_whole(stream, request, MAX_ANSWER_BYTES)
        .await
        .map_err(|_| Unreached)?;
    let status = StatusCode::from_u16(answered.status).map_err(|_| Unreached)?;
    Ok((status, answered.body))
}

#[cfg(test)]
mod tests {
    use super::{Unreached, WriteFailed};
    use crate::tool::local::NoRandomness;

    /// The sentences are those of the HEAD writers (they returned a `String` as the error).
    #[test]
    fn the_file_that_finds_vibe_dev_says_what_it_said() {
        assert_eq!(
            WriteFailed::NoRandomness(NoRandomness::System).to_string(),
            "the system gave no randomness"
        );
        assert_eq!(
            WriteFailed::Io(std::io::Error::other("no")).to_string(),
            "the file that finds vibe dev cannot be written (no)"
        );
        assert_eq!(
            WriteFailed::Lost.to_string(),
            "the file that finds vibe dev could not be written"
        );
        assert_eq!(
            Unreached.to_string(),
            "the running vibe dev could not be reached, or its answer could not be read"
        );
    }
}

#[cfg(test)]
mod old_bytes {
    use super::ControlFile;

    /// The exact bytes v0.1.4's writer made (`json!(..).to_string()`).
    #[test]
    fn old_bytes_of_v0_1_4_read() {
        let secret = "ab".repeat(32);
        let text = format!(r#"{{"application":"shop","port":8080,"secret":"{secret}"}}"#);
        let file: ControlFile = crate::open::read(text.as_bytes()).expect("read");
        assert_eq!((file.application.as_str(), file.port), ("shop", 8080));
        assert_eq!(file.secret.as_str(), secret);
        assert!(crate::open::read::<ControlFile>(br#"["shop",8080,"s"]"#).is_err());
    }
}
