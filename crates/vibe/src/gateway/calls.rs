//! What the program holds of host calls not yet answered
//! (blackbox/CONTRACT.md, "A host call's arguments are bounded"): **one
//! Application 64 MiB, the program 256 MiB**, a call counting from the
//! moment the Gateway takes it until the host has let go of its arguments
//! ("An Application's share of what the program holds"). The request's
//! 16 MiB and 1,024-call limits are held by its engine before arguments are
//! parsed (`crate::engine::RequestCallBounds`).
//!
//! [`RequestCalls`] remains the request's Gateway handle in
//! [`InFlight`](crate::runner::InFlight); [`ProgramCalls`] is the program's,
//! in [`PlatformGateway`](super::PlatformGateway). It is the sole accounting
//! here; the engine's request bounds do not share or mirror it.
//!
//! A call that would pass a bound is answered at once, never waited for,
//! whatever the operation's name: `unavailable` for the Application's
//! share and the program's, each with no Operation log entry and its
//! `host-call` record `refused` with the reason. A refusal for the share writes the program's
//! `share-full` record (`crate::shares`); one for the program's bound
//! writes none. A call within them holds a [`Guard`] that travels **with
//! its arguments**: into the future that waits for an operation's permit,
//! and into the task that runs the operation, which outlives a request
//! that ended. A call the host answers at once (a refusal, a malformed
//! call, an operation it does not know) never holds one: its guard is
//! dropped before the answer leaves
//! [`Gateway::operate`](super::Gateway::operate).
//!
//! The program's counters are protected by one small mutex, taken
//! synchronously to reserve or release bytes, never across an await.

use std::sync::{Arc, Mutex, PoisonError};

use crate::shares::{Bytes, Kind, Mentions};

pub use crate::boundary::{WORD_BYTES, WORD_CALLS};

/// The program: at most this many bytes in the calls not yet answered of
/// all requests.
pub const PROGRAM_BYTES: u64 = 256 * 1024 * 1024;

/// Of them, at most this many for one Application ("An Application's share
/// of what the program holds"); exactly that is taken.
pub const PER_APPLICATION_BYTES: u64 = 64 * 1024 * 1024;

/// What one request holds of its calls not yet answered: their bytes and
/// their count.
#[derive(Default)]
pub struct RequestCalls;

/// What the program holds of the calls not yet answered of all requests,
/// and its 64 MiB for each Application, in one structure behind one lock so
/// that a call is refused for one bound or the other and never takes and
/// gives back a place meanwhile.
pub struct ProgramCalls {
    held: Mutex<Held>,
    mentions: Arc<Mentions>,
}

/// The program's bytes and the bytes each Application holds.
#[derive(Debug)]
struct Held {
    program: u64,
    applications: Bytes,
}

impl ProgramCalls {
    /// The program's 256 MiB, sharing out `mentions` for
    /// `call-arguments`.
    pub fn new(mentions: Arc<Mentions>) -> Self {
        Self {
            held: Mutex::new(Held {
                program: 0,
                applications: Bytes::new(PER_APPLICATION_BYTES),
            }),
            mentions,
        }
    }

    /// Takes `size` bytes of `application`'s share and then of the
    /// program's; `Err` says which had no room. Both are decided under the
    /// one lock, so nothing is taken and given back.
    fn take(&self, application: &Arc<str>, size: u64) -> Result<(), Refused> {
        let refusal = {
            let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
            if !held.applications.would_take(application, size) {
                Some(Refused::Share)
            } else if held.program.saturating_add(size) > PROGRAM_BYTES {
                Some(Refused::Program)
            } else {
                held.program = held.program.saturating_add(size);
                held.applications.take(application, size);
                None
            }
        };
        match refusal {
            None => Ok(()),
            Some(Refused::Share) => {
                // The record is written outside the lock, and only for the
                // share: the Application's own held bytes would pass.
                self.mentions.record(application, Kind::CallArguments);
                Err(Refused::Share)
            }
            Some(Refused::Program) => Err(Refused::Program),
        }
    }

    /// Gives `size` bytes of `application` back: the program's and its
    /// share's, at the moment the call's guard drops.
    fn release(&self, application: &Arc<str>, size: u64) {
        let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        held.program = held.program.saturating_sub(size);
        held.applications.give_back(application, size);
    }
}

/// What taking a call's place in the program came to.
pub enum Took {
    /// The call's place, held until its arguments are let go of.
    Taken(Guard),
    /// The Application's share: answered `unavailable` as the program's
    /// bound is, with the `share-full` record written by the share.
    Share,
    /// The program's: answered `unavailable`.
    Program,
}

/// The precheck's word for the program's.
pub const WORD_PROGRAM: &str = super::vocabulary::FailureKind::Unavailable.word();

/// A call's place among what its request, its Application and the program
/// hold, given back when the host lets go of the call's arguments: the
/// guard travels with them, into the task that runs the operation, so a
/// request that ends first does not free what its operation still reads.
pub struct Guard {
    program: Arc<ProgramCalls>,
    application: Arc<str>,
    bytes: u64,
}

impl RequestCalls {
    /// Takes one call of `size` bytes against the Application's share and
    /// the program's bounds. The request's own limits were decided by its
    /// engine before the arguments were parsed.
    pub fn take(
        self: &Arc<Self>,
        program: &Arc<ProgramCalls>,
        application: &Arc<str>,
        size: u64,
    ) -> Took {
        if let Err(refused) = program.take(application, size) {
            return match refused {
                Refused::Share => Took::Share,
                Refused::Program => Took::Program,
            };
        }
        Took::Taken(Guard {
            program: Arc::clone(program),
            application: Arc::clone(application),
            bytes: size,
        })
    }
}

/// Which bound refused a call whose request's bounds it passed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
enum Refused {
    /// The Application's share.
    #[error("the Application's share is full")]
    Share,
    /// The program's bound.
    #[error("the program's bound is reached")]
    Program,
}

impl Drop for Guard {
    fn drop(&mut self) {
        self.program.release(&self.application, self.bytes);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(name: &str) -> Arc<str> {
        Arc::from(name)
    }

    fn program_calls() -> Arc<ProgramCalls> {
        Arc::new(ProgramCalls::new(Arc::new(Mentions::default())))
    }

    /// Which bound a call of `size` bytes would pass, or `""` when it is
    /// taken (its guard dropped with the call: the place is given back).
    fn would_pass(
        request: &Arc<RequestCalls>,
        program: &Arc<ProgramCalls>,
        application: &Arc<str>,
        size: u64,
    ) -> &'static str {
        match request.take(program, application, size) {
            Took::Taken(_) => "",
            Took::Share => "share",
            Took::Program => "program",
        }
    }

    #[test]
    fn the_program_holds_at_most_256_mib_whichever_request_holds_it() {
        let program = program_calls();
        // 16 requests of 16 MiB each fill the program exactly.
        let guards: Vec<Guard> = (0..16)
            .flat_map(|n| {
                let program = Arc::clone(&program);
                let request = Arc::new(RequestCalls);
                let application: Arc<str> = Arc::from(format!("app-{n}"));
                (0..4).map(
                    move |_| match request.take(&program, &application, 4 * 1024 * 1024) {
                        Took::Taken(guard) => guard,
                        _ => panic!("a holder's call, request {n}"),
                    },
                )
            })
            .collect();
        let request = Arc::new(RequestCalls);
        assert_eq!(
            would_pass(&request, &program, &app("probe"), 1),
            "program",
            "a call one byte over the program's 256 MiB is `unavailable`, whichever request it is of"
        );
        assert_eq!(
            would_pass(&request, &program, &app("probe"), 0),
            "",
            "a call of no bytes fits, as `whoami` must"
        );
        drop(guards);
        assert_eq!(
            would_pass(&request, &program, &app("probe"), 4 * 1024 * 1024),
            "",
            "the program's places are given back when the guards drop"
        );
    }

    #[test]
    fn nothing_is_held_for_a_call_that_would_pass_a_bound() {
        let request = Arc::new(RequestCalls);
        let program = program_calls();
        // The program full: a call that would pass it leaves the
        // request's places as they were — a call of no bytes after it
        // still fits, so it held nothing of its request's.
        let holders: Vec<Guard> = (0..16)
            .flat_map(|n| {
                let program = Arc::clone(&program);
                let other = Arc::new(RequestCalls);
                let application: Arc<str> = Arc::from(format!("app-{n}"));
                (0..4).map(
                    move |_| match other.take(&program, &application, 4 * 1024 * 1024) {
                        Took::Taken(guard) => guard,
                        _ => panic!("a holder's call"),
                    },
                )
            })
            .collect();
        assert_eq!(
            would_pass(&request, &program, &app("probe"), 1024),
            "program"
        );
        assert_eq!(would_pass(&request, &program, &app("probe"), 0), "");
        drop(holders);
        assert_eq!(would_pass(&request, &program, &app("probe"), 1024), "");
    }

    #[test]
    fn an_application_at_its_share_is_refused_by_the_share_and_writes_one_record() {
        let mentions = Arc::new(Mentions::default());
        let program = Arc::new(ProgramCalls::new(Arc::clone(&mentions)));
        let a = app("a");
        // A holds exactly its 64 MiB in four calls of 16 MiB.
        let holders: Vec<Guard> = (0..4)
            .map(
                |_| match Arc::new(RequestCalls).take(&program, &a, 16 * 1024 * 1024) {
                    Took::Taken(guard) => guard,
                    _ => panic!("a call of A within its share"),
                },
            )
            .collect();
        let request = Arc::new(RequestCalls);
        assert!(
            matches!(request.take(&program, &a, 1), Took::Share),
            "A's next byte passes its share, though the program has room"
        );
        assert_eq!(
            mentions.remembered(),
            1,
            "the share refusal writes one record"
        );
        // A second refusal within the minute writes none; another
        // Application is served.
        assert!(matches!(
            Arc::new(RequestCalls).take(&program, &a, 1),
            Took::Share
        ));
        assert_eq!(mentions.remembered(), 1);
        assert!(matches!(
            Arc::new(RequestCalls).take(&program, &app("b"), 1),
            Took::Taken(_)
        ));
        drop(holders);
    }

    #[test]
    fn a_call_past_the_program_within_the_share_is_the_programs_and_writes_no_record() {
        let mentions = Arc::new(Mentions::default());
        let program = Arc::new(ProgramCalls::new(Arc::clone(&mentions)));
        // Four Applications at their 64 MiB exactly fill the program's
        // 256 MiB.
        let mut holders = Vec::new();
        for n in 0..4 {
            let application: Arc<str> = Arc::from(format!("app-{n}"));
            for _ in 0..4 {
                let request = Arc::new(RequestCalls);
                match request.take(&program, &application, 16 * 1024 * 1024) {
                    Took::Taken(guard) => holders.push(guard),
                    _ => panic!("a holder's call within the program"),
                }
            }
        }
        let probe = app("probe");
        let request = Arc::new(RequestCalls);
        assert!(
            matches!(request.take(&program, &probe, 1), Took::Program),
            "the program's 256 MiB are full and the probe is within its share"
        );
        assert_eq!(
            mentions.remembered(),
            0,
            "a refusal for the program's bound writes no `share-full`"
        );
        drop(holders);
    }
}
