//! The load of a bundle with no request (blackbox/CONTRACT.md, "A Version is
//! made only of a bundle that loads"): what it ends with, the words of its
//! refusal, and the refusal's members as JSON, one type that the API writes
//! and the tool reads.
//!
//! The load itself is the runner's (`crate::runner::RequestRunner::load`),
//! which the registry asks through [`Loader`] when a Version is sent, and
//! the local run and `vibe check` through the same runner.

use std::future::Future;
use std::pin::Pin;

use serde::{Deserialize, Serialize};

use crate::answer::RefusalReason;
use crate::application_name::ApplicationName;
use crate::boundary::{ConsoleLevel, LoadLimit, LoadReason, NotLoaded};
use crate::open::Open;
use crate::user::User;

/// How a load ended: the one result of loading a bundle.
#[derive(Debug)]
pub enum Loading {
    /// The bundle loads: it may be made a Version.
    Loaded,
    /// It does not: refused with these words.
    Refused(Refusal),
    /// It could not be loaded now (no engine process could be had, or the
    /// code was not given to one within its wait): nothing is made, try again.
    Unavailable,
}

/// A bundle that does not load: why, and the lines it printed before.
#[derive(Debug, Clone)]
pub struct Refusal {
    /// Its error at most 16,384 bytes.
    pub not_loaded: NotLoaded,
    /// At most 200 lines and 64 KiB, each line at most 8,192 bytes, cut as
    /// an entry of the logs cuts them.
    pub printed: Vec<PrintedLine>,
}

impl Refusal {
    /// The reason the refusal says.
    pub fn reason(&self) -> LoadReason {
        self.not_loaded.reason()
    }

    /// The sentence the refusal says.
    pub fn message(&self) -> String {
        message(&self.not_loaded)
    }

    /// The members beside `reason` and `message`, as the API writes them.
    pub fn members(&self) -> LoadMembers {
        // Copied once, into the refusal's body: the lines and the error are
        // bounded (above).
        let printed = self.printed.clone();
        match &self.not_loaded {
            NotLoaded::SyntaxError(t) | NotLoaded::Threw(t) => LoadMembers::Thrown(ThrownMembers {
                error: t.error.clone(),
                line: t.place.map(|p| p.line),
                column: t.place.map(|p| p.column),
                printed,
            }),
            NotLoaded::NotDefined { thrown: t, name } => {
                LoadMembers::NotDefined(NotDefinedMembers {
                    error: t.error.clone(),
                    name: name.clone(),
                    line: t.place.map(|p| p.line),
                    column: t.place.map(|p| p.column),
                    printed,
                })
            }
            NotLoaded::NotFinished(limit) => LoadMembers::NotFinished(NotFinishedMembers {
                limit: *limit,
                printed,
            }),
            NotLoaded::NoHandler => LoadMembers::NoHandler(NoHandlerMembers { printed }),
        }
    }
}

/// The sentence of a refusal of `not_loaded`: the same words in the API's
/// refusal, `vibe check`'s problem and the local run's refusal.
pub fn message(not_loaded: &NotLoaded) -> String {
    match not_loaded {
        NotLoaded::SyntaxError(_) => "the bundle does not load: the runtime cannot compile it (a bundle is a classic script, with no import or export statement)".to_owned(),
        NotLoaded::NotDefined { name: Some(name), .. } => format!(
            "the bundle does not load: its top level used {name:?}, which is not defined (the platform has no such global, or the code never declared it)"
        ),
        NotLoaded::NotDefined { name: None, .. } => "the bundle does not load: its top level used a name that is not defined (the platform has no such global, or the code never declared it)".to_owned(),
        NotLoaded::Threw(_) => "the bundle does not load: its top level threw an error".to_owned(),
        NotLoaded::NotFinished(LoadLimit::Fault) => "the bundle does not load: its engine process ended while it loaded".to_owned(),
        NotLoaded::NotFinished(limit) => format!(
            "the bundle does not load: its top level did not finish within the load's limits (it was ended at the {} limit)",
            limit.word()
        ),
        NotLoaded::NoHandler => "the bundle does not load: it registers no handler (globalThis.default must be an object with a fetch function; in a project, src/index.ts must `export default defineApp(manifest, { fetch })`)".to_owned(),
    }
}

/// The API's reason of a refusal for `reason`.
pub fn refusal_reason(reason: LoadReason) -> RefusalReason {
    match reason {
        LoadReason::SyntaxError => RefusalReason::LoadSyntaxError,
        LoadReason::NotDefined => RefusalReason::LoadNotDefined,
        LoadReason::Threw => RefusalReason::LoadThrew,
        LoadReason::NotFinished => RefusalReason::LoadNotFinished,
        LoadReason::NoHandler => RefusalReason::LoadNoHandler,
    }
}

/// The load's reason of the API's `reason`, when it is one.
pub fn load_reason(reason: RefusalReason) -> Option<LoadReason> {
    LoadReason::ALL
        .iter()
        .copied()
        .find(|load| refusal_reason(*load) == reason)
}

/// A line the load printed, as a refusal holds it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrintedLine {
    pub level: ConsoleLevel,
    pub message: String,
}

/// The members of a refused load beside `reason` and `message`, by reason:
/// written untagged (only the members of the struct it holds), read by the
/// reason ([`LoadMembers::read`]). A member that may be null is there as
/// null.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum LoadMembers {
    /// `load-syntax-error` and `load-threw`.
    Thrown(ThrownMembers),
    /// `load-not-defined`.
    NotDefined(NotDefinedMembers),
    /// `load-not-finished`.
    NotFinished(NotFinishedMembers),
    /// `load-no-handler`.
    NoHandler(NoHandlerMembers),
}

impl LoadMembers {
    /// What `rest`, the members of a refusal of `reason` beside `reason` and
    /// `message`, hold; none when they are not that reason's.
    pub fn read(reason: LoadReason, rest: &Open) -> Option<Self> {
        match reason {
            LoadReason::SyntaxError | LoadReason::Threw => rest.to().ok().map(Self::Thrown),
            LoadReason::NotDefined => rest.to().ok().map(Self::NotDefined),
            LoadReason::NotFinished => rest.to().ok().map(Self::NotFinished),
            LoadReason::NoHandler => rest.to().ok().map(Self::NoHandler),
        }
    }

    /// The lines the load printed.
    pub fn printed(&self) -> &[PrintedLine] {
        match self {
            Self::Thrown(m) => &m.printed,
            Self::NotDefined(m) => &m.printed,
            Self::NotFinished(m) => &m.printed,
            Self::NoHandler(m) => &m.printed,
        }
    }
}

/// `load-syntax-error` and `load-threw`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThrownMembers {
    pub error: String,
    pub line: Option<u64>,
    pub column: Option<u64>,
    pub printed: Vec<PrintedLine>,
}

/// `load-not-defined`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotDefinedMembers {
    pub error: String,
    pub name: Option<String>,
    pub line: Option<u64>,
    pub column: Option<u64>,
    pub printed: Vec<PrintedLine>,
}

/// `load-not-finished`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotFinishedMembers {
    pub limit: LoadLimit,
    pub printed: Vec<PrintedLine>,
}

/// `load-no-handler`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoHandlerMembers {
    pub printed: Vec<PrintedLine>,
}

/// What a load's future is.
pub type LoadFuture<'a> = Pin<Box<dyn Future<Output = Loading> + Send + 'a>>;

/// What loads a bundle for those that come before the runner (the
/// registry, when a Version is sent).
pub trait Loader: Send + Sync {
    /// Loads `bundle` of the Application `application` for `sender`, within
    /// the limits of a request.
    fn load<'a>(
        &'a self,
        application: &'a ApplicationName,
        id: i64,
        sender: &'a User,
        bundle: &'a str,
    ) -> LoadFuture<'a>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_reason_is_a_refusal_reason_and_back() {
        for reason in LoadReason::ALL {
            assert_eq!(refusal_reason(*reason).word(), reason.word());
            assert_eq!(load_reason(refusal_reason(*reason)), Some(*reason));
        }
    }
}
