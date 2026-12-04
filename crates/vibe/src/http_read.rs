//! Reading part of a representation, and reading it on a condition: the
//! decision of RFC 9110 sections 13 (conditional requests) and 14 (range
//! requests) for a `GET` or a `HEAD`, as pure functions.
//!
//! It knows nothing of where the bytes are: what it is given is the texts of
//! the request's headers (or the members of an explicit condition), and what
//! the representation is (its size, its entity tag, the time it was last
//! changed); what it answers is the bytes to read, or that the request is not
//! to be served ([`Verdict`]). Storage's `get` and, after it, the files
//! Ingress serves are both decided here.
//!
//! - [`Conditions`]: `If-Match`, `If-Unmodified-Since`, `If-None-Match`,
//!   `If-Modified-Since` and `If-Range`, read from header texts
//!   ([`Conditions::of_headers`]) or made of the four members of an explicit
//!   condition ([`Conditions::of_members`]). A header that is empty, or a
//!   date that is no HTTP date, is as if it were not sent.
//! - [`RangeAsk`]: a `Range` header's text ([`RangeAsk::of_header`]), or an
//!   explicit offset and length, or a suffix.
//! - [`decide`]: the conditions in section 13.2.2's order, then the range.
//!
//! Chosen by the agent, as the contract says (blackbox/CONTRACT.md, "Reading
//! part of a file, and reading on a condition"): a `Range` header with a
//! unit other than `bytes`, that is malformed, or that holds more than one
//! range is ignored (the whole is read); the explicit forms are refused only
//! when their offset is past the end.

use crate::calendar::Timestamp;
use crate::clock;

/// The one unit of a range this program reads and writes (RFC 9110 section 14.1).
pub const RANGE_UNIT: &[u8] = b"bytes";

/// How an entity tag is compared with another (RFC 9110 section 8.8.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Strength {
    Strong,
    Weak,
}

/// An entity tag as a header writes it: its opaque text and whether it is
/// weak (`W/"..."`).
#[derive(Clone, Debug, PartialEq, Eq)]
struct Tag {
    strength: Strength,
    opaque: String,
}

/// What an `If-Match` or an `If-None-Match` names.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Tags {
    /// `*`: any representation there is.
    Any,
    /// A list of entity tags (a tag that could not be read is left out, so
    /// that it matches nothing).
    Listed(Vec<Tag>),
}

impl Tags {
    /// Whether the representation's tag (strong, `etag` opaque) is one of
    /// these, by the comparison `how`.
    fn matches(&self, etag: &str, how: Strength) -> bool {
        match self {
            Self::Any => true,
            Self::Listed(tags) => tags.iter().any(|tag| {
                tag.opaque == etag && (how == Strength::Weak || tag.strength == Strength::Strong)
            }),
        }
    }
}

/// What an `If-Range` holds: the validator the `Range` is to be read on.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Validator {
    /// An entity tag in quotes.
    Tag(Tag),
    /// An HTTP date.
    Date(Timestamp),
    /// Anything else: it matches nothing.
    Unreadable,
}

/// The conditions of a read. Made by [`Conditions::of_headers`] or
/// [`Conditions::of_members`]; `Conditions::default()` has none.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Conditions {
    if_match: Option<Tags>,
    if_unmodified_since: Option<Timestamp>,
    if_none_match: Option<Tags>,
    if_modified_since: Option<Timestamp>,
    if_range: Option<Validator>,
}

/// The texts of a request's headers, each as the client sent it.
#[derive(Clone, Copy, Debug, Default)]
pub struct HeaderTexts<'a> {
    pub if_match: Option<&'a str>,
    pub if_none_match: Option<&'a str>,
    /// `If-Modified-Since`.
    pub if_changed: Option<&'a str>,
    /// `If-Unmodified-Since`.
    pub if_unchanged: Option<&'a str>,
    pub if_range: Option<&'a str>,
}

/// The members of an explicit condition: an entity tag's opaque text (no
/// quotes) and times.
#[derive(Clone, Copy, Debug, Default)]
pub struct Members<'a> {
    pub etag_matches: Option<&'a str>,
    pub etag_does_not_match: Option<&'a str>,
    pub uploaded_before: Option<Timestamp>,
    pub uploaded_after: Option<Timestamp>,
}

/// A header's text, none when it is empty.
fn present(text: Option<&str>) -> Option<&str> {
    text.map(str::trim).filter(|text| !text.is_empty())
}

/// The entity tags a header names, or `*`.
fn tags_of(text: &str) -> Tags {
    if text == "*" {
        return Tags::Any;
    }
    let mut listed = Vec::new();
    let mut rest = text;
    loop {
        rest = rest.trim_start_matches(|c: char| c == ',' || c.is_ascii_whitespace());
        if rest.is_empty() {
            break;
        }
        match tag_at(rest) {
            Some((tag, tail)) => {
                listed.push(tag);
                rest = tail;
            }
            // Not a tag: passed over up to the next comma.
            None => rest = rest.split_once(',').map_or("", |(_, tail)| tail),
        }
    }
    Tags::Listed(listed)
}

/// The entity tag `text` begins with, and what follows it.
fn tag_at(text: &str) -> Option<(Tag, &str)> {
    let (strength, quoted) = match text.strip_prefix("W/") {
        Some(quoted) => (Strength::Weak, quoted),
        None => (Strength::Strong, text),
    };
    let (opaque, tail) = quoted.strip_prefix('"')?.split_once('"')?;
    Some((
        Tag {
            strength,
            opaque: opaque.to_owned(),
        },
        tail,
    ))
}

/// The time an HTTP date says (RFC 9110 section 5.6.7, the three forms), or
/// none when the text is none.
fn http_date(text: &str) -> Option<Timestamp> {
    let time = httpdate::parse_http_date(text.trim()).ok()?;
    clock::unix_seconds_of(time).map(Timestamp::from_unix_seconds)
}

/// What an `If-Range` says: a tag in quotes and nothing after it, or a date.
fn validator_of(text: &str) -> Validator {
    if let Some((tag, tail)) = tag_at(text) {
        return if tail.is_empty() {
            Validator::Tag(tag)
        } else {
            Validator::Unreadable
        };
    }
    http_date(text).map_or(Validator::Unreadable, Validator::Date)
}

impl Conditions {
    /// The conditions the headers state.
    #[must_use]
    pub fn of_headers(headers: &HeaderTexts<'_>) -> Self {
        let date = |text| present(text).and_then(http_date);
        Self {
            if_match: present(headers.if_match).map(tags_of),
            if_unmodified_since: date(headers.if_unchanged),
            if_none_match: present(headers.if_none_match).map(tags_of),
            if_modified_since: date(headers.if_changed),
            if_range: present(headers.if_range).map(validator_of),
        }
    }

    /// The conditions the members state (there is no `If-Range` of them).
    #[must_use]
    pub fn of_members(members: &Members<'_>) -> Self {
        let tags = |opaque: Option<&str>| {
            opaque.map(|opaque| {
                Tags::Listed(vec![Tag {
                    strength: Strength::Strong,
                    opaque: opaque.to_owned(),
                }])
            })
        };
        Self {
            if_match: tags(members.etag_matches),
            if_unmodified_since: members.uploaded_before,
            if_none_match: tags(members.etag_does_not_match),
            if_modified_since: members.uploaded_after,
            if_range: None,
        }
    }

    /// Whether the conditions are none at all.
    #[must_use]
    pub fn is_none(&self) -> bool {
        *self == Self::default()
    }

    /// The first condition that does not hold, in the order of RFC 9110
    /// section 13.2.2 for a `GET`: `If-Match`, else `If-Unmodified-Since`;
    /// then `If-None-Match`, else `If-Modified-Since`.
    fn unmet(&self, file: &Representation<'_>) -> Option<Verdict> {
        let changed = file.last_modified.unix_seconds();
        match (&self.if_match, self.if_unmodified_since) {
            (Some(tags), _) => {
                if !tags.matches(file.etag, Strength::Strong) {
                    return Some(Verdict::PreconditionFailed);
                }
            }
            (None, Some(date)) => {
                if changed > date.unix_seconds() {
                    return Some(Verdict::PreconditionFailed);
                }
            }
            (None, None) => {}
        }
        match (&self.if_none_match, self.if_modified_since) {
            (Some(tags), _) => {
                if tags.matches(file.etag, Strength::Weak) {
                    return Some(Verdict::NotModified);
                }
            }
            (None, Some(date)) => {
                if changed <= date.unix_seconds() {
                    return Some(Verdict::NotModified);
                }
            }
            (None, None) => {}
        }
        None
    }

    /// Whether the `If-Range` validator, if there is one, matches the
    /// representation: with none, the range stands.
    fn range_stands(&self, file: &Representation<'_>) -> bool {
        match &self.if_range {
            None => true,
            Some(Validator::Tag(tag)) => {
                tag.strength == Strength::Strong && tag.opaque == file.etag
            }
            Some(Validator::Date(date)) => date.unix_seconds() == file.last_modified.unix_seconds(),
            Some(Validator::Unreadable) => false,
        }
    }
}

/// What the decision knows of the representation.
#[derive(Clone, Copy, Debug)]
pub struct Representation<'a> {
    /// Its length in bytes.
    pub size: u64,
    /// Its entity tag's opaque text: a strong validator.
    pub etag: &'a str,
    /// When it was last changed.
    pub last_modified: Timestamp,
}

/// Bytes of a representation: from `offset`, `length` of them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    pub offset: u64,
    pub length: u64,
}

/// A `Range` header as it was read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HeaderRange {
    /// Absent, another unit, malformed or several ranges: the whole.
    Ignored,
    /// `first-last`, or `first-` without a last.
    From { first: u64, last: Option<u64> },
    /// `-n`: the last `n` bytes.
    Last(u64),
}

/// A number of ASCII digits, saturating at the most a `u64` holds.
fn digits(text: &str) -> Option<u64> {
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(text.bytes().fold(0_u64, |n, b| {
        n.saturating_mul(10)
            .saturating_add(u64::from(b.saturating_sub(b'0')))
    }))
}

impl HeaderRange {
    /// RFC 9110 section 14.1 and 14.2: `bytes=` and one range-spec.
    fn of(text: &str) -> Self {
        let Some((unit, set)) = text.trim().split_once('=') else {
            return Self::Ignored;
        };
        if !unit.trim().as_bytes().eq_ignore_ascii_case(RANGE_UNIT) {
            return Self::Ignored;
        }
        let mut specs = set.split(',').map(str::trim).filter(|s| !s.is_empty());
        let (Some(spec), None) = (specs.next(), specs.next()) else {
            // None, or several: `multipart/byteranges` is not answered.
            return Self::Ignored;
        };
        let Some((first, last)) = spec.split_once('-') else {
            return Self::Ignored;
        };
        let (first, last) = (first.trim(), last.trim());
        if first.is_empty() {
            return digits(last).map_or(Self::Ignored, Self::Last);
        }
        if last.is_empty() {
            return digits(first).map_or(Self::Ignored, |first| Self::From { first, last: None });
        }
        match (digits(first), digits(last)) {
            (Some(first), Some(last)) if first <= last => Self::From {
                first,
                last: Some(last),
            },
            _ => Self::Ignored,
        }
    }
}

/// The range a read asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RangeAsk {
    /// `{ offset, length }` of an explicit range, at least one of them.
    Explicit {
        offset: Option<u64>,
        length: Option<u64>,
    },
    /// `{ suffix }`: the last `suffix` bytes.
    Suffix(u64),
    /// A request's `Range` header (none when it did not have one); its
    /// `If-Range` is read with it.
    Header(Option<String>),
}

impl RangeAsk {
    /// The ask of a `Range` header's text, none when there was none.
    #[must_use]
    pub fn of_header(text: Option<&str>) -> Self {
        Self::Header(present(text).map(str::to_owned))
    }
}

/// What the decision answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Taking {
    /// The whole representation, as no range was asked, or the one asked was
    /// ignored (not read, or its `If-Range` did not match).
    Whole,
    /// Bytes of it, as a range asked.
    Part(Span),
}

/// The outcome of a read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Serve these bytes.
    Read(Taking),
    /// `If-None-Match` or `If-Modified-Since` held the read back (`304`).
    NotModified,
    /// `If-Match` or `If-Unmodified-Since` failed (`412`).
    PreconditionFailed,
    /// The range's first byte is at or past the end (`416`).
    NotSatisfiable,
}

/// Decides a read of `file`: the conditions first (so that a read that is
/// not to be served is never refused for its range), then the range.
#[must_use]
pub fn decide(
    conditions: &Conditions,
    range: Option<&RangeAsk>,
    file: &Representation<'_>,
) -> Verdict {
    if let Some(unmet) = conditions.unmet(file) {
        return unmet;
    }
    let size = file.size;
    let part = |offset: u64, length: u64| Verdict::Read(Taking::Part(Span { offset, length }));
    match range {
        None => Verdict::Read(Taking::Whole),
        Some(RangeAsk::Explicit { offset, length }) => {
            let offset = offset.unwrap_or(0);
            if offset > size {
                return Verdict::NotSatisfiable;
            }
            let room = size.saturating_sub(offset);
            part(offset, length.map_or(room, |length| length.min(room)))
        }
        Some(RangeAsk::Suffix(suffix)) => {
            let length = (*suffix).min(size);
            part(size.saturating_sub(length), length)
        }
        Some(RangeAsk::Header(None)) => Verdict::Read(Taking::Whole),
        Some(RangeAsk::Header(Some(text))) => {
            if !conditions.range_stands(file) {
                return Verdict::Read(Taking::Whole);
            }
            match HeaderRange::of(text) {
                HeaderRange::Ignored => Verdict::Read(Taking::Whole),
                HeaderRange::From { first, last } => {
                    if first >= size {
                        return Verdict::NotSatisfiable;
                    }
                    let end = last.map_or(size, |last| last.saturating_add(1).min(size));
                    part(first, end.saturating_sub(first))
                }
                HeaderRange::Last(n) => {
                    if n == 0 || size == 0 {
                        return Verdict::NotSatisfiable;
                    }
                    let length = n.min(size);
                    part(size.saturating_sub(length), length)
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ETAG: &str = "abc123";

    fn file(size: u64) -> Representation<'static> {
        Representation {
            size,
            etag: ETAG,
            // Sun, 06 Nov 1994 08:49:37 GMT
            last_modified: Timestamp::from_unix_seconds(784_111_777),
        }
    }

    fn header(text: &str, size: u64) -> Verdict {
        decide(
            &Conditions::default(),
            Some(&RangeAsk::of_header(Some(text))),
            &file(size),
        )
    }

    fn part(offset: u64, length: u64) -> Verdict {
        Verdict::Read(Taking::Part(Span { offset, length }))
    }

    const WHOLE: Verdict = Verdict::Read(Taking::Whole);

    #[test]
    fn a_range_header_is_read_as_section_14_says() {
        assert_eq!(header("bytes=0-9", 100), part(0, 10));
        assert_eq!(header("bytes=90-", 100), part(90, 10));
        assert_eq!(header("bytes=0-", 100), part(0, 100));
        assert_eq!(header("bytes=-10", 100), part(90, 10));
        assert_eq!(header("bytes=-500", 100), part(0, 100));
        assert_eq!(header("bytes=50-5000", 100), part(50, 50));
        assert_eq!(header("BYTES = 1-2", 100), part(1, 2));
        assert_eq!(header("bytes=0-1,", 100), part(0, 2));
    }

    #[test]
    fn a_range_header_that_is_no_range_reads_the_whole() {
        for text in [
            "",
            "bytes=",
            "bytes=abc",
            "bytes=5-2",
            "bytes=-",
            "bytes=0-1,5-6",
            "items=0-1",
            "0-1",
            "bytes=+1-2",
        ] {
            assert_eq!(header(text, 100), WHOLE, "{text:?}");
        }
        assert_eq!(
            decide(
                &Conditions::default(),
                Some(&RangeAsk::of_header(None)),
                &file(100)
            ),
            WHOLE
        );
        assert_eq!(decide(&Conditions::default(), None, &file(100)), WHOLE);
    }

    #[test]
    fn a_header_range_that_cannot_be_satisfied_is_refused() {
        assert_eq!(header("bytes=100-", 100), Verdict::NotSatisfiable);
        assert_eq!(header("bytes=500-600", 100), Verdict::NotSatisfiable);
        assert_eq!(header("bytes=-0", 100), Verdict::NotSatisfiable);
        assert_eq!(header("bytes=0-", 0), Verdict::NotSatisfiable);
        assert_eq!(header("bytes=-5", 0), Verdict::NotSatisfiable);
        assert_eq!(
            header("bytes=99999999999999999999999-", 100),
            Verdict::NotSatisfiable
        );
    }

    fn explicit(offset: Option<u64>, length: Option<u64>, size: u64) -> Verdict {
        decide(
            &Conditions::default(),
            Some(&RangeAsk::Explicit { offset, length }),
            &file(size),
        )
    }

    #[test]
    fn an_explicit_range_is_cut_to_the_end_and_refused_only_past_it() {
        assert_eq!(explicit(Some(10), Some(5), 100), part(10, 5));
        assert_eq!(explicit(Some(10), None, 100), part(10, 90));
        assert_eq!(explicit(None, Some(5), 100), part(0, 5));
        assert_eq!(explicit(Some(90), Some(50), 100), part(90, 10));
        assert_eq!(explicit(Some(100), None, 100), part(100, 0));
        assert_eq!(explicit(Some(101), None, 100), Verdict::NotSatisfiable);
        assert_eq!(explicit(Some(0), None, 0), part(0, 0));
        assert_eq!(explicit(Some(1), None, 0), Verdict::NotSatisfiable);
        let suffix = |n, size| {
            decide(
                &Conditions::default(),
                Some(&RangeAsk::Suffix(n)),
                &file(size),
            )
        };
        assert_eq!(suffix(10, 100), part(90, 10));
        assert_eq!(suffix(500, 100), part(0, 100));
        assert_eq!(suffix(0, 100), part(100, 0));
    }

    fn headers(f: impl FnOnce(&mut HeaderTexts<'static>)) -> Conditions {
        let mut texts = HeaderTexts::default();
        f(&mut texts);
        Conditions::of_headers(&texts)
    }

    fn on(conditions: &Conditions) -> Verdict {
        decide(conditions, None, &file(100))
    }

    #[test]
    fn if_match_is_strong_and_decides_before_if_unmodified_since() {
        let tag = format!("\"{ETAG}\"");
        let held = |text: &str| {
            on(&Conditions::of_headers(&HeaderTexts {
                if_match: Some(text),
                ..HeaderTexts::default()
            }))
        };
        assert_eq!(held(&tag), WHOLE);
        assert_eq!(held("*"), WHOLE);
        assert_eq!(held(&format!("\"x\", {tag}")), WHOLE);
        assert_eq!(held("\"x\""), Verdict::PreconditionFailed);
        assert_eq!(held(&format!("W/{tag}")), Verdict::PreconditionFailed);
        assert_eq!(held("garbage"), Verdict::PreconditionFailed);
        // `If-Unmodified-Since` is read only without `If-Match`.
        let both = headers(|h| {
            h.if_match = Some("*");
            h.if_unchanged = Some("Sun, 06 Nov 1994 08:49:36 GMT");
        });
        assert_eq!(on(&both), WHOLE);
        let date = |text| on(&headers(|h| h.if_unchanged = Some(text)));
        assert_eq!(date("Sun, 06 Nov 1994 08:49:37 GMT"), WHOLE);
        assert_eq!(
            date("Sun, 06 Nov 1994 08:49:36 GMT"),
            Verdict::PreconditionFailed
        );
        assert_eq!(date("not a date"), WHOLE);
    }

    #[test]
    fn if_none_match_is_weak_and_decides_before_if_modified_since() {
        let held = |text: &'static str| on(&headers(|h| h.if_none_match = Some(text)));
        assert_eq!(held("\"abc123\""), Verdict::NotModified);
        assert_eq!(held("W/\"abc123\""), Verdict::NotModified);
        assert_eq!(held("*"), Verdict::NotModified);
        assert_eq!(held("\"x\", \"abc123\""), Verdict::NotModified);
        assert_eq!(held("\"x\""), WHOLE);
        assert_eq!(held(""), WHOLE);
        let both = headers(|h| {
            h.if_none_match = Some("\"x\"");
            h.if_changed = Some("Sun, 06 Nov 1994 08:49:37 GMT");
        });
        assert_eq!(on(&both), WHOLE);
        let date = |text: &'static str| on(&headers(|h| h.if_changed = Some(text)));
        assert_eq!(date("Sun, 06 Nov 1994 08:49:37 GMT"), Verdict::NotModified);
        assert_eq!(date("Sun, 06 Nov 1994 08:49:36 GMT"), WHOLE);
        assert_eq!(date("Sunday, 06-Nov-94 08:49:37 GMT"), Verdict::NotModified);
        assert_eq!(date("nope"), WHOLE);
    }

    #[test]
    fn a_condition_that_fails_is_decided_before_the_range() {
        let conditions = headers(|h| h.if_none_match = Some("*"));
        let range = RangeAsk::Explicit {
            offset: Some(500),
            length: None,
        };
        assert_eq!(
            decide(&conditions, Some(&range), &file(100)),
            Verdict::NotModified
        );
        let failing = headers(|h| h.if_match = Some("\"x\""));
        assert_eq!(
            decide(&failing, Some(&range), &file(100)),
            Verdict::PreconditionFailed
        );
    }

    #[test]
    fn if_range_makes_a_range_that_does_not_match_the_whole() {
        let range = RangeAsk::of_header(Some("bytes=0-9"));
        let with = |text: &'static str| {
            decide(
                &headers(|h| h.if_range = Some(text)),
                Some(&range),
                &file(100),
            )
        };
        assert_eq!(with("\"abc123\""), part(0, 10));
        assert_eq!(with("\"other\""), WHOLE);
        assert_eq!(with("W/\"abc123\""), WHOLE);
        assert_eq!(with("Sun, 06 Nov 1994 08:49:37 GMT"), part(0, 10));
        assert_eq!(with("Sun, 06 Nov 1994 08:49:38 GMT"), WHOLE);
        assert_eq!(with("garbage"), WHOLE);
        // Without a `Range`, and in an explicit form, it is not read; and a
        // range that would be refused is ignored with it.
        let past = RangeAsk::of_header(Some("bytes=500-"));
        assert_eq!(
            decide(
                &headers(|h| h.if_range = Some("\"x\"")),
                Some(&past),
                &file(100)
            ),
            WHOLE
        );
        let explicit = RangeAsk::Suffix(5);
        assert_eq!(
            decide(
                &headers(|h| h.if_range = Some("\"x\"")),
                Some(&explicit),
                &file(100)
            ),
            part(95, 5)
        );
    }

    #[test]
    fn members_are_the_same_conditions_under_the_same_precedence() {
        let members = |m: Members<'_>| on(&Conditions::of_members(&m));
        let at = |s| Some(Timestamp::from_unix_seconds(s));
        assert_eq!(
            members(Members {
                etag_matches: Some(ETAG),
                ..Members::default()
            }),
            WHOLE
        );
        assert_eq!(
            members(Members {
                etag_matches: Some("x"),
                uploaded_before: at(784_111_777),
                ..Members::default()
            }),
            Verdict::PreconditionFailed
        );
        assert_eq!(
            members(Members {
                etag_does_not_match: Some(ETAG),
                ..Members::default()
            }),
            Verdict::NotModified
        );
        assert_eq!(
            members(Members {
                uploaded_after: at(784_111_777),
                ..Members::default()
            }),
            Verdict::NotModified
        );
        assert_eq!(
            members(Members {
                uploaded_after: at(784_111_776),
                ..Members::default()
            }),
            WHOLE
        );
        assert!(Conditions::default().is_none());
        assert!(
            !Conditions::of_members(&Members {
                etag_matches: Some("x"),
                ..Members::default()
            })
            .is_none()
        );
    }
}
