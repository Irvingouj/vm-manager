//! Getting the `vibe` binary (CONTRACT.md, "How the tests get the program"),
//! and running it to its exit with a timeout.

use std::ffi::OsStr;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStderr, ChildStdout, Command, ExitStatus, Stdio};
use std::sync::OnceLock;
use std::thread;
use std::time::Duration;

use serde_json::Value;

/// How long building the program may take. The first build of a fresh
/// checkout compiles the execution core; later ones are no-ops.
const BUILD_TIMEOUT: Duration = Duration::from_secs(60 * 60);

/// How long a run that is expected to end by itself may take.
pub const EXIT_TIMEOUT: Duration = Duration::from_secs(15);

/// The most bytes kept from one stream of a program run to its exit.
const MAX_OUTPUT_BYTES: usize = 4 * 1024 * 1024;

/// The `vibe` binary: `VIBE_BIN` when set, otherwise the one `cargo build -p vibe
/// --bin vibe` produces, built once per test binary (cargo makes the builds of
/// several test binaries wait for each other, and all but the first are
/// no-ops).
pub fn vm_binary() -> &'static Path {
    static BINARY: OnceLock<Result<PathBuf, String>> = OnceLock::new();
    match BINARY.get_or_init(find_or_build) {
        Ok(path) => path,
        Err(problem) => panic!("cannot get the vibe program: {problem}"),
    }
}

fn find_or_build() -> Result<PathBuf, String> {
    if let Some(path) = std::env::var_os("VIBE_BIN") {
        let path = PathBuf::from(path);
        return if path.is_file() {
            Ok(path)
        } else {
            Err(format!(
                "VIBE_BIN names {}, which is not a file",
                path.display()
            ))
        };
    }
    let manifest = manifest_dir();
    let workspace = manifest
        .parent()
        .ok_or("the blackbox crate has no parent directory")?;
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let mut command = Command::new(cargo);
    command.current_dir(workspace).args([
        "build",
        "-p",
        "vibe",
        "--bin",
        "vibe",
        "--message-format=json-render-diagnostics",
    ]);
    // Under `cargo test` this process carries the test crate's own
    // `CARGO_PKG_*`, `CARGO_MANIFEST_DIR` and `CARGO_MANIFEST_PATH`. Handed
    // on, they make the build differ from a plain `cargo build -p vibe` and
    // compile ring, rustls, the runtime and vibe again (about 17 seconds,
    // measured 2026-11-29) each time the two kinds of build alternate.
    for (name, _) in std::env::vars_os() {
        let Some(text) = name.to_str() else { continue };
        if text.starts_with("CARGO_PKG_")
            || text == "CARGO_MANIFEST_DIR"
            || text == "CARGO_MANIFEST_PATH"
        {
            command.env_remove(&name);
        }
    }
    let finished = run_to_exit(command, BUILD_TIMEOUT)?;
    if !finished.status.is_some_and(|s| s.success()) {
        return Err(format!(
            "`cargo build -p vibe --bin vibe` failed ({}):\n{}",
            finished.status_text(),
            finished.stderr
        ));
    }
    finished
        .stdout
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|m| m["reason"] == "compiler-artifact" && m["target"]["name"] == "vibe")
        .find_map(|m| m["executable"].as_str().map(PathBuf::from))
        .ok_or_else(|| "cargo built no `vibe` executable".to_owned())
}

/// The `blackbox` crate's directory in the checkout being tested: the value
/// cargo gives the test process at run time, else the one this crate was
/// compiled in. Run time first, so that two checkouts sharing one `target/`
/// each test their own program and fixtures.
pub fn manifest_dir() -> PathBuf {
    std::env::var_os("CARGO_MANIFEST_DIR")
        .filter(|dir| !dir.is_empty())
        .map_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")), PathBuf::from)
}

/// What a program run to its exit left behind.
#[derive(Debug)]
pub struct Finished {
    /// `None` when it had to be killed at the timeout.
    pub status: Option<ExitStatus>,
    pub stdout: String,
    pub stderr: String,
}

impl Finished {
    pub fn status_text(&self) -> String {
        match self.status {
            Some(status) => status.to_string(),
            None => "still running at the timeout, killed".to_owned(),
        }
    }
}

/// What a program run whose raw standard output was kept left behind.
#[derive(Debug)]
pub struct RawFinished {
    /// `None` when it had to be killed at the timeout.
    pub status: Option<ExitStatus>,
    pub stdout: Vec<u8>,
    pub stderr: String,
}

/// Runs `vibe` with these arguments until it exits by itself, killing it at
/// [`EXIT_TIMEOUT`]. `VIBE_DATABASE_URL` is set to `database_url`, or unset
/// when it is `None`, whatever the test's own environment holds.
pub fn run_vm_to_exit<I, S>(args: I, database_url: Option<&str>) -> Finished
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let mut command = Command::new(vm_binary());
    command.args(args).env_remove("VIBE_DATABASE_URL");
    if let Some(url) = database_url {
        command.env("VIBE_DATABASE_URL", url);
    }
    run_to_exit(command, EXIT_TIMEOUT)
        .unwrap_or_else(|problem| panic!("cannot run {}: {problem}", vm_binary().display()))
}

/// Runs `command` with no input until it exits, at most `timeout`, keeping
/// a bounded amount of its output.
pub fn run_to_exit(command: Command, timeout: Duration) -> Result<Finished, String> {
    run_with_input(command, Stdio::null(), timeout)
}

/// As `run_to_exit`, with a fixture file as standard input.
pub fn run_with_input(
    command: Command,
    input: Stdio,
    timeout: Duration,
) -> Result<Finished, String> {
    let (status, stdout, stderr) = run_with_drains(command, input, timeout, drain, drain)?;
    Ok(Finished {
        status,
        stdout,
        stderr,
    })
}

/// As `run_with_input`, but keeps standard output as exact raw bytes and
/// fails if it is larger than [`MAX_OUTPUT_BYTES`], draining the pipes to
/// their ends and waiting for the child before returning.
pub fn run_with_input_raw_stdout(
    command: Command,
    input: Stdio,
    timeout: Duration,
) -> Result<RawFinished, String> {
    let (status, stdout, stderr) = run_with_drains(command, input, timeout, drain_raw, drain)?;
    if stdout.exceeded {
        return Err(format!(
            "raw standard output exceeded the {MAX_OUTPUT_BYTES}-byte limit; refusing to truncate binary output"
        ));
    }
    Ok(RawFinished {
        status,
        stdout: stdout.bytes,
        stderr,
    })
}

fn run_with_drains<O, E>(
    mut command: Command,
    input: Stdio,
    timeout: Duration,
    drain_stdout: impl FnOnce(ChildStdout) -> thread::JoinHandle<O>,
    drain_stderr: impl FnOnce(ChildStderr) -> thread::JoinHandle<E>,
) -> Result<(Option<ExitStatus>, O, E), String>
where
    O: Default + Send + 'static,
    E: Default + Send + 'static,
{
    let mut child = command
        .stdin(input)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot start {command:?}: {e}"))?;
    let stdout = child.stdout.take().map(drain_stdout);
    let stderr = child.stderr.take().map(drain_stderr);
    // The rig's memory cap, for as long as the program runs.
    let watch = crate::memory_cap::Watch::start(child.id());
    let status = wait_with_timeout(&mut child, timeout);
    drop(watch);
    let stdout = stdout
        .map(|reader| reader.join().unwrap_or_default())
        .unwrap_or_default();
    let stderr = stderr
        .map(|reader| reader.join().unwrap_or_default())
        .unwrap_or_default();
    Ok((status, stdout, stderr))
}

/// Waits for `child` to exit, at most `timeout`; kills it after that.
pub(crate) fn wait_with_timeout(child: &mut Child, timeout: Duration) -> Option<ExitStatus> {
    let ended = crate::wait::within(timeout, Duration::from_millis(10), || {
        child.try_wait().ok().flatten().ok_or(())
    });
    if ended.is_err() {
        drop(child.kill());
        drop(child.wait());
    }
    ended.ok()
}

#[derive(Default)]
struct DrainedRaw {
    bytes: Vec<u8>,
    exceeded: bool,
}

/// Reads a stream to its end on a thread, keeping the first
/// [`MAX_OUTPUT_BYTES`], noting whether more bytes followed, and discarding
/// the rest so the writer never blocks.
fn drain_with<T: Send + 'static>(
    mut stream: impl Read + Send + 'static,
    finish: impl FnOnce(Vec<u8>, bool) -> T + Send + 'static,
) -> thread::JoinHandle<T> {
    thread::spawn(move || {
        let mut kept = Vec::new();
        let mut exceeded = false;
        let mut chunk = [0_u8; 8192];
        loop {
            match stream.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let room = MAX_OUTPUT_BYTES.saturating_sub(kept.len());
                    if n > room {
                        exceeded = true;
                    }
                    kept.extend_from_slice(chunk.get(..n.min(room)).unwrap_or_default());
                }
            }
        }
        finish(kept, exceeded)
    })
}

/// Reads a stream to its end on a thread, keeping at most
/// [`MAX_OUTPUT_BYTES`] and discarding the rest so the writer never blocks.
pub(crate) fn drain(stream: impl Read + Send + 'static) -> thread::JoinHandle<String> {
    drain_with(stream, |kept, _| {
        String::from_utf8_lossy(&kept).into_owned()
    })
}

fn drain_raw(stream: impl Read + Send + 'static) -> thread::JoinHandle<DrainedRaw> {
    drain_with(stream, |bytes, exceeded| DrainedRaw { bytes, exceeded })
}

/// How long `cp` may take to write one program of the harness's.
const COPY_TIMEOUT: Duration = Duration::from_secs(120);

/// Writes `bytes` to `path` as a program (mode `0755`) that can be started
/// at once by this process, its children or the program under test,
/// without "Text file busy" (CONTRACT.md, "The local run on a busy machine:
/// The harness").
///
/// The race it closes: a file this process holds open for writing is
/// inherited by every child another thread forks at that moment, until
/// that child's `exec` closes it (the descriptor is close-on-exec); a start
/// of the file meanwhile is `ETXTBSY`. So the program is never opened for
/// writing by this process: the bytes go to a file beside it that is
/// never started, a `cp` of the harness's (a child, whose descriptors no
/// other child inherits) writes the program under a name of its own, and
/// that is renamed into place. A rename and a `chmod` open nothing.
pub fn write_program(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let source = beside(path, "source")?;
    std::fs::write(&source, bytes)
        .map_err(|e| format!("cannot write {}: {e}", source.display()))?;
    let copied = copy_program(&source, path);
    drop(std::fs::remove_file(&source));
    copied
}

/// Copies the program `from` to `to` (mode `0755`), as
/// [`write_program`] writes one: through a `cp` child, under a name of its
/// own, renamed into place, so that `to` is never open for writing in this
/// process. A program that was at `to` is replaced, not written over (one
/// still running is not disturbed).
pub fn copy_program(from: &Path, to: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    let partial = beside(to, "partial")?;
    let mut command = Command::new("cp");
    command.arg("--").arg(from).arg(&partial);
    let finished = run_to_exit(command, COPY_TIMEOUT)?;
    let done = if finished.status.is_some_and(|s| s.success()) {
        std::fs::set_permissions(&partial, std::fs::Permissions::from_mode(0o755))
            .map_err(|e| format!("cannot make {} executable: {e}", partial.display()))
            .and_then(|()| {
                std::fs::rename(&partial, to).map_err(|e| {
                    format!(
                        "cannot rename {} to {}: {e}",
                        partial.display(),
                        to.display()
                    )
                })
            })
    } else {
        Err(format!(
            "`cp {} {}` ended {}: {}",
            from.display(),
            partial.display(),
            finished.status_text(),
            finished.stderr
        ))
    };
    if done.is_err() {
        drop(std::fs::remove_file(&partial));
    }
    done
}

/// A name beside `path`, in the same folder, that no other call of this
/// process (nor another process) gives: `.<name>.<what>-<pid>-<n>`.
fn beside(path: &Path, what: &str) -> Result<PathBuf, String> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let name = path
        .file_name()
        .ok_or_else(|| format!("{} names no file", path.display()))?
        .to_string_lossy();
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    Ok(path.with_file_name(format!(".{name}.{what}-{}-{n}", std::process::id())))
}
