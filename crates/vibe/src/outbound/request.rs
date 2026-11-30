//! What the glue hands the host of a `fetch` call, read and bounded
//! (blackbox/CONTRACT.md, "Outbound calls": "What goes over the wire",
//! "Bounds"), and how a redirect changes the request.
//!
//! The arguments are read as types, the way the gateway's other operations
//! are (`crate::gateway::args`, docs/adr/0029): a struct that derives
//! `Deserialize` with `deny_unknown_fields` (a member the call does not take
//! is refused), read through `ObjectOnly`, whose member readers never fail
//! the read of the whole but give the member's [`Problem`] as its value (a
//! [`Given`]); the one reader, [`read`], says the first problem in the order
//! of the members (the address, its length, the method, the redirect, the
//! headers, the body). The sentence of a problem is a fixed text that names
//! no value the code gave.

use std::borrow::Cow;

use hyper::header::{HeaderName, HeaderValue};
use serde::Deserialize;
use serde::de::{self, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};

use super::target::ADDRESS_BYTES;
use crate::open::ObjectOnly;

/// The most headers a call may set, and the most bytes of them together
/// (the names and the values).
pub const MOST_HEADERS: usize = 100;
pub const MOST_HEADER_BYTES: usize = 64 * 1024;

/// A string of at most this many bytes may travel inside the arguments as
/// a body: the glue pumps a larger one as a stream.
pub const INLINE_BODY_BYTES: usize = 64 * 1024;

/// Why a call's arguments are none: one fixed sentence for each, never
/// naming what was sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Problem {
    Shape,
    Url,
    UrlLong,
    MethodWord,
    MethodType,
    RedirectWord,
    RedirectType,
    Headers,
    HeadersMany,
    HeaderShape,
    HeadersBytes,
    HeaderName,
    HeaderValue,
    Body,
}

impl Problem {
    /// Every problem, in the order of the variants.
    #[cfg(test)]
    pub const ALL: &'static [Self] = &[
        Self::Shape,
        Self::Url,
        Self::UrlLong,
        Self::MethodWord,
        Self::MethodType,
        Self::RedirectWord,
        Self::RedirectType,
        Self::Headers,
        Self::HeadersMany,
        Self::HeaderShape,
        Self::HeadersBytes,
        Self::HeaderName,
        Self::HeaderValue,
        Self::Body,
    ];

    /// The sentence the answer's `message` carries.
    #[must_use]
    pub const fn words(self) -> &'static str {
        match self {
            Self::Shape => {
                "the arguments of a fetch are an object with `url`, `method`, `headers`, `redirect` and `body`, and no other member"
            }
            Self::Url => "`url` is a string",
            Self::UrlLong => "the address is longer than 8 KiB",
            Self::MethodWord => {
                "the method is none of GET, HEAD, POST, PUT, PATCH, DELETE and OPTIONS"
            }
            Self::MethodType => "`method` is a string",
            Self::RedirectWord => "`redirect` is follow, manual or error",
            Self::RedirectType => "`redirect` is a string",
            Self::Headers => "`headers` is a list of [name, value]",
            Self::HeadersMany => "more than 100 headers",
            Self::HeaderShape => "a header is a [name, value] of strings",
            Self::HeadersBytes => "the headers are more than 64 KiB together",
            Self::HeaderName => "a header's name cannot be sent",
            Self::HeaderValue => "a header's value cannot be sent",
            Self::Body => {
                "`body` is a string, bytes, a stream, URLSearchParams, FormData or a Blob"
            }
        }
    }
}

/// A member of the arguments, when given: what it is, or the problem with
/// it. A member reader never fails the read of the whole, so that the problem
/// that is said is chosen by [`read`], in its order.
type Given<T> = Option<Result<T, Problem>>;

/// The member as [`read`] takes it: absent, or its value, or its problem.
fn got<T>(given: Given<T>) -> Result<Option<T>, Problem> {
    given.transpose()
}

/// What a redirect does: the words of the call's `redirect`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Redirect {
    Follow,
    Manual,
    Error,
}

/// The call's body, as the glue named it. No `Debug`: a string may hold
/// what the code means to keep to itself.
#[derive(Clone)]
pub enum BodyArg {
    None,
    /// A string that went with the arguments.
    Text(String),
    /// A stream of the request or of a stored file, fed by the host.
    Native(u64),
    /// A stream the glue pumped the code's own body into, with its length
    /// when it has one (bytes, a long string).
    Pumped {
        id: u64,
        length: Option<u64>,
    },
    /// The code has no more streams of its own to make one with.
    Busy,
}

/// A call's arguments, read. No `Debug`: the headers may hold a credential
/// and the address a secret.
pub struct Args {
    pub url: String,
    pub method: &'static str,
    pub headers: Vec<(HeaderName, HeaderValue)>,
    pub redirect: Redirect,
    pub body: BodyArg,
}

const METHODS: [&str; 7] = ["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE", "OPTIONS"];

/// Headers the platform sets itself: given by the code, they are dropped.
pub fn platform_sets(name: &HeaderName) -> bool {
    matches!(
        name.as_str(),
        "host"
            | "connection"
            | "content-length"
            | "transfer-encoding"
            | "upgrade"
            | "te"
            | "trailer"
            | "keep-alive"
            | "expect"
    ) || name.as_str().starts_with("proxy-")
}

/// The method a redirect goes on with, and whether its body is dropped:
/// `303`, and `301` or `302` after a `POST`, go on as `GET` (a `HEAD` stays
/// one) with no body; every other redirect sends the method and the body
/// again.
pub fn after_redirect(status: u16, method: &'static str) -> Redirected {
    let (method, body) = match (status, method) {
        (303, "HEAD") => ("HEAD", BodyAfter::Dropped),
        (303, _) => ("GET", BodyAfter::Dropped),
        (301 | 302, "POST") => ("GET", BodyAfter::Dropped),
        (_, method) => (method, BodyAfter::Sent),
    };
    Redirected { method, body }
}

/// What a redirect goes on with: the method, and what becomes of the body.
/// What becomes of a request's body when a redirect is followed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BodyAfter {
    /// The body is sent again.
    Sent,
    /// The body is dropped.
    Dropped,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Redirected {
    pub method: &'static str,
    pub body: BodyAfter,
}

/// Whether a redirect to another host or port keeps this header.
pub fn credential(name: &HeaderName) -> bool {
    matches!(
        name.as_str(),
        "authorization" | "cookie" | "proxy-authorization"
    )
}

// ------------------------------------------------------------ member readers

/// The address: a string.
fn url_member<'de, D: Deserializer<'de>>(d: D) -> Result<Given<&'de str>, D::Error> {
    Ok(Some(<&'de str>::deserialize(d).map_err(|_| Problem::Url)))
}

/// The method, one of [`METHODS`] in any case; `null` is none.
fn method_member<'de, D: Deserializer<'de>>(d: D) -> Result<Given<&'static str>, D::Error> {
    Ok(match Option::<&'de str>::deserialize(d) {
        Ok(None) => None,
        Ok(Some(given)) => Some(
            METHODS
                .iter()
                .find(|known| known.eq_ignore_ascii_case(given))
                .copied()
                .ok_or(Problem::MethodWord),
        ),
        Err(_) => Some(Err(Problem::MethodType)),
    })
}

/// The redirect, by its words; `null` is none.
fn redirect_member<'de, D: Deserializer<'de>>(d: D) -> Result<Given<Redirect>, D::Error> {
    use serde::de::IntoDeserializer;
    Ok(match Option::<&'de str>::deserialize(d) {
        Ok(None) => None,
        Ok(Some(word)) => {
            let word: de::value::StrDeserializer<'_, de::value::Error> = word.into_deserializer();
            Some(Redirect::deserialize(word).map_err(|_| Problem::RedirectWord))
        }
        Err(_) => Some(Err(Problem::RedirectType)),
    })
}

/// A value that is a string or is not: reading it never fails.
enum Piece<'a> {
    Text(Cow<'a, str>),
    Other,
}

impl<'de> Deserialize<'de> for Piece<'de> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Reader;
        impl<'de> Visitor<'de> for Reader {
            type Value = Piece<'de>;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("anything")
            }

            fn visit_borrowed_str<E: de::Error>(self, text: &'de str) -> Result<Self::Value, E> {
                Ok(Piece::Text(Cow::Borrowed(text)))
            }

            fn visit_str<E: de::Error>(self, text: &str) -> Result<Self::Value, E> {
                // Only a deserializer that cannot lend the text comes here
                // (the engine's arguments are a `Value`, which does); the
                // copy is bounded by the arguments' own bound.
                Ok(Piece::Text(Cow::Owned(text.to_owned())))
            }

            fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> {
                Ok(Piece::Other)
            }

            fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> {
                Ok(Piece::Other)
            }

            fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> {
                Ok(Piece::Other)
            }

            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> {
                Ok(Piece::Other)
            }

            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(Piece::Other)
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                Ok(Piece::Other)
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
                Ok(Piece::Other)
            }
        }
        d.deserialize_any(Reader)
    }
}

/// One entry of `headers`: its name and value when it is a list whose first
/// two members are strings (more members are not looked at). Reading it never
/// fails.
struct HeaderPair<'a>(Option<RawHeader<'a>>);

/// A header as the list wrote it, before it is checked.
struct RawHeader<'a> {
    name: Cow<'a, str>,
    value: Cow<'a, str>,
}

impl<'de> Deserialize<'de> for HeaderPair<'de> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Reader;
        impl<'de> Visitor<'de> for Reader {
            type Value = HeaderPair<'de>;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("anything")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let name = seq.next_element::<Piece<'de>>()?;
                let value = seq.next_element::<Piece<'de>>()?;
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                Ok(HeaderPair(match (name, value) {
                    (Some(Piece::Text(name)), Some(Piece::Text(value))) => {
                        Some(RawHeader { name, value })
                    }
                    _ => None,
                }))
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
                Ok(HeaderPair(None))
            }

            fn visit_str<E: de::Error>(self, _: &str) -> Result<Self::Value, E> {
                Ok(HeaderPair(None))
            }

            fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> {
                Ok(HeaderPair(None))
            }

            fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> {
                Ok(HeaderPair(None))
            }

            fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> {
                Ok(HeaderPair(None))
            }

            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> {
                Ok(HeaderPair(None))
            }

            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(HeaderPair(None))
            }
        }
        d.deserialize_any(Reader)
    }
}

/// The entries of `headers`: the first [`MOST_HEADERS`] of them, and how
/// many there were in all (the rest are read and dropped, so that nothing
/// held grows with the list).
struct HeaderList<'a> {
    kept: Vec<HeaderPair<'a>>,
    count: usize,
}

impl<'de> Deserialize<'de> for HeaderList<'de> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Reader;
        impl<'de> Visitor<'de> for Reader {
            type Value = HeaderList<'de>;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a list")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut kept = Vec::new();
                let mut count = 0_usize;
                while count < MOST_HEADERS {
                    match seq.next_element::<HeaderPair<'de>>()? {
                        Some(pair) => kept.push(pair),
                        None => return Ok(HeaderList { kept, count }),
                    }
                    count = count.saturating_add(1);
                }
                while seq.next_element::<IgnoredAny>()?.is_some() {
                    count = count.saturating_add(1);
                }
                Ok(HeaderList { kept, count })
            }
        }
        d.deserialize_seq(Reader)
    }
}

/// `headers`: a list of `[name, value]`, `null` is none. In the order of the
/// list, each entry is a pair of strings, within the bytes so far, a name and
/// a value that can be sent.
fn headers_member<'de, D: Deserializer<'de>>(
    d: D,
) -> Result<Given<Vec<(HeaderName, HeaderValue)>>, D::Error> {
    let list = match Option::<HeaderList<'de>>::deserialize(d) {
        Ok(None) => return Ok(Some(Ok(Vec::new()))),
        Ok(Some(list)) => list,
        Err(_) => return Ok(Some(Err(Problem::Headers))),
    };
    Ok(Some(headers_of(list)))
}

fn headers_of(list: HeaderList<'_>) -> Result<Vec<(HeaderName, HeaderValue)>, Problem> {
    if list.count > MOST_HEADERS {
        return Err(Problem::HeadersMany);
    }
    let mut bytes = 0_usize;
    let mut headers = Vec::with_capacity(list.kept.len());
    for pair in list.kept {
        let Some(RawHeader { name, value }) = pair.0 else {
            return Err(Problem::HeaderShape);
        };
        bytes = bytes.saturating_add(name.len()).saturating_add(value.len());
        if bytes > MOST_HEADER_BYTES {
            return Err(Problem::HeadersBytes);
        }
        let name = HeaderName::from_bytes(name.as_bytes()).map_err(|_| Problem::HeaderName)?;
        let value = HeaderValue::from_bytes(value.as_bytes()).map_err(|_| Problem::HeaderValue)?;
        headers.push((name, value));
    }
    Ok(headers)
}

/// A member of a body's marker: absent, or what it holds. `null` and any
/// kind that is none of these are [`Slot::Other`]: not an absent member.
#[derive(Default)]
enum Slot {
    #[default]
    Absent,
    Number(u64),
    Flag(bool),
    Other,
}

impl<'de> Deserialize<'de> for Slot {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Reader;
        impl<'de> Visitor<'de> for Reader {
            type Value = Slot;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("anything")
            }

            fn visit_u64<E: de::Error>(self, number: u64) -> Result<Self::Value, E> {
                Ok(Slot::Number(number))
            }

            fn visit_bool<E: de::Error>(self, flag: bool) -> Result<Self::Value, E> {
                Ok(Slot::Flag(flag))
            }

            fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> {
                Ok(Slot::Other)
            }

            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> {
                Ok(Slot::Other)
            }

            fn visit_str<E: de::Error>(self, _: &str) -> Result<Self::Value, E> {
                Ok(Slot::Other)
            }

            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(Slot::Other)
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                Ok(Slot::Other)
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
                Ok(Slot::Other)
            }
        }
        d.deserialize_any(Reader)
    }
}

/// What the glue hands over in place of a body JSON cannot carry. Exactly
/// one of `$busy` alone, `$native` alone, `$pumped` with or without
/// `$length`: nothing else is a marker.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Marker {
    #[serde(rename = "$native", default)]
    native: Slot,
    #[serde(rename = "$pumped", default)]
    pumped: Slot,
    #[serde(rename = "$length", default)]
    length: Slot,
    #[serde(rename = "$busy", default)]
    busy: Slot,
}

impl Marker {
    fn body(self) -> Result<BodyArg, Problem> {
        match (self.native, self.pumped, self.length, self.busy) {
            (Slot::Number(id), Slot::Absent, Slot::Absent, Slot::Absent) => Ok(BodyArg::Native(id)),
            (Slot::Absent, Slot::Number(id), Slot::Absent, Slot::Absent) => {
                Ok(BodyArg::Pumped { id, length: None })
            }
            (Slot::Absent, Slot::Number(id), Slot::Number(length), Slot::Absent) => {
                Ok(BodyArg::Pumped {
                    id,
                    length: Some(length),
                })
            }
            (Slot::Absent, Slot::Absent, Slot::Absent, Slot::Flag(true)) => Ok(BodyArg::Busy),
            _ => Err(Problem::Body),
        }
    }
}

/// Reads `body` in one pass: a string within [`INLINE_BODY_BYTES`], a marker
/// as a map only (a list is no marker), `null` for none.
struct BodyReader;

impl<'de> Visitor<'de> for BodyReader {
    type Value = Result<BodyArg, Problem>;

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a body")
    }

    fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
        Ok(Ok(BodyArg::None))
    }

    fn visit_str<E: de::Error>(self, text: &str) -> Result<Self::Value, E> {
        // The string is the body the call carries: the one copy, at most
        // `INLINE_BODY_BYTES` of it.
        Ok(if text.len() > INLINE_BODY_BYTES {
            Err(Problem::Body)
        } else {
            Ok(BodyArg::Text(text.to_owned()))
        })
    }

    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
        Ok(
            match Marker::deserialize(de::value::MapAccessDeserializer::new(map)) {
                Ok(marker) => marker.body(),
                Err(_) => Err(Problem::Body),
            },
        )
    }
}

fn body_member<'de, D: Deserializer<'de>>(d: D) -> Result<Given<BodyArg>, D::Error> {
    Ok(Some(
        d.deserialize_any(BodyReader).unwrap_or(Err(Problem::Body)),
    ))
}

// ----------------------------------------------------------------------- read

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Wire<'a> {
    #[serde(default, deserialize_with = "url_member", borrow)]
    url: Given<&'a str>,
    #[serde(default, deserialize_with = "method_member")]
    method: Given<&'static str>,
    #[serde(default, deserialize_with = "redirect_member")]
    redirect: Given<Redirect>,
    #[serde(default, deserialize_with = "headers_member")]
    headers: Given<Vec<(HeaderName, HeaderValue)>>,
    #[serde(default, deserialize_with = "body_member")]
    body: Given<BodyArg>,
}

/// The arguments of a call, or the sentence saying why they are none. `args`
/// is what the engine's boundary hands over: the one `Value` of this module.
pub fn read(args: &serde_json::Value) -> Result<Args, Problem> {
    let wire = ObjectOnly::<Wire<'_>>::deserialize(args)
        .map(|only| only.0)
        .map_err(|_| Problem::Shape)?;
    let url = got(wire.url)?.ok_or(Problem::Url)?;
    if url.len() > ADDRESS_BYTES {
        return Err(Problem::UrlLong);
    }
    let method = got(wire.method)?.unwrap_or("GET");
    let redirect = got(wire.redirect)?.unwrap_or(Redirect::Follow);
    let headers = got(wire.headers)?.unwrap_or_default();
    let body = got(wire.body)?.unwrap_or(BodyArg::None);
    Ok(Args {
        url: url.to_owned(),
        method,
        headers,
        redirect,
        body,
    })
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    // The sentences are the literals of the code before `RequestProblem`
    // existed.
    #[test]
    fn each_refusal_is_its_variant() {
        let says = |args: Value| read(&args).err();
        let url = "https://a.example/";
        let many: Vec<Value> = (0..101).map(|i| json!([format!("x-{i}"), "v"])).collect();
        let cases = [
            (json!(7), Problem::Shape),
            (json!({}), Problem::Url),
            (
                json!({ "url": format!("{url}{}", "x".repeat(ADDRESS_BYTES)) }),
                Problem::UrlLong,
            ),
            (
                json!({ "url": url, "method": "TRACE" }),
                Problem::MethodWord,
            ),
            (json!({ "url": url, "method": 3 }), Problem::MethodType),
            (
                json!({ "url": url, "redirect": "other" }),
                Problem::RedirectWord,
            ),
            (json!({ "url": url, "redirect": 1 }), Problem::RedirectType),
            (json!({ "url": url, "headers": 1 }), Problem::Headers),
            (json!({ "url": url, "headers": many }), Problem::HeadersMany),
            (
                json!({ "url": url, "headers": [[1, 2]] }),
                Problem::HeaderShape,
            ),
            (
                json!({ "url": url, "headers": [["x-big", "v".repeat(MOST_HEADER_BYTES)]] }),
                Problem::HeadersBytes,
            ),
            (
                json!({ "url": url, "headers": [["bad name", "v"]] }),
                Problem::HeaderName,
            ),
            (
                json!({ "url": url, "headers": [["x", "a\r\nb: c"]] }),
                Problem::HeaderValue,
            ),
            (json!({ "url": url, "body": 7 }), Problem::Body),
            (json!({ "url": url, "body": { "other": 1 } }), Problem::Body),
            (
                json!({ "url": url, "body": { "$pumped": 1, "$length": "3" } }),
                Problem::Body,
            ),
            (
                json!({ "url": url, "body": "x".repeat(INLINE_BODY_BYTES + 1) }),
                Problem::Body,
            ),
        ];
        for (args, sentence) in cases {
            assert_eq!(says(args.clone()), Some(sentence), "{args}");
        }
    }

    /// What a read came to, in a line: the arguments' summary, or the
    /// sentence.
    fn outcome(args: &Value) -> String {
        match read(args) {
            Ok(args) => {
                let body = match args.body {
                    BodyArg::None => "none".to_owned(),
                    BodyArg::Text(text) => format!("text {}", text.len()),
                    BodyArg::Native(id) => format!("native {id}"),
                    BodyArg::Pumped { id, length } => format!("pumped {id} {length:?}"),
                    BodyArg::Busy => "busy".to_owned(),
                };
                format!(
                    "ok {} {:?} headers {} body {body}",
                    args.method,
                    args.redirect,
                    args.headers.len()
                )
            }
            Err(problem) => format!("err {}", problem.words()),
        }
    }

    /// Inputs and what they came to before the arguments were read as a type:
    /// what is accepted and refused, and which refusal wins, stays.
    #[test]
    fn the_table_of_inputs_and_outcomes() {
        let url = "https://a.example/";
        let shape = Problem::Shape.words();
        let urls = "`url` is a string";
        let kinds = "`body` is a string, bytes, a stream, URLSearchParams, FormData or a Blob";
        let pair = "a header is a [name, value] of strings";
        let many: Vec<Value> = (0..101).map(|i| json!([format!("x-{i}"), "v"])).collect();
        let bad_many: Vec<Value> = (0..101).map(|_| json!([1, 2])).collect();
        let ok = "ok GET Follow headers 0 body none";
        let rows: Vec<(Value, String)> = vec![
            // The arguments as a whole.
            (json!(null), format!("err {shape}")),
            (json!([]), format!("err {shape}")),
            (json!([url]), format!("err {shape}")),
            (json!("x"), format!("err {shape}")),
            (json!(true), format!("err {shape}")),
            (json!({}), format!("err {urls}")),
            // The address.
            (json!({ "url": null }), format!("err {urls}")),
            (json!({ "url": 5 }), format!("err {urls}")),
            (json!({ "url": [url] }), format!("err {urls}")),
            (json!({ "url": {} }), format!("err {urls}")),
            (json!({ "url": "" }), ok.to_owned()),
            (json!({ "url": "x".repeat(ADDRESS_BYTES) }), ok.to_owned()),
            (
                json!({ "url": "x".repeat(ADDRESS_BYTES + 1) }),
                "err the address is longer than 8 KiB".to_owned(),
            ),
            // The first problem in the order url, address length, method,
            // redirect, headers, body wins.
            (json!({ "method": 3 }), format!("err {urls}")),
            (
                json!({ "url": "x".repeat(ADDRESS_BYTES + 1), "method": 3 }),
                "err the address is longer than 8 KiB".to_owned(),
            ),
            (
                json!({ "url": url, "method": 3, "redirect": 1, "headers": 1, "body": 7 }),
                "err `method` is a string".to_owned(),
            ),
            (
                json!({ "url": url, "redirect": 1, "headers": 1, "body": 7 }),
                "err `redirect` is a string".to_owned(),
            ),
            (
                json!({ "url": url, "headers": 1, "body": 7 }),
                "err `headers` is a list of [name, value]".to_owned(),
            ),
            (
                json!({ "url": url, "headers": [], "body": 7 }),
                format!("err {kinds}"),
            ),
            // The method.
            (json!({ "url": url, "method": null }), ok.to_owned()),
            (json!({ "url": url, "method": "get" }), ok.to_owned()),
            (
                json!({ "url": url, "method": "Patch" }),
                "ok PATCH Follow headers 0 body none".to_owned(),
            ),
            (
                json!({ "url": url, "method": [] }),
                "err `method` is a string".to_owned(),
            ),
            (
                json!({ "url": url, "method": true }),
                "err `method` is a string".to_owned(),
            ),
            (
                json!({ "url": url, "method": "" }),
                "err the method is none of GET, HEAD, POST, PUT, PATCH, DELETE and OPTIONS"
                    .to_owned(),
            ),
            // The redirect.
            (json!({ "url": url, "redirect": null }), ok.to_owned()),
            (
                json!({ "url": url, "redirect": "manual" }),
                "ok GET Manual headers 0 body none".to_owned(),
            ),
            (
                json!({ "url": url, "redirect": "error" }),
                "ok GET Error headers 0 body none".to_owned(),
            ),
            (json!({ "url": url, "redirect": "follow" }), ok.to_owned()),
            (
                json!({ "url": url, "redirect": "Follow" }),
                "err `redirect` is follow, manual or error".to_owned(),
            ),
            (
                json!({ "url": url, "redirect": true }),
                "err `redirect` is a string".to_owned(),
            ),
            (
                json!({ "url": url, "redirect": {} }),
                "err `redirect` is a string".to_owned(),
            ),
            // The headers.
            (json!({ "url": url, "headers": null }), ok.to_owned()),
            (json!({ "url": url, "headers": [] }), ok.to_owned()),
            (
                json!({ "url": url, "headers": {} }),
                "err `headers` is a list of [name, value]".to_owned(),
            ),
            (
                json!({ "url": url, "headers": "x" }),
                "err `headers` is a list of [name, value]".to_owned(),
            ),
            (
                json!({ "url": url, "headers": [["a", "b"]] }),
                "ok GET Follow headers 1 body none".to_owned(),
            ),
            (
                json!({ "url": url, "headers": [["a", "b", "c"]] }),
                "ok GET Follow headers 1 body none".to_owned(),
            ),
            (
                json!({ "url": url, "headers": [["a", ""]] }),
                "ok GET Follow headers 1 body none".to_owned(),
            ),
            (
                json!({ "url": url, "headers": many }),
                "err more than 100 headers".to_owned(),
            ),
            (
                json!({ "url": url, "headers": bad_many }),
                "err more than 100 headers".to_owned(),
            ),
            (
                json!({ "url": url, "headers": [["a"]] }),
                format!("err {pair}"),
            ),
            (
                json!({ "url": url, "headers": [[]] }),
                format!("err {pair}"),
            ),
            (
                json!({ "url": url, "headers": ["ab"] }),
                format!("err {pair}"),
            ),
            (
                json!({ "url": url, "headers": [null] }),
                format!("err {pair}"),
            ),
            (
                json!({ "url": url, "headers": [{ "0": "a", "1": "b" }] }),
                format!("err {pair}"),
            ),
            (
                json!({ "url": url, "headers": [[["a"], "b"]] }),
                format!("err {pair}"),
            ),
            (
                json!({ "url": url, "headers": [["a", null]] }),
                format!("err {pair}"),
            ),
            // Within the list, in its order: a pair's shape, then the
            // bytes so far, then its name, then its value.
            (
                json!({ "url": url, "headers": [["bad name", "v"], [1, 2]] }),
                "err a header's name cannot be sent".to_owned(),
            ),
            (
                json!({ "url": url, "headers": [["a", "b"], [1, 2], ["bad name", "v"]] }),
                format!("err {pair}"),
            ),
            (
                json!({ "url": url, "headers": [["bad name", "v".repeat(MOST_HEADER_BYTES)]] }),
                "err the headers are more than 64 KiB together".to_owned(),
            ),
            (
                json!({ "url": url, "headers": [["x", "v".repeat(MOST_HEADER_BYTES - 1)]] }),
                "ok GET Follow headers 1 body none".to_owned(),
            ),
            (
                json!({ "url": url, "headers": [["x", "v".repeat(MOST_HEADER_BYTES - 1)], ["", ""]] }),
                "err a header's name cannot be sent".to_owned(),
            ),
            (
                json!({ "url": url, "headers": [["", "v"]] }),
                "err a header's name cannot be sent".to_owned(),
            ),
            (
                json!({ "url": url, "headers": [["a", "v".repeat(MOST_HEADER_BYTES)], ["b", "c"]] }),
                "err the headers are more than 64 KiB together".to_owned(),
            ),
            (
                json!({ "url": url, "headers": [["a", "b\n"], ["bad name", "v"]] }),
                "err a header's value cannot be sent".to_owned(),
            ),
            // The body.
            (json!({ "url": url, "body": null }), ok.to_owned()),
            (
                json!({ "url": url, "body": "" }),
                "ok GET Follow headers 0 body text 0".to_owned(),
            ),
            (
                json!({ "url": url, "body": "abc" }),
                "ok GET Follow headers 0 body text 3".to_owned(),
            ),
            (
                json!({ "url": url, "body": "x".repeat(INLINE_BODY_BYTES) }),
                format!("ok GET Follow headers 0 body text {INLINE_BODY_BYTES}"),
            ),
            (
                json!({ "url": url, "body": "x".repeat(INLINE_BODY_BYTES + 1) }),
                format!("err {kinds}"),
            ),
            (json!({ "url": url, "body": true }), format!("err {kinds}")),
            (json!({ "url": url, "body": 1.5 }), format!("err {kinds}")),
            (json!({ "url": url, "body": [] }), format!("err {kinds}")),
            (json!({ "url": url, "body": ["a"] }), format!("err {kinds}")),
            (json!({ "url": url, "body": {} }), format!("err {kinds}")),
            (
                json!({ "url": url, "body": { "$busy": true } }),
                "ok GET Follow headers 0 body busy".to_owned(),
            ),
            (
                json!({ "url": url, "body": { "$busy": false } }),
                format!("err {kinds}"),
            ),
            (
                json!({ "url": url, "body": { "$busy": null } }),
                format!("err {kinds}"),
            ),
            (
                json!({ "url": url, "body": { "$busy": 1 } }),
                format!("err {kinds}"),
            ),
            (
                json!({ "url": url, "body": { "$native": 4 } }),
                "ok GET Follow headers 0 body native 4".to_owned(),
            ),
            (
                json!({ "url": url, "body": { "$native": u64::MAX } }),
                format!("ok GET Follow headers 0 body native {}", u64::MAX),
            ),
            (
                json!({ "url": url, "body": { "$native": -1 } }),
                format!("err {kinds}"),
            ),
            (
                json!({ "url": url, "body": { "$native": 1.5 } }),
                format!("err {kinds}"),
            ),
            (
                json!({ "url": url, "body": { "$native": null } }),
                format!("err {kinds}"),
            ),
            (
                json!({ "url": url, "body": { "$native": "1" } }),
                format!("err {kinds}"),
            ),
            (
                json!({ "url": url, "body": { "$pumped": 5 } }),
                "ok GET Follow headers 0 body pumped 5 None".to_owned(),
            ),
            (
                json!({ "url": url, "body": { "$pumped": 5, "$length": 0 } }),
                "ok GET Follow headers 0 body pumped 5 Some(0)".to_owned(),
            ),
            (
                json!({ "url": url, "body": { "$pumped": 5, "$length": null } }),
                format!("err {kinds}"),
            ),
            (
                json!({ "url": url, "body": { "$pumped": 5, "$length": -1 } }),
                format!("err {kinds}"),
            ),
            (
                json!({ "url": url, "body": { "$pumped": "5" } }),
                format!("err {kinds}"),
            ),
            (
                json!({ "url": url, "body": { "$pumped": 5, "$busy": true } }),
                format!("err {kinds}"),
            ),
            (
                json!({ "url": url, "body": { "$length": 5 } }),
                format!("err {kinds}"),
            ),
            (
                json!({ "url": url, "body": { "$native": 1, "$pumped": 2 } }),
                format!("err {kinds}"),
            ),
            (
                json!({ "url": url, "body": { "$locked": true } }),
                format!("err {kinds}"),
            ),
            (
                json!({ "url": url, "body": { "$pumped": 5, "x": 1 } }),
                format!("err {kinds}"),
            ),
        ];
        for (args, expected) in rows {
            let shown = args.to_string();
            let shown: String = shown.chars().take(120).collect();
            assert_eq!(outcome(&args), expected, "{shown}");
        }
    }

    /// A member the call does not take is refused, as for every operation
    /// ("Reading is strict"): `fetch` once ignored it, and the glue sends
    /// only the five.
    #[test]
    fn a_member_the_call_does_not_take_is_refused() {
        let shape = format!("err {}", Problem::Shape.words());
        for args in [
            json!({ "url": "https://a.example/", "signal": 1 }),
            json!({ "url": "https://a.example/", "signal": null }),
            json!({ "url": "https://a.example/", "Url": "x" }),
            json!({ "url": "https://a.example/", "method": 3, "other": 1 }),
            json!({ "other": 1 }),
        ] {
            assert_eq!(outcome(&args), shape, "{args}");
        }
    }

    #[test]
    fn every_problem_is_listed_once_and_says_its_own_sentence() {
        for problem in Problem::ALL {
            // Exhaustive: a problem added without being listed does not
            // compile.
            let _: () = match problem {
                Problem::Shape
                | Problem::Url
                | Problem::UrlLong
                | Problem::MethodWord
                | Problem::MethodType
                | Problem::RedirectWord
                | Problem::RedirectType
                | Problem::Headers
                | Problem::HeadersMany
                | Problem::HeaderShape
                | Problem::HeadersBytes
                | Problem::HeaderName
                | Problem::HeaderValue
                | Problem::Body => (),
            };
        }
        let mut sentences: Vec<&str> = Problem::ALL.iter().map(|p| p.words()).collect();
        sentences.sort_unstable();
        sentences.dedup();
        assert_eq!(sentences.len(), Problem::ALL.len());
    }

    #[test]
    fn a_call_with_nothing_but_an_address_is_a_get_that_follows() {
        let args =
            read(&json!({ "url": "https://a.example/" })).unwrap_or_else(|e| panic!("{e:?}"));
        assert_eq!(args.method, "GET");
        assert_eq!(args.redirect, Redirect::Follow);
        assert!(args.headers.is_empty());
        assert!(matches!(args.body, BodyArg::None));
    }

    #[test]
    fn the_seven_methods_are_read_in_any_case_and_no_other() {
        for method in ["get", "Head", "POST", "put", "PATCH", "delete", "options"] {
            let args = read(&json!({ "url": "https://a.example/", "method": method }))
                .unwrap_or_else(|e| panic!("{method}: {e:?}"));
            assert_eq!(args.method, method.to_ascii_uppercase());
        }
        for method in ["TRACE", "CONNECT", "FOO", "", "GET "] {
            assert!(
                read(&json!({ "url": "https://a.example/", "method": method })).is_err(),
                "{method:?}"
            );
        }
    }

    #[test]
    fn headers_are_bounded_in_number_and_size_and_must_be_sendable() {
        let many: Vec<Value> = (0..101).map(|i| json!([format!("x-{i}"), "v"])).collect();
        assert!(read(&json!({ "url": "https://a/", "headers": many })).is_err());
        let hundred: Vec<Value> = (0..100).map(|i| json!([format!("x-{i}"), "v"])).collect();
        assert!(read(&json!({ "url": "https://a/", "headers": hundred })).is_ok());
        let big = "v".repeat(MOST_HEADER_BYTES);
        assert!(read(&json!({ "url": "https://a/", "headers": [["x-big", big]] })).is_err());
        assert!(read(&json!({ "url": "https://a/", "headers": [["bad name", "v"]] })).is_err());
        assert!(read(&json!({ "url": "https://a/", "headers": [["x", "a\r\nb: c"]] })).is_err());
        assert!(read(&json!({ "url": "https://a/", "headers": [["x", "caf\u{e9}"]] })).is_ok());
    }

    #[test]
    fn an_address_of_more_than_8_kib_is_malformed() {
        let long = format!("https://a.example/{}", "x".repeat(ADDRESS_BYTES));
        assert!(read(&json!({ "url": long })).is_err());
        let exact = format!("https://a.example/{}", "x".repeat(ADDRESS_BYTES - 18));
        assert!(read(&json!({ "url": exact })).is_ok());
    }

    #[test]
    fn the_body_markers_are_read_and_nothing_else() {
        let kind = |body: Value| read(&json!({ "url": "https://a/", "body": body }));
        assert!(matches!(
            kind(json!("text")).map(|a| a.body),
            Ok(BodyArg::Text(_))
        ));
        assert!(matches!(
            kind(json!({ "$native": 4 })).map(|a| a.body),
            Ok(BodyArg::Native(4))
        ));
        assert!(matches!(
            kind(json!({ "$pumped": 5, "$length": 9 })).map(|a| a.body),
            Ok(BodyArg::Pumped {
                id: 5,
                length: Some(9)
            })
        ));
        assert!(matches!(
            kind(json!({ "$busy": true })).map(|a| a.body),
            Ok(BodyArg::Busy)
        ));
        assert!(matches!(
            kind(json!({ "$pumped": 5 })).map(|a| a.body),
            Ok(BodyArg::Pumped {
                id: 5,
                length: None
            })
        ));
        assert!(kind(json!(7)).is_err());
        assert!(kind(json!({ "other": 1 })).is_err());
        // A marker of two kinds, or with a member that is none of its own,
        // is nothing.
        for marker in [
            json!({ "$native": 1, "$pumped": 2 }),
            json!({ "$native": 1, "$busy": true }),
            json!({ "$busy": true, "$pumped": 2 }),
            json!({ "$busy": true, "other": 1 }),
            json!({ "$native": 1, "$length": 3 }),
            json!({ "$native": 1, "x": 0 }),
            json!({ "$pumped": 2, "$length": 3, "x": 0 }),
            json!({ "$pumped": 2, "$length": "3" }),
            json!({ "$length": 3 }),
            json!({ "$busy": false }),
            json!({ "$native": "1" }),
        ] {
            assert!(kind(marker.clone()).is_err(), "{marker} is no marker");
        }
    }

    #[test]
    fn a_redirect_changes_the_method_and_drops_the_body_as_the_contract_says() {
        assert_eq!(
            after_redirect(303, "POST"),
            Redirected {
                method: "GET",
                body: BodyAfter::Dropped
            }
        );
        assert_eq!(
            after_redirect(303, "PUT"),
            Redirected {
                method: "GET",
                body: BodyAfter::Dropped
            }
        );
        assert_eq!(
            after_redirect(303, "HEAD"),
            Redirected {
                method: "HEAD",
                body: BodyAfter::Dropped
            }
        );
        assert_eq!(
            after_redirect(301, "POST"),
            Redirected {
                method: "GET",
                body: BodyAfter::Dropped
            }
        );
        assert_eq!(
            after_redirect(302, "POST"),
            Redirected {
                method: "GET",
                body: BodyAfter::Dropped
            }
        );
        assert_eq!(
            after_redirect(301, "GET"),
            Redirected {
                method: "GET",
                body: BodyAfter::Sent
            }
        );
        assert_eq!(
            after_redirect(302, "PUT"),
            Redirected {
                method: "PUT",
                body: BodyAfter::Sent
            }
        );
        assert_eq!(
            after_redirect(307, "POST"),
            Redirected {
                method: "POST",
                body: BodyAfter::Sent
            }
        );
        assert_eq!(
            after_redirect(308, "DELETE"),
            Redirected {
                method: "DELETE",
                body: BodyAfter::Sent
            }
        );
    }

    #[test]
    fn the_platform_sets_these_and_a_redirect_drops_these_credentials() {
        for name in [
            "host",
            "connection",
            "content-length",
            "transfer-encoding",
            "upgrade",
            "te",
            "trailer",
            "keep-alive",
            "expect",
            "proxy-authorization",
            "proxy-x",
        ] {
            let name = HeaderName::from_bytes(name.as_bytes()).unwrap_or_else(|e| panic!("{e:?}"));
            assert!(platform_sets(&name), "{name}");
        }
        let kept = HeaderName::from_static("x-kept");
        assert!(!platform_sets(&kept));
        assert!(credential(&HeaderName::from_static("authorization")));
        assert!(credential(&HeaderName::from_static("cookie")));
        assert!(!credential(&kept));
    }
}
