//! Job submission takes available places immediately. A Job does not
//! wait in the queue of operations that can run on a Resource.

use super::accounting::Immediate;
use super::{
    Args, Decision, Failed, Guard, InFlight, Operations, Refusal, Said, call_unavailable, malformed,
};
use crate::platform_db::PlatformDatabase;
use crate::registry::Registry;
use std::sync::{Arc, Weak};

pub(crate) struct JobSubmission {
    pub(crate) database: Arc<PlatformDatabase>,
    pub(crate) registry: Weak<Registry>,
}

impl JobSubmission {
    pub(super) fn enqueue(
        &self,
        operations: &Operations,
        flight: &Arc<InFlight>,
        args: Args,
        held: Guard,
    ) -> Decision {
        use crate::jobs::{Decision as Submitted, Origin, Queue};
        let authority = match flight.facts.origin {
            Origin::Foreground(authority) => authority,
            Origin::Load => return Decision::refused(&Refusal::no_request()),
            Origin::Local => {
                return malformed("a local run cannot enqueue a Job on the installation");
            }
            Origin::Job => return malformed("a Job cannot enqueue another Job"),
        };
        let Some(input) = args.enqueue() else {
            return malformed("give a Job name and JSON payload");
        };
        if !flight.facts.declared.jobs.contains(&input.name) {
            return malformed("the Version did not declare this Job");
        }
        let (Some(registry), Some(place)) = (
            self.registry.upgrade(),
            operations.try_place(Immediate::Job(&flight.facts.application)),
        ) else {
            return call_unavailable();
        };
        let database = Arc::clone(&self.database);
        let flight = Arc::clone(flight);
        Decision::pending(None, async move {
            let _guards = (held, place);
            if flight.stop.is_stopped() {
                return Said::refusal(&Refusal::application_disabled());
            }
            let queue = Queue {
                database: &database,
                registry: &registry,
            };
            match queue
                .submit(
                    &flight.facts.application,
                    &flight.facts.user,
                    authority,
                    input,
                )
                .await
            {
                Ok(Submitted::Accepted(job)) => Said::enqueued(&job.id),
                Ok(Submitted::Invalid | Submitted::NotAllowed | Submitted::Missing) => {
                    Failed::malformed("give a declared Job name and at most 16 KiB of JSON").into()
                }
                _ => Failed::unavailable().into(),
            }
        })
    }
}
