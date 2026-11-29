use std::collections::BTreeMap;

use super::admin::MAX_ADMIN_PAGE;
use super::forms::MAX_ENTRY_BYTES;
use crate::app_logs::{self};
use crate::calendar::rfc3339_micros;
use crate::oplog::{self};
use crate::registry::{NameProblem, check_name};
use crate::resources::{self, is_resource_name};

/// The parameters of `GET /v1/applications/<name>/logs`: `limit` (1 to
/// 1000, written plainly; 100 without it), `after` (a cursor) and `request`,
/// each at most once and percent-decoded; others are ignored. `None` for
/// anything else.
pub(super) fn logs_query(query: Option<&str>) -> Option<app_logs::Query> {
    let mut limit = None;
    let mut after = None;
    let mut request = None;
    for pair in query.unwrap_or("").split('&') {
        if pair.is_empty() {
            continue;
        }
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        let slot = match key {
            "limit" => &mut limit,
            "after" => &mut after,
            "request" => &mut request,
            _ => continue,
        };
        if slot.is_some() {
            return None;
        }
        *slot = Some(crate::percent::decode(value, false)?);
    }
    let limit = match limit {
        None => 100,
        Some(text) => plain_limit(&text)?,
    };
    let after = match after {
        None => None,
        Some(text) => Some((app_logs::cursor(&text)?, text)),
    };
    Some(app_logs::Query {
        limit,
        after,
        request,
    })
}

/// The most Versions one answer holds.
const MAX_VERSIONS: u16 = 1000;

/// The `?limit` of a list of Versions: the newest 1 to [`MAX_VERSIONS`], by
/// default all of those; `None` when malformed or given twice. Other parameters are
/// ignored.
pub(super) fn versions_limit(query: Option<&str>) -> Option<u16> {
    let mut limit = None;
    for pair in query.unwrap_or("").split('&') {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        if key != "limit" {
            continue;
        }
        if limit.is_some() {
            return None;
        }
        let given = plain_limit(&crate::percent::decode(value, false)?)?;
        limit = Some((given <= MAX_VERSIONS).then_some(given)?);
    }
    Some(limit.unwrap_or(MAX_VERSIONS))
}

/// A limit written plainly: digits, no sign, no leading zero, 1 to 1000.
fn plain_limit(text: &str) -> Option<u16> {
    let canonical = !text.is_empty()
        && !text.starts_with('0')
        && text.len() <= 4
        && text.bytes().all(|b| b.is_ascii_digit());
    let limit: u16 = canonical.then(|| text.parse().ok()).flatten()?;
    (1..=app_logs::MAX_READ).contains(&limit).then_some(limit)
}

/// `?after` and `?limit` of `GET /v1/admin/resources`.
pub(super) fn resource_list_query(query: Option<&str>) -> Result<(Option<String>, usize), String> {
    let mut found = query_parameters(query, &["after", "limit"])
        .map_err(|name| format!("?{name} is given twice or is not percent-encoded"))?;
    let limit = match found.get("limit") {
        None => 100,
        Some(text) => plain_number(text)
            .and_then(|n| usize::try_from(n).ok())
            .filter(|n| (1..=100).contains(n))
            .ok_or_else(|| {
                "?limit must be a whole number from 1 to 100, written plainly".to_owned()
            })?,
    };
    let after = found.remove("after");
    if let Some(after) = &after
        && !is_resource_name(after)
    {
        return Err("?after must be a name a Resource could have: 1 to 63 lower-case letters, digits and underscores, starting with a letter".into());
    }
    Ok((after, limit))
}

/// A query's parameters, each value percent-decoded (`+` read as a space,
/// as a form writes one), only those named in `known`; `Err` with the name
/// of one given twice or whose value cannot be decoded. A parameter written
/// without `=` has the empty value.
pub(crate) fn query_parameters<'k>(
    query: Option<&str>,
    known: &[&'k str],
) -> Result<BTreeMap<&'k str, String>, &'k str> {
    let mut found = BTreeMap::new();
    for pair in query.unwrap_or("").split('&') {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        let Some(name) = known.iter().find(|k| **k == key) else {
            continue;
        };
        let spaced = value.replace('+', " ");
        let Some(decoded) = crate::percent::decode(&spaced, false) else {
            return Err(name);
        };
        if found.insert(*name, decoded).is_some() {
            return Err(name);
        }
    }
    Ok(found)
}

/// `?after` and `?limit` of `GET /v1/admin/applications`.
pub(crate) fn admin_list_query(query: Option<&str>) -> Result<(Option<String>, u8), String> {
    let mut found = query_parameters(query, &["after", "limit"])
        .map_err(|name| format!("?{name} is given twice or is not percent-encoded"))?;
    let limit = match found.get("limit") {
        None => MAX_ADMIN_PAGE,
        Some(text) => plain_number(text)
            .and_then(|n| u8::try_from(n).ok())
            .filter(|n| (1..=MAX_ADMIN_PAGE).contains(n))
            .ok_or_else(|| {
                "?limit must be a whole number from 1 to 100, written plainly".to_owned()
            })?,
    };
    let after = found.remove("after");
    if let Some(after) = &after
        && matches!(check_name(after), Err(NameProblem::Invalid))
    {
        return Err("?after must be a name an Application could have: 1 to 63 lower-case letters, digits and hyphens".into());
    }
    Ok((after, limit))
}

/// A whole number written plainly: digits, no sign, no leading zero, above
/// 0, at most 18 digits.
pub(crate) fn plain_number(text: &str) -> Option<i64> {
    let canonical = !text.is_empty()
        && !text.starts_with('0')
        && text.len() <= 18
        && text.bytes().all(|b| b.is_ascii_digit());
    canonical.then(|| text.parse().ok()).flatten()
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

/// What is wrong with the filters of a reading of the Operation log.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error("{}", self.message())]
pub(crate) enum LogProblem {
    /// A parameter given twice, or whose value is not percent-encoded.
    Repeated(&'static str),
    /// A value not taken as the contract's table says (empty included).
    Value(&'static str),
    /// `since` not before `until`.
    Order,
}

impl LogProblem {
    /// The API's message, naming the parameter.
    pub fn message(&self) -> String {
        match self {
            Self::Repeated(name) => format!("?{name} is given twice or is not percent-encoded"),
            Self::Order => "?since must be before ?until".into(),
            Self::Value("user") => {
                "?user must be a user id of 1 to 256 bytes without control characters".into()
            }
            Self::Value("application") => "?application must be a name an Application could have: 1 to 63 lower-case letters, digits and hyphens".into(),
            Self::Value("resource") => "?resource must be a name a Resource could have".into(),
            Self::Value("host") => format!(
                "?host must be a call's host with its port when it is not 443, as the list writes one, 1 to {} bytes, a name or an address",
                crate::outbound::MAX_FILTER_BYTES
            ),
            Self::Value("outcome") => "?outcome must be allowed, refused, failed or unfinished".into(),
            Self::Value(time @ ("since" | "until")) => format!(
                "?{time} must be RFC 3339 with a date, a time and an offset (Z or ±hh:mm, + written %2B), up to microseconds"
            ),
            Self::Value("before") => "?before must be a positive whole number, written plainly".into(),
            Self::Value(_) => "?limit must be a whole number from 1 to 1000, written plainly".into(),
        }
    }
}

impl LogQuery {
    /// Every parameter's problem is told naming it.
    pub(super) fn read(query: Option<&str>) -> Result<Self, LogProblem> {
        let mut names = LOG_FILTERS.to_vec();
        names.push("limit");
        let mut found = query_parameters(query, &names).map_err(LogProblem::Repeated)?;
        let limit = found.remove("limit");
        let mut asked = Self::of_filters(found)?;
        if let Some(limit) = limit {
            asked.limit = plain_number(&limit)
                .filter(|n| (1..=i64::from(oplog::MAX_READ)).contains(n))
                .ok_or(LogProblem::Value("limit"))?;
        }
        Ok(asked)
    }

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
                return Err(LogProblem::Value("user"));
            }
            asked.user = Some(user);
        }
        if let Some(application) = found.remove("application") {
            if matches!(check_name(&application), Err(NameProblem::Invalid)) {
                return Err(LogProblem::Value("application"));
            }
            asked.application = Some(application);
        }
        if let Some(resource) = found.remove("resource") {
            if !is_resource_name(&resource) {
                return Err(LogProblem::Value("resource"));
            }
            asked.resource = Some(resource);
        }
        if let Some(host) = found.remove("host") {
            // An entry whose `host` is exactly this text: whatever a call's
            // host with its port could be, 1 to 260 bytes. (A host that is
            // no entry matches nothing, and is no fault.)
            let usable = !host.is_empty() && host.len() <= crate::outbound::MAX_FILTER_BYTES;
            if !usable {
                return Err(LogProblem::Value("host"));
            }
            asked.host = Some(host);
        }
        if let Some(outcome) = found.remove("outcome") {
            if !matches!(
                outcome.as_str(),
                "allowed" | "refused" | "failed" | "unfinished"
            ) {
                return Err(LogProblem::Value("outcome"));
            }
            asked.outcome = Some(outcome);
        }
        let mut times = [None, None];
        for (at, name) in [(0, "since"), (1, "until")] {
            if let Some(time) = found.remove(name) {
                let Some(micros) = rfc3339_micros(&time) else {
                    return Err(LogProblem::Value(name));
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
                return Err(LogProblem::Value("before"));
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
