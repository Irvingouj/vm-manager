use std::collections::BTreeMap;

use super::admin::MAX_ADMIN_PAGE;
use super::forms::MAX_ENTRY_BYTES;
use crate::app_logs::{self};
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

/// Whether `text` is RFC 3339 with a date, a time, up to six digits of a
/// second's fraction, and an offset (`Z` or `±hh:mm`), each part in its
/// range; answers it as microseconds since 1970 (for comparing `since` with
/// `until`).
pub(crate) fn rfc3339_micros(text: &str) -> Option<i64> {
    fn digits(text: &str) -> Option<i64> {
        (!text.is_empty() && text.bytes().all(|b| b.is_ascii_digit()))
            .then(|| text.parse().ok())
            .flatten()
    }
    let date = text.get(..10)?;
    let rest = text.get(10..)?;
    let (year, month, day) = (
        digits(date.get(..4)?)?,
        digits(date.get(5..7)?)?,
        digits(date.get(8..10)?)?,
    );
    if date.get(4..5)? != "-" || date.get(7..8)? != "-" {
        return None;
    }
    let rest = rest.strip_prefix(['T', 't'])?;
    let (hour, minute, second) = (
        digits(rest.get(..2)?)?,
        digits(rest.get(3..5)?)?,
        digits(rest.get(6..8)?)?,
    );
    if rest.get(2..3)? != ":" || rest.get(5..6)? != ":" {
        return None;
    }
    let mut rest = rest.get(8..)?;
    let mut micros = 0;
    if let Some(fraction) = rest.strip_prefix('.') {
        let length = fraction.bytes().take_while(u8::is_ascii_digit).count();
        if length == 0 || length > 6 {
            return None;
        }
        let padded = format!("{:0<6}", fraction.get(..length)?);
        micros = digits(&padded)?;
        rest = fraction.get(length..)?;
    }
    let offset = match rest {
        "Z" | "z" => 0,
        _ => {
            let sign = match rest.get(..1)? {
                "+" => 1,
                "-" => -1,
                _ => return None,
            };
            if rest.len() != 6 || rest.get(3..4)? != ":" {
                return None;
            }
            let (h, m) = (digits(rest.get(1..3)?)?, digits(rest.get(4..6)?)?);
            if h > 23 || m > 59 {
                return None;
            }
            sign * (h * 60 + m)
        }
    };
    let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
    let days_in_month = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return None,
    };
    if year < 1 || day < 1 || day > days_in_month || hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    // Days since 1970-01-01 (the civil-from-days inverse).
    let (y, m) = if month <= 2 {
        (year - 1, month + 9)
    } else {
        (year, month - 3)
    };
    let era = y.div_euclid(400);
    let year_of_era = y - era * 400;
    let day_of_year = (153 * m + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days = era * 146_097 + day_of_era - 719_468;
    let seconds = days * 86_400 + hour * 3600 + minute * 60 + second - offset * 60;
    Some(seconds * 1_000_000 + micros)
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
#[derive(Debug, PartialEq, Eq)]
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
