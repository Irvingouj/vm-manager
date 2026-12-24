use std::sync::Arc;
use std::sync::atomic::Ordering;

use crate::platform_db::Client;
use tokio::time::Instant;

use crate::log;
use crate::platform_db::{DbError, FromRow, column};

use super::Registry;
use super::rows::ReadBack;
use super::types::ApplicationName;
use super::types::{
    Began, Found, Held, Kept, Lists, ListsWrittenBy, LostWrite, Seen, Serving, Stop, Switch,
};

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
            None => ForRequest::NoSuchApplication,
            Some(Held::Unknown { .. }) => ForRequest::NotKnown,
            Some(Held::Known(kept)) => {
                let stop = {
                    let mut stops = self.stops.lock();
                    match stops.get(name) {
                        Some(stop) => Arc::clone(stop),
                        None => {
                            let stop = Arc::new(Stop::default());
                            stops.insert(Arc::new(name.clone()), Arc::clone(&stop));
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

    /// End the old lifetime even if a concurrent restore has already
    /// committed. A fresh epoch prevents an earlier read from reviving it.
    pub(super) fn invalidate_lifetime(&self, name: &ApplicationName) {
        let mut all = self.held.write();
        if let Some(stop) = self.stops.lock().remove(name) {
            stop.fire();
        }
        all.insert(
            Arc::new(name.clone()),
            Held::Unknown {
                seen: Seen::default(),
                epoch: self.forgotten.fetch_add(1, Ordering::Relaxed),
            },
        );
    }

    /// After memory's disabled state of `name` changed (`switch`), with
    /// [`Registry::held`] written: a disable fires the Application's
    /// [`Stop`]; an enable leaves a fired one behind, so that the next
    /// request gets a new one.
    fn settle_stop(&self, name: &ApplicationName, switch: Switch) {
        let mut stops = self.stops.lock();
        if switch == Switch::Disable {
            if let Some(stop) = stops.get(name) {
                stop.fire();
            }
        } else if stops.get(name).is_some_and(|stop| stop.is_stopped()) {
            stops.remove(name);
        }
    }

    /// The Application `name` as memory has it: no round trip, and the
    /// lock is held for the lookup alone.
    pub fn find(&self, name: &ApplicationName) -> Found {
        match self.held.read().get(name) {
            None => Found::NoSuchApplication,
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
            None => Began::Nothing(self.forgotten.load(Ordering::Relaxed)),
            Some(Held::Known(_)) => Began::Known,
            Some(Held::Unknown { epoch, .. }) => Began::Unknown(*epoch),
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
            if let (Some(Held::Unknown { epoch, .. }), Began::Unknown(at)) = (all.get(name), began)
                && *epoch == at
            {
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
                        "SELECT id FROM applications WHERE expires_at IS NULL AND name = $1 FOR SHARE NOWAIT",
                        &[&name.as_str()],
                    )
                    .await?;
                let Some(found) = found else {
                    return Ok(None);
                };
                let id: i64 = column(&found, "id")?;
                let row = transaction
                    .query_one(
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
                         WHERE a.id = $1",
                        &[&id],
                    )
                    .await?;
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

    /// Puts into memory the lists a creation (`created`) or a change
    /// committed: over lists of a lower generation; over a forgotten
    /// Application it only raises `seen`, since a lost write may have gone
    /// further. An Application memory does not hold that was not just
    /// created (its creation's answer was lost) is held as not known: its
    /// serving Version is read back at a request.
    pub(super) fn install_lists(&self, name: &ApplicationName, lists: Lists, by: ListsWrittenBy) {
        let mut all = self.held.write();
        match all.get_mut(name) {
            None => {
                let held = if let ListsWrittenBy::Creation(id) = by {
                    Held::Known(Arc::new(Kept {
                        id,
                        lists: Arc::new(lists),
                        serving: None,
                        serving_generation: 0,
                        disabled: false,
                        disabled_generation: 0,
                    }))
                } else {
                    Held::Unknown {
                        seen: Seen {
                            lists: lists.generation,
                            ..Seen::default()
                        },
                        epoch: self.forgotten.fetch_add(1, Ordering::Relaxed),
                    }
                };
                all.insert(Arc::new(name.clone()), held);
            }
            Some(Held::Known(kept)) => {
                if kept.lists.generation < lists.generation {
                    *kept = Arc::new(kept.with_lists(lists));
                }
            }
            Some(Held::Unknown { seen, .. }) => {
                seen.lists = seen.lists.max(lists.generation);
            }
        }
    }

    /// A lost creation can leave memory empty. Establish the read-back
    /// obligation while the writer still holds the Application row lock:
    /// a late COMMIT reply alone must never reclaim a released name.
    pub(super) fn before_serving_commit(&self, name: &ApplicationName, id: i64) {
        let mut all = self.held.write();
        let mut seen = match all.get(name) {
            Some(Held::Known(_)) => return,
            Some(Held::Unknown { seen, .. }) if seen.id.is_none_or(|at| at == id) => *seen,
            _ => Seen::default(),
        };
        // A read that saw absence before creation must not remove this
        // entry after the Version has committed.
        seen.id = Some(id);
        let epoch = self.forgotten.fetch_add(1, Ordering::Relaxed);
        all.insert(Arc::new(name.clone()), Held::Unknown { seen, epoch });
    }

    /// Generations order writes only within one Application. A forgotten
    /// entry can inherit a minimum generation only for the same id.
    pub(super) fn install_serving(
        &self,
        name: &ApplicationName,
        serving: Serving,
        generation: i64,
    ) {
        let Some(id) = serving.declared.application_id else {
            return;
        };
        let mut all = self.held.write();
        match all.get_mut(name) {
            Some(Held::Known(kept)) => {
                if id == kept.id && kept.serving_generation < generation {
                    *kept = Arc::new(Kept {
                        id: kept.id,
                        lists: Arc::clone(&kept.lists),
                        serving: Some(Arc::new(serving)),
                        serving_generation: generation,
                        disabled: kept.disabled,
                        disabled_generation: kept.disabled_generation,
                    });
                }
            }
            Some(Held::Unknown { seen, .. }) if seen.id == Some(id) => {
                seen.serving = seen.serving.max(generation);
            }
            Some(Held::Unknown { .. }) | None => {}
        }
    }

    /// Puts into memory whether `name` is disabled, as a disable or an
    /// enable committed it at `generation`: over a lower generation; over a
    /// forgotten Application it raises `seen`. Whatever memory holds, a
    /// disable of a higher generation fires the Application's [`Stop`] (the
    /// requests in flight hold it) and an enable takes a fired one away. An
    /// Application memory does not hold is held as not known.
    pub(super) fn install_disabled(&self, name: &ApplicationName, switch: Switch, generation: i64) {
        let mut all = self.held.write();
        match all.get_mut(name) {
            None => {
                let seen = Seen {
                    disabled: generation,
                    ..Seen::default()
                };
                let epoch = self.forgotten.fetch_add(1, Ordering::Relaxed);
                all.insert(Arc::new(name.clone()), Held::Unknown { seen, epoch });
                // Requests begun while it was known hold its stop.
                self.settle_stop(name, switch);
            }
            Some(Held::Known(kept)) => {
                if kept.disabled_generation < generation {
                    *kept = Arc::new(Kept {
                        id: kept.id,
                        lists: Arc::clone(&kept.lists),
                        serving: kept.serving.as_ref().map(Arc::clone),
                        serving_generation: kept.serving_generation,
                        disabled: switch == Switch::Disable,
                        disabled_generation: generation,
                    });
                    self.settle_stop(name, switch);
                }
            }
            Some(Held::Unknown { seen, .. }) => {
                // Not known now, but requests begun while it was known are
                // in flight with its stop: a disable stops them at once. An
                // enable takes a fired stop away, so that the requests after
                // the read-back get a new one (as the read-back's own
                // install does). An earlier generation, installed late,
                // changes nothing.
                if seen.disabled < generation {
                    seen.disabled = generation;
                    self.settle_stop(name, switch);
                }
            }
        }
    }

    /// Puts what a request's read-back read into memory: over a forgotten
    /// Application only when it was forgotten before the read began, and
    /// what was read is at least of the generations reported since; never
    /// over one memory knows (its writes keep it).
    fn install_read(&self, name: &ApplicationName, kept: Kept, began: Began) {
        let mut all = self.held.write();
        let switch = if kept.disabled {
            Switch::Disable
        } else {
            Switch::Enable
        };
        match all.get_mut(name) {
            None => {
                // The same absence can follow a deletion while this read
                // was in flight. Discard the snapshot across invalidation.
                if let Began::Nothing(at) = began
                    && self.forgotten.load(Ordering::Relaxed) == at
                {
                    all.insert(Arc::new(name.clone()), Held::Known(Arc::new(kept)));
                    self.settle_stop(name, switch);
                }
            }
            Some(Held::Known(_)) => {}
            Some(held @ Held::Unknown { .. }) => {
                if let (Held::Unknown { seen, epoch }, Began::Unknown(at)) = (&*held, began)
                    && *epoch == at
                    && seen.lists <= kept.lists.generation
                    && (seen.id != Some(kept.id) || seen.serving <= kept.serving_generation)
                    && seen.disabled <= kept.disabled_generation
                {
                    *held = Held::Known(Arc::new(kept));
                    self.settle_stop(name, switch);
                }
            }
        }
    }

    /// After a write whose answer was lost: it may still be made (its
    /// commit on its way), so the Application is forgotten at once, with
    /// nothing read first that could be earlier than it; requests read it
    /// back once it is settled. A name memory does not hold is held as not
    /// known only when the database has the Application ([`LostWrite::OfExisting`]: it was
    /// found there before the write); a lost creation adds nothing.
    pub(super) fn after_lost(&self, name: &ApplicationName, lost: LostWrite) {
        let mut all = self.held.write();
        if let LostWrite::Serving(id) = lost {
            match all.get(name) {
                None => return,
                Some(Held::Known(kept)) if kept.id != id => return,
                Some(Held::Unknown { seen, .. }) if seen.id != Some(id) => return,
                _ => {}
            }
        }
        let epoch = self.forgotten.fetch_add(1, Ordering::Relaxed);
        match all.get_mut(name) {
            Some(held) => {
                let seen = match held {
                    Held::Known(kept) => Seen {
                        id: Some(kept.id),
                        lists: kept.lists.generation,
                        serving: kept.serving_generation,
                        disabled: kept.disabled_generation,
                    },
                    Held::Unknown { seen, .. } => *seen,
                };
                *held = Held::Unknown { seen, epoch };
            }
            None if lost == LostWrite::OfExisting => {
                let seen = Seen::default();
                all.insert(Arc::new(name.clone()), Held::Unknown { seen, epoch });
            }
            None => {}
        }
        drop(all);
        log::report(&super::ApplicationUnknown::of_one(name.as_str()));
    }
}
