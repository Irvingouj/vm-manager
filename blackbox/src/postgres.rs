//! The harness's private Postgres (CONTRACT.md, "How the tests get a
//! Postgres"), and the platform databases the programs under test get on it.
//!
//! The binaries come from the directory `VIBE_TEST_PG_BIN` names, else from a
//! Postgres found on the machine, else from zonky's prebuilt binaries on
//! Maven Central, downloaded once to a per-user cache and checked against
//! the SHA-256 pinned here; the archive alone is fetched, never the checksum
//! file published beside it (`docs/research/local-postgres-without-docker.md`). No Docker, no
//! administrator rights. It is a Postgres 18 ([`MAJOR`]), the one version
//! the platform supports (CONTRACT.md, "One Postgres version"): nothing
//! chooses another. `VIBE_TEST_PG_BIN` naming a Postgres of another version
//! stops the harness, saying so; a Postgres on the machine of another
//! version is passed over, saying so, and 18 is downloaded.
//!
//! For the tests that need a server of another version, [`other_binaries`]
//! downloads a Postgres 17 ([`OTHER_MAJOR`]) beside it, to the same cache by
//! the same means, and [`PrivatePostgres::start_other_version`] starts an
//! instance of it, which its test stops (on drop).
//!
//! [`PrivatePostgres::start`] runs `initdb` into a fresh directory under the
//! system temp directory and starts `postgres` on a free 127.0.0.1 port, with
//! a superuser that logs in with a random password. One instance serves all
//! the tests of a test binary ([`shared`]); each test's program gets its own
//! platform database on it ([`Platform::fresh`]).
//!
//! Stopping: a test binary cannot run code when its last test is done, and
//! a `static` is never dropped. So every instance has a guardian, a small
//! `sh` process that waits for its standard input to close and then stops
//! the server and removes the directory. Its standard input is a pipe whose
//! only writer is the test process, so it closes when the test process
//! exits, however it exits: all tests done, a test panicking, Ctrl-C, or a
//! kill. An instance that is dropped stops itself at once.

use std::fmt;
use std::fs;
use std::io::{self, Cursor, Read, Seek, SeekFrom};
use std::net::{Ipv4Addr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::body::sha256_hex;
use crate::program::run_to_exit;
use crate::wait::{self, Missed, Probe, poll_until};

/// The Postgres major version the harness runs: the one the platform
/// supports.
pub const MAJOR: u32 = 18;

/// The major version of the server of another version that
/// [`other_binaries`] downloads, for the tests that the program refuses it.
pub const OTHER_MAJOR: u32 = 17;

/// Per major version and platform: the major, the version of zonky's build
/// that is downloaded, Rust's `(OS, ARCH)`, zonky's name for the platform,
/// and the SHA-256 of its archive, taken from the `.sha256` files Maven
/// Central publishes, when this was written. Pinned, so that an archive
/// that changes under the same version is refused rather than run; the
/// harness never fetches those files, only the archive.
const ARCHIVES: &[(u32, &str, &str, &str, &str, &str)] = &[
    (
        18,
        "18.6.0",
        "linux",
        "x86_64",
        "linux-amd64",
        "008ee189eaa7ca2b58bd01dd950291e638b998392cf982297acd4779ec898ac1",
    ),
    (
        18,
        "18.6.0",
        "linux",
        "aarch64",
        "linux-arm64v8",
        "5f54e016723afa6213925a8acb939bac52944b1d348f65c7a20f0cd2928c31be",
    ),
    (
        18,
        "18.6.0",
        "macos",
        "x86_64",
        "darwin-amd64",
        "690941008aac9ee360820fde9bb7870a4f3dcac5e9e2f9e45e42333a436ad0f9",
    ),
    (
        18,
        "18.6.0",
        "macos",
        "aarch64",
        "darwin-arm64v8",
        "8f6ed6f38195b50a40712ada8b2a12060b6193c1a6977a6eb5cff053bb5a1b89",
    ),
    (
        17,
        "17.11.0",
        "linux",
        "x86_64",
        "linux-amd64",
        "0dd7b72b6f335b8ecfb355fa24c5781e8a93edd09880bb77eb52ebbf29b3e96d",
    ),
    (
        17,
        "17.11.0",
        "linux",
        "aarch64",
        "linux-arm64v8",
        "8b042e0ea418b1927d95399207950da0734d27fe01e29503ade3bdc464ad4c2b",
    ),
    (
        17,
        "17.11.0",
        "macos",
        "x86_64",
        "darwin-amd64",
        "d464ff178e9860ba204662ac23fa547504b7fd392392ff2fb92e3fd73b5bdb64",
    ),
    (
        17,
        "17.11.0",
        "macos",
        "aarch64",
        "darwin-arm64v8",
        "a1c2786acb0c398f9b2d76806fc52f5dc8b222cbc8e9383a9b9702084daaf3a5",
    ),
];

/// How long the download of the archive may take, all of it.
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// The largest archive accepted (zonky's largest, macOS, is 68 MiB).
const MAX_ARCHIVE_BYTES: u64 = 256 * 1024 * 1024;
/// How long `initdb` may take.
const INITDB_TIMEOUT: Duration = Duration::from_secs(120);
/// How long the server may take to say it is ready.
const READY_TIMEOUT: Duration = Duration::from_secs(60);
/// How long stopping the server may take.
const STOP_TIMEOUT: Duration = Duration::from_secs(15);
/// How long `postgres --version` may take.
const VERSION_TIMEOUT: Duration = Duration::from_secs(10);
/// How many free ports are tried before starting is given up.
const PORT_ATTEMPTS: usize = 5;

/// The superuser the harness creates and hands to the program.
pub const SUPERUSER: &str = "vm_test";

/// Where the binaries came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    /// The directory `VIBE_TEST_PG_BIN` names.
    Variable,
    /// A Postgres installed on the machine.
    OnTheMachine,
    /// The per-user cache the harness downloads to.
    Cache,
}

/// A directory holding `postgres`, `initdb` and `pg_ctl`.
#[derive(Debug)]
pub struct Binaries {
    pub bin: PathBuf,
    pub origin: Origin,
}

impl Binaries {
    pub fn postgres(&self) -> PathBuf {
        self.bin.join(exe("postgres"))
    }

    pub fn initdb(&self) -> PathBuf {
        self.bin.join(exe("initdb"))
    }

    pub fn pg_ctl(&self) -> PathBuf {
        self.bin.join(exe("pg_ctl"))
    }
}

fn exe(name: &str) -> String {
    format!("{name}{}", std::env::consts::EXE_SUFFIX)
}

fn has_all_three(bin: &Path) -> bool {
    ["postgres", "initdb", "pg_ctl"]
        .iter()
        .all(|name| bin.join(exe(name)).is_file())
}

static BINARIES: OnceLock<Result<Binaries, String>> = OnceLock::new();

/// The Postgres binaries, found or downloaded once per test binary.
pub fn binaries() -> &'static Binaries {
    match BINARIES.get_or_init(|| find_binaries(CacheMiss::Download)) {
        Ok(binaries) => binaries,
        Err(problem) => panic!("cannot get Postgres binaries for the tests: {problem}"),
    }
}

#[derive(Clone, Copy)]
enum CacheMiss {
    Download,
    Fail,
}

/// Pin the existing installation for the disposable VM without caching offline misses.
pub fn offline_binaries() -> &'static Binaries {
    let found = find_binaries(CacheMiss::Fail).unwrap_or_else(|problem| {
        panic!("cannot get Postgres binaries offline for the tests: {problem}")
    });
    match BINARIES.get_or_init(|| Ok(found)) {
        Ok(binaries) => binaries,
        Err(problem) => panic!("previous Postgres discovery failed: {problem}"),
    }
}

fn find_binaries(miss: CacheMiss) -> Result<Binaries, String> {
    if let Some(dir) = std::env::var_os("VIBE_TEST_PG_BIN") {
        let bin = PathBuf::from(dir);
        if !has_all_three(&bin) {
            return Err(format!(
                "VIBE_TEST_PG_BIN names {}, which does not hold postgres, initdb and pg_ctl",
                bin.display()
            ));
        }
        return match major_version(&bin.join(exe("postgres"))) {
            Some(MAJOR) => Ok(Binaries {
                bin,
                origin: Origin::Variable,
            }),
            found => Err(format!(
                "VIBE_TEST_PG_BIN names {}, a Postgres {}: the harness runs Postgres {MAJOR} only, the one version the platform supports; unset it, or name a Postgres {MAJOR}",
                bin.display(),
                found.map_or_else(
                    || "of a version it cannot tell".to_owned(),
                    |m| m.to_string()
                )
            )),
        };
    }
    if let Some(bin) = on_the_machine() {
        return Ok(Binaries {
            bin,
            origin: Origin::OnTheMachine,
        });
    }
    let bin = cached_binaries(MAJOR, miss)?;
    Ok(Binaries {
        bin,
        origin: Origin::Cache,
    })
}

/// The binaries of a Postgres 17 ([`OTHER_MAJOR`]), downloaded once to the
/// same cache as the 18, by the same means: for the tests that the program
/// refuses a server of another version. Never a Postgres on the machine,
/// nor `VIBE_TEST_PG_BIN`'s.
pub fn other_binaries() -> &'static Binaries {
    static OTHER: OnceLock<Result<Binaries, String>> = OnceLock::new();
    match OTHER.get_or_init(|| {
        cached_binaries(OTHER_MAJOR, CacheMiss::Download).map(|bin| Binaries {
            bin,
            origin: Origin::Cache,
        })
    }) {
        Ok(binaries) => binaries,
        Err(problem) => {
            panic!("cannot get the binaries of Postgres {OTHER_MAJOR} for the tests: {problem}")
        }
    }
}

/// A directory on the machine with all three binaries of a Postgres 18
/// ([`MAJOR`]), on `PATH`, or where packages and installers put them. One
/// of another version is passed over, and the harness says so.
fn on_the_machine() -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).collect())
        .unwrap_or_default();
    for pattern_dir in [
        "/usr/lib/postgresql",
        "/opt/homebrew/opt",
        "/usr/local/opt",
        "/Applications/Postgres.app/Contents/Versions",
    ] {
        if let Ok(entries) = fs::read_dir(pattern_dir) {
            for entry in entries.flatten() {
                candidates.push(entry.path().join("bin"));
            }
        }
    }
    candidates.push(PathBuf::from("/usr/local/pgsql/bin"));
    candidates
        .into_iter()
        .filter(|bin| has_all_three(bin))
        .find(|bin| match major_version(&bin.join(exe("postgres"))) {
            Some(MAJOR) => true,
            found => {
                eprintln!(
                    "blackbox: not using the Postgres at {} ({}): the harness runs Postgres {MAJOR} only",
                    bin.display(),
                    found.map_or_else(
                        || "of a version it cannot tell".to_owned(),
                        |m| format!("version {m}")
                    )
                );
                false
            }
        })
}

/// The major version `postgres --version` reports: the number after
/// `(PostgreSQL)`, whatever follows it ("postgres (PostgreSQL) 18.1
/// (Debian 18.1-1)", "18beta1").
fn major_version(postgres: &Path) -> Option<u32> {
    let mut command = Command::new(postgres);
    command.arg("--version");
    let finished = run_to_exit(command, VERSION_TIMEOUT).ok()?;
    let words = finished.stdout;
    let after = words.split("(PostgreSQL)").nth(1)?;
    let version = after.split_whitespace().next()?;
    let digits: String = version.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

/// The per-user cache directory the downloaded binaries are kept in.
pub fn cache_dir() -> Result<PathBuf, String> {
    let base = if let Some(xdg) = std::env::var_os("XDG_CACHE_HOME").filter(|v| !v.is_empty()) {
        PathBuf::from(xdg)
    } else if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        if cfg!(target_os = "macos") {
            PathBuf::from(home).join("Library").join("Caches")
        } else {
            PathBuf::from(home).join(".cache")
        }
    } else if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
        PathBuf::from(local)
    } else {
        return Err("no per-user cache directory: set HOME, or set VIBE_TEST_PG_BIN".to_owned());
    };
    Ok(base.join("vm-blackbox"))
}

/// The unpacked `bin` directory for this platform, downloading only when permitted.
fn cached_binaries(major: u32, miss: CacheMiss) -> Result<PathBuf, String> {
    let (zonky_version, platform, sha256) = ARCHIVES
        .iter()
        .find(|(m, _, os, arch, _, _)| {
            *m == major && *os == std::env::consts::OS && *arch == std::env::consts::ARCH
        })
        .map(|(_, version, _, _, platform, sha256)| (*version, *platform, *sha256))
        .ok_or_else(|| {
            format!(
                "no prebuilt Postgres {major} is known for {} {}: install Postgres {major} or set VIBE_TEST_PG_BIN",
                std::env::consts::OS,
                std::env::consts::ARCH
            )
        })?;
    let cache = cache_dir()?;
    let home = cache.join(format!("postgres-{zonky_version}-{platform}"));
    // The directory is only ever created by a rename of a complete unpack,
    // so if it is there, it is whole.
    if has_all_three(&home.join("bin")) {
        return Ok(home.join("bin"));
    }
    if let CacheMiss::Fail = miss {
        return Err(format!(
            "no local or cached Postgres {major} available offline; set VIBE_TEST_PG_BIN to its bin directory"
        ));
    }
    fs::create_dir_all(&cache)
        .map_err(|e| format!("cannot create the cache {}: {e}", cache.display()))?;
    let artifact = format!("embedded-postgres-binaries-{platform}");
    let pinned = Archive {
        version: zonky_version.to_owned(),
        platform: platform.to_owned(),
        sha256: sha256.to_owned(),
        maven_path: format!(
            "io/zonky/test/postgres/{artifact}/{zonky_version}/{artifact}-{zonky_version}.jar"
        ),
    };
    let url = format!("{MAVEN_CENTRAL}/{}", pinned.maven_path);
    eprintln!(
        "blackbox: downloading Postgres {zonky_version} once, from {url}, to {}",
        home.display()
    );
    let began = Instant::now();
    let archive = fetch_archive(MAVEN_CENTRAL, &pinned, &DOWNLOAD_PAUSES)?;
    eprintln!(
        "blackbox: downloaded {} bytes of Postgres {zonky_version} in {:?}",
        archive.len(),
        began.elapsed()
    );
    let unpacking = cache.join(format!(
        ".postgres-{zonky_version}-{platform}.unpacking-{}-{}",
        std::process::id(),
        unique()
    ));
    let unpacked = unpack(&archive, &unpacking).and_then(|()| {
        if has_all_three(&unpacking.join("bin")) {
            programs_written_by_a_child(&unpacking.join("bin"))
        } else {
            Err(format!(
                "the archive from {url} holds no bin/postgres, bin/initdb and bin/pg_ctl"
            ))
        }
    });
    if let Err(problem) = unpacked {
        drop(fs::remove_dir_all(&unpacking));
        return Err(problem);
    }
    if fs::rename(&unpacking, &home).is_err() {
        // Another process unpacked it first; theirs is as good as ours.
        drop(fs::remove_dir_all(&unpacking));
    }
    if has_all_three(&home.join("bin")) {
        eprintln!(
            "blackbox: Postgres {zonky_version} downloaded and unpacked in {:?}",
            began.elapsed()
        );
        Ok(home.join("bin"))
    } else {
        Err(format!(
            "cannot put the unpacked Postgres at {}",
            home.display()
        ))
    }
}

/// zonky's archive of this major version for this machine, as Maven lays it
/// out: the version, the platform's name, the SHA-256 pinned above, and the
/// path below a repository's base URL
/// (`io/zonky/test/postgres/embedded-postgres-binaries-<platform>/<version>/embedded-postgres-binaries-<platform>-<version>.jar`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Archive {
    pub version: String,
    pub platform: String,
    pub sha256: String,
    pub maven_path: String,
}

/// Maven Central's repository, where the archives are fetched from.
pub const MAVEN_CENTRAL: &str = "https://repo1.maven.org/maven2";

/// Fetches `archive` from the Maven repository at `base` (the harness gives
/// [`MAVEN_CENTRAL`]): the archive alone, at `<base>/<maven_path>`, never the
/// checksum file published beside it. A try that does not bring it is tried
/// again ([`download`], after `pauses`); an archive larger than the limit,
/// or whose SHA-256 is not the one pinned, stops at once. Nothing is
/// unpacked or kept.
pub fn fetch_archive(
    base: &str,
    archive: &Archive,
    pauses: &[Duration],
) -> Result<Vec<u8>, String> {
    let url = format!("{}/{}", base.trim_end_matches('/'), archive.maven_path);
    download(&url, MAX_ARCHIVE_BYTES, pauses, |bytes| {
        let actual = sha256_hex(bytes);
        if actual.eq_ignore_ascii_case(&archive.sha256) {
            Ok(())
        } else {
            Err(format!(
                "the archive downloaded from {url} has SHA-256 {actual}, not the {} pinned in the harness: refusing it",
                archive.sha256
            ))
        }
    })
}

/// The [`Archive`] of this major version for this machine; `None` when the
/// harness knows none.
pub fn archive_of(major: u32) -> Option<Archive> {
    ARCHIVES
        .iter()
        .find(|(m, _, os, arch, _, _)| {
            *m == major && *os == std::env::consts::OS && *arch == std::env::consts::ARCH
        })
        .map(|(_, version, _, _, platform, sha256)| {
            let artifact = format!("embedded-postgres-binaries-{platform}");
            Archive {
                version: (*version).to_owned(),
                platform: (*platform).to_owned(),
                sha256: (*sha256).to_owned(),
                maven_path: format!(
                    "io/zonky/test/postgres/{artifact}/{version}/{artifact}-{version}.jar"
                ),
            }
        })
}

/// The bytes of zonky's archive of this major version for this machine
/// (the jar itself, not unpacked), kept in the per-user cache beside the
/// unpacked binaries: fetched from Maven Central once, checked against the
/// SHA-256 pinned above, and read from the cache after. For the tests of
/// the local loop's download, which serve it from a mirror of the
/// harness's own. Fails the test when it cannot be had.
pub fn archive_bytes(major: u32) -> Vec<u8> {
    let archive = archive_of(major).unwrap_or_else(|| {
        panic!(
            "the harness knows no archive of Postgres {major} for {} {}",
            std::env::consts::OS,
            std::env::consts::ARCH
        )
    });
    let cache = cache_dir().unwrap_or_else(|problem| panic!("{problem}"));
    let file = cache.join(
        archive
            .maven_path
            .rsplit('/')
            .next()
            .unwrap_or("postgres.jar"),
    );
    if let Ok(bytes) = fs::read(&file)
        && sha256_hex(&bytes) == archive.sha256
    {
        return bytes;
    }
    let url = format!("{MAVEN_CENTRAL}/{}", archive.maven_path);
    eprintln!(
        "blackbox: downloading the Postgres archive once, from {url}, to {}",
        file.display()
    );
    let bytes = fetch_archive(MAVEN_CENTRAL, &archive, &DOWNLOAD_PAUSES)
        .unwrap_or_else(|problem| panic!("{problem}"));
    fs::create_dir_all(&cache)
        .unwrap_or_else(|e| panic!("cannot create the cache {}: {e}", cache.display()));
    let partial = cache.join(format!(".archive-{}-{}", std::process::id(), unique()));
    fs::write(&partial, &bytes)
        .unwrap_or_else(|e| panic!("cannot write {}: {e}", partial.display()));
    if fs::rename(&partial, &file).is_err() {
        drop(fs::remove_file(&partial));
    }
    bytes
}

/// How many tries one download of the harness makes in all (CONTRACT.md:
/// "four tries in all").
pub const DOWNLOAD_TRIES: usize = 4;

/// The pauses between the tries of the harness's own downloads: two, four
/// and eight seconds.
pub const DOWNLOAD_PAUSES: [Duration; 3] = [
    Duration::from_secs(2),
    Duration::from_secs(4),
    Duration::from_secs(8),
];

/// Why one try of a download did not bring a file that may be used.
enum Failed {
    /// It did not bring the file (the connection failed or was cut, the
    /// time limit passed, the status was not 200): tried again.
    Again(String),
    /// It brought one, and it is wrong (larger than the limit): never
    /// tried again.
    Wrong(String),
}

/// One try: `GET url` within [`DOWNLOAD_TIMEOUT`], at most `limit` bytes.
fn fetch_once(url: &str, limit: u64) -> Result<Vec<u8>, Failed> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(DOWNLOAD_TIMEOUT))
        .build()
        .into();
    let mut response = agent
        .get(url)
        .call()
        .map_err(|e| Failed::Again(e.to_string()))?;
    let status = response.status().as_u16();
    if status != 200 {
        return Err(Failed::Again(format!("http status: {status}")));
    }
    response
        .body_mut()
        .with_config()
        .limit(limit)
        .read_to_vec()
        .map_err(|e| match e {
            ureq::Error::BodyExceedsLimit(_) => Failed::Wrong(format!(
                "larger than the limit of {limit} bytes: refusing it"
            )),
            other => Failed::Again(other.to_string()),
        })
}

/// Downloads `url` (at most `limit` bytes) and hands it to `check`. A try
/// that does not bring the file is said on standard error, with the address
/// and what happened, and tried again after the next of `pauses` (the
/// harness's callers give [`DOWNLOAD_PAUSES`]; the last is kept if there
/// are fewer), [`DOWNLOAD_TRIES`] tries in all; then it fails with the last
/// failure and the number of tries. A file over the limit, or one `check`
/// refuses (its words are the failure), fails at once, never tried again.
pub fn download(
    url: &str,
    limit: u64,
    pauses: &[Duration],
    check: impl Fn(&[u8]) -> Result<(), String>,
) -> Result<Vec<u8>, String> {
    let mut last = String::new();
    for attempt in 1..=DOWNLOAD_TRIES {
        match fetch_once(url, limit) {
            Ok(bytes) => {
                check(&bytes)?;
                return Ok(bytes);
            }
            Err(Failed::Wrong(problem)) => return Err(format!("cannot download {url}: {problem}")),
            Err(Failed::Again(problem)) => {
                if attempt < DOWNLOAD_TRIES {
                    let pause = pauses
                        .get(attempt - 1)
                        .or_else(|| pauses.last())
                        .copied()
                        .unwrap_or(Duration::ZERO);
                    eprintln!(
                        "blackbox: try {attempt} of {DOWNLOAD_TRIES} to download {url} failed: {problem}; trying again in {pause:?}"
                    );
                    thread::sleep(pause);
                } else {
                    eprintln!(
                        "blackbox: try {attempt} of {DOWNLOAD_TRIES} to download {url} failed: {problem}"
                    );
                }
                last = problem;
            }
        }
    }
    Err(format!(
        "cannot download {url}: {last} ({DOWNLOAD_TRIES} tries)"
    ))
}

/// Writes each program of `bin` again through
/// [`crate::program::copy_program`]: the unpack wrote them in this process,
/// and a child another thread forked meanwhile may still hold one open for
/// writing, so that starting it would be "Text file busy". The copies were
/// never open in this process.
fn programs_written_by_a_child(bin: &Path) -> Result<(), String> {
    // Listed first: the copies are renamed into this folder.
    let programs: Vec<PathBuf> = fs::read_dir(bin)
        .map_err(|e| format!("cannot list {}: {e}", bin.display()))?
        .map(|entry| entry.map(|e| e.path()))
        .collect::<Result<_, _>>()
        .map_err(|e| format!("cannot list {}: {e}", bin.display()))?;
    for path in programs {
        if fs::symlink_metadata(&path).is_ok_and(|m| m.is_file()) {
            crate::program::copy_program(&path, &path)?;
        }
    }
    Ok(())
}

/// Unpacks zonky's jar: a zip holding one `.txz`, a tar compressed with xz.
fn unpack(archive: &[u8], into: &Path) -> Result<(), String> {
    let mut jar = zip::ZipArchive::new(Cursor::new(archive))
        .map_err(|e| format!("the downloaded archive is not a zip: {e}"))?;
    let name = jar
        .file_names()
        .filter_map(Result::ok)
        .find(|name| name.ends_with(".txz"))
        .map(|name| name.into_owned())
        .ok_or("the downloaded archive holds no .txz")?;
    let entry = jar
        .by_name(&name)
        .map_err(|e| format!("cannot read {name} in the archive: {e}"))?;
    let mut txz = Vec::new();
    entry
        .take(MAX_ARCHIVE_BYTES)
        .read_to_end(&mut txz)
        .map_err(|e| format!("cannot read {name} in the archive: {e}"))?;
    fs::create_dir_all(into).map_err(|e| format!("cannot create {}: {e}", into.display()))?;
    let mut tar = tar::Archive::new(liblzma::read::XzDecoder::new(Cursor::new(txz)));
    tar.set_preserve_permissions(true);
    tar.unpack(into)
        .map_err(|e| format!("cannot unpack {name} into {}: {e}", into.display()))
}

/// A number no other call in this process returns, mixed with the clock so
/// that names differ between processes too.
fn unique() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or_default();
    format!("{n}-{nanos}")
}

/// The superuser's password: random per instance, and never printed by the
/// harness (AGENTS.md, Rust rule 9). Tests read it with [`Password::expose`]
/// to check that the program never prints it either.
#[derive(Clone)]
pub struct Password(String);

impl Password {
    fn random() -> Self {
        use std::hash::{BuildHasher, Hasher};
        let mut text = String::from("pw");
        for round in 0..3_u64 {
            let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
            hasher.write_u64(round);
            hasher.write(unique().as_bytes());
            hasher.write_u32(std::process::id());
            text.push_str(&format!("{:016x}", hasher.finish()));
        }
        Self(text)
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Password {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Password(<not shown>)")
    }
}

/// The process that stops the server and removes its directory once the
/// test process is gone (see the module's documentation).
struct Guardian {
    /// Closing this tells the guardian to clean up.
    stdin: Option<ChildStdin>,
    child: Child,
}

/// The guardian's script: ignore the signals a Ctrl-C or a group kill sends,
/// wait for standard input to close, then stop the server and remove the
/// directory. Paths are passed as arguments, never pasted into the script.
const GUARDIAN_SCRIPT: &str = r#"trap '' INT TERM HUP
while read -r _ignored; do :; done
"$1" stop -D "$2" -m immediate -w -t 15 >/dev/null 2>&1
rm -rf -- "$3""#;

impl Guardian {
    fn spawn(pg_ctl: &Path, data: &Path, root: &Path) -> Result<Self, String> {
        let mut child = Command::new("sh")
            .arg("-c")
            .arg(GUARDIAN_SCRIPT)
            .arg("vm-blackbox-postgres-guardian")
            .arg(pg_ctl)
            .arg(data)
            .arg(root)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("cannot start the guardian of the test Postgres (sh): {e}"))?;
        let stdin = child.stdin.take();
        Ok(Self { stdin, child })
    }

    /// Tells the guardian to clean up now, and waits for it a bounded time.
    fn release(&mut self) {
        drop(self.stdin.take());
        let ended = poll_until(
            STOP_TIMEOUT,
            Duration::from_millis(10),
            || matches!(self.child.try_wait(), Ok(Some(_))),
            |ended| *ended,
        );
        if ended {
            return;
        }
        drop(self.child.kill());
        drop(self.child.wait());
    }
}

/// A Postgres server of the harness's own.
pub struct PrivatePostgres {
    root: PathBuf,
    data: PathBuf,
    port: u16,
    /// A second loopback address it also listens on, if any.
    also_on: Option<Ipv4Addr>,
    password: Password,
    binaries: &'static Binaries,
    server: Option<Child>,
    guardian: Option<Guardian>,
    /// How long `initdb` and the start took, for the report.
    pub initdb_took: Duration,
    pub start_took: Duration,
}

impl fmt::Debug for PrivatePostgres {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PrivatePostgres")
            .field("root", &self.root)
            .field("port", &self.port)
            .finish_non_exhaustive()
    }
}

/// Where an instance's files go: memory (`/dev/shm`) when the machine has
/// it, else the temporary directory. On a disk, the instance's writes wait
/// behind whatever else is being written out, and right after a large build
/// that made the first connections to it take seconds: `vibe serve` then gave
/// up at start ("opening a connection took longer than 5000 ms").
fn scratch_dir() -> PathBuf {
    let memory = Path::new("/dev/shm");
    if memory.is_dir() {
        memory.to_path_buf()
    } else {
        std::env::temp_dir()
    }
}

impl PrivatePostgres {
    /// Runs `initdb` into a new directory under the system temp directory
    /// and starts the server on a free 127.0.0.1 port. It listens on no
    /// Unix socket and only on loopback.
    pub fn start() -> Result<Self, String> {
        Self::start_also_on(None)
    }

    /// As [`PrivatePostgres::start`], listening also on this second loopback
    /// address (on Linux all of 127.0.0.0/8 is loopback).
    pub fn start_also_on(also_on: Option<Ipv4Addr>) -> Result<Self, String> {
        Self::start_from(binaries(), also_on)
    }

    /// An instance of the Postgres 17 of [`other_binaries`], on its own data
    /// folder and port, with a superuser as the harness's own instance has.
    /// It is the test's to stop: dropping it stops it, also when the test
    /// fails.
    pub fn start_other_version() -> Result<Self, String> {
        Self::start_from(other_binaries(), None)
    }

    fn start_from(binaries: &'static Binaries, also_on: Option<Ipv4Addr>) -> Result<Self, String> {
        let root = scratch_dir().join(format!(
            "vm-blackbox-pg-{}-{}",
            std::process::id(),
            unique()
        ));
        create_private_dir(&root)?;
        let data = root.join("data");
        let mut postgres = Self {
            root,
            data,
            port: 0,
            also_on,
            password: Password::random(),
            binaries,
            server: None,
            guardian: None,
            initdb_took: Duration::ZERO,
            start_took: Duration::ZERO,
        };
        // From here on, dropping `postgres` cleans up whatever was made.
        postgres.guardian = Some(Guardian::spawn(
            &binaries.pg_ctl(),
            &postgres.data,
            &postgres.root,
        )?);
        postgres.initdb()?;
        postgres.serve()?;
        Ok(postgres)
    }

    fn initdb(&mut self) -> Result<(), String> {
        let password_file = self.root.join("superuser-password");
        write_private_file(&password_file, self.password.expose())?;
        let began = Instant::now();
        let mut command = Command::new(self.binaries.initdb());
        command
            .arg("-D")
            .arg(&self.data)
            .arg("-U")
            .arg(SUPERUSER)
            .arg(format!("--pwfile={}", password_file.display()))
            .args([
                "-A",
                "scram-sha-256",
                "-E",
                "UTF8",
                "--no-locale",
                "--no-sync",
            ]);
        let finished = run_to_exit(command, INITDB_TIMEOUT)?;
        drop(fs::remove_file(&password_file));
        self.initdb_took = began.elapsed();
        if finished.status.is_some_and(|s| s.success()) {
            Ok(())
        } else {
            Err(format!(
                "initdb failed ({}):\n{}\n{}",
                finished.status_text(),
                finished.stdout,
                finished.stderr
            ))
        }
    }

    fn serve(&mut self) -> Result<(), String> {
        self.serve_at(None)
    }

    /// Starts the server again on its own data and its own port after
    /// [`PrivatePostgres::stop`]: what a program that lost its Postgres
    /// finds when it comes back.
    pub fn start_again(&mut self) -> Result<(), String> {
        if self.server.is_some() {
            return Ok(());
        }
        self.serve_at(Some(self.port))
    }

    fn serve_at(&mut self, fixed: Option<u16>) -> Result<(), String> {
        let log_path = self.root.join("postgres.log");
        let began = Instant::now();
        let mut last_problem = String::new();
        for _ in 0..PORT_ATTEMPTS {
            let port = match fixed {
                Some(port) => port,
                None => free_port()?,
            };
            let log = fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&log_path)
                .map_err(|e| format!("cannot open {}: {e}", log_path.display()))?;
            let log_too = log
                .try_clone()
                .map_err(|e| format!("cannot open {}: {e}", log_path.display()))?;
            let listen = match self.also_on {
                Some(other) => format!("listen_addresses=127.0.0.1,{other}"),
                None => "listen_addresses=127.0.0.1".to_owned(),
            };
            let server = Command::new(self.binaries.postgres())
                .arg("-D")
                .arg(&self.data)
                .arg("-p")
                .arg(port.to_string())
                .arg("-c")
                .arg(listen)
                .args([
                    // Each line of the server's log says which database and
                    // role it is about, so that a test can read what one
                    // database received (statements are logged only for
                    // databases that ask for it: see `shared_database`).
                    "-c",
                    "log_line_prefix=%m [%p] db=%d user=%u: ",
                    "-c",
                    "unix_socket_directories=",
                    "-c",
                    "max_connections=500",
                    "-c",
                    "shared_buffers=64MB",
                    // A throwaway cluster: speed over durability.
                    "-c",
                    "fsync=off",
                    "-c",
                    "synchronous_commit=off",
                    "-c",
                    "full_page_writes=off",
                ])
                .stdin(Stdio::null())
                .stdout(log)
                .stderr(log_too)
                .spawn()
                .map_err(|e| format!("cannot start {}: {e}", self.binaries.postgres().display()))?;
            self.server = Some(server);
            match self.wait_until_ready() {
                Ok(()) => {
                    self.port = port;
                    self.start_took = began.elapsed();
                    return Ok(());
                }
                Err(problem) => {
                    self.stop_server();
                    let log = fs::read_to_string(&log_path).unwrap_or_default();
                    last_problem = format!("{problem}\nits log:\n{log}");
                    if !log.contains("could not bind") && !log.contains("in use") {
                        break;
                    }
                }
            }
        }
        Err(format!("cannot start the test Postgres: {last_problem}"))
    }

    /// Waits until `postmaster.pid` says the server is ready.
    fn wait_until_ready(&mut self) -> Result<(), String> {
        let pid_file = self.data.join("postmaster.pid");
        wait::probe(READY_TIMEOUT, Duration::from_millis(5), || {
            let status = fs::read_to_string(&pid_file).unwrap_or_default();
            if status.lines().nth(7).is_some_and(|l| l.trim() == "ready") {
                return Probe::Done(());
            }
            if let Some(server) = self.server.as_mut()
                && let Ok(Some(exit)) = server.try_wait()
            {
                return Probe::GiveUp(format!("postgres exited ({exit}) before it was ready"));
            }
            Probe::Again(format!("postgres was not ready within {READY_TIMEOUT:?}"))
        })
        .map_err(Missed::seen)
    }

    /// Stops the server now, as abruptly as a crash (`pg_ctl stop -m
    /// immediate`): to show what the program does when its Postgres goes
    /// away.
    pub fn stop(&mut self) {
        self.stop_server();
    }

    fn stop_server(&mut self) {
        let Some(mut server) = self.server.take() else {
            return;
        };
        let mut command = Command::new(self.binaries.pg_ctl());
        command
            .arg("stop")
            .arg("-D")
            .arg(&self.data)
            .args(["-m", "immediate", "-w", "-t", "15"]);
        drop(run_to_exit(command, STOP_TIMEOUT));
        let ended = poll_until(
            STOP_TIMEOUT,
            Duration::from_millis(10),
            || matches!(server.try_wait(), Ok(Some(_))),
            |ended| *ended,
        );
        if ended {
            return;
        }
        drop(server.kill());
        drop(server.wait());
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// The address a client connects to: the second loopback address when
    /// there is one, else 127.0.0.1.
    pub fn host(&self) -> String {
        self.also_on
            .map_or_else(|| "127.0.0.1".to_owned(), |a| a.to_string())
    }

    /// Everything the server has written to its log so far.
    pub fn server_log(&self) -> String {
        let path = self.root.join("postgres.log");
        let bytes = fs::read(&path).unwrap_or_default();
        String::from_utf8_lossy(&bytes).into_owned()
    }

    pub fn password(&self) -> &Password {
        &self.password
    }

    pub fn binaries(&self) -> &'static Binaries {
        self.binaries
    }

    /// The directory under the system temp directory that holds the data.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The superuser's connection address to `database`.
    pub fn url(&self, database: &str) -> String {
        self.url_as(SUPERUSER, self.password.expose(), database)
    }

    /// A connection address to `database` as `role` with `password`.
    pub fn url_as(&self, role: &str, password: &str, database: &str) -> String {
        format!(
            "postgres://{role}:{password}@{}:{}/{database}",
            self.host(),
            self.port
        )
    }

    /// Whether the server is still running.
    pub fn is_running(&mut self) -> bool {
        self.server
            .as_mut()
            .is_some_and(|s| matches!(s.try_wait(), Ok(None)))
    }
}

impl Drop for PrivatePostgres {
    fn drop(&mut self) {
        self.stop_server();
        drop(fs::remove_dir_all(&self.root));
        if let Some(mut guardian) = self.guardian.take() {
            guardian.release();
        }
    }
}

fn create_private_dir(path: &Path) -> Result<(), String> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder
        .create(path)
        .map_err(|e| format!("cannot create {}: {e}", path.display()))
}

fn write_private_file(path: &Path, content: &str) -> Result<(), String> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options
        .open(path)
        .map_err(|e| format!("cannot create {}: {e}", path.display()))?;
    io::Write::write_all(&mut file, content.as_bytes())
        .map_err(|e| format!("cannot write {}: {e}", path.display()))
}

/// A 127.0.0.1 port nothing listens on at this moment, chosen for later
/// from outside the system's own range ([`crate::ports::chosen`]).
pub fn free_port() -> Result<u16, String> {
    crate::ports::chosen()
}

/// The instance all tests of this test binary share. It is never dropped;
/// its guardian stops it when the test process exits.
pub fn shared() -> &'static PrivatePostgres {
    match SHARED.get_or_init(PrivatePostgres::start) {
        Ok(postgres) => postgres,
        Err(problem) => panic!("{problem}"),
    }
}

static SHARED: OnceLock<Result<PrivatePostgres, String>> = OnceLock::new();

/// The instance of [`shared`] if it has been started, without starting
/// it: for failure messages.
pub fn shared_if_started() -> Option<&'static PrivatePostgres> {
    SHARED.get().and_then(|started| started.as_ref().ok())
}

/// A second loopback address that is not 127.0.0.1, if this machine has one
/// (Linux routes all of 127.0.0.0/8 to loopback; macOS by default does not).
/// The instance shared databases live on listens there too, so that their
/// host is a value nothing else the program handles contains.
pub const DISTINCT_LOOPBACK: Ipv4Addr = Ipv4Addr::new(127, 71, 43, 29);

fn distinct_loopback() -> Option<Ipv4Addr> {
    TcpListener::bind((DISTINCT_LOOPBACK, 0))
        .ok()
        .map(|_| DISTINCT_LOOPBACK)
}

/// A second instance for this test binary, where the shared databases the
/// tests register as Resources live: a different port from the platform
/// databases, and on Linux a different host, so that neither appears in
/// anything the program says unless it leaked a Resource's connection.
/// Never dropped; its guardian stops it when the test process exits.
pub fn for_shared_databases() -> &'static PrivatePostgres {
    static OTHER: OnceLock<Result<PrivatePostgres, String>> = OnceLock::new();
    match OTHER.get_or_init(|| PrivatePostgres::start_also_on(distinct_loopback())) {
        Ok(postgres) => postgres,
        Err(problem) => panic!("{problem}"),
    }
}

/// A platform database on the shared Postgres: the name a program is given
/// in `VIBE_DATABASE_URL`. A fresh one does not exist until the program
/// creates it.
#[derive(Clone)]
pub struct Platform {
    name: String,
    url: String,
    role: String,
    log_path: PathBuf,
    superuser_password: Password,
    limited_password: Option<Password>,
    source_cache: std::sync::Arc<crate::source::SourceCache>,
}

impl Platform {
    /// A name no other test of this test binary uses.
    pub fn fresh() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self::named(&format!(
            "vm_platform_{}",
            NEXT.fetch_add(1, Ordering::Relaxed)
        ))
    }

    /// This name, on the shared Postgres, as its superuser.
    pub fn named(name: &str) -> Self {
        Self::on(shared(), name)
    }

    /// This name, on another of the harness's instances, as its superuser.
    pub fn on(postgres: &PrivatePostgres, name: &str) -> Self {
        Self {
            name: name.to_owned(),
            url: postgres.url(name),
            role: SUPERUSER.to_owned(),
            log_path: postgres.root.join("postgres.log"),
            superuser_password: postgres.password().clone(),
            limited_password: None,
            source_cache: std::sync::Arc::new(crate::source::SourceCache::new()),
        }
    }

    /// This name on this instance, reached at `address` instead of at the
    /// instance's own: a harness proxy that stands between a program and its
    /// database ([`crate::outbound_surface::DbProxy`]).
    pub fn on_address(
        postgres: &PrivatePostgres,
        name: &str,
        address: std::net::SocketAddr,
    ) -> Self {
        Self {
            url: format!(
                "postgres://{SUPERUSER}:{}@{}:{}/{name}",
                postgres.password().expose(),
                address.ip(),
                address.port()
            ),
            ..Self::on(postgres, name)
        }
    }

    /// A fresh name on the shared Postgres, for a role of its own that is
    /// not a superuser and may only create databases and roles (`LOGIN
    /// CREATEDB CREATEROLE`): what CONTRACT.md says `VIBE_DATABASE_URL`'s role
    /// needs ("The Application's own database: What it looks like in
    /// Postgres"). The platform database does not exist until the program
    /// creates it.
    pub fn fresh_with_limited_role() -> Self {
        let fresh = Self::fresh();
        let token = unique().replace('-', "_");
        let role = format!("vm_limited_{token}");
        let password = format!("pw-limited-{}", Password::random().expose());
        let superuser = crate::sql::Sql::connect(&shared().url("postgres"))
            .unwrap_or_else(|e| panic!("cannot reach the test Postgres: {e}"));
        superuser.batch(&format!(
            "CREATE ROLE {role} LOGIN CREATEDB CREATEROLE NOSUPERUSER PASSWORD '{password}'"
        ));
        Self {
            url: shared().url_as(&role, &password, &fresh.name),
            limited_password: Some(Password(password)),
            role,
            ..fresh
        }
    }

    /// Read only the last 64 KiB, even if the file grows during the read.
    /// Discard partial lines at both ends before parsing or masking.
    pub(crate) fn log_tail(&self, lines: usize) -> io::Result<String> {
        const BYTES: u64 = 64 * 1024;
        let mut file = fs::File::open(&self.log_path)?;
        let offset = file.metadata()?.len().saturating_sub(BYTES);
        file.seek(SeekFrom::Start(offset))?;
        let mut bytes = Vec::new();
        file.take(BYTES).read_to_end(&mut bytes)?;
        let text = String::from_utf8_lossy(&bytes);
        let mut complete = text.split_terminator('\n');
        if offset != 0 {
            complete.next();
        }
        if !text.ends_with('\n') {
            complete.next_back();
        }
        let tail: Vec<_> = complete
            .rev()
            .filter_map(crate::server_log::diagnostic)
            .take(lines)
            .collect();
        let mut result = String::new();
        for line in tail.into_iter().rev() {
            result.push_str(&line);
            result.push('\n');
        }
        Ok(result)
    }

    pub(crate) fn masked(&self, text: &str) -> String {
        let text = text.replace(self.superuser_password.expose(), "<hidden>");
        match &self.limited_password {
            Some(password) => text.replace(password.expose(), "<hidden>"),
            None => text,
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// The receipt cache of the fixture source helper, scoped to this
    /// platform database and shared by the programs started on it.
    pub(crate) fn source_cache(&self) -> &crate::source::SourceCache {
        &self.source_cache
    }

    /// The guardian removes this with the private Postgres instance. A
    /// restarted server sees the same files, including through a DB proxy.
    pub fn data_home(&self) -> PathBuf {
        self.log_path
            .with_file_name("server-data")
            .join(sha256_hex(self.name.as_bytes()))
    }

    /// The role `VIBE_DATABASE_URL` names: the superuser, or the limited role
    /// of [`Platform::fresh_with_limited_role`].
    pub fn role(&self) -> &str {
        &self.role
    }

    /// The value for `VIBE_DATABASE_URL`. It holds the password: never print it.
    pub fn url(&self) -> &str {
        &self.url
    }
}

impl fmt::Debug for Platform {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Platform({:?})", self.name)
    }
}
