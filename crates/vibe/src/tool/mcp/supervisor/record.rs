//! The shared control-record codec and in-progress record accumulator for
//! the Linux supervisor parent and child.

use tokio::io::AsyncReadExt;
use tokio::net::unix::OwnedReadHalf;

pub(crate) const STOP_BYTE: u8 = b'S';
const RECORD_LEN: usize = 11;
const RECORD_VERSION: u8 = 1;

/// The CLI's exact wait outcome, or an explicit failure to learn it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CliCompletion {
    Exited { code: i32 },
    Signaled { signal: i32 },
    StartFailed,
    StatusLost,
}

/// Whether the whole owned tree was confirmed finished.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CleanupCompletion {
    Confirmed,
    Failed,
}

/// The normal supervisor exit outcome expected for a terminal record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ExpectedExit {
    Success,
    Failure,
}

impl ExpectedExit {
    pub(crate) fn code(self) -> u8 {
        match self {
            Self::Success => 0,
            Self::Failure => 1,
        }
    }
}

/// One bounded terminal record: the CLI outcome and cleanup outcome.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TerminalRecord {
    pub(crate) cli: CliCompletion,
    pub(crate) cleanup: CleanupCompletion,
}

impl TerminalRecord {
    /// The one source of the supervisor's expected normal exit code:
    /// confirmed cleanup with a normal CLI exit or signal is success; every
    /// other legitimate record (StartFailed, StatusLost, failed cleanup) is
    /// the normal failure code. A signal death or other code does not match.
    pub(crate) fn expected_exit(self) -> ExpectedExit {
        let success = self.cleanup == CleanupCompletion::Confirmed
            && matches!(
                self.cli,
                CliCompletion::Exited { .. } | CliCompletion::Signaled { .. }
            );
        if success {
            ExpectedExit::Success
        } else {
            ExpectedExit::Failure
        }
    }

    pub(crate) fn encode(self) -> [u8; RECORD_LEN] {
        let (cli_tag, value) = match self.cli {
            CliCompletion::Exited { code } => (0_u8, code),
            CliCompletion::Signaled { signal } => (1_u8, signal),
            CliCompletion::StartFailed => (2_u8, 0),
            CliCompletion::StatusLost => (3_u8, 0),
        };
        let cleanup_tag = match self.cleanup {
            CleanupCompletion::Confirmed => 0_u8,
            CleanupCompletion::Failed => 1_u8,
        };
        let [v0, v1, v2, v3] = value.to_le_bytes();
        [
            b'V',
            b'M',
            b'S',
            b'P',
            RECORD_VERSION,
            cli_tag,
            v0,
            v1,
            v2,
            v3,
            cleanup_tag,
        ]
    }

    fn decode(bytes: &[u8; RECORD_LEN]) -> Option<Self> {
        let [
            m0,
            m1,
            m2,
            m3,
            version,
            cli_tag,
            v0,
            v1,
            v2,
            v3,
            cleanup_tag,
        ] = *bytes;
        if [m0, m1, m2, m3] != *b"VMSP" || version != RECORD_VERSION {
            return None;
        }
        let value = i32::from_le_bytes([v0, v1, v2, v3]);
        let cli = match cli_tag {
            0 if (0..=255).contains(&value) => CliCompletion::Exited { code: value },
            1 if value > 0 => CliCompletion::Signaled { signal: value },
            2 if value == 0 => CliCompletion::StartFailed,
            3 if value == 0 => CliCompletion::StatusLost,
            _ => return None,
        };
        let cleanup = match cleanup_tag {
            0 => CleanupCompletion::Confirmed,
            1 => CleanupCompletion::Failed,
            _ => return None,
        };
        Some(Self { cli, cleanup })
    }
}

/// Progress of reading the bounded terminal record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RecordProgress {
    Incomplete,
    Complete(TerminalRecord),
    Failed,
}

/// Persistent partial-record bytes and progress, retained across
/// cancellation and reentry of the parent-side wait loop.
pub(crate) struct RecordBuffer {
    bytes: [u8; RECORD_LEN],
    len: usize,
    progress: RecordProgress,
}

impl RecordBuffer {
    pub(crate) fn new() -> Self {
        Self {
            bytes: [0u8; RECORD_LEN],
            len: 0,
            progress: RecordProgress::Incomplete,
        }
    }

    /// Four bytes of continuation diagnostics, not a secret.
    pub(crate) fn progress(&self) -> RecordProgress {
        self.progress
    }

    /// The CLI status known from a complete record, if any.
    pub(crate) fn status(&self) -> Option<CliCompletion> {
        match self.progress {
            RecordProgress::Complete(record) => Some(record.cli),
            RecordProgress::Incomplete | RecordProgress::Failed => None,
        }
    }

    pub(crate) fn needed_bytes(&self) -> usize {
        if matches!(self.progress, RecordProgress::Incomplete) {
            RECORD_LEN.saturating_sub(self.len)
        } else {
            0
        }
    }

    pub(crate) fn needs_read(&self) -> bool {
        self.needed_bytes() > 0
    }

    /// Accepts one read chunk. A chunk larger than the remaining record or
    /// one that fails to decode marks the record failed.
    pub(crate) fn accept_chunk(&mut self, chunk: &[u8]) {
        if !matches!(self.progress, RecordProgress::Incomplete) {
            return;
        }
        let remaining = RECORD_LEN.saturating_sub(self.len);
        if chunk.len() > remaining {
            self.fail();
            return;
        }
        let end = self.len.saturating_add(chunk.len());
        if end > RECORD_LEN {
            self.fail();
            return;
        }
        let Some(destination) = self.bytes.get_mut(self.len..end) else {
            self.fail();
            return;
        };
        if destination.len() != chunk.len() {
            self.fail();
            return;
        }
        destination.copy_from_slice(chunk);
        self.len = end;
        if self.len == RECORD_LEN {
            self.progress = match TerminalRecord::decode(&self.bytes) {
                Some(record) => RecordProgress::Complete(record),
                None => RecordProgress::Failed,
            };
        }
    }

    /// EOF before the whole record arrived is a missing/truncated record.
    pub(crate) fn end_of_stream(&mut self) {
        if matches!(self.progress, RecordProgress::Incomplete) {
            self.progress = RecordProgress::Failed;
        }
    }

    /// A read error marks an incomplete record failed; a complete record is
    /// kept intact.
    pub(crate) fn read_error(&mut self) {
        if matches!(self.progress, RecordProgress::Incomplete) {
            self.progress = RecordProgress::Failed;
        }
    }

    /// Marks an incomplete record failed after a failed control write,
    /// preserving an already-complete record.
    pub(crate) fn fail_incomplete(&mut self) {
        if matches!(self.progress, RecordProgress::Incomplete) {
            self.progress = RecordProgress::Failed;
        }
    }

    fn fail(&mut self) {
        self.progress = RecordProgress::Failed;
    }

    /// Reads the next bounded piece of the terminal record. Cancellation-safe:
    /// bytes are only accepted after a completed read, in the same poll.
    pub(crate) async fn read_step(&mut self, reader: &mut OwnedReadHalf) {
        let needed = self.needed_bytes();
        if needed == 0 {
            return;
        }
        let mut chunk = [0u8; RECORD_LEN];
        let Some(target) = chunk.get_mut(..needed) else {
            self.fail();
            return;
        };
        match reader.read(target).await {
            Ok(0) => self.end_of_stream(),
            Ok(n) => match chunk.get(..n) {
                Some(part) => self.accept_chunk(part),
                None => self.fail(),
            },
            Err(_) => self.read_error(),
        }
    }
}
