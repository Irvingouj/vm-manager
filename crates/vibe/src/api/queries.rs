//! The queries the API's paths take, each a type [`super::inputs::ApiQuery`]
//! reads (ADR 0030): a parameter given twice or written as the path does not
//! take it is `400` `malformed`, and one the path does not name is ignored.
//! A number is a [`Limit`]; a name is checked as the path's own name is.
//!
//! The Dashboard's pages read their own queries as `page_input::PageQuery`
//! and hand [`LogQuery::of_filters`] the filters it checks.

use std::collections::BTreeMap;

use serde::{Deserialize, Deserializer};

use super::forms::MAX_ENTRY_BYTES;
use super::inputs::{Limit, plain_number};
use crate::app_logs;
use crate::calendar::Timestamp;
use crate::oplog;
use crate::registry::ApplicationName;
use crate::resources::{self, Group, ResourceName};

const _: () = assert!(super::MAX_ADMIN_PAGE == 100 && oplog::MAX_READ == 1000);

/// The most Versions one answer holds.
const MAX_VERSIONS: i64 = 1000;

/// `GET /v1/applications/<name>/versions`: `?limit`, the newest 1 to 1000;
/// all of them (up to 1000) without it.
#[derive(Deserialize)]
pub(super) struct VersionsQuery {
    limit: Option<Limit<MAX_VERSIONS>>,
}

impl VersionsQuery {
    pub(super) fn limit(&self) -> u16 {
        self.limit
            .and_then(|limit| u16::try_from(limit.0).ok())
            .unwrap_or(app_logs::MAX_READ)
    }
}

/// A cursor of the logs: the decimal digits of an entry's `id`, or `0`.
struct Cursor(i64, String);

impl<'de> Deserialize<'de> for Cursor {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        app_logs::cursor(&text)
            .map(|id| Self(id, text))
            .ok_or_else(|| serde::de::Error::custom("not a cursor"))
    }
}

/// `GET /v1/applications/<name>/logs`: `?limit` (1 to 1000, 100 without it),
/// `?after` (a cursor) and `?request`.
#[derive(Deserialize)]
pub(super) struct LogsQuery {
    limit: Option<Limit<1000>>,
    after: Option<Cursor>,
    request: Option<String>,
}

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
struct ResourceAfter(String);

impl<'de> Deserialize<'de> for ResourceAfter {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        if ResourceName::check(&text).is_ok() {
            Ok(Self(text))
        } else {
            Err(serde::de::Error::custom("not a name a Resource could have"))
        }
    }
}

/// A page asked for: the name it comes after, and how many of them at most.
pub(super) struct Page<L> {
    pub after: Option<String>,
    pub limit: L,
}

/// `GET /v1/admin/resources`: `?after` (a Resource's name) and `?limit`
/// (1 to 100, 100 without it).
#[derive(Deserialize)]
pub(super) struct ResourcesPageQuery {
    after: Option<ResourceAfter>,
    limit: Option<Limit<100>>,
}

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
struct ApplicationAfter(String);

impl<'de> Deserialize<'de> for ApplicationAfter {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        if ApplicationName::check_shaped(&text).is_err() {
            Err(serde::de::Error::custom(
                "not a name an Application could have",
            ))
        } else {
            Ok(Self(text))
        }
    }
}

/// `GET /v1/admin/applications`: `?after` (an Application's name) and
/// `?limit` (1 to [`super::MAX_ADMIN_PAGE`], that many without it).
#[derive(Deserialize)]
pub(super) struct ApplicationsPageQuery {
    after: Option<ApplicationAfter>,
    limit: Option<Limit<100>>,
}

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

/// A Group, as `?group` takes it: 1 to 256 bytes without a control
/// character.
struct GroupParam(Group);

impl<'de> Deserialize<'de> for GroupParam {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Group::from_owned(text)
            .map(Self)
            .map_err(|_| serde::de::Error::custom("not a Group"))
    }
}

/// `GET /v1/admin/grants`: `?group`, one Group.
#[derive(Deserialize)]
pub(super) struct GroupQuery {
    group: GroupParam,
}

impl GroupQuery {
    pub(super) fn group(self) -> Group {
        self.group.0
    }
}

/// The filters of the Operation log's reading, each as the query or the form
/// holds it: [`LogFilter`] by name, all but `limit`. **The one struct of
/// them**: the API's `GET /v1/operation-log` reads its query as this, and the
/// Dashboard's page of the log reads its query and its form as this (the page
/// takes no `limit`, which this does not name, so a `limit` there is
/// ignored).
#[derive(Debug, Default, Deserialize)]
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
#[derive(Deserialize)]
pub(super) struct OperationLogLimit {
    limit: Option<Limit<1000>>,
}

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
    Value(LogFilter),
    /// `since` not before `until`.
    Order,
}

impl LogProblem {
    /// The API's message, naming the parameter.
    pub fn message(&self) -> String {
        match self {
            Self::Repeated(name) => format!("?{name} is given twice or is not percent-encoded"),
            Self::Order => "?since must be before ?until".into(),
            Self::Value(LogFilter::User) => {
                "?user must be a user id of 1 to 256 bytes without control characters".into()
            }
            Self::Value(LogFilter::Application) => "?application must be a name an Application could have: 1 to 63 lower-case letters, digits and hyphens".into(),
            Self::Value(LogFilter::Resource) => "?resource must be a name a Resource could have".into(),
            Self::Value(LogFilter::Host) => format!(
                "?host must be a call's host with its port when it is not 443, as the list writes one, 1 to {} bytes, a name or an address",
                crate::outbound::MAX_FILTER_BYTES
            ),
            Self::Value(LogFilter::Outcome) => "?outcome must be allowed, refused, failed or unfinished".into(),
            Self::Value(time @ (LogFilter::Since | LogFilter::Until)) => format!(
                "?{} must be RFC 3339 with a date, a time and an offset (Z or ±hh:mm, + written %2B), up to microseconds",
                time.word()
            ),
            Self::Value(LogFilter::Before) => "?before must be a positive whole number, written plainly".into(),
            Self::Value(LogFilter::Limit) => "?limit must be a whole number from 1 to 1000, written plainly".into(),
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
                return Err(LogProblem::Value(LogFilter::User));
            }
            asked.user = Some(user);
        }
        if let Some(application) = found.remove(&LogFilter::Application) {
            if ApplicationName::check_shaped(&application).is_err() {
                return Err(LogProblem::Value(LogFilter::Application));
            }
            asked.application = Some(application);
        }
        if let Some(resource) = found.remove(&LogFilter::Resource) {
            if ResourceName::check(&resource).is_err() {
                return Err(LogProblem::Value(LogFilter::Resource));
            }
            asked.resource = Some(resource);
        }
        if let Some(host) = found.remove(&LogFilter::Host) {
            // An entry whose `host` is exactly this text: whatever a call's
            // host with its port could be, 1 to 260 bytes. (A host that is
            // no entry matches nothing, and is no fault.)
            let usable = !host.is_empty() && host.len() <= crate::outbound::MAX_FILTER_BYTES;
            if !usable {
                return Err(LogProblem::Value(LogFilter::Host));
            }
            asked.host = Some(host);
        }
        if let Some(outcome) = found.remove(&LogFilter::Outcome) {
            if oplog::Outcome::of(&outcome).is_none() {
                return Err(LogProblem::Value(LogFilter::Outcome));
            }
            asked.outcome = Some(outcome);
        }
        let mut times = [None, None];
        for (at, filter) in [(0, LogFilter::Since), (1, LogFilter::Until)] {
            if let Some(text) = found.remove(&filter) {
                let Some(time) = Timestamp::parse_asked(&text) else {
                    return Err(LogProblem::Value(filter));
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
                return Err(LogProblem::Value(LogFilter::Before));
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
