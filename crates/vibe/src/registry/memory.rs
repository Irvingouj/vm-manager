use std::sync::atomic::Ordering;
use std::sync::{Arc, PoisonError};

use tokio::time::Instant;
use tokio_postgres::Client;

use crate::log;
use crate::platform_db::{DbError, column};

use super::Registry;
use super::rows::serving_at;
use super::types::{Began, Found, Held, Kept, Lists, Named, Seen, Serving, Stop};

impl Registry {
    /// [`Registry::find`], with the Application's [`Stop`] when memory
    /// knows it: both read under one lock, so that a disable put into
    /// memory after this fires the one answered.
    pub fn find_for_request(&self, name: &str) -> (Found, Option<Arc<Stop>>) {
        let all = self.held.read().unwrap_or_else(PoisonError::into_inner);
        match all.get(name) {
            None => (Found::NoSuchApplication, None),
            Some(Held::Unknown { .. }) => (Found::NotKnown, None),
            Some(Held::Known(kept)) => {
                let stop = {
                    let mut stops = self.stops.lock().unwrap_or_else(PoisonError::into_inner);
                    match stops.get(name) {
                        Some(stop) => Arc::clone(stop),
                        None => {
                            let stop = Arc::new(Stop::default());
                            stops.insert(Arc::from(name), Arc::clone(&stop));
                            stop
                        }
                    }
                };
                (Found::Known(Arc::clone(kept)), Some(stop))
            }
        }
    }

    /// After memory's disabled state of `name` changed (`disabled`), with
    /// [`Registry::held`] written: a disable fires the Application's
    /// [`Stop`]; an enable leaves a fired one behind, so that the next
    /// request gets a new one.
    fn settle_stop(&self, name: &str, disabled: bool) {
        let mut stops = self.stops.lock().unwrap_or_else(PoisonError::into_inner);
        if disabled {
            if let Some(stop) = stops.get(name) {
                stop.fire();
            }
        } else if stops.get(name).is_some_and(|stop| stop.is_stopped()) {
            stops.remove(name);
        }
    }

    /// The Application `name` as memory has it: no round trip, and the
    /// lock is held for the lookup alone.
    pub fn find(&self, name: &str) -> Found {
        match self
            .held
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(name)
        {
            None => Found::NoSuchApplication,
            Some(Held::Unknown { .. }) => Found::NotKnown,
            Some(Held::Known(kept)) => Found::Known(Arc::clone(kept)),
        }
    }

    /// Whether `name` may be served: memory knows it to have a serving
    /// Version, or does not know it now (it is read back at its request).
    pub fn may_serve(&self, name: &str) -> bool {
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
    pub async fn read_back(&self, name: &str, deadline: Instant) -> Result<bool, DbError> {
        let Ok(_permit) = self.reading_back.try_acquire() else {
            return Err(DbError::unexpected("too many read-backs at once"));
        };
        let began = match self
            .held
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(name)
        {
            None => Began::Nothing,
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
    async fn kept_of(&self, name: &str) -> Result<Option<Kept>, DbError> {
        let row = self
            .database
            .pool()
            .run(async |client: &mut Client| {
                let transaction = client.transaction().await.map_err(DbError::from)?;
                // Row locks only: nothing of this transaction must last, so
                // its commit need not wait to be flushed or replicated.
                transaction
                    .batch_execute("SET LOCAL synchronous_commit = off")
                    .await
                    .map_err(DbError::from)?;
                let found = transaction
                    .query_opt(
                        "SELECT id FROM applications WHERE name = $1 FOR SHARE NOWAIT",
                        &[&name],
                    )
                    .await
                    .map_err(DbError::from)?;
                let Some(found) = found else {
                    return Ok(None);
                };
                let id: i64 = column(&found, 0)?;
                let row = transaction
                    .query_one(
                        "SELECT a.lists_generation, a.serving_generation,
                                v.number, v.bundle, v.declared_access,
                                ARRAY(SELECT e.kind FROM application_entries e
                                      WHERE e.application_id = a.id ORDER BY e.id),
                                ARRAY(SELECT e.name FROM application_entries e
                                      WHERE e.application_id = a.id ORDER BY e.id),
                                a.disabled_at IS NOT NULL, a.disabled_generation
                         FROM applications a
                         LEFT JOIN versions v ON v.application_id = a.id
                                             AND v.number = a.serving_version
                         WHERE a.id = $1",
                        &[&id],
                    )
                    .await
                    .map_err(DbError::from)?;
                transaction.commit().await.map_err(DbError::from)?;
                Ok(Some(row))
            })
            .await?;
        let Some(row) = row else { return Ok(None) };
        let mut lists = Lists {
            generation: column(&row, 0)?,
            ..Lists::default()
        };
        let kinds: Vec<&str> = column(&row, 5)?;
        let names: Vec<String> = column(&row, 6)?;
        for (kind, named) in kinds.into_iter().zip(names) {
            lists.add(&Named::of_stored(kind, named)?);
        }
        Ok(Some(Kept {
            lists: Arc::new(lists),
            serving: serving_at(name, &row, 2)?.map(Arc::new),
            serving_generation: column(&row, 1)?,
            disabled: column(&row, 7)?,
            disabled_generation: column(&row, 8)?,
        }))
    }

    /// Puts into memory the lists a creation (`created`) or a change
    /// committed: over lists of a lower generation; over a forgotten
    /// Application it only raises `seen`, since a lost write may have gone
    /// further. An Application memory does not hold that was not just
    /// created (its creation's answer was lost) is held as not known: its
    /// serving Version is read back at a request.
    pub(super) fn install_lists(&self, name: &str, lists: Lists, created: bool) {
        let mut all = self.held.write().unwrap_or_else(PoisonError::into_inner);
        match all.get_mut(name) {
            None => {
                let held = if created {
                    Held::Known(Arc::new(Kept {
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
                all.insert(Arc::from(name), held);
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

    /// Puts into memory the Version a Version sent or a go-back made the
    /// serving one, as of `generation`: over a lower generation; over a
    /// forgotten Application it only raises `seen`. An Application memory
    /// does not hold (its creation's answer was lost) is held as not known:
    /// its lists are read back at a request.
    pub(super) fn install_serving(&self, name: &str, serving: Serving, generation: i64) {
        let mut all = self.held.write().unwrap_or_else(PoisonError::into_inner);
        match all.get_mut(name) {
            None => {
                let seen = Seen {
                    serving: generation,
                    ..Seen::default()
                };
                let epoch = self.forgotten.fetch_add(1, Ordering::Relaxed);
                all.insert(Arc::from(name), Held::Unknown { seen, epoch });
            }
            Some(Held::Known(kept)) => {
                if kept.serving_generation < generation {
                    *kept = Arc::new(Kept {
                        lists: Arc::clone(&kept.lists),
                        serving: Some(Arc::new(serving)),
                        serving_generation: generation,
                        disabled: kept.disabled,
                        disabled_generation: kept.disabled_generation,
                    });
                }
            }
            Some(Held::Unknown { seen, .. }) => {
                seen.serving = seen.serving.max(generation);
            }
        }
    }

    /// Puts into memory whether `name` is disabled, as a disable or an
    /// enable committed it at `generation`: over a lower generation; over a
    /// forgotten Application it raises `seen`. Whatever memory holds, a
    /// disable of a higher generation fires the Application's [`Stop`] (the
    /// requests in flight hold it) and an enable takes a fired one away. An
    /// Application memory does not hold is held as not known.
    pub(super) fn install_disabled(&self, name: &str, disabled: bool, generation: i64) {
        let mut all = self.held.write().unwrap_or_else(PoisonError::into_inner);
        match all.get_mut(name) {
            None => {
                let seen = Seen {
                    disabled: generation,
                    ..Seen::default()
                };
                let epoch = self.forgotten.fetch_add(1, Ordering::Relaxed);
                all.insert(Arc::from(name), Held::Unknown { seen, epoch });
                // Requests begun while it was known hold its stop.
                self.settle_stop(name, disabled);
            }
            Some(Held::Known(kept)) => {
                if kept.disabled_generation < generation {
                    *kept = Arc::new(Kept {
                        lists: Arc::clone(&kept.lists),
                        serving: kept.serving.as_ref().map(Arc::clone),
                        serving_generation: kept.serving_generation,
                        disabled,
                        disabled_generation: generation,
                    });
                    self.settle_stop(name, disabled);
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
                    self.settle_stop(name, disabled);
                }
            }
        }
    }

    /// Puts what a request's read-back read into memory: over a forgotten
    /// Application only when it was forgotten before the read began, and
    /// what was read is at least of the generations reported since; never
    /// over one memory knows (its writes keep it).
    fn install_read(&self, name: &str, kept: Kept, began: Began) {
        let mut all = self.held.write().unwrap_or_else(PoisonError::into_inner);
        let disabled = kept.disabled;
        match all.get_mut(name) {
            None => {
                if matches!(began, Began::Nothing) {
                    all.insert(Arc::from(name), Held::Known(Arc::new(kept)));
                    self.settle_stop(name, disabled);
                }
            }
            Some(Held::Known(_)) => {}
            Some(held @ Held::Unknown { .. }) => {
                if let (Held::Unknown { seen, epoch }, Began::Unknown(at)) = (&*held, began)
                    && *epoch == at
                    && seen.lists <= kept.lists.generation
                    && seen.serving <= kept.serving_generation
                    && seen.disabled <= kept.disabled_generation
                {
                    *held = Held::Known(Arc::new(kept));
                    self.settle_stop(name, disabled);
                }
            }
        }
    }

    /// After a write whose answer was lost: it may still be made (its
    /// commit on its way), so the Application is forgotten at once, with
    /// nothing read first that could be earlier than it; requests read it
    /// back once it is settled. A name memory does not hold is held as not
    /// known only when the database has the Application (`exists`: it was
    /// found there before the write); a lost creation adds nothing.
    pub(super) fn after_lost(&self, name: &str, exists: bool) {
        log::record(
            "application-unknown",
            serde_json::json!({ "application": name }),
        );
        let epoch = self.forgotten.fetch_add(1, Ordering::Relaxed);
        let mut all = self.held.write().unwrap_or_else(PoisonError::into_inner);
        match all.get_mut(name) {
            Some(held) => {
                let seen = match held {
                    Held::Known(kept) => Seen {
                        lists: kept.lists.generation,
                        serving: kept.serving_generation,
                        disabled: kept.disabled_generation,
                    },
                    Held::Unknown { seen, .. } => *seen,
                };
                *held = Held::Unknown { seen, epoch };
            }
            None if exists => {
                let seen = Seen::default();
                all.insert(Arc::from(name), Held::Unknown { seen, epoch });
            }
            None => {}
        }
    }
}
