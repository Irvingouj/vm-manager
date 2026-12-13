//! One decision for both sources, before HTTP body handling or a Job start.

use std::sync::Arc;

use tokio_postgres::error::SqlState;

use super::Ingress;
use crate::app_logs::Collected;
use crate::gateway::Transactions;
use crate::jobs::Origin;
use crate::log;
use crate::platform_groups::Reach;
use crate::registry::{ApplicationName, ForRequest, Found, Serving, Stop};
use crate::request_id::RequestId;
use crate::resources::read_back_deadline;
use crate::runner::InFlight;
use crate::user::User;

pub(super) enum Refusal {
    Missing,
    Unknown,
    NotShared,
    Disabled,
}

/// Pins this Version and its stop signal across a durable Job start.
pub(super) struct Admitted {
    pub(super) serving: Arc<Serving>,
    stop: Arc<Stop>,
}

impl Ingress {
    pub(super) async fn admit(
        &self,
        name: &ApplicationName,
        user: &User,
    ) -> Result<Admitted, Refusal> {
        // All the readings share one limit, from the first.
        let mut deadline = None;
        let ForRequest {
            mut found,
            mut stop,
        } = self.registry.find_for_request(name);
        if matches!(found, Found::NotKnown) {
            let until = *deadline.get_or_insert_with(read_back_deadline);
            found = match self.registry.read_back(name, until).await {
                // Still not held (a forgetting while it was read): not
                // known, never a guess.
                Ok(_) => {
                    let again = self.registry.find_for_request(name);
                    stop = again.stop;
                    again.found
                }
                Err(error) => {
                    // A write on its way is no failure: it is waited out by
                    // asking again at a later request.
                    if error.code() != Some(&SqlState::LOCK_NOT_AVAILABLE) {
                        log::report(&crate::platform_db::PlatformDatabaseFailed {
                            error: error.to_string(),
                        });
                    }
                    Found::NotKnown
                }
            };
        }
        let kept = match found {
            Found::Known(kept) => kept,
            Found::NotKnown => return Err(Refusal::Unknown),
            Found::NoSuchApplication => return Err(Refusal::Missing),
        };
        // Only someone with access learns that an Application is disabled
        // or that no Version serves. The local run serves every test User.
        if self.decides_opening {
            match kept.opens(user, &self.registry.membership()) {
                Reach::Unknown => return Err(Refusal::Unknown),
                Reach::Out => return Err(Refusal::NotShared),
                Reach::In => {}
            }
        }
        if kept.disabled() {
            return Err(Refusal::Disabled);
        }
        let serving = kept.serving().map(Arc::clone).ok_or(Refusal::Missing)?;
        // The Grants memory does not know on the Resources this Version
        // declares are read back before any of its code runs, so that once a
        // write of them is settled the next request's operations are decided
        // by the Grants the database has. With nothing forgotten this costs
        // one atomic load. Readings not done in time leave those Grants not
        // known: their operations are refused `grants-unknown`.
        if self.resources.any_grants_unknown() {
            let until = *deadline.get_or_insert_with(read_back_deadline);
            for declared in serving.declared.resources.keys() {
                if let Some(resource) = self.resources.get(declared)
                    && !resource.grants_known()
                {
                    self.resources.read_back(&resource, until).await;
                }
            }
        }
        Ok(Admitted {
            serving,
            stop: stop.unwrap_or_default(),
        })
    }
}

pub(super) struct Prepared {
    pub(super) in_flight: Arc<InFlight>,
    pub(super) serving: Arc<Serving>,
}

impl Admitted {
    pub(super) fn prepare(
        self,
        id: &RequestId,
        user: User,
        origin: Origin,
        stated_length: Option<u64>,
    ) -> Prepared {
        let Self { serving, stop } = self;
        let in_flight = Arc::new(InFlight {
            origin,
            request: id.shared(),
            user,
            // Share the name with the pinned Version.
            application: serving.application.clone(),
            version: serving.version,
            declared: Arc::clone(&serving.declared),
            transactions: Transactions::default(),
            collected: Collected::default(),
            bodies: std::sync::Arc::new(crate::storage::bodies::Bodies::default()),
            calls: std::sync::Arc::new(crate::gateway::RequestCalls),
            // The request's stated length: a put of its own body checks
            // the file's bound against it before a byte is read.
            content_length: stated_length,
            streams: std::sync::OnceLock::new(),
            stop,
            fetches: crate::outbound::Turns::default(),
            ends: std::sync::OnceLock::new(),
        });
        Prepared { in_flight, serving }
    }
}
