//! Postgres downloaded once into the user's own folder (blackbox/CONTRACT.md,
//! "The local loop: What a run does", step 1): zonky's build for this
//! machine, from Maven Central (`https://repo1.maven.org/maven2`) or the
//! mirror `VIBE_LOCAL_POSTGRES_MIRROR` names, checked against the SHA-256 this
//! program carries before anything of it is unpacked, and unpacked beside its
//! final place and renamed.
//!
//! **Fetching.** HTTP/1.1 through hyper's client connection, over TLS
//! (rustls, with ring; the authorities of crate::trust: Mozilla's roots
//! compiled in and those of `VIBE_CA_FILE`) for `https`; plain
//! for an `http` mirror. Bounds: [`CONNECT_TIMEOUT`] to resolve and connect,
//! [`READ_TIMEOUT`] for the answer's head and for each piece of the body,
//! [`DOWNLOAD_TIMEOUT`] for all of it; at most [`MAX_REDIRECTS`] redirects,
//! each to the scheme the base address has or to `https`; the body is
//! counted as it comes and the download stops at [`MAX_ARCHIVE_BYTES`],
//! whatever `Content-Length` says. It is written to a file of the folder as
//! it comes (hashed on the way), so memory holds one piece at a time.
//!
//! **Unpacking.** On a blocking thread: the jar (a zip) holds one `.txz`,
//! read through xz into tar, entry by entry. Every entry's path must stay
//! inside the folder it is unpacked into (no `..`, no absolute path), a link
//! must point inside it too, and only files, folders and links are taken:
//! anything else refuses the whole archive. At most [`MAX_ENTRIES`] entries
//! and [`MAX_UNPACKED_BYTES`] in all. A command that ends meanwhile sets a
//! flag the thread looks at between pieces.
//!
//! What is left half done (the downloaded file, the half-unpacked folder) is
//! removed whatever way the download ends ([`Leftover`]); the half-unpacked
//! folder is removed by whichever of the command and the unpacking thread
//! is last to let go of it, so never while the thread still writes in it.
//! What a command killed outright left (it removed nothing) is removed by
//! the next download once it is [`STALE_AFTER`] old ([`remove_stale`]): a
//! download of its own ends within [`DOWNLOAD_TIMEOUT`] and its unpacking
//! within [`UNPACK_TIMEOUT`], so anything older is no command's at work.

use crate::origin::Scheme;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt, Empty};
use hyper::header::{CONTENT_LENGTH, HOST, LOCATION, USER_AGENT};
use hyper::{Request, StatusCode, Uri};
use parking_lot::Mutex;
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;

/// The version downloaded.
pub(super) const VERSION: &str = "18.6.0";

/// Where it is downloaded from without `VIBE_LOCAL_POSTGRES_MIRROR`.
pub(super) const MAVEN_CENTRAL: &str = "https://repo1.maven.org/maven2";

/// zonky's builds of [`VERSION`] this program has a checksum for: Rust's
/// `(OS, ARCH)`, zonky's name of the platform, and the SHA-256 of the jar,
/// as Maven Central publishes it beside the jar (`<jar>.sha256`).
const ARCHIVES: [Build; 4] = [
    Build {
        os: "linux",
        arch: "x86_64",
        platform: "linux-amd64",
        sha256: "008ee189eaa7ca2b58bd01dd950291e638b998392cf982297acd4779ec898ac1",
    },
    Build {
        os: "linux",
        arch: "aarch64",
        platform: "linux-arm64v8",
        sha256: "5f54e016723afa6213925a8acb939bac52944b1d348f65c7a20f0cd2928c31be",
    },
    Build {
        os: "macos",
        arch: "x86_64",
        platform: "darwin-amd64",
        sha256: "690941008aac9ee360820fde9bb7870a4f3dcac5e9e2f9e45e42333a436ad0f9",
    },
    Build {
        os: "macos",
        arch: "aarch64",
        platform: "darwin-arm64v8",
        sha256: "8f6ed6f38195b50a40712ada8b2a12060b6193c1a6977a6eb5cff053bb5a1b89",
    },
];

/// One of zonky's builds this program knows: the machine it is for, zonky's
/// name of the platform and the jar's checksum.
struct Build {
    os: &'static str,
    arch: &'static str,
    platform: &'static str,
    sha256: &'static str,
}

/// The largest archive taken; the download stops there.
const MAX_ARCHIVE_BYTES: u64 = 256 * 1024 * 1024;

/// The most a download may take, all of it.
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// The longest resolving the name and connecting (TLS included) may take.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// The longest the answer's head, or any one piece of its body, may take.
const READ_TIMEOUT: Duration = Duration::from_secs(30);

/// The longest unpacking may take; the thread looks at it between pieces.
const UNPACK_TIMEOUT: Duration = Duration::from_secs(4 * 60);

/// The age past which what a download left is no command's at work: above
/// [`DOWNLOAD_TIMEOUT`] and [`UNPACK_TIMEOUT`] together.
const STALE_AFTER: Duration = Duration::from_secs(15 * 60);

/// Redirects followed.
const MAX_REDIRECTS: usize = 5;

/// What may be unpacked, in all (zonky's largest build is about 200 MiB
/// unpacked).
const MAX_UNPACKED_BYTES: u64 = 1024 * 1024 * 1024;

/// Entries an archive may have (zonky's have about a thousand).
const MAX_ENTRIES: usize = 20_000;

/// zonky's build for this machine: its platform's name and checksum.
pub(super) struct Archive {
    pub platform: &'static str,
    sha256: &'static str,
}

impl Archive {
    /// The build for this machine, if this program knows one.
    pub(super) fn for_this_machine() -> Option<Self> {
        ARCHIVES
            .iter()
            .find(|b| b.os == std::env::consts::OS && b.arch == std::env::consts::ARCH)
            .map(|b| Self {
                platform: b.platform,
                sha256: b.sha256,
            })
    }

    /// The folder of the folder downloaded into that holds it once
    /// unpacked.
    pub(super) fn folder_name(&self) -> String {
        format!("{VERSION}-{}", self.platform)
    }

    /// The jar's path below a Maven repository's base address.
    pub(super) fn maven_path(&self) -> String {
        let artifact = format!("embedded-postgres-binaries-{}", self.platform);
        format!("io/zonky/test/postgres/{artifact}/{VERSION}/{artifact}-{VERSION}.jar")
    }
}

/// Removes, when dropped, what a download left half done; and tells the
/// unpacking thread to stop.
struct Leftover {
    jar: PathBuf,
    unpacking: Arc<Unpacking>,
}

/// The half-unpacked folder, shared by the command and the unpacking
/// thread: whichever lets go of it last removes it (unless it was renamed
/// into its place). Shared as an `Arc`.
struct Unpacking {
    folder: PathBuf,
    /// Set by the command when it lets go.
    stop: AtomicBool,
    /// Whether the thread has let go (or was never started). Held only
    /// while it is read and set, and while the folder is removed.
    thread_done: Mutex<bool>,
}

impl Unpacking {
    /// The thread lets go: it removes the folder if the command already
    /// has.
    fn thread_ends(&self) {
        let mut done = self.thread_done.lock();
        if self.stop.load(Ordering::SeqCst) {
            fs::remove_dir_all(&self.folder).ok();
        }
        *done = true;
    }

    /// The command lets go: it removes the folder if the thread already
    /// has (else the thread will, when it ends).
    fn command_ends(&self) {
        self.stop.store(true, Ordering::SeqCst);
        let done = self.thread_done.lock();
        if *done {
            fs::remove_dir_all(&self.folder).ok();
        }
    }
}

impl Drop for Leftover {
    fn drop(&mut self) {
        // Quick calls on files of this run's own; once per download.
        fs::remove_file(&self.jar).ok();
        self.unpacking.command_ends();
    }
}

/// Removes what downloads killed outright left in `folder`: each
/// `.download-*` and `.unpacking-*` older than [`STALE_AFTER`].
fn remove_stale(folder: &Path) {
    let Ok(entries) = fs::read_dir(folder) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !name.starts_with(".download-") && !name.starts_with(".unpacking-") {
            continue;
        }
        let Ok(meta) = entry.path().symlink_metadata() else {
            continue;
        };
        let old = meta
            .modified()
            .ok()
            .and_then(|m| m.elapsed().ok())
            .is_some_and(|age| age > STALE_AFTER);
        if !old {
            continue;
        }
        if meta.is_dir() {
            fs::remove_dir_all(entry.path()).ok();
        } else {
            fs::remove_file(entry.path()).ok();
        }
    }
}

/// Why a download failed. Each variant is one sentence of the tool's own
/// words, with the parts it names.
#[derive(Debug, thiserror::Error)]
pub(super) enum Failed {
    /// `VIBE_CA_FILE` cannot be used (crate::trust's message): found when
    /// a connection is about to be made over `https`, whether the base
    /// address is one (in any letter case: `HTTPS://` is `https` to the URI
    /// parser) or an `http` mirror redirects to one; nothing was asked.
    #[error("VIBE_CA_FILE cannot be used: {0}")]
    CaFile(crate::trust::ConfigError),
    /// `<path> cannot be <what> (<the system's reason>)`.
    #[error("{} cannot be {what} ({error})", path.display())]
    Io {
        path: PathBuf,
        what: &'static str,
        error: std::io::Error,
    },
    #[error("no randomness for a file name")]
    NoRandomness,
    #[error("the download from {url} did not end within {minutes} minutes")]
    DownloadTimeout { url: String, minutes: u64 },
    #[error(
        "what {url} sent has the SHA-256 {fetched}, not the {expected} this program carries for it: it is not the archive this program runs, and nothing of it was unpacked"
    )]
    WrongArchive {
        url: String,
        fetched: String,
        expected: String,
    },
    #[error("the archive could not be unpacked (the unpacking stopped)")]
    UnpackingLost,
    #[error("the archive from {url} has no bin/{program}: it is not a build of Postgres")]
    NoProgram { url: String, program: &'static str },
    #[error("{} cannot be made", home.display())]
    HomeNotMade { home: PathBuf },
    /// The mirror (named by its variable, never repeated: it may hold a
    /// credential) is no address the tool can download from.
    #[error("{variable} is not an address the tool can download from")]
    NotAnAddress { variable: &'static str },
    #[error("{variable} is neither http:// nor https://")]
    NotHttp { variable: &'static str },
    #[error("{url} redirects to an address that cannot be read")]
    RedirectUnreadable { url: String },
    #[error("{url} redirects to {next}, which is neither https:// nor the mirror's own scheme")]
    RedirectScheme { url: String, next: String },
    #[error("{url} redirects more than {MAX_REDIRECTS} times")]
    TooManyRedirects { url: String },
    #[error("{uri} names no host")]
    NoHost { uri: String },
    #[error("{uri} did not accept a connection within {} s", CONNECT_TIMEOUT.as_secs())]
    ConnectTimeout { uri: String },
    #[error("{uri} cannot be reached ({error})")]
    Unreachable { uri: String, error: std::io::Error },
    #[error("{uri} cannot be asked for")]
    NotAskable { uri: String },
    #[error("{uri}: the TLS handshake did not end within {} s", CONNECT_TIMEOUT.as_secs())]
    HandshakeTimeout { uri: String },
    #[error("{host} is not a name TLS can check")]
    BadHost { host: String },
    #[error(
        "the certificate of {host} is issued by a certificate authority this program does not trust: if the mirror's certificate is issued by your company's own authority, put that authority's certificate (PEM) in a file and name it with {}",
        crate::trust::VARIABLE
    )]
    UnknownAuthority { host: String },
    #[error("the certificate of {host} is for another name, not for {host}")]
    OtherName { host: String },
    #[error("the certificate of {host} has expired")]
    Expired { host: String },
    #[error("the certificate of {host} is not valid yet (check this machine's clock)")]
    NotValidYet { host: String },
    #[error("the TLS handshake with {host} failed ({error})")]
    Handshake { host: String, error: std::io::Error },
    #[error("the download from {uri} failed ({error})")]
    Http { uri: String, error: hyper::Error },
    #[error("{uri} did not answer within {} s", READ_TIMEOUT.as_secs())]
    NoAnswer { uri: String },
    #[error("{uri} answered {status} without a Location")]
    NoLocation { uri: String, status: StatusCode },
    #[error("{uri} answered {status}")]
    Status { uri: String, status: StatusCode },
    #[error("{uri} sent nothing for {} s", READ_TIMEOUT.as_secs())]
    Silent { uri: String },
    #[error("the download from {uri} was cut short ({error})")]
    CutShortBy { uri: String, error: hyper::Error },
    #[error("the download from {uri} was cut short")]
    CutShort { uri: String },
    #[error("{uri} sends more than the {} MiB an archive of Postgres may be", MAX_ARCHIVE_BYTES / (1024 * 1024))]
    TooBig { uri: String },
    #[error("the unpacking was stopped")]
    Stopped,
    #[error("the unpacking did not end within {} minutes", UNPACK_TIMEOUT.as_secs() / 60)]
    UnpackTimeout,
    #[error("the archive is refused: {0}")]
    Refused(Refused),
}

/// What is wrong with an archive, as it is unpacked.
#[derive(Debug, thiserror::Error)]
pub(super) enum Refused {
    #[error("it is not a jar ({0})")]
    NotAJar(zip::result::ZipError),
    #[error("it holds no .txz")]
    NoTxz,
    #[error("{name} cannot be read ({error})")]
    TxzUnreadable {
        name: String,
        error: zip::result::ZipError,
    },
    #[error("its tar cannot be read ({0})")]
    TarUnreadable(std::io::Error),
    #[error("it unpacks to more than this program takes")]
    TooMuch,
    #[error("an entry's name cannot be read ({0})")]
    NameUnreadable(std::io::Error),
    #[error("{} leaves the folder", path.display())]
    LeavesFolder { path: PathBuf },
    #[error("a link cannot be read ({0})")]
    LinkUnreadable(std::io::Error),
    #[error("a link without a target")]
    NoTarget,
    #[error("the link {} points outside the folder", path.display())]
    LinkOutside { path: PathBuf },
    #[error("{} is neither a file, a folder nor a link", path.display())]
    NotFileFolderLink { path: PathBuf },
}

/// The address of `path` below `base` (the operator's mirror, as text): the
/// base's path without its trailing slashes, then the path's segments, added
/// as segments so that nothing in the base can become part of the path. A
/// base that is no address is refused as `NotAnAddress`, naming the mirror's
/// variable and not its text (`config` has refused one the later steps cannot
/// use before any work begins, so this is a second line of defence).
fn jar_address(base: &str, path: &str) -> Result<String, Failed> {
    crate::config::below_mirror(base, path).ok_or(Failed::NotAnAddress {
        variable: crate::config::Variable::LocalPostgresMirror.name(),
    })
}

/// Downloads `archive` from `base` (a repository's base address) into
/// `folder` (made with mode `0700` if it is not there), and answers the
/// folder its programs are in. The error says what failed.
pub(super) async fn download(
    archive: &Archive,
    base: &str,
    folder: &Path,
) -> Result<PathBuf, Failed> {
    // Made 0700 where it is missing; one that is there is left as it is.
    crate::disk::ensure_private_folder(folder).map_err(|error| Failed::Io {
        path: folder.to_path_buf(),
        what: "made",
        error,
    })?;
    let tag = crate::random::hex::<8>().map_err(|_| Failed::NoRandomness)?;
    let jar = folder.join(format!(".download-{tag}.jar"));
    let unpacking = folder.join(format!(".unpacking-{tag}"));
    // Quick: a few entries of the folder.
    remove_stale(folder);
    let shared = Arc::new(Unpacking {
        // Paths copied once per download, not on a request's path.
        folder: unpacking.clone(),
        stop: AtomicBool::new(false),
        // No thread yet: the command alone removes the folder.
        thread_done: Mutex::new(true),
    });
    let _leftover = Leftover {
        jar: jar.clone(),
        unpacking: Arc::clone(&shared),
    };
    let url = jar_address(base, &archive.maven_path())?;
    let fetched = tokio::time::timeout(DOWNLOAD_TIMEOUT, fetch(&url, &jar))
        .await
        .map_err(|_| Failed::DownloadTimeout {
            url: url.clone(),
            minutes: DOWNLOAD_TIMEOUT.as_secs() / 60,
        })??;
    if fetched != archive.sha256 {
        return Err(Failed::WrongArchive {
            url,
            fetched,
            expected: archive.sha256.to_owned(),
        });
    }
    let from = jar.clone();
    let thread = Arc::clone(&shared);
    *shared.thread_done.lock() = false;
    let deadline = std::time::Instant::now() + UNPACK_TIMEOUT;
    tokio::task::spawn_blocking(move || {
        let unpacked = unpack(&from, &thread.folder, &thread.stop, deadline);
        thread.thread_ends();
        unpacked
    })
    .await
    .map_err(|_| Failed::UnpackingLost)??;
    let bin = unpacking.join("bin");
    for program in ["postgres", "initdb", "pg_ctl"] {
        if !bin.join(program).is_file() {
            return Err(Failed::NoProgram { url, program });
        }
    }
    let home = folder.join(archive.folder_name());
    if crate::disk::move_folder(&unpacking, &home).is_err()
        && !home.join("bin").join("postgres").is_file()
    {
        return Err(Failed::HomeNotMade { home });
    }
    // Another run that unpacked it first left its own, as good as this
    // one's; this one's is removed with the leftovers.
    Ok(home.join("bin"))
}

/// Fetches `url` (following redirects) into the file `into`, and answers
/// the SHA-256 of what came, in lower-case hex.
async fn fetch(url: &str, into: &Path) -> Result<String, Failed> {
    // `url` is the mirror's address: a failure here names the variable.
    let mirror = crate::config::Variable::LocalPostgresMirror.name();
    let first: Uri = url
        .parse()
        .map_err(|_| Failed::NotAnAddress { variable: mirror })?;
    let scheme = first.scheme_str().unwrap_or_default().to_owned();
    if scheme != Scheme::Https.word() && scheme != Scheme::Http.word() {
        return Err(Failed::NotHttp { variable: mirror });
    }
    let mut at = first;
    for _ in 0..=MAX_REDIRECTS {
        match get(&at, into).await? {
            Got::Body(sha256) => return Ok(sha256),
            Got::Redirect(location) => {
                let next = resolve(&at, &location).ok_or_else(|| Failed::RedirectUnreadable {
                    url: at.to_string(),
                })?;
                let to = next.scheme_str().unwrap_or_default();
                if to != Scheme::Https.word() && to != scheme {
                    return Err(Failed::RedirectScheme {
                        url: at.to_string(),
                        next: next.to_string(),
                    });
                }
                at = next;
            }
        }
    }
    Err(Failed::TooManyRedirects {
        url: url.to_owned(),
    })
}

/// What one `GET` came to.
enum Got {
    /// The body is in the file; its SHA-256.
    Body(String),
    Redirect(String),
}

/// A redirect's `Location`, absolute or relative to `from`.
fn resolve(from: &Uri, location: &str) -> Option<Uri> {
    if location.starts_with("https://") || location.starts_with("http://") {
        return location.parse().ok();
    }
    let path = location.starts_with('/').then_some(location)?;
    let scheme = from.scheme()?;
    let authority = from.authority()?;
    // `Uri`'s parser refuses an address longer than `u16::MAX - 1` bytes
    // (`http::uri::MAX_LEN`); its builder does not count: the same bound
    // here, so that a relative `Location` is taken exactly as its absolute
    // text was before the builder wrote it.
    let length = scheme.as_str().len() + "://".len() + authority.as_str().len() + path.len();
    if length > usize::from(u16::MAX - 1) {
        return None;
    }
    // The parts are the `Bytes` of `from`: a count raised, no copy.
    Uri::builder()
        .scheme(scheme.clone())
        .authority(authority.clone())
        .path_and_query(path)
        .build()
        .ok()
}

/// One `GET` of `uri`, its body into `into`.
async fn get(uri: &Uri, into: &Path) -> Result<Got, Failed> {
    let host = uri
        .host()
        .ok_or_else(|| Failed::NoHost {
            uri: uri.to_string(),
        })?
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_owned();
    let tls = uri.scheme_str() == Some(Scheme::Https.word());
    let port = uri
        .port_u16()
        .unwrap_or(if tls { crate::origin::HTTPS_PORT } else { 80 });
    // The authorities before connecting: a VIBE_CA_FILE that cannot be
    // used ends the download, as its own cause, before anything is asked.
    let config = if tls {
        Some(crate::trust::client_config().map_err(Failed::CaFile)?)
    } else {
        None
    };
    let connected =
        tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect((host.as_str(), port)))
            .await
            .map_err(|_| Failed::ConnectTimeout {
                uri: uri.to_string(),
            })?
            .map_err(|error| Failed::Unreachable {
                uri: uri.to_string(),
                error,
            })?;
    let path = uri.path_and_query().map_or("/", |p| p.as_str());
    let authority = uri.authority().map_or(host.as_str(), |a| a.as_str());
    let request = Request::get(path)
        .header(HOST, authority)
        .header(USER_AGENT, "vibe")
        .body(Empty::<Bytes>::new())
        .map_err(|_| Failed::NotAskable {
            uri: uri.to_string(),
        })?;
    if let Some(config) = config {
        let stream = tokio::time::timeout(CONNECT_TIMEOUT, tls_connect(config, &host, connected))
            .await
            .map_err(|_| Failed::HandshakeTimeout {
                uri: uri.to_string(),
            })??;
        Ok(exchange(stream, request, uri, into).await?)
    } else {
        Ok(exchange(connected, request, uri, into).await?)
    }
}

/// TLS over `stream`, the server checked against the authorities the
/// program trusts (crate::trust).
async fn tls_connect(
    config: Arc<rustls::ClientConfig>,
    host: &str,
    stream: TcpStream,
) -> Result<tokio_rustls::client::TlsStream<TcpStream>, Failed> {
    let name =
        rustls::pki_types::ServerName::try_from(host.to_owned()).map_err(|_| Failed::BadHost {
            host: host.to_owned(),
        })?;
    crate::client::tls(&config, name, stream)
        .await
        .map_err(|error| handshake_failed(host, error))
}

/// A failed handshake with the mirror `host`: which way its certificate was
/// not taken, read from rustls's error by its type (crate::trust::refusal),
/// else the handshake's own words.
fn handshake_failed(host: &str, error: std::io::Error) -> Failed {
    use crate::trust::Refusal;
    let host = host.to_owned();
    match crate::trust::refusal(&error) {
        Some(Refusal::UnknownAuthority) => Failed::UnknownAuthority { host },
        Some(Refusal::OtherName) => Failed::OtherName { host },
        Some(Refusal::Expired) => Failed::Expired { host },
        Some(Refusal::NotValidYet) => Failed::NotValidYet { host },
        Some(Refusal::Other) | None => Failed::Handshake { host, error },
    }
}

/// The request on one connection, the body of a `200` written into `into`.
async fn exchange<T>(
    io: T,
    request: Request<Empty<Bytes>>,
    uri: &Uri,
    into: &Path,
) -> Result<Got, Failed>
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let failed = |error: hyper::Error| Failed::Http {
        uri: uri.to_string(),
        error,
    };
    let crate::client::Handshaken {
        mut sender,
        connection,
    } = crate::client::handshake(io, None).await.map_err(failed)?;
    let answer = async {
        let response = tokio::time::timeout(READ_TIMEOUT, sender.send_request(request))
            .await
            .map_err(|_| Failed::NoAnswer {
                uri: uri.to_string(),
            })?
            .map_err(failed)?;
        let status = response.status();
        if status.is_redirection() {
            let location = response
                .headers()
                .get(LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| Failed::NoLocation {
                    uri: uri.to_string(),
                    status,
                })?;
            return Ok(Got::Redirect(location.to_owned()));
        }
        if status != StatusCode::OK {
            return Err(Failed::Status {
                uri: uri.to_string(),
                status,
            });
        }
        let announced = response
            .headers()
            .get(CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<u64>().ok());
        let mut body = response.into_body();
        let mut file = tokio::fs::File::create(into)
            .await
            .map_err(|error| Failed::Io {
                path: into.to_path_buf(),
                what: "written",
                error,
            })?;
        let mut hash = Sha256::new();
        let mut total: u64 = 0;
        loop {
            let frame = tokio::time::timeout(READ_TIMEOUT, body.frame())
                .await
                .map_err(|_| Failed::Silent {
                    uri: uri.to_string(),
                })?;
            let Some(frame) = frame else { break };
            let frame = frame.map_err(|error| Failed::CutShortBy {
                uri: uri.to_string(),
                error,
            })?;
            let Ok(data) = frame.into_data() else {
                continue;
            };
            total = total.saturating_add(u64::try_from(data.len()).unwrap_or(u64::MAX));
            if total > MAX_ARCHIVE_BYTES {
                return Err(Failed::TooBig {
                    uri: uri.to_string(),
                });
            }
            hash.update(&data);
            file.write_all(&data).await.map_err(|error| Failed::Io {
                path: into.to_path_buf(),
                what: "written",
                error,
            })?;
        }
        file.flush().await.map_err(|error| Failed::Io {
            path: into.to_path_buf(),
            what: "written",
            error,
        })?;
        if announced.is_some_and(|n| n != total) {
            return Err(Failed::CutShort {
                uri: uri.to_string(),
            });
        }
        Ok(Got::Body(crate::hex::encode(&hash.finalize())))
    };
    crate::http_drive::until_answered(connection, answer).await
}

/// Unpacks the jar `jar` into `into` (see the module's text).
fn unpack(
    jar: &Path,
    into: &Path,
    stop: &AtomicBool,
    deadline: std::time::Instant,
) -> Result<(), Failed> {
    let refused = |why: Refused| Failed::Refused(why);
    let file = File::open(jar).map_err(|error| Failed::Io {
        path: jar.to_path_buf(),
        what: "read",
        error,
    })?;
    let mut zip = zip::ZipArchive::new(file).map_err(|e| refused(Refused::NotAJar(e)))?;
    let name = zip
        .file_names()
        .filter_map(Result::ok)
        .find(|n| n.ends_with(".txz"))
        .map(|n| n.into_owned())
        .ok_or_else(|| refused(Refused::NoTxz))?;
    let txz = zip.by_name(&name).map_err(|error| {
        refused(Refused::TxzUnreadable {
            name: name.clone(),
            error,
        })
    })?;
    crate::disk::create_private_folder(into).map_err(|error| Failed::Io {
        path: into.to_path_buf(),
        what: "made",
        error,
    })?;
    // Bounds the bytes that come out of xz, whatever the headers say.
    let xz = liblzma::read::XzDecoder::new(txz).take(MAX_UNPACKED_BYTES);
    let mut tar = tar::Archive::new(xz);
    let entries = tar
        .entries()
        .map_err(|e| refused(Refused::TarUnreadable(e)))?;
    let mut count = 0usize;
    let mut total: u64 = 0;
    for entry in entries {
        if stop.load(Ordering::SeqCst) {
            return Err(Failed::Stopped);
        }
        if std::time::Instant::now() >= deadline {
            return Err(Failed::UnpackTimeout);
        }
        let mut entry = entry.map_err(|e| refused(Refused::TarUnreadable(e)))?;
        count = count.saturating_add(1);
        total = total.saturating_add(entry.header().size().unwrap_or(u64::MAX));
        if count > MAX_ENTRIES || total > MAX_UNPACKED_BYTES {
            return Err(refused(Refused::TooMuch));
        }
        let path = entry
            .path()
            .map_err(|e| refused(Refused::NameUnreadable(e)))?
            .into_owned();
        let Some(depth) = depth_of(&path) else {
            return Err(refused(Refused::LeavesFolder { path }));
        };
        let kind = entry.header().entry_type();
        if kind.is_symlink() || kind.is_hard_link() {
            let target = entry
                .link_name()
                .map_err(|e| refused(Refused::LinkUnreadable(e)))?
                .ok_or_else(|| refused(Refused::NoTarget))?
                .into_owned();
            // A symbolic link is read from its own folder; a hard link
            // names an entry of the archive.
            let inside = if kind.is_symlink() {
                stays_inside(depth.saturating_sub(1), &target)
            } else {
                depth_of(&target).is_some()
            };
            if !inside {
                return Err(refused(Refused::LinkOutside { path }));
            }
        } else if !kind.is_file() && !kind.is_dir() {
            return Err(refused(Refused::NotFileFolderLink { path }));
        }
        entry.unpack_in(into).map_err(|error| Failed::Io {
            path,
            what: "unpacked",
            error,
        })?;
    }
    Ok(())
}

/// How many folders deep `path` is, if it is relative and never goes up.
fn depth_of(path: &Path) -> Option<usize> {
    let mut depth = 0usize;
    for component in path.components() {
        match component {
            Component::Normal(_) => depth = depth.saturating_add(1),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    Some(depth)
}

/// Whether `target`, read from a folder `depth` folders deep, stays inside.
fn stays_inside(depth: usize, target: &Path) -> bool {
    let mut at = depth;
    for component in target.components() {
        match component {
            Component::Normal(_) => at = at.saturating_add(1),
            Component::CurDir => {}
            Component::ParentDir => match at.checked_sub(1) {
                Some(up) => at = up,
                None => return false,
            },
            Component::RootDir | Component::Prefix(_) => return false,
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use hyper::StatusCode;

    use super::*;

    /// A relative `Location` is taken as the text `<scheme>://<authority>
    /// <path>` parsed whole was, which the builder now writes: the same
    /// address, the same refusals, the same bound on the length.
    #[test]
    fn a_relative_location_resolves_as_its_absolute_text_parsed() {
        let from: Uri = "https://mirror.example:8443/a/b?c=d".parse().unwrap();
        let long = format!("/{}", "x".repeat(70_000));
        let at_bound = format!(
            "/{}",
            "x".repeat(65_534 - "https://mirror.example:8443/".len())
        );
        for location in [
            "/next",
            "/next?x=1",
            "//evil.example/x",
            "/a/../b",
            "/a#frag",
            "/a b",
            "/\u{e9}",
            "next",
            "",
            long.as_str(),
            at_bound.as_str(),
        ] {
            let by_text: Option<Uri> = location
                .starts_with('/')
                .then(|| format!("https://mirror.example:8443{location}"))
                .and_then(|text| text.parse().ok());
            let resolved = resolve(&from, location);
            assert_eq!(
                resolved.as_ref().map(ToString::to_string),
                by_text.as_ref().map(ToString::to_string),
                "{location:.40}"
            );
        }
        assert!(resolve(&from, &at_bound).is_some());
        assert!(resolve(&from, &long).is_none());
    }

    fn uri() -> String {
        "https://m.example/a".to_owned()
    }

    fn io() -> std::io::Error {
        std::io::Error::other("why")
    }

    /// The jar's address as it was written by `format!`.
    fn old_address(base: &str, path: &str) -> String {
        format!("{}/{}", base.trim_end_matches('/'), path)
    }

    #[test]
    fn the_jar_address_is_what_it_was_for_a_mirror_without_a_query() {
        let path = "io/zonky/test/postgres/embedded-postgres-binaries-linux-amd64/16.1.0/a.jar";
        for base in [
            "https://repo1.maven.org/maven2",
            "https://repo1.maven.org/maven2/",
            "https://repo1.maven.org/maven2//",
            "https://repo1.maven.org",
            "https://repo1.maven.org/",
            "http://127.0.0.1:8080",
            "http://127.0.0.1:8080/m/",
            "https://m.example:8443/a/b",
            "http://[::1]:9000/mirror",
            "https://m.example/a%20b",
        ] {
            assert_eq!(
                jar_address(base, path).unwrap(),
                old_address(base, path),
                "{base}"
            );
        }
        // Where the bytes differ the new ones are the same address, written
        // in `Url`'s form (host in lower case, a default port left out).
        assert_eq!(
            jar_address("https://M.Example:443/x", "a/b").unwrap(),
            "https://m.example/x/a/b"
        );
    }

    #[test]
    fn a_query_of_the_mirror_stays_a_query_and_a_text_that_is_no_address_is_refused() {
        assert_eq!(
            jar_address("https://m.example/x?token=1", "a/b").unwrap(),
            "https://m.example/x/a/b?token=1"
        );
        // The refusal names the variable and never the text (it may hold a
        // credential).
        let refused = jar_address("not a url with s3cret", "a/b").unwrap_err();
        assert!(matches!(
            refused,
            Failed::NotAnAddress { variable } if variable == "VIBE_LOCAL_POSTGRES_MIRROR"
        ));
        assert!(!refused.to_string().contains("s3cret"));
        assert!(matches!(
            jar_address("mailto:x@y", "a/b"),
            Err(Failed::NotAnAddress { .. })
        ));
    }

    /// The sentences are those of the HEAD `format!`s, with the same parts
    /// in the same order. The two that wrap a `hyper::Error` are not
    /// built here (one cannot be made by hand).
    #[test]
    fn each_failure_is_the_sentence_it_was() {
        let u = "https://m.example/a";
        let cases: Vec<(Failed, String)> = vec![
            (Failed::Io { path: PathBuf::from("/f"), what: "made", error: io() }, "/f cannot be made (why)".into()),
            (Failed::Io { path: PathBuf::from("/f"), what: "written", error: io() }, "/f cannot be written (why)".into()),
            (Failed::Io { path: PathBuf::from("/f"), what: "read", error: io() }, "/f cannot be read (why)".into()),
            (Failed::Io { path: PathBuf::from("/f"), what: "unpacked", error: io() }, "/f cannot be unpacked (why)".into()),
            (Failed::NoRandomness, "no randomness for a file name".into()),
            (Failed::DownloadTimeout { url: "u".into(), minutes: 5 }, "the download from u did not end within 5 minutes".into()),
            (Failed::WrongArchive { url: "u".into(), fetched: "aa".into(), expected: "bb".into() }, "what u sent has the SHA-256 aa, not the bb this program carries for it: it is not the archive this program runs, and nothing of it was unpacked".into()),
            (Failed::UnpackingLost, "the archive could not be unpacked (the unpacking stopped)".into()),
            (Failed::NoProgram { url: "u".into(), program: "initdb" }, "the archive from u has no bin/initdb: it is not a build of Postgres".into()),
            (Failed::HomeNotMade { home: PathBuf::from("/h") }, "/h cannot be made".into()),
            (Failed::NotAnAddress { variable: "V" }, "V is not an address the tool can download from".into()),
            (Failed::NotHttp { variable: "V" }, "V is neither http:// nor https://".into()),
            (Failed::RedirectUnreadable { url: uri() }, format!("{u} redirects to an address that cannot be read")),
            (Failed::RedirectScheme { url: uri(), next: "ftp://x/".to_owned() }, format!("{u} redirects to ftp://x/, which is neither https:// nor the mirror's own scheme")),
            (Failed::TooManyRedirects { url: "u".into() }, format!("u redirects more than {MAX_REDIRECTS} times")),
            (Failed::NoHost { uri: uri() }, format!("{u} names no host")),
            (Failed::ConnectTimeout { uri: uri() }, format!("{u} did not accept a connection within {} s", CONNECT_TIMEOUT.as_secs())),
            (Failed::Unreachable { uri: uri(), error: io() }, format!("{u} cannot be reached (why)")),
            (Failed::NotAskable { uri: uri() }, format!("{u} cannot be asked for")),
            (Failed::HandshakeTimeout { uri: uri() }, format!("{u}: the TLS handshake did not end within {} s", CONNECT_TIMEOUT.as_secs())),
            (Failed::BadHost { host: "h".into() }, "h is not a name TLS can check".into()),
            (Failed::UnknownAuthority { host: "h".into() }, format!("the certificate of h is issued by a certificate authority this program does not trust: if the mirror's certificate is issued by your company's own authority, put that authority's certificate (PEM) in a file and name it with {}", crate::trust::VARIABLE)),
            (Failed::OtherName { host: "h".into() }, "the certificate of h is for another name, not for h".into()),
            (Failed::Expired { host: "h".into() }, "the certificate of h has expired".into()),
            (Failed::NotValidYet { host: "h".into() }, "the certificate of h is not valid yet (check this machine's clock)".into()),
            (Failed::Handshake { host: "h".into(), error: io() }, "the TLS handshake with h failed (why)".into()),
            (Failed::NoAnswer { uri: uri() }, format!("{u} did not answer within {} s", READ_TIMEOUT.as_secs())),
            (Failed::NoLocation { uri: uri(), status: StatusCode::FOUND }, format!("{u} answered 302 Found without a Location")),
            (Failed::Status { uri: uri(), status: StatusCode::NOT_FOUND }, format!("{u} answered 404 Not Found")),
            (Failed::Silent { uri: uri() }, format!("{u} sent nothing for {} s", READ_TIMEOUT.as_secs())),
            (Failed::CutShort { uri: uri() }, format!("the download from {u} was cut short")),
            (Failed::TooBig { uri: uri() }, format!("{u} sends more than the {} MiB an archive of Postgres may be", MAX_ARCHIVE_BYTES / (1024 * 1024))),
            (Failed::Stopped, "the unpacking was stopped".into()),
            (Failed::UnpackTimeout, format!("the unpacking did not end within {} minutes", UNPACK_TIMEOUT.as_secs() / 60)),
            (Failed::Refused(Refused::NotAJar(zip::result::ZipError::FileNotFound)), format!("the archive is refused: it is not a jar ({})", zip::result::ZipError::FileNotFound)),
            (Failed::Refused(Refused::NoTxz), "the archive is refused: it holds no .txz".into()),
            (Failed::Refused(Refused::TxzUnreadable { name: "n".into(), error: zip::result::ZipError::FileNotFound }), format!("the archive is refused: n cannot be read ({})", zip::result::ZipError::FileNotFound)),
            (Failed::Refused(Refused::TarUnreadable(io())), "the archive is refused: its tar cannot be read (why)".into()),
            (Failed::Refused(Refused::TooMuch), "the archive is refused: it unpacks to more than this program takes".into()),
            (Failed::Refused(Refused::NameUnreadable(io())), "the archive is refused: an entry's name cannot be read (why)".into()),
            (Failed::Refused(Refused::LeavesFolder { path: PathBuf::from("../x") }), "the archive is refused: ../x leaves the folder".into()),
            (Failed::Refused(Refused::LinkUnreadable(io())), "the archive is refused: a link cannot be read (why)".into()),
            (Failed::Refused(Refused::NoTarget), "the archive is refused: a link without a target".into()),
            (Failed::Refused(Refused::LinkOutside { path: PathBuf::from("l") }), "the archive is refused: the link l points outside the folder".into()),
            (Failed::Refused(Refused::NotFileFolderLink { path: PathBuf::from("p") }), "the archive is refused: p is neither a file, a folder nor a link".into()),
        ];
        for (failed, expected) in cases {
            assert_eq!(failed.to_string(), expected);
        }
    }
}
