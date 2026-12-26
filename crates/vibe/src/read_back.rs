//! Reading a table back into memory after a write whose answer was lost
//! (blackbox/CONTRACT.md, "A write whose answer is lost"): one task for the
//! table, started by the first write and owned by what holds the table in
//! memory, that reads the whole table again and again until it has an
//! answer, each time it is asked. The outbound list (crate::outbound), the
//! limits (crate::limits) and the retention period (crate::retention) hold
//! their tables this way; what each does with a lost answer meanwhile is
//! its own (the list forgets the entry, a limit and the period stay what
//! they were). A write holds [`Unsettled`] so that a write dropped before
//! its answer asks for the table to be read back.

use std::future::Future;
use std::sync::{Arc, Weak};
use std::time::Duration;

use parking_lot::Mutex;
use tokio::sync::mpsc;

use crate::task::OwnedTask;

/// How one attempt at reading the table back went.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Read {
    /// Memory is what the table held.
    Done,
    /// The table could not be read: tried again after the pause.
    Again,
}

/// What holds a table in memory and can read it back whole.
pub trait ReadsBack: Send + Sync + 'static {
    /// One attempt at reading the whole table into memory, within its own
    /// time bound.
    fn read_back(&self) -> impl Future<Output = Read> + Send;
}

/// The read-back of one table: the request already made of it, and the task
/// that serves every request. Declared in its owner before what the task
/// reads, so that the task is ended first when the owner is dropped.
#[derive(Default)]
pub struct ReadBack {
    inner: Mutex<Inner>,
}

#[derive(Default)]
struct Inner {
    /// The task that reads the table back ends with what owns it (rule 6).
    /// Declared first: it is aborted before `ask` is dropped.
    task: Option<OwnedTask>,
    /// A request is waiting, or one will be sent: `try_send` on a full
    /// channel leaves one there, which the task reads once its attempt is
    /// over.
    ask: Option<mpsc::Sender<()>>,
}

impl ReadBack {
    /// Starts the one read-back task of `owner` if it is not started yet.
    /// Called on entering a write (inside the runtime), so that asking for a
    /// read-back never spawns: a guard dropped anywhere only signals. The
    /// task holds `owner` weakly: it ends when the owner is gone, and
    /// between two attempts it holds nothing of it. `pause` is the wait
    /// between two attempts while the table cannot be read.
    pub fn ensure<T: ReadsBack>(&self, owner: &Arc<T>, pause: Duration) {
        let mut inner = self.inner.lock();
        if inner.task.is_none() {
            let (ask, mut asked) = mpsc::channel(1);
            let owner: Weak<T> = Arc::downgrade(owner);
            inner.task = Some(OwnedTask::spawn(async move {
                while asked.recv().await.is_some() {
                    loop {
                        let Some(held) = owner.upgrade() else {
                            return;
                        };
                        let read = held.read_back().await;
                        // Neither the task nor a pause holds the owner.
                        drop(held);
                        if read == Read::Done {
                            break;
                        }
                        tokio::time::sleep(pause).await;
                    }
                }
            }));
            inner.ask = Some(ask);
        }
    }

    /// Asks the one read-back task to read the whole table into memory.
    /// Asked again while it runs, the task reads once more after the attempt
    /// under way: a call made after memory was changed is served by a read
    /// that starts after that. It only signals (a channel of one): it spawns
    /// nothing and may be called from a `Drop` in any context.
    pub fn later(&self) {
        let inner = self.inner.lock();
        if let Some(ask) = &inner.ask {
            // A full channel already holds a request the task reads after
            // its attempt under way.
            match ask.try_send(()) {
                Ok(()) => {}
                Err(_) => {
                    // A request is waiting already: it is served next.
                }
            }
        }
    }
}

/// A write whose answer has not come: held across the write, it asks for the
/// table to be read back if dropped before [`Unsettled::settle`]. Settling
/// consumes it once the write's outcome is known, so memory is decided by
/// its answer and no read-back is asked for.
pub struct Unsettled<'a> {
    read_back: &'a ReadBack,
    state: Settling,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Settling {
    Open,
    Settled,
}

impl<'a> Unsettled<'a> {
    /// Guards one write of the table `read_back` belongs to.
    pub fn new(read_back: &'a ReadBack) -> Self {
        Self {
            read_back,
            state: Settling::Open,
        }
    }

    /// The write has an answer, or its failure asks for a read-back itself:
    /// dropping this asks for nothing.
    pub fn settle(mut self) {
        self.state = Settling::Settled;
    }
}

impl Drop for Unsettled<'_> {
    fn drop(&mut self) {
        if self.state == Settling::Open {
            self.read_back.later();
        }
    }
}
