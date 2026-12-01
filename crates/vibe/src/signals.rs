//! The signals that end a run of the program or of the tool, and the one place
//! that listens for them (Rust rules 13 and 14: a known library does a known
//! job; here it is `tokio::signal::unix`).
//!
//! A [`Signals`] is made inside a runtime that has the signal driver
//! (`enable_all`). From the moment it is made a signal that comes is held until
//! [`Signals::next`] asks for it, so one that comes before the first wait is not
//! lost. Dropping the value gives the signals back to the system.

use std::future::poll_fn;
use std::task::Poll;

use tokio::signal::unix::{Signal, SignalKind, signal};

words! {
    /// A signal that ends a run, by its name as the tool says it in a
    /// message.
    Stop {
        /// `SIGINT`: Ctrl-C at a terminal.
        Interrupt => "SIGINT",
        /// `SIGTERM`: the system asks the program to stop.
        Terminate => "SIGTERM",
        /// `SIGHUP`: the terminal went away.
        Hangup => "SIGHUP",
    }
}

impl Stop {
    fn kind(self) -> SignalKind {
        match self {
            Self::Interrupt => SignalKind::interrupt(),
            Self::Terminate => SignalKind::terminate(),
            Self::Hangup => SignalKind::hangup(),
        }
    }
}

/// The signals could not be listened for.
#[derive(Debug, thiserror::Error)]
#[error("cannot listen for {name}: {source}")]
pub struct ListenError {
    name: &'static str,
    source: std::io::Error,
}

/// A listener for some of the ending signals.
pub struct Signals {
    listening: Vec<(Stop, Signal)>,
}

impl Signals {
    /// Starts listening for `endings`. Needs a runtime with the signal driver.
    pub fn listen(endings: &[Stop]) -> Result<Self, ListenError> {
        let mut listening = Vec::with_capacity(endings.len());
        for ending in endings {
            let signal = signal(ending.kind()).map_err(|source| ListenError {
                name: ending.word(),
                source,
            })?;
            listening.push((*ending, signal));
        }
        Ok(Self { listening })
    }

    /// Waits for the next signal. With none to listen for, never returns.
    pub async fn next(&mut self) -> Stop {
        poll_fn(|context| {
            for (ending, signal) in &mut self.listening {
                if signal.poll_recv(context).is_ready() {
                    return Poll::Ready(*ending);
                }
            }
            Poll::Pending
        })
        .await
    }
}
