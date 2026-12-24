//! The same Resource and Grant decision for database and Storage calls.
//! Observe current membership and Grants at each operation, including
//! each statement of an open transaction.

use super::{
    Activity, Facts, InFlight, OperationLogFailed, Reason, Refusal, Resolved, ResourceCalls, wire,
};
use crate::executor::LabelActor;
use crate::log;
use crate::registry::ApplicationName;
use crate::resources::{Resource, ResourceKind};
use crate::who::NamedView;
use authz::{AccessLevel, Question};
use std::sync::Arc;

impl Refusal {
    /// The refusal of the Authorization decision's `reason`, for an
    /// operation needing `needed` on the Resource `name` by `user`. On the
    /// own database only `no-request` refuses, and it names no Resource.
    pub(super) fn of(
        reason: authz::Reason<'_>,
        needed: AccessLevel,
        name: &str,
        user: &crate::user::UserId,
        resource: Option<&Resource>,
        kinds: Kinds,
    ) -> Self {
        match reason {
            authz::Reason::NotDeclared if kinds.told(kinds.declared) => {
                let fix = match (kinds.asked, kinds.declared) {
                    (ResourceKind::Storage, Some(_)) => format!(
                        "the serving Version declares {name:?} with kind \"postgres\", a database, and this is an operation on Storage: declare it with kind \"storage\" (access {:?} or higher), or use it as a database with db(...)",
                        needed.word()
                    ),
                    (ResourceKind::Storage, None) => format!(
                        "the serving Version does not declare the Storage Resource {name:?}: add it to declared_access.resources with kind \"storage\" (access {:?} or higher) and send a new Version",
                        needed.word()
                    ),
                    (ResourceKind::Postgres, _) => format!(
                        "the serving Version declares {name:?} with kind \"storage\", a place of files, and this is an operation on a database: use its files with storage(...), or declare a database with kind \"postgres\""
                    ),
                };
                Self::not_declared_kinds(name, kinds.asked, kinds.declared, fix)
            }
            authz::Reason::NotRegistered if kinds.told(kinds.registered) => {
                let fix = match (kinds.asked, kinds.registered) {
                    (ResourceKind::Storage, Some(_)) => format!(
                        "the Resource {name:?} is registered as a database, not as Storage: declare it with kind \"postgres\" and use it as a database, or ask a Platform administrator for the Storage Resource you need"
                    ),
                    (ResourceKind::Storage, None) => format!(
                        "no Storage Resource named {name:?} is registered: check the name, or ask a Platform administrator to register it"
                    ),
                    (ResourceKind::Postgres, _) => format!(
                        "the Resource {name:?} is registered as Storage (a place of files), not as a database: declare it with kind \"storage\" and use its files with storage(...)"
                    ),
                };
                Self::not_registered_kinds(name, kinds.asked, kinds.registered, fix)
            }
            authz::Reason::NoRequest => Self::no_request(),
            authz::Reason::NotOwnDatabase => Self::of_resource(
                Reason::NotOwnDatabase,
                name,
                format!(
                    "acting as the Application is only for its own database, not the Resource {name:?}: act as the User"
                ),
            ),
            authz::Reason::NotDeclared => Self::of_resource(
                Reason::NotDeclared,
                name,
                format!(
                    "the serving Version does not declare the Resource {name:?}: add it to declared_access.resources (kind \"postgres\", access {:?} or higher) and send a new Version",
                    needed.word()
                ),
            ),
            authz::Reason::NotRegistered => Self::of_resource(
                Reason::NotRegistered,
                name,
                format!(
                    "no Resource named {name:?} is registered: check the name, or ask a Platform administrator to register it"
                ),
            ),
            authz::Reason::DeclaredLower { declared, needed } => Self::declared_lower(
                name,
                declared,
                needed,
                format!(
                    "the serving Version declares {name:?} at {:?} and this operation needs {:?}: declare it at {:?} and send a new Version",
                    declared.word(),
                    needed.word(),
                    needed.word()
                ),
            ),
            authz::Reason::NoGrant {
                held,
                through,
                needed,
            } => {
                let contact = resource.map(|r| r.contact());
                let contact = contact.as_deref().unwrap_or("");
                let holds = held.map_or_else(
                    || "no Grant".to_owned(),
                    |level| format!("only {:?}", level.word()),
                );
                Self::no_grant(
                    &wire::Asked {
                        resource: name,
                        user,
                        contact,
                    },
                    needed,
                    held,
                    through,
                    format!(
                        "the User {:?} holds {holds} on {name:?} and this operation needs {:?}: ask {contact} for access; a Platform administrator can give it to the person, to a Group they are in, or to everyone",
                        user.as_str(),
                        needed.word()
                    ),
                )
            }
        }
    }
}

/// The kinds an operation was decided with: the kind it works on, and the
/// other kind the name is declared or registered as, if it is.
#[derive(Clone, Copy, Debug)]
pub(super) struct Kinds {
    pub(super) asked: ResourceKind,
    pub(super) declared: Option<ResourceKind>,
    pub(super) registered: Option<ResourceKind>,
}

impl Kinds {
    /// Whether a `not-declared` (with `other` the kind it is declared as)
    /// or a `not-registered` (`other` the kind registered) says the kinds:
    /// always for Storage; for a database only when the name is Storage's
    /// there, so that nothing else of a database's refusals changes.
    fn told(self, other: Option<ResourceKind>) -> bool {
        self.asked == ResourceKind::Storage || other.is_some()
    }
}

pub(super) struct Decision {
    pub(super) target: On,
    pub(super) refusal: Option<Refusal>,
}

impl ResourceCalls {
    /// Observe membership, Grants and the Application's stop signal for this call.
    pub(super) fn decide_kind(
        &self,
        needed: AccessLevel,
        actor: authz::Actor,
        target: Resolved<'_>,
        kind: ResourceKind,
        in_flight: &InFlight,
        activity: Activity,
    ) -> Decision {
        let (target, refusal) =
            self.decide_access(needed, actor, target, kind, &in_flight.facts, activity);
        // Disabled: refused before every other check but `no-request`.
        let refusal = if activity.is_in_flight() && in_flight.stop.is_stopped() {
            Some(Refusal::application_disabled())
        } else {
            refusal
        };
        Decision { target, refusal }
    }

    /// The Authorization decision of [`ResourceCalls::decide_kind`].
    fn decide_access(
        &self,
        needed: AccessLevel,
        actor: authz::Actor,
        target: Resolved<'_>,
        kind: ResourceKind,
        facts: &Facts,
        activity: Activity,
    ) -> (On, Option<Refusal>) {
        let deciding = facts.user().deciding();
        let user = deciding.id;
        let groups = deciding.groups;
        match target {
            Resolved::Own if kind == ResourceKind::Storage => (
                On::Private(facts.private_files(actor)),
                (!activity.is_in_flight()).then(Refusal::no_request),
            ),
            Resolved::Own => {
                let decision = authz::decide(&Question {
                    request_in_flight: activity.is_in_flight(),
                    actor,
                    user,
                    own_database: true,
                    groups: &groups,
                    platform_groups: &[],
                    declared: None,
                    registered: false,
                    grants: &[],
                    needed,
                });
                let refusal = match decision {
                    authz::Decision::Allow { .. } => None,
                    // Only `no-request` refuses on the own database.
                    authz::Decision::Refuse(_) => Some(Refusal::no_request()),
                };
                (On::Own, refusal)
            }
            Resolved::Resource(name) => {
                // Only Resources of the operation's kind are its: a name
                // declared or registered as the other kind is as if not
                // declared or not registered, and the refusal says so.
                let found = self.resources.get(name);
                let declaration = facts.declared().resources.get(name).copied();
                let kinds = Kinds {
                    asked: kind,
                    declared: declaration.map(|d| d.kind).filter(|k| *k != kind),
                    registered: found.as_ref().map(|r| r.kind).filter(|k| *k != kind),
                };
                let declared = declaration.filter(|d| d.kind == kind).map(|d| d.level);
                let resource = found.filter(|r| r.kind == kind);
                // What is decided, and the Grant that decided, owned: the
                // operation runs on another thread, beyond the lock on the
                // Grants that lent the holder's name (one copy of an id or a
                // Group, for an operation that came to the check of a
                // Grant).
                let decide = |grants: &[authz::Grant<'_>], platform_groups: &[&str]| {
                    let decision = authz::decide(&Question {
                        request_in_flight: activity.is_in_flight(),
                        actor,
                        user,
                        own_database: false,
                        groups: &groups,
                        platform_groups,
                        declared,
                        registered: resource.is_some(),
                        grants,
                        needed,
                    });
                    let (through, came) = match decision {
                        authz::Decision::Allow { through }
                        | authz::Decision::Refuse(authz::Reason::NoGrant { through, .. }) => (
                            through.map(|holder| NamedView::of_holder(holder).into_owned()),
                            Came::ToTheGrant,
                        ),
                        authz::Decision::Refuse(_) => (None, Came::NotToTheGrant),
                    };
                    let refusal = match decision {
                        authz::Decision::Allow { .. } => None,
                        authz::Decision::Refuse(reason) => Some(Refusal::of(
                            reason,
                            needed,
                            name,
                            &facts.user().id,
                            resource.as_deref(),
                            kinds,
                        )),
                    };
                    Decided {
                        refusal,
                        through,
                        came,
                    }
                };
                // Grants memory does not know now: asked with none, so that
                // the refusals checked before the Grant are given as ever,
                // and `grants-unknown` in place of the Grant's.
                let decided = match &resource {
                    // The Groups of the platform as memory knows them at this
                    // operation: a change of members made while the request
                    // is in flight holds from its next operation.
                    Some(resource) => match resource.with_grants(
                        user,
                        &groups,
                        &self.resources.membership(),
                        decide,
                    ) {
                        Some(decided) => decided,
                        None => {
                            let decided = decide(&[], &[]);
                            match decided.came {
                                // Allowed or `no-grant` with no Grant known.
                                Came::ToTheGrant => Decided {
                                    refusal: Some(Refusal::grants_unknown(name)),
                                    through: None,
                                    came: Came::ToTheGrant,
                                },
                                Came::NotToTheGrant => decided,
                            }
                        }
                    },
                    None => decide(&[], &[]),
                };
                // Copied: the operation runs on another thread, beyond the
                // Application's call that lent the name.
                let on = On::Resource {
                    name: name.to_owned(),
                    resource,
                    through: decided.through,
                };
                (on, decided.refusal)
            }
        }
    }
}

/// What a decided operation is on.
pub(super) enum On {
    Own,
    Private(crate::storage::directory::Namespace),
    Resource {
        name: String,
        /// `None` when not registered (then it was refused).
        resource: Option<Arc<Resource>>,
        /// The Grant that decided, for its Operation log entry.
        through: Option<NamedView<'static>>,
    },
}

/// What the Authorization decision of an operation on a Resource came to:
/// its refusal, if refused, the Grant that decided, and whether it came to
/// the check of a Grant.
struct Decided {
    refusal: Option<Refusal>,
    through: Option<NamedView<'static>>,
    came: Came,
}

/// Whether a decision came to the check of a Grant (allowed, or refused
/// `no-grant`) or was refused before it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Came {
    ToTheGrant,
    NotToTheGrant,
}

impl On {
    /// The Resource's name; `None` on the own database.
    pub(super) fn name(&self) -> Option<&str> {
        match self {
            On::Own | On::Private(_) => None,
            On::Resource { name, .. } => Some(name),
        }
    }

    /// The Grant that decided; `None` on the own database, and for an
    /// operation that did not come to the check of a Grant.
    pub(super) fn through(&self) -> Option<&NamedView<'static>> {
        match self {
            On::Own | On::Private(_) => None,
            On::Resource { through, .. } => through.as_ref(),
        }
    }

    /// The actor a statement's label names: only on the own database.
    pub(super) fn label_actor(&self, actor: authz::Actor) -> Option<LabelActor> {
        match self {
            On::Own => Some(actor.into()),
            On::Resource { .. } | On::Private(_) => None,
        }
    }

    /// A record of an entry of a statement's work (a `query`, an `execute`,
    /// a transaction's `begin`, `commit` or `rollback`) that could not be
    /// written or completed. It carries no request id: it may come after
    /// its request ended. A fetch records its own host.
    pub(super) fn unlogged(
        &self,
        application: &ApplicationName,
        error: &crate::platform_db::DbError,
    ) {
        log::report(&OperationLogFailed {
            application,
            resource: self.name(),
            own_database: matches!(self, On::Own),
            error: error.to_string(),
        });
    }
}
