//! The prepared directory stays exclusively claimed until a write is
//! known. Losing an HTTP request can only enqueue the original claim.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;

use super::Changes;
use crate::read_back::{Read, ReadBack, ReadsBack};
use crate::resources::{self, Resource, Resources};
use crate::storage::directory::Prepared;

/// One task, started on the first write. Every pending item owns a
/// different claim on the installation's root, at most directory::CLAIMS.
#[derive(Default)]
pub(super) struct Recovery {
    worker: ReadBack,
    pending: Mutex<VecDeque<Pending>>,
}

pub(super) enum Target {
    Registration,
    Location(Arc<Resource>),
}

struct Pending {
    target: Target,
    prepared: Prepared,
}

enum Attempt {
    Command,
    Recovery,
}

impl Pending {
    /// Even a definitive refusal must not undo a serving backend.
    async fn undo_if_unused(self, changes: &Changes) {
        let installed = changes
            .resources
            .get(self.prepared.name().as_str())
            .and_then(|resource| resource.storage());
        if !installed.is_some_and(|directory| self.prepared.matches(&directory)) {
            self.prepared.undo(&changes.storage.files).await;
        }
    }

    async fn settle(&self, resources: &Resources, attempt: Attempt) -> resources::ReadBack {
        match &self.target {
            Target::Registration => resources.after_registration(self.prepared.name()).await,
            Target::Location(resource) => {
                let deadline = resources::read_back_deadline();
                // Only the command still holds the Resource's write turn.
                match attempt {
                    Attempt::Command => resources.read_back_locked(resource, deadline).await,
                    Attempt::Recovery => resources.read_back(resource, deadline).await,
                }
            }
        }
    }
}

pub(super) struct Writing<'a> {
    changes: &'a Changes,
    pending: Option<Pending>,
}

impl Changes {
    pub(super) fn writing(self: &Arc<Self>, target: Target, prepared: Prepared) -> Writing<'_> {
        self.recovery
            .worker
            .ensure(self, Duration::from_millis(200));
        Writing {
            changes: self,
            pending: Some(Pending { target, prepared }),
        }
    }
}

impl Writing<'_> {
    pub(super) fn published(mut self) {
        drop(self.pending.take());
    }

    /// Wait for a known rollback's cleanup before answering. A cancelled
    /// lookup or an unknown outcome leaves the claim with the guard.
    pub(super) async fn settle_now(self) {
        if let Some(pending) = &self.pending
            && pending
                .settle(&self.changes.resources, Attempt::Command)
                .await
                != resources::ReadBack::Unknown
        {
            self.resolved().await;
        }
    }

    pub(super) async fn resolved(mut self) {
        if let Some(pending) = self.pending.take() {
            pending.undo_if_unused(self.changes).await;
        }
    }
}

impl Drop for Writing<'_> {
    fn drop(&mut self) {
        if let Some(pending) = self.pending.take() {
            let recovery = &self.changes.recovery;
            recovery.pending.lock().push_back(pending);
            recovery.worker.later();
        }
    }
}

impl ReadsBack for Changes {
    async fn read_back(&self) -> Read {
        let Some(pending) = self.recovery.pending.lock().pop_front() else {
            return Read::Done;
        };
        if pending.settle(&self.resources, Attempt::Recovery).await == resources::ReadBack::Unknown
        {
            self.recovery.pending.lock().push_back(pending);
            return Read::Again;
        }
        pending.undo_if_unused(self).await;
        if !self.recovery.pending.lock().is_empty() {
            self.recovery.worker.later();
        }
        Read::Done
    }
}
