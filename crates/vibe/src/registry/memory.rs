use std::sync::Arc;
use std::sync::atomic::Ordering;

use crate::platform_db::Client;
use tokio::time::Instant;

use crate::log;
use crate::platform_db::{DbError, FromRow, column};

use super::Registry;
use super::rows::ReadBack;
use super::types::ApplicationName;
use super::types::{Found, Held, Kept, Lists, Seen, Serving, Stop, Switch};

#[derive(Default)]
pub(super) struct Requests {
    stop: Arc<Stop>,
    // An enable can replace the stop while COMMIT's reply is in flight.
    deletion: Option<Arc<Deletion>>,
}

/// Restore preserves the id. Each deletion has its own Arc identity.
pub(super) struct Deletion {
    pub(super) id: i64,
}

/// What [`Registry::find_for_request`] answers: the Application as memory
/// knows it, and its [`Stop`] when memory knows it.
pub enum ForRequest<'a> {
    Known { kept: Known<'a>, stop: Arc<Stop> },
    NotKnown,
    NoSuchApplication,
}

/// Only the registry can pair its issuer with a Version. The snapshot
/// comes from the same lookup as its lists and stop signal.
pub struct Known<'a> {
    kept: Arc<Kept>,
    log_counts: Option<Arc<super::LogCounts>>,
    issuer: &'a crate::serving::Issuer,
}

impl<'a> Known<'a> {
    pub(crate) fn into_log_counts(self) -> Option<Arc<super::LogCounts>> {
        self.log_counts
    }

    pub fn entry(&self) -> &Kept {
        &self.kept
    }

    pub(crate) fn select(&self) -> Option<crate::serving::Selection<'a>> {
        self.kept
            .serving()
            .map(|serving| self.issuer.select(serving))
    }
}

impl Registry {
    /// [`Registry::find`], with the Application's [`Stop`] when memory
    /// knows it: both read under one lock, so that a disable put into
    /// memory after this fires the one answered.
    pub fn find_for_request(&self, name: &ApplicationName) -> ForRequest<'_> {
        let all = self.held.read();
        match all.get(name) {
            None | Some(Held::Creating(_)) => ForRequest::NoSuchApplication,
            Some(Held::Unknown { .. }) => ForRequest::NotKnown,
            Some(Held::Known(kept)) => {
                let stop = {
                    let mut requests = self.requests.lock();
                    match requests.get(name) {
                        Some(current) => Arc::clone(&current.stop),
                        None => {
                            let current = Requests::default();
                            let stop = Arc::clone(&current.stop);
                            requests.insert(Arc::new(name.clone()), current);
                            stop
                        }
                    }
                };
                let log_counts = kept.serving().and_then(|version| {
                    let id = version.declared.application_id?;
                    let mut counts = self.log_counts.lock();
                    Some(Arc::clone(counts.entry(id).or_insert_with(|| {
                        Arc::new(super::LogCounts {
                            id,
                            queue_drops: Default::default(),
                            writer: Default::default(),
                        })
                    })))
                });
                ForRequest::Known {
                    kept: Known {
                        log_counts,
                        kept: Arc::clone(kept),
                        issuer: &self.issuer,
                    },
                    stop,
                }
            }
        }
    }

    /// The INSERT owns the name until COMMIT. Its marker lasts only until
    /// the answer, cancellation, or a writer that has locked the new row.
    pub(super) fn creating(&self, name: &ApplicationName, id: i64) {
        let mut all = self.held.write();
        self.end_requests(name);
        all.insert(Arc::new(name.clone()), Held::Creating(id));
    }

    pub(super) fn finish_creation(&self, name: &ApplicationName, id: i64, lists: Option<Lists>) {
        let mut all = self.held.write();
        if !matches!(all.get(name), Some(Held::Creating(at)) if *at == id) {
            return;
        }
        let Some(lists) = lists else {
            all.remove(name);
            drop(all);
            log::report(&super::ApplicationUnknown::of_one(name.as_str()));
            return;
        };
        let kept = Kept {
            id,
            lists: Arc::new(lists),
            serving: None,
            serving_generation: 0,
            disabled: false,
            disabled_generation: 0,
        };
        all.insert(Arc::new(name.clone()), Held::Known(Arc::new(kept)));
    }

    /// Called under the registry write lock before replacing a lifetime.
    fn end_requests(&self, name: &ApplicationName) {
        if let Some(current) = self.requests.lock().remove(name) {
            current.stop.fire();
        }
    }

    pub(super) fn retire_snapshot(&self, name: &ApplicationName, id: i64) {
        let mut all = self.held.write();
        if all.get(name).is_some_and(|held| held.id() == id) {
            self.end_requests(name);
            all.remove(name);
        }
    }

    /// A restore owns the deleted row. Invalidate even if the deletion's
    /// reply has yet to arrive. Read-back locks deleted rows too, so it
    /// cannot observe absence until the restore has settled.
    pub(super) fn restoring(&self, name: &ApplicationName, id: i64) {
        let mut all = self.held.write();
        self.end_requests(name);
        all.insert(
            Arc::new(name.clone()),
            self.unknown(Seen {
                id,
                ..Seen::default()
            }),
        );
    }

    /// Register under the live row lock, without interrupting requests.
    /// Restore takes the same row lock and ends this lifetime before COMMIT.
    pub(super) fn deleting(&self, name: &ApplicationName, deletion: &Arc<Deletion>) {
        let mut all = self.held.write();
        self.ensure_snapshot(&mut all, name, deletion.id);
        let mut requests = self.requests.lock();
        let current = requests.entry(Arc::new(name.clone())).or_default();
        current.deletion = Some(Arc::clone(deletion));
    }

    pub(super) fn deleted(
        &self,
        name: &ApplicationName,
        deletion: &Arc<Deletion>,
        outcome: DeleteOutcome,
    ) {
        let mut all = self.held.write();
        let Some(held) = all.get_mut(name).filter(|held| held.id() == deletion.id) else {
            return;
        };
        let current = self
            .requests
            .lock()
            .get(name)
            .and_then(|requests| requests.deletion.as_ref())
            .is_some_and(|pending| Arc::ptr_eq(pending, deletion));
        if !current {
            return;
        }
        self.end_requests(name);
        match outcome {
            DeleteOutcome::Committed => {
                all.remove(name);
            }
            DeleteOutcome::Unconfirmed => {
                *held = self.unknown(Seen {
                    id: deletion.id,
                    ..Seen::default()
                });
            }
        }
    }

    /// After memory's disabled state of `name` changed (`switch`), with
    /// [`Registry::held`] written: a disable fires the Application's
    /// [`Stop`]; an enable replaces a fired one for the next request.
    fn settle_stop(&self, name: &ApplicationName, switch: Switch) {
        let mut requests = self.requests.lock();
        let Some(current) = requests.get_mut(name) else {
            return;
        };
        if switch == Switch::Disable {
            current.stop.fire();
        } else if current.stop.is_stopped() {
            current.stop = Arc::default();
        }
    }

    /// The Application `name` as memory has it: no round trip, and the
    /// lock is held for the lookup alone.
    pub fn find(&self, name: &ApplicationName) -> Found {
        match self.held.read().get(name) {
            None | Some(Held::Creating(_)) => Found::NoSuchApplication,
            Some(Held::Unknown { .. }) => Found::NotKnown,
            Some(Held::Known(kept)) => Found::Known(Arc::clone(kept)),
        }
    }

    /// Whether `name` may be served: memory knows it to have a serving
    /// Version, or does not know it now (it is read back at its request).
    pub fn may_serve(&self, name: &ApplicationName) -> bool {
        match self.find(name) {
            Found::Known(kept) => kept.serving.is_some(),
            Found::NotKnown => true,
            Found::NoSuchApplication => false,
        }
    }

    /// Reads `name` back from the platform database into memory, for a
    /// request that found it not known. `false` when there is no such
    /// Application. Never waits for the platform database: at most
    /// [`crate::resources::READ_BACKS`] readings at once in the program
    /// (one more is refused at once), done by `deadline` (the request's,
    /// shared by all its readings), and refused at once while a write of it
    /// is on its way (the row is locked).
    pub async fn read_back(
        &self,
        name: &ApplicationName,
        deadline: Instant,
    ) -> Result<bool, DbError> {
        let Ok(_permit) = self.reading_back.try_acquire() else {
            return Err(DbError::unexpected("too many read-backs at once"));
        };
        let began = match self.held.read().get(name) {
            None | Some(Held::Creating(_)) => return Ok(false),
            Some(Held::Known(_)) => return Ok(true),
            Some(Held::Unknown { epoch, .. }) => *epoch,
        };
        let read = tokio::time::timeout_at(deadline, self.kept_of(name))
            .await
            .map_err(|_| {
                DbError::timed_out(
                    "reading an Application back",
                    crate::resources::READ_BACK_WAIT,
                )
            })?;
        let Some(kept) = read? else {
            let mut all = self.held.write();
            if let Some(Held::Unknown { epoch, .. }) = all.get(name)
                && *epoch == began
            {
                self.end_requests(name);
                all.remove(name);
            }
            return Ok(false);
        };
        self.install_read(name, kept, began);
        Ok(true)
    }

    /// `name` from the platform database, never earlier than a write of
    /// it: in one transaction, the Application's row share lock taken
    /// without waiting (`NOWAIT`: a write holds the row's lock until its
    /// commit is done, so while one is on its way this fails at once with
    /// `lock_not_available`), then, in a second statement whose snapshot
    /// is after the lock was got, the generations, the serving Version
    /// with its bundle, and the entries of both lists. `None` for no such
    /// Application.
    async fn kept_of(&self, name: &ApplicationName) -> Result<Option<Kept>, DbError> {
        let row = self
            .database
            .pool()
            .run(async |client: &mut Client| {
                let transaction = client.transaction().await?;
                // Row locks only: nothing of this transaction must last, so
                // its commit need not wait to be flushed or replicated.
                transaction
                    .batch_execute("SET LOCAL synchronous_commit = off")
                    .await?;
                let found = transaction
                    .query_opt(
                        "SELECT id FROM applications WHERE name = $1 FOR SHARE NOWAIT",
                        &[&name.as_str()],
                    )
                    .await?;
                let Some(found) = found else {
                    return Ok(None);
                };
                let id: i64 = column(&found, "id")?;
                let row = transaction
                    .query_opt(
                        "SELECT a.lists_generation, a.serving_generation,
                                a.id AS serving_id, a.private_by_id, v.number AS serving_number, v.not_found AS serving_not_found,
                                v.bundle AS serving_bundle,
                                v.declared_access AS serving_declared_access,
                                (SELECT coalesce(jsonb_agg(jsonb_build_object(
                                            'kind', e.kind, 'name', e.name) ORDER BY e.id),
                                          '[]'::jsonb)
                                   FROM application_entries e
                                  WHERE e.application_id = a.id) AS entries,
                                a.disabled_at IS NOT NULL AS disabled, a.disabled_generation
                         FROM applications a
                         LEFT JOIN versions v ON v.application_id = a.id
                                             AND v.number = a.serving_version
                         WHERE a.id = $1 AND a.expires_at IS NULL",
                        &[&id],
                    )
                    .await?;
                let Some(row) = row else { return Ok(None) };
                let mut files = super::static_files::serving_files(&transaction, &[id]).await?;
                transaction.commit().await?;
                Ok(Some((row, files.remove(&id).unwrap_or_default())))
            })
            .await?;
        let Some((row, files)) = row else {
            return Ok(None);
        };
        Ok(Some(ReadBack::from_row(&row)?.into_kept(name, files)))
    }

    fn unknown(&self, seen: Seen) -> Held {
        Held::Unknown {
            seen,
            epoch: self.forgotten.fetch_add(1, Ordering::Relaxed),
        }
    }

    /// Only a writer holding the live row lock can establish an obligation
    /// after a lost or delayed creation. Replies alone cannot add entries.
    pub(super) fn before_commit(&self, name: &ApplicationName, id: i64) {
        self.ensure_snapshot(&mut self.held.write(), name, id);
    }

    fn ensure_snapshot(
        &self,
        all: &mut std::collections::HashMap<Arc<ApplicationName>, Held>,
        name: &ApplicationName,
        id: i64,
    ) {
        match all.get(name) {
            Some(Held::Known(kept)) if kept.id == id => return,
            Some(Held::Unknown { seen, .. }) if seen.id == id => return,
            _ => {}
        }
        self.end_requests(name);
        all.insert(
            Arc::new(name.clone()),
            self.unknown(Seen {
                id,
                ..Seen::default()
            }),
        );
    }

    /// Generations are comparable only within one Application. A late
    /// answer cannot install over a replacement or its read-back obligation.
    fn publish(&self, name: &ApplicationName, id: i64, update: impl FnOnce(&mut Held)) {
        let mut all = self.held.write();
        if let Some(held) = all.get_mut(name).filter(|held| held.id() == id) {
            update(held);
        }
    }

    pub(super) fn install_lists(&self, name: &ApplicationName, id: i64, lists: Lists) {
        self.publish(name, id, |held| match held {
            Held::Known(kept) if kept.lists.generation < lists.generation => {
                *kept = Arc::new(kept.with_lists(lists));
            }
            Held::Unknown { seen, .. } => seen.lists = seen.lists.max(lists.generation),
            _ => {}
        });
    }

    pub(super) fn install_serving(
        &self,
        name: &ApplicationName,
        serving: Serving,
        generation: i64,
    ) {
        let Some(id) = serving.declared.application_id else {
            return;
        };
        self.publish(name, id, |held| match held {
            Held::Known(kept) if kept.serving_generation < generation => {
                *kept = Arc::new(Kept {
                    lists: Arc::clone(&kept.lists),
                    serving: Some(Arc::new(serving)),
                    serving_generation: generation,
                    ..**kept
                });
            }
            Held::Unknown { seen, .. } => seen.serving = seen.serving.max(generation),
            _ => {}
        });
    }

    pub(super) fn install_disabled(
        &self,
        name: &ApplicationName,
        id: i64,
        switch: Switch,
        generation: i64,
    ) {
        self.publish(name, id, |held| {
            match held {
                Held::Known(kept) if kept.disabled_generation < generation => {
                    *kept = Arc::new(Kept {
                        lists: Arc::clone(&kept.lists),
                        serving: kept.serving.as_ref().map(Arc::clone),
                        disabled: switch == Switch::Disable,
                        disabled_generation: generation,
                        ..**kept
                    });
                }
                Held::Unknown { seen, .. } if seen.disabled < generation => {
                    seen.disabled = generation
                }
                _ => return,
            }
            // Requests begun before a lost write still hold this stop.
            self.settle_stop(name, switch);
        });
    }

    fn install_read(&self, name: &ApplicationName, kept: Kept, began: u64) {
        self.publish(name, kept.id, |held| {
            if let Held::Unknown { seen, epoch } = held
                && *epoch == began
                && seen.lists <= kept.lists.generation
                && seen.serving <= kept.serving_generation
                && seen.disabled <= kept.disabled_generation
            {
                self.settle_stop(
                    name,
                    if kept.disabled {
                        Switch::Disable
                    } else {
                        Switch::Enable
                    },
                );
                *held = Held::Known(Arc::new(kept));
            }
        });
    }

    pub(super) fn after_lost(&self, name: &ApplicationName, id: i64) {
        let mut all = self.held.write();
        let Some(held) = all.get_mut(name).filter(|held| held.id() == id) else {
            return;
        };
        let seen = match held {
            Held::Known(kept) => Seen {
                id,
                lists: kept.lists.generation,
                serving: kept.serving_generation,
                disabled: kept.disabled_generation,
            },
            Held::Unknown { seen, .. } => *seen,
            Held::Creating(_) => return,
        };
        *held = self.unknown(seen);
        drop(all);
        log::report(&super::ApplicationUnknown::of_one(name.as_str()));
    }
}

#[derive(Clone, Copy)]
pub(super) enum DeleteOutcome {
    Committed,
    Unconfirmed,
}

impl Held {
    fn id(&self) -> i64 {
        match self {
            Self::Creating(id) => *id,
            Self::Known(kept) => kept.id,
            Self::Unknown { seen, .. } => seen.id,
        }
    }
}
