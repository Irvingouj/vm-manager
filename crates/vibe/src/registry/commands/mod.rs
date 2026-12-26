//! Contributor commands for an existing Application. Surfaces check
//! standing before disclosing input problems. A valid command uses that
//! same identity and the registry checks again under the write lock.

use std::sync::Arc;
mod source;
pub(super) use source::verify_repository;
pub(crate) use source::{Attempt, Push};

use serde::Serialize;

use super::{
    ApplicationName, Change, Changed, Decision, Denied, Entry, List, NewVersion, Registry, Sent,
    WentBack,
};
use crate::calendar::Timestamp;
use crate::log;
use crate::platform_db::DbError;
use crate::user::User;
use crate::version_number::GoBack;
use crate::who::HolderView;

pub(crate) struct Editor<'a> {
    id: i64,
    registry: &'a Arc<Registry>,
    name: &'a ApplicationName,
    user: &'a User,
}

impl Registry {
    pub(crate) async fn edit<'a>(
        self: &'a Arc<Self>,
        name: &'a ApplicationName,
        user: &'a User,
    ) -> Result<Decision<Editor<'a>>, DbError> {
        self.edit_identity(name, user, None).await
    }

    pub(crate) async fn edit_identity<'a>(
        self: &'a Arc<Self>,
        name: &'a ApplicationName,
        user: &'a User,
        expected: Option<i64>,
    ) -> Result<Decision<Editor<'a>>, DbError> {
        let Some(found) = self.admission(name, user).await? else {
            return Ok(Decision::Refused(Denied::Missing));
        };
        if expected.is_some_and(|id| id != found.id) {
            return Ok(Decision::Refused(Denied::Missing));
        }
        if let Some(why) = found.standing.edit_refusal() {
            return Ok(Decision::Refused(why));
        }
        Ok(Decision::Allowed(Editor {
            id: found.id,
            registry: self,
            name,
            user,
        }))
    }
}

impl Editor<'_> {
    pub(crate) fn id(&self) -> i64 {
        self.id
    }
    pub(crate) async fn delete(self) -> Result<Decision<Timestamp>, DbError> {
        self.registry.delete(self.name, self.user, self.id).await
    }

    pub(crate) async fn change(self, change: Change) -> Result<Changed, DbError> {
        let list = change.list;
        let made = self
            .registry
            .change(self.name, self.user, self.id, change)
            .await?;
        if let Changed::Changed { added, removed, .. } = &made
            && (!added.is_empty() || !removed.is_empty())
        {
            let what = ListChange {
                application: self.name,
                by: self.user.id.as_str(),
                added: added.iter().map(KeptView::of).collect(),
                removed: removed.iter().map(KeptView::of).collect(),
            };
            match list {
                List::Contributors => log::report(&ContributorsChanged { what }),
                List::SharedWith => log::report(&SharingChanged { what }),
            }
        }
        Ok(made)
    }

    pub(crate) async fn go_back(self, back: GoBack) -> Result<WentBack, DbError> {
        let outcome = self
            .registry
            .go_back(self.name, self.user, self.id, back)
            .await?;
        if let WentBack::WentBack { to, .. } = &outcome {
            log::report(&VersionWentBack {
                application: self.name.as_str(),
                user: self.user.id.as_str(),
                from: back.from().get(),
                to: to.get(),
            });
        }
        Ok(outcome)
    }

    pub(crate) async fn send(self, version: NewVersion) -> Result<Sent, DbError> {
        let outcome = self
            .registry
            .send_version(self.name, self.id, version, self.user)
            .await?;
        // Only the step and SQLSTATE are safe to put in the request's log.
        if let Sent::OwnDatabaseUnavailable { step, cause } = &outcome {
            log::report(&OwnDatabaseFailed {
                application: self.name.as_str(),
                step: step.words,
                code: cause.sqlstate(),
            });
        }
        Ok(outcome)
    }
}

/// An entry as kept, for the program's log: what it names, who added it
/// and when; nothing of the person's record.
///
/// The members are declared in byte order of their names: the record's keys
/// were sorted when it was built from a `serde_json::Value`, and an object
/// inside it is written as its type writes it.
#[derive(Serialize)]
struct KeptView<'a> {
    added_at: Timestamp,
    added_by: &'a str,
    /// Who it names, by the one writer of a holder; a pending address as
    /// `email` with `pending`.
    #[serde(flatten)]
    holder: HolderView<'a>,
}

impl<'a> KeptView<'a> {
    fn of(entry: &'a Entry) -> Self {
        Self {
            added_at: entry.added_at,
            added_by: &entry.added_by,
            holder: HolderView::bare(&entry.named),
        }
    }
}

/// What a change of a list of an Application says in the program's log.
#[derive(Serialize)]
pub(crate) struct ListChange<'a> {
    application: &'a ApplicationName,
    by: &'a str,
    added: Vec<KeptView<'a>>,
    removed: Vec<KeptView<'a>>,
}

log::record_type! {
    /// A Contributor changed the Application's Contributors.
    ContributorsChanged<'a> = "contributors-changed", Info {
        #[serde(flatten)]
        what: ListChange<'a>
    }
}

log::record_type! {
    /// A Contributor changed whom the Application is shared with.
    SharingChanged<'a> = "sharing-changed", Info {
        #[serde(flatten)]
        what: ListChange<'a>
    }
}

log::record_type! {
    /// The own database could not take a Version.
    OwnDatabaseFailed<'a> = "own-database-failed", Error {
        application: &'a str,
        step: &'a str,
        code: Option<&'a str>,
    }
}

log::record_type! {
    /// An earlier Version serves again.
    VersionWentBack<'a> = "went-back", Info {
        application: &'a str,
        user: &'a str,
        from: u64,
        to: u64,
    }
}

#[cfg(test)]
mod record_tests;
