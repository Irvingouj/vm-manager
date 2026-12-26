//! The Version the registry serves and the immutable snapshot a request
//! keeps through its last operation.
use std::collections::BTreeMap;
use std::sync::Arc;

use authz::AccessLevel;

use crate::application_name::ApplicationName;
use crate::resource_name::{JobName, Names, SecretName};
use crate::user::User;

words! {
    /// The kinds of Resource there are, as the manifest, the API, the
    /// refusals and the `kind` column write them.
    ResourceKind {
        Postgres => "postgres",
        Storage => "storage",
    }
}

// No CHECK holds the column (`resources.kind`), but only these two words are
// ever written (`register.rs`); one outside them fails the read, it is not
// taken for a database.
sql_words!(
    ResourceKind,
    "a Resource of a kind the program does not know"
);

/// One snapshot of all three namespaces, shared by the requests of a Version.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Declared {
    /// Bound by the registry when these declarations become executable.
    /// Unbound loads and scripted test subjects have no installed identity.
    pub(crate) application_id: Option<i64>,
    pub(crate) private_by_id: bool,
    pub resources: BTreeMap<String, Declaration>,
    pub(crate) secrets: Names<SecretName>,
    pub(crate) jobs: Names<JobName>,
}

impl Declared {
    pub(crate) fn iter(&self) -> std::collections::btree_map::Iter<'_, String, Declaration> {
        self.resources.iter()
    }

    pub fn is_empty(&self) -> bool {
        self.resources.is_empty() && self.secrets.is_empty() && self.jobs.is_empty()
    }
}

/// One Resource a Version declares: its kind and its Access level.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Declaration {
    pub kind: ResourceKind,
    pub level: AccessLevel,
}

/// The Version that serves an Application: what the Request runner runs.
/// Shared, never copied, between the registry and the requests running it.
#[derive(Debug)]
pub struct Serving {
    /// Shared with every request running it (`ApplicationName`'s text is an
    /// `Arc`'s).
    pub application: crate::application_name::ApplicationName,
    pub version: u64,
    /// One classic script that registers
    /// `globalThis.default = { fetch(request, ctx) }`.
    pub bundle: Arc<str>,
    /// Its Declared access.
    pub declared: Arc<Declared>,
    /// Its static files, when it has any: matched in memory at each
    /// request (blackbox/CONTRACT.md, "Static files").
    pub site: Option<Arc<crate::static_site::Site>>,
}

/// The registry alone keeps this end. A second issuer can never create
/// evidence for the first registry's sender.
#[derive(Default)]
pub(crate) struct Issuer(Arc<()>);

pub(crate) struct Verifier(Arc<()>);

impl Issuer {
    pub(crate) fn verifier(&self) -> Verifier {
        Verifier(Arc::clone(&self.0))
    }

    pub(crate) fn select<'a>(&'a self, serving: &Arc<Serving>) -> Selection<'a> {
        Selection {
            issuer: Some(self),
            serving: Arc::clone(serving),
        }
    }
}

/// The registry's own Version. A caller can take the Arc for execution
/// only by giving up the ability to issue subjects from this selection.
pub(crate) struct Selection<'a> {
    issuer: Option<&'a Issuer>,
    serving: Arc<Serving>,
}

impl Selection<'_> {
    pub(crate) fn serving(&self) -> &Serving {
        &self.serving
    }

    pub(crate) fn into_serving(self) -> Arc<Serving> {
        self.serving
    }

    pub(crate) fn local(self) -> Self {
        Self {
            issuer: None,
            ..self
        }
    }

    pub(crate) fn subject(&self, user: User) -> Subject {
        let issued_by = self
            .issuer
            .filter(|_| !self.serving.declared.secrets.is_empty())
            .map(|issuer| Arc::clone(&issuer.0));
        Subject::of(user, &self.serving, issued_by)
    }
}

pub(crate) struct Subject {
    user: User,
    application: ApplicationName,
    version: u64,
    declared: Arc<Declared>,
    issued_by: Option<Arc<()>>,
}

impl Subject {
    pub(crate) fn local(user: User, serving: &Serving) -> Self {
        Self::of(user, serving, None)
    }

    fn of(user: User, serving: &Serving, issued_by: Option<Arc<()>>) -> Self {
        Self {
            user,
            // Both the name and declaration share storage with the Version.
            application: serving.application.clone(),
            version: serving.version,
            declared: Arc::clone(&serving.declared),
            issued_by,
        }
    }

    pub(crate) fn load(sender: &User, application: &ApplicationName) -> Self {
        // The load adapter can outlive its borrow of the sender and name.
        Self {
            user: sender.clone(),
            application: application.clone(),
            version: 0,
            declared: Arc::default(),
            issued_by: None,
        }
    }

    pub(crate) fn user(&self) -> &User {
        &self.user
    }

    pub(crate) fn application(&self) -> &ApplicationName {
        &self.application
    }

    pub(crate) fn version(&self) -> u64 {
        self.version
    }

    pub(crate) fn declared(&self) -> &Declared {
        &self.declared
    }

    pub(crate) fn declares_secret(&self, verifier: &Verifier, name: &SecretName) -> bool {
        self.issued_by
            .as_ref()
            .is_some_and(|issuer| Arc::ptr_eq(issuer, &verifier.0))
            && self.declared.secrets.contains(name)
    }
}
