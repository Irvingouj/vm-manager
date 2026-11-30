//! The queries the API's paths take, each a type [`super::inputs::ApiQuery`]
//! reads (ADR 0030): a parameter given twice or written as the path does not
//! take it is `400` `malformed`, and one the path does not name is ignored.
//! A number is a [`Limit`]; a name is checked as the path's own name is.
//!
//! What the Dashboard's pages still read of a query by hand
//! ([`query_parameters`], [`LogQuery::of_filters`]) is here until the
//! Dashboard moves to typed queries of its own.

use std::collections::BTreeMap;

use serde::{Deserialize, Deserializer};

use super::forms::MAX_ENTRY_BYTES;
use super::inputs::{Limit, plain_number};
use crate::app_logs;
use crate::calendar::rfc3339_micros;
use crate::oplog;
use crate::registry::{NameProblem, check_name};
use crate::resources::{self, is_resource_name};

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
            after: self.after.map(|Cursor(id, text)| (id, text)),
            request: self.request,
        }
    }
}

/// A name a Resource could have, as `?after` takes it.
struct ResourceAfter(String);

impl<'de> Deserialize<'de> for ResourceAfter {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        if is_resource_name(&text) {
            Ok(Self(text))
        } else {
            Err(serde::de::Error::custom("not a name a Resource could have"))
        }
    }
}

/// `GET /v1/admin/resources`: `?after` (a Resource's name) and `?limit`
/// (1 to 100, 100 without it).
#[derive(Deserialize)]
pub(super) struct ResourcesPageQuery {
    after: Option<ResourceAfter>,
    limit: Option<Limit<100>>,
}

impl ResourcesPageQuery {
    pub(super) fn into_page(self) -> (Option<String>, usize) {
        let limit = self
            .limit
            .and_then(|limit| usize::try_from(limit.0).ok())
            .unwrap_or(100);
        (self.after.map(|after| after.0), limit)
    }
}

/// A name an Application could have (a reserved one too), as `?after` takes
/// it.
struct ApplicationAfter(String);

impl<'de> Deserialize<'de> for ApplicationAfter {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        if matches!(check_name(&text), Err(NameProblem::Invalid)) {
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
    pub(super) fn into_page(self) -> (Option<String>, u8) {
        let limit = self
            .limit
            .and_then(|limit| u8::try_from(limit.0).ok())
            .unwrap_or(super::MAX_ADMIN_PAGE);
        (self.after.map(|after| after.0), limit)
    }
}

/// A Group, as `?group` takes it: 1 to 256 bytes without a control
/// character.
struct GroupParam(String);

impl<'de> Deserialize<'de> for GroupParam {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        if resources::is_group(&text) {
            Ok(Self(text))
        } else {
            Err(serde::de::Error::custom("not a Group"))
        }
    }
}

/// `GET /v1/admin/grants`: `?group`, one Group.
#[derive(Deserialize)]
pub(super) struct GroupQuery {
    group: GroupParam,
}

impl GroupQuery {
    pub(super) fn group(self) -> String {
        self.group.0
    }
}

/// `GET /v1/operation-log`: the filters of [`LOG_FILTERS`] and `?limit` (1 to
/// 1000, 100 without it).
#[derive(Deserialize)]
pub(super) struct OperationLogQuery {
    user: Option<String>,
    application: Option<String>,
    resource: Option<String>,
    host: Option<String>,
    outcome: Option<String>,
    since: Option<String>,
    until: Option<String>,
    before: Option<String>,
    limit: Option<Limit<1000>>,
}

impl OperationLogQuery {
    /// The filters, each checked as the contract's table says.
    pub(super) fn into_asked(self) -> Result<LogQuery, LogProblem> {
        let mut found = BTreeMap::new();
        for (name, value) in [
            ("user", self.user),
            ("application", self.application),
            ("resource", self.resource),
            ("host", self.host),
            ("outcome", self.outcome),
            ("since", self.since),
            ("until", self.until),
            ("before", self.before),
        ] {
            if let Some(value) = value {
                found.insert(name, value);
            }
        }
        let mut asked = LogQuery::of_filters(found)?;
        if let Some(limit) = self.limit {
            asked.limit = limit.0;
        }
        Ok(asked)
    }
}

/// A parameter given twice, or whose value is not percent-encoded: the
/// name of the parameter.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("?{0} is given twice or is not percent-encoded")]
pub(crate) struct Repeated<'k>(pub(crate) &'k str);

/// A query's parameters, each value percent-decoded (`+` read as a space,
/// as a form writes one), only those named in `known`; `Err` with the name
/// of one given twice or whose value cannot be decoded. A parameter written
/// without `=` has the empty value. Read by the Dashboard's pages.
pub(crate) fn query_parameters<'k>(
    query: Option<&str>,
    known: &[&'k str],
) -> Result<BTreeMap<&'k str, String>, Repeated<'k>> {
    let mut found = BTreeMap::new();
    for pair in query.unwrap_or("").split('&') {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        let Some(name) = known.iter().find(|k| **k == key) else {
            continue;
        };
        let spaced = value.replace('+', " ");
        let Some(decoded) = crate::percent::decode(&spaced, false) else {
            return Err(Repeated(name));
        };
        if found.insert(*name, decoded).is_some() {
            return Err(Repeated(name));
        }
    }
    Ok(found)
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
    pub since: Option<String>,
    pub until: Option<String>,
    pub before: Option<i64>,
    pub limit: i64,
}

/// The filters of `GET /v1/operation-log`, as named in a query.
pub(crate) const LOG_FILTERS: [&str; 8] = [
    "user",
    "application",
    "resource",
    "host",
    "outcome",
    "since",
    "until",
    "before",
];

/// A filter of the Operation log's reading, or its `limit`: the parameter a
/// value was not taken for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LogFilter {
    User,
    Application,
    Resource,
    Host,
    Outcome,
    Since,
    Until,
    Before,
    /// Refused by [`Limit`] in the API's own words; the Dashboard's page
    /// matches it.
    #[expect(
        dead_code,
        reason = "the API's `limit` is read as a `Limit`, whose refusal is serde's; the Dashboard's page matches this variant"
    )]
    Limit,
}

impl LogFilter {
    /// The parameter's name in a query.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Application => "application",
            Self::Resource => "resource",
            Self::Host => "host",
            Self::Outcome => "outcome",
            Self::Since => "since",
            Self::Until => "until",
            Self::Before => "before",
            Self::Limit => "limit",
        }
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
                time.name()
            ),
            Self::Value(LogFilter::Before) => "?before must be a positive whole number, written plainly".into(),
            Self::Value(LogFilter::Limit) => "?limit must be a whole number from 1 to 1000, written plainly".into(),
        }
    }
}

impl LogQuery {
    /// The filters of [`LOG_FILTERS`] given, each decoded once, checked as
    /// the API checks them, with the API's `limit` of 100. Shared by the
    /// API and the Dashboard's page of the Operation log, which gives what
    /// its form sent here.
    pub(crate) fn of_filters(mut found: BTreeMap<&str, String>) -> Result<Self, LogProblem> {
        let mut asked = Self {
            limit: 100,
            ..Self::default()
        };
        if let Some(user) = found.remove("user") {
            if !resources::fits_text(&user, MAX_ENTRY_BYTES) {
                return Err(LogProblem::Value(LogFilter::User));
            }
            asked.user = Some(user);
        }
        if let Some(application) = found.remove("application") {
            if matches!(check_name(&application), Err(NameProblem::Invalid)) {
                return Err(LogProblem::Value(LogFilter::Application));
            }
            asked.application = Some(application);
        }
        if let Some(resource) = found.remove("resource") {
            if !is_resource_name(&resource) {
                return Err(LogProblem::Value(LogFilter::Resource));
            }
            asked.resource = Some(resource);
        }
        if let Some(host) = found.remove("host") {
            // An entry whose `host` is exactly this text: whatever a call's
            // host with its port could be, 1 to 260 bytes. (A host that is
            // no entry matches nothing, and is no fault.)
            let usable = !host.is_empty() && host.len() <= crate::outbound::MAX_FILTER_BYTES;
            if !usable {
                return Err(LogProblem::Value(LogFilter::Host));
            }
            asked.host = Some(host);
        }
        if let Some(outcome) = found.remove("outcome") {
            if !matches!(
                outcome.as_str(),
                "allowed" | "refused" | "failed" | "unfinished"
            ) {
                return Err(LogProblem::Value(LogFilter::Outcome));
            }
            asked.outcome = Some(outcome);
        }
        let mut times = [None, None];
        for (at, name, filter) in [
            (0, "since", LogFilter::Since),
            (1, "until", LogFilter::Until),
        ] {
            if let Some(time) = found.remove(name) {
                let Some(micros) = rfc3339_micros(&time) else {
                    return Err(LogProblem::Value(filter));
                };
                if let Some(slot) = times.get_mut(at) {
                    *slot = Some(micros);
                }
                if at == 0 {
                    asked.since = Some(time);
                } else {
                    asked.until = Some(time);
                }
            }
        }
        if let [Some(since), Some(until)] = times
            && since >= until
        {
            return Err(LogProblem::Order);
        }
        if let Some(before) = found.remove("before") {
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
            since: self.since.as_deref(),
            until: self.until.as_deref(),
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
                .map(|(name, value)| (*name, (*value).to_owned()))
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

    #[test]
    fn the_dashboards_reader_refuses_a_repeated_or_broken_parameter() {
        assert_eq!(
            query_parameters(Some("after=a&after=b"), &["after"]),
            Err(Repeated("after"))
        );
        assert_eq!(
            query_parameters(Some("after=%zz"), &["after"]),
            Err(Repeated("after"))
        );
        assert_eq!(
            query_parameters(Some("x=%zz&after=a+b"), &["after"])
                .ok()
                .and_then(|found| found.get("after").cloned()),
            Some("a b".to_owned())
        );
    }
}
