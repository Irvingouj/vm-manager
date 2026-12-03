//! The queries the API's paths take, each a type [`super::inputs::ApiQuery`]
//! reads (ADR 0030): a parameter given twice or written as the path does not
//! take it is `400` `malformed`, and one the path does not name is ignored.
//! A number is a [`Limit`]; a name is checked as the path's own name is.
//!
//! The Dashboard's pages read their own queries as `page_input::PageQuery`
//! and hand [`LogQuery::of_filters`] the filters it checks.

use std::collections::BTreeMap;

use serde::Deserialize;

use super::forms::MAX_ENTRY_BYTES;
use super::inputs::{Limit, plain_number};
use crate::api_path::shape::{self, LimitQuery, PageQuery};
use crate::app_logs;
use crate::calendar::Timestamp;
use crate::oplog;
use crate::registry::ApplicationName;
use crate::resources::{self, ResourceName};
use crate::who::{Asked, EntryIn, EntryProblem, Takes};

const _: () = assert!(super::MAX_ADMIN_PAGE == 100 && oplog::MAX_READ == 1000);

/// The most Versions one answer holds.
const MAX_VERSIONS: i64 = 1000;

/// `GET /v1/applications/<name>/versions`: `?limit`, the newest 1 to 1000;
/// all of them (up to 1000) without it.
pub(super) type VersionsQuery = LimitQuery<Limit<MAX_VERSIONS>>;

impl VersionsQuery {
    pub(super) fn limit(&self) -> u16 {
        self.limit
            .and_then(|limit| u16::try_from(limit.0).ok())
            .unwrap_or(app_logs::MAX_READ)
    }
}

/// A cursor of the logs: the decimal digits of an entry's `id`, or `0`.
#[derive(Deserialize)]
#[serde(try_from = "String")]
pub(super) struct Cursor(i64, String);

/// A text that is no cursor.
#[derive(Debug, thiserror::Error)]
#[error("not a cursor")]
pub(super) struct NotACursor;

impl TryFrom<String> for Cursor {
    type Error = NotACursor;

    fn try_from(text: String) -> Result<Self, NotACursor> {
        app_logs::cursor(&text)
            .map(|id| Self(id, text))
            .ok_or(NotACursor)
    }
}

/// `GET /v1/applications/<name>/logs`: `?limit` (1 to 1000, 100 without it),
/// `?after` (a cursor) and `?request`.
pub(super) type LogsQuery = shape::LogsQuery<Limit<1000>, Cursor, String>;

impl LogsQuery {
    pub(super) fn into_query(self) -> app_logs::Query {
        app_logs::Query {
            limit: self
                .limit
                .and_then(|limit| u16::try_from(limit.0).ok())
                .unwrap_or(100),
            after: self
                .after
                .map(|Cursor(id, given)| app_logs::After { id, given }),
            request: self.request,
        }
    }
}

/// A name a Resource could have, as `?after` takes it.
#[derive(Deserialize)]
#[serde(try_from = "String")]
pub(super) struct ResourceAfter(String);

/// A text that is no name a Resource could have.
#[derive(Debug, thiserror::Error)]
#[error("not a name a Resource could have")]
pub(super) struct NotAResourceAfter;

impl TryFrom<String> for ResourceAfter {
    type Error = NotAResourceAfter;

    fn try_from(text: String) -> Result<Self, NotAResourceAfter> {
        ResourceName::check(&text).map_err(|_| NotAResourceAfter)?;
        Ok(Self(text))
    }
}

/// A page asked for: the name it comes after, and how many of them at most.
pub(super) struct Page<L> {
    pub after: Option<String>,
    pub limit: L,
}

/// `GET /v1/admin/resources`: `?after` (a Resource's name) and `?limit`
/// (1 to 100, 100 without it).
pub(super) type ResourcesPageQuery = PageQuery<Limit<100>, ResourceAfter>;

impl ResourcesPageQuery {
    pub(super) fn into_page(self) -> Page<usize> {
        let limit = self
            .limit
            .and_then(|limit| usize::try_from(limit.0).ok())
            .unwrap_or(100);
        Page {
            after: self.after.map(|after| after.0),
            limit,
        }
    }
}

/// A name an Application could have (a reserved one too), as `?after` takes
/// it.
#[derive(Deserialize)]
#[serde(try_from = "String")]
pub(super) struct ApplicationAfter(String);

/// A text that is no name an Application could have.
#[derive(Debug, thiserror::Error)]
#[error("not a name an Application could have")]
pub(super) struct NotAnApplicationAfter;

impl TryFrom<String> for ApplicationAfter {
    type Error = NotAnApplicationAfter;

    fn try_from(text: String) -> Result<Self, NotAnApplicationAfter> {
        ApplicationName::check_shaped(&text).map_err(|_| NotAnApplicationAfter)?;
        Ok(Self(text))
    }
}

/// `GET /v1/admin/applications`: `?after` (an Application's name) and
/// `?limit` (1 to [`super::MAX_ADMIN_PAGE`], that many without it).
pub(super) type ApplicationsPageQuery = PageQuery<Limit<100>, ApplicationAfter>;

impl ApplicationsPageQuery {
    pub(super) fn into_page(self) -> Page<u8> {
        let limit = self
            .limit
            .and_then(|limit| u8::try_from(limit.0).ok())
            .unwrap_or(super::MAX_ADMIN_PAGE);
        Page {
            after: self.after.map(|after| after.0),
            limit,
        }
    }
}

/// `GET /v1/admin/grants` and `DELETE /v1/resources/<name>/grants`: who
/// holds a Grant, exactly one of `?group`, `?user`, `?email` and
/// `?everyone=true`, each read as an entry of a list is
/// ([`crate::who::EntryIn`]).
pub(crate) type HolderQuery = shape::HolderQuery<String>;

/// `GET /v1/directory-groups`: `?q`, at most
/// [`crate::oidc::directory::MAX_QUERY_BYTES`] bytes.
pub(crate) type DirectoryGroupsQuery = shape::DirectoryGroupsQuery<String>;

impl HolderQuery {
    /// Who it names; the refusal's words when it names none, more than one,
    /// or a value that is none of its kind.
    pub(crate) fn holder(self) -> Result<Asked, HolderProblem> {
        let everyone = match self.everyone.as_deref() {
            None => None,
            Some("true") => Some(true),
            Some(_) => return Err(HolderProblem("everyone is not true")),
        };
        let source = match self.source.as_deref() {
            None => None,
            Some(word) => Some(
                crate::who::Source::of(word)
                    .ok_or(HolderProblem("source is not directory or platform"))?,
            ),
        };
        // With neither a user nor a Group given, a value out of bounds is
        // the email's, and is said as one.
        let only_an_email = self.user.is_none() && self.group.is_none();
        EntryIn {
            user: self.user,
            group: self.group,
            email: self.email,
            everyone,
            source,
        }
        .read(Takes::PeopleAndEveryone)
        .map_err(|problem| {
            HolderProblem(match problem {
                EntryProblem::Fixed(text) => text,
                EntryProblem::Bounds { .. } if only_an_email => {
                    "email is 1 to 256 bytes without control characters"
                }
                EntryProblem::Bounds { .. } => {
                    "a user id, a Group or an email is 1 to 256 bytes without control characters"
                }
                EntryProblem::NotAnAddress => {
                    "email is not an address: exactly one @, with something on each side of it"
                }
            })
        })
    }
}

/// Why a query does not name one holder: the sentence, never a value.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub(crate) struct HolderProblem(pub(crate) &'static str);

/// The filters of the Operation log's reading, each as the query or the form
/// holds it: [`LogFilter`] by name, all but `limit`. **The one struct of
/// them**: the API's `GET /v1/operation-log` reads its query as this, and the
/// Dashboard's page of the log reads its query and its form as this (the page
/// takes no `limit`, which this does not name, so a `limit` there is
/// ignored).
#[derive(Debug, Default, Deserialize, serde::Serialize)]
pub(crate) struct LogParams {
    pub(crate) user: Option<String>,
    pub(crate) application: Option<String>,
    pub(crate) resource: Option<String>,
    pub(crate) host: Option<String>,
    pub(crate) outcome: Option<String>,
    pub(crate) since: Option<String>,
    pub(crate) until: Option<String>,
    pub(crate) before: Option<String>,
}

/// A filter of the Operation log and the value it was given, if any.
pub(crate) struct Given {
    pub filter: LogFilter,
    pub value: Option<String>,
}

impl LogParams {
    /// Each filter with the value it was given, in [`LogFilter`]'s order.
    pub(crate) fn given(self) -> [Given; 8] {
        let given = |filter, value| Given { filter, value };
        [
            given(LogFilter::User, self.user),
            given(LogFilter::Application, self.application),
            given(LogFilter::Resource, self.resource),
            given(LogFilter::Host, self.host),
            given(LogFilter::Outcome, self.outcome),
            given(LogFilter::Since, self.since),
            given(LogFilter::Until, self.until),
            given(LogFilter::Before, self.before),
        ]
    }

    /// The filters, each checked as the contract's table says, with `limit`
    /// (1 to 1000, 100 without it).
    pub(super) fn into_asked(self, limit: &OperationLogLimit) -> Result<LogQuery, LogProblem> {
        let mut found = BTreeMap::new();
        for Given { filter, value } in self.given() {
            if let Some(value) = value {
                found.insert(filter, value);
            }
        }
        let mut asked = LogQuery::of_filters(found)?;
        if let Some(limit) = &limit.limit {
            asked.limit = limit.0;
        }
        Ok(asked)
    }
}

/// `?limit` of `GET /v1/operation-log` (1 to 1000, 100 without it): read
/// beside [`LogParams`], which the Dashboard's page reads too and which has
/// no `limit`.
pub(super) type OperationLogLimit = LimitQuery<Limit<1000>>;

/// The filters of `GET /v1/operation-log`, read and checked.
#[derive(Debug, Default)]
pub(crate) struct LogQuery {
    pub user: Option<String>,
    pub application: Option<String>,
    pub resource: Option<String>,
    /// The host of a `fetch`, as the list writes it.
    pub host: Option<String>,
    pub outcome: Option<String>,
    pub since: Option<Timestamp>,
    pub until: Option<Timestamp>,
    /// `since` and `until` as they were asked, echoed by the Dashboard's page
    /// and its links.
    pub since_asked: Option<String>,
    pub until_asked: Option<String>,
    pub before: Option<i64>,
    pub limit: i64,
}

words! {
    /// A filter of the Operation log's reading, or its `limit`: the parameter
    /// a value was not taken for; its word is the parameter's name in a query.
    #[derive(PartialOrd, Ord, Hash)]
    LogFilter {
        User => "user",
        Application => "application",
        Resource => "resource",
        Host => "host",
        Outcome => "outcome",
        Since => "since",
        Until => "until",
        Before => "before",
        /// Refused by [`Limit`] in the API's own words; the Dashboard's page
        /// matches it.
        Limit => "limit",
    }
}

/// What is wrong with the filters of a reading of the Operation log.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error("{}", self.message())]
pub(crate) enum LogProblem {
    /// A parameter given twice, or whose value is not percent-encoded.
    Repeated(&'static str),
    /// A value not taken as the contract's table says (empty included).
    Unfit(LogFilter),
    /// `since` not before `until`.
    Order,
}

impl LogProblem {
    /// The API's message, naming the parameter.
    pub fn message(&self) -> String {
        match self {
            Self::Repeated(name) => format!("?{name} is given twice or is not percent-encoded"),
            Self::Order => "?since must be before ?until".into(),
            Self::Unfit(LogFilter::User) => {
                "?user must be a user id of 1 to 256 bytes without control characters".into()
            }
            Self::Unfit(LogFilter::Application) => "?application must be a name an Application could have: 1 to 63 lower-case letters, digits and hyphens".into(),
            Self::Unfit(LogFilter::Resource) => "?resource must be a name a Resource could have".into(),
            Self::Unfit(LogFilter::Host) => format!(
                "?host must be a call's host with its port when it is not 443, as the list writes one, 1 to {} bytes, a name or an address",
                crate::outbound::MAX_FILTER_BYTES
            ),
            Self::Unfit(LogFilter::Outcome) => "?outcome must be allowed, refused, failed or unfinished".into(),
            Self::Unfit(time @ (LogFilter::Since | LogFilter::Until)) => format!(
                "?{} must be RFC 3339 with a date, a time and an offset (Z or ±hh:mm, + written %2B), up to microseconds",
                time.word()
            ),
            Self::Unfit(LogFilter::Before) => "?before must be a positive whole number, written plainly".into(),
            Self::Unfit(LogFilter::Limit) => "?limit must be a whole number from 1 to 1000, written plainly".into(),
        }
    }
}

impl LogQuery {
    /// The filters of [`LogFilter`] (all but `limit`) given, each decoded once, checked as
    /// the API checks them, with the API's `limit` of 100. Shared by the
    /// API and the Dashboard's page of the Operation log, which gives what
    /// its form sent here.
    pub(crate) fn of_filters(mut found: BTreeMap<LogFilter, String>) -> Result<Self, LogProblem> {
        let mut asked = Self {
            limit: 100,
            ..Self::default()
        };
        if let Some(user) = found.remove(&LogFilter::User) {
            if !resources::fits_text(&user, MAX_ENTRY_BYTES) {
                return Err(LogProblem::Unfit(LogFilter::User));
            }
            asked.user = Some(user);
        }
        if let Some(application) = found.remove(&LogFilter::Application) {
            if ApplicationName::check_shaped(&application).is_err() {
                return Err(LogProblem::Unfit(LogFilter::Application));
            }
            asked.application = Some(application);
        }
        if let Some(resource) = found.remove(&LogFilter::Resource) {
            if ResourceName::check(&resource).is_err() {
                return Err(LogProblem::Unfit(LogFilter::Resource));
            }
            asked.resource = Some(resource);
        }
        if let Some(host) = found.remove(&LogFilter::Host) {
            // An entry whose `host` is exactly this text: whatever a call's
            // host with its port could be, 1 to 260 bytes. (A host that is
            // no entry matches nothing, and is no fault.)
            let usable = !host.is_empty() && host.len() <= crate::outbound::MAX_FILTER_BYTES;
            if !usable {
                return Err(LogProblem::Unfit(LogFilter::Host));
            }
            asked.host = Some(host);
        }
        if let Some(outcome) = found.remove(&LogFilter::Outcome) {
            if oplog::Outcome::of(&outcome).is_none() {
                return Err(LogProblem::Unfit(LogFilter::Outcome));
            }
            asked.outcome = Some(outcome);
        }
        let mut times = [None, None];
        for (at, filter) in [(0, LogFilter::Since), (1, LogFilter::Until)] {
            if let Some(text) = found.remove(&filter) {
                let Some(time) = Timestamp::parse_asked(&text) else {
                    return Err(LogProblem::Unfit(filter));
                };
                if let Some(slot) = times.get_mut(at) {
                    *slot = Some(time);
                }
                if at == 0 {
                    asked.since = Some(time);
                    asked.since_asked = Some(text);
                } else {
                    asked.until = Some(time);
                    asked.until_asked = Some(text);
                }
            }
        }
        if let [Some(since), Some(until)] = times
            && since >= until
        {
            return Err(LogProblem::Order);
        }
        if let Some(before) = found.remove(&LogFilter::Before) {
            let Some(before) = plain_number(&before) else {
                return Err(LogProblem::Unfit(LogFilter::Before));
            };
            asked.before = Some(before);
        }
        Ok(asked)
    }

    pub(super) fn filter(&self) -> oplog::Filter<'_> {
        oplog::Filter {
            user: self.user.as_deref(),
            application: self.application.as_deref(),
            resource: self.resource.as_deref(),
            host: self.host.as_deref(),
            outcome: self.outcome.as_deref(),
            since: self.since,
            until: self.until,
            before: self.before,
            limit: self.limit,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_log_filters_say_which_parameter_they_refuse() {
        let said = |filters: &[(&'static str, &str)]| {
            let found = filters
                .iter()
                .filter_map(|(name, value)| Some((LogFilter::of(name)?, (*value).to_owned())))
                .collect();
            LogQuery::of_filters(found).err().map(|p| p.message())
        };
        assert_eq!(
            said(&[
                ("since", "2026-01-02T00:00:00Z"),
                ("until", "2026-01-01T00:00:00Z")
            ])
            .as_deref(),
            Some("?since must be before ?until")
        );
        assert_eq!(
            said(&[("user", "")]).as_deref(),
            Some("?user must be a user id of 1 to 256 bytes without control characters")
        );
        assert_eq!(
            said(&[("outcome", "x")]).as_deref(),
            Some("?outcome must be allowed, refused, failed or unfinished")
        );
        assert_eq!(
            said(&[("before", "0")]).as_deref(),
            Some("?before must be a positive whole number, written plainly")
        );
        assert_eq!(said(&[("outcome", "refused")]), None);
    }
}
