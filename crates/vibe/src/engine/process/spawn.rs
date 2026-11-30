//! How the program starts an engine process: its own executable in
//! production, a stand-in in a test. The seam of ADR 0024, "How it is built".

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;

use tokio::io::{AsyncRead, AsyncWrite};

use crate::application_name::ApplicationName;

/// Starts an engine process for an Application.
pub(crate) trait Spawner: Send + Sync + 'static {
    /// Starts the process. Needs a runtime: the production spawner registers
    /// the child with it.
    fn spawn(&self, application: &ApplicationName) -> Result<Spawned, SpawnError>;
}

/// A process that exists, and the program's ends of what leads to it.
pub(crate) struct Spawned {
    /// The operating system's id of the process.
    pub process: u32,
    /// The program's end of the requests channel (the child's standard input).
    pub requests: Box<dyn Channel>,
    /// The program's end of the operations channel (the child's standard output).
    pub operations: Box<dyn Channel>,
    /// What the child writes to standard error.
    pub said: Box<dyn AsyncRead + Send + Unpin>,
    pub child: Box<dyn Child>,
}

/// One of the two channels: bytes both ways.
pub(crate) trait Channel: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> Channel for T {}

/// The process itself: ended through this and nothing else (never by a
/// process id that was kept).
pub(crate) trait Child: Send {
    /// Ends the process and its process group. May be called more than once.
    fn end(&mut self);
    /// Resolves when the process has ended, with how it ended.
    fn ended(&mut self) -> Pin<Box<dyn Future<Output = Exit> + Send + '_>>;
}

/// How a process ended, as the system gave it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Exit {
    Code(i32),
    Signal(i32),
}

/// Why no process could be started.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub(crate) enum SpawnError {
    #[error("the program's executable was not found")]
    NotFound,
    #[error("the program may not start its executable")]
    Permission,
    #[error("the system has no room for another process")]
    Resources,
    #[error("the engine process could not be started")]
    Other,
}

words! {
    /// Why no process could be started, as the program's log says it.
    SpawnWord {
        NotFound => "not-found",
        Permission => "permission",
        Resources => "resources",
        Other => "other",
    }
}

impl SpawnError {
    /// The word the program's log says (rule 12).
    pub(crate) fn word(self) -> SpawnWord {
        match self {
            Self::NotFound => SpawnWord::NotFound,
            Self::Permission => SpawnWord::Permission,
            Self::Resources => SpawnWord::Resources,
            Self::Other => SpawnWord::Other,
        }
    }

    fn of(error: &std::io::Error) -> Self {
        use rustix::io::Errno;
        if let Some(raw) = error.raw_os_error() {
            let errno = Errno::from_raw_os_error(raw);
            if errno == Errno::NOENT {
                return Self::NotFound;
            }
            if errno == Errno::ACCESS || errno == Errno::PERM {
                return Self::Permission;
            }
            if [Errno::AGAIN, Errno::NOMEM, Errno::MFILE, Errno::NFILE].contains(&errno) {
                return Self::Resources;
            }
        }
        match error.kind() {
            std::io::ErrorKind::NotFound => Self::NotFound,
            std::io::ErrorKind::PermissionDenied => Self::Permission,
            std::io::ErrorKind::OutOfMemory | std::io::ErrorKind::WouldBlock => Self::Resources,
            _ => Self::Other,
        }
    }
}

/// The program's own executable, started as an engine process.
pub(crate) struct ProgramSpawner {
    executable: PathBuf,
}

impl ProgramSpawner {
    pub(crate) fn new(executable: PathBuf) -> Self {
        Self { executable }
    }
}

impl Spawner for ProgramSpawner {
    #[cfg(unix)]
    fn spawn(&self, _application: &ApplicationName) -> Result<Spawned, SpawnError> {
        use std::os::fd::OwnedFd;
        use std::process::Stdio;

        use tokio::net::UnixStream;

        // The two channels are socket pairs: the program keeps one end of
        // each, the child gets the other as its standard input and output.
        let (program_requests, child_requests) =
            UnixStream::pair().map_err(|error| SpawnError::of(&error))?;
        let (program_operations, child_operations) =
            UnixStream::pair().map_err(|error| SpawnError::of(&error))?;
        let child_requests: OwnedFd = child_requests
            .into_std()
            .map_err(|error| SpawnError::of(&error))?
            .into();
        let child_operations: OwnedFd = child_operations
            .into_std()
            .map_err(|error| SpawnError::of(&error))?
            .into();

        let mut child = tokio::process::Command::new(&self.executable)
            .arg(crate::engine::ENGINE_ARGUMENT)
            .env_clear()
            .current_dir("/")
            .process_group(0)
            .kill_on_drop(true)
            .stdin(Stdio::from(child_requests))
            .stdout(Stdio::from(child_operations))
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| SpawnError::of(&error))?;
        let process = child.id().ok_or(SpawnError::Other)?;
        let said = child.stderr.take().ok_or(SpawnError::Other)?;
        Ok(Spawned {
            process,
            requests: Box::new(program_requests),
            operations: Box::new(program_operations),
            said: Box::new(said),
            child: Box::new(ProgramChild {
                child,
                group: i32::try_from(process)
                    .ok()
                    .and_then(rustix::process::Pid::from_raw),
                reaped: false,
            }),
        })
    }

    #[cfg(not(unix))]
    fn spawn(&self, _application: &ApplicationName) -> Result<Spawned, SpawnError> {
        let _executable = &self.executable;
        Err(SpawnError::Other)
    }
}

/// The child of the program's own executable, the leader of a process group
/// of its own.
#[cfg(unix)]
struct ProgramChild {
    child: tokio::process::Child,
    /// The group (the child's own process id); `None` if the id does not fit.
    group: Option<rustix::process::Pid>,
    /// The child has been waited for: its id may be used by another process
    /// now, and is never signalled again.
    reaped: bool,
}

#[cfg(unix)]
impl Child for ProgramChild {
    fn end(&mut self) {
        if self.reaped {
            return;
        }
        if let Some(group) = self.group {
            // A group that no longer exists is not a failure here.
            let _ended = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
        }
    }

    fn ended(&mut self) -> Pin<Box<dyn Future<Output = Exit> + Send + '_>> {
        use std::os::unix::process::ExitStatusExt;

        Box::pin(async move {
            let status = self.child.wait().await;
            self.reaped = status.is_ok();
            match status {
                Ok(status) => match (status.code(), status.signal()) {
                    (Some(code), _) => Exit::Code(code),
                    (None, Some(signal)) => Exit::Signal(signal),
                    (None, None) => Exit::Code(-1),
                },
                Err(_) => Exit::Code(-1),
            }
        })
    }
}

#[cfg(unix)]
impl Drop for ProgramChild {
    fn drop(&mut self) {
        self.end();
    }
}
