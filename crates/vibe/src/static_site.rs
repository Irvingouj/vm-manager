//! The static files of a Version, as a request is matched to them and
//! answered (blackbox/CONTRACT.md, "Static files"): the rules of a path, the
//! match of a request's path to a file, and the status and headers of the
//! answer. All of it is pure: where the bytes come from differs (the
//! platform database under `vibe serve`, the project's disk in the local
//! run), and `crate::ingress` and the local run both call this, so that the
//! two cannot disagree.
//!
//! - [`Site`]: a Version's files (`path -> File`) and its [`NotFound`].
//! - [`Site::lookup`]: the file a request's path names, or the page the
//!   single-page application falls back to ([`Wants`]).
//! - [`reply`]: what a `GET` or a `HEAD` of a file is answered, by the
//!   decision of `crate::http_read` (no `Last-Modified`: the date conditions
//!   are not given to it).
//! - [`path_fault`]: the rules a path of a file holds, the one place they
//!   are written (the API checks a Version's paths by it, the tool a folder's).

use std::collections::HashMap;

use hyper::header::{
    ACCEPT, CACHE_CONTROL, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, ETAG, HeaderName,
    HeaderValue, RANGE,
};
use hyper::{HeaderMap, StatusCode};

use crate::calendar::Timestamp;
use crate::http_read::{Conditions, HeaderTexts, RangeAsk, Representation, Span, Taking, Verdict};
use crate::percent::Plus;

words! {
    /// What a request that no file answers does (the Manifest's `notFound`).
    NotFound {
        /// It reaches the handler.
        Handler => "handler",
        /// A navigation to a page is answered with `index.html`.
        SinglePageApplication => "single-page-application",
    }
}

sql_words!(
    NotFound,
    "a Version whose static files do something unknown when no file answers"
);

/// The most files a Version has.
pub const MAX_FILES: usize = 2_000;

/// The largest a file may be: 25 MiB, exactly that is taken.
pub const MAX_FILE_BYTES: u64 = 25 * 1024 * 1024;

/// The most the files of a Version add up to: 100 MiB, exactly that is taken.
pub const MAX_TOTAL_BYTES: u64 = 100 * 1024 * 1024;

/// The longest a path is, in bytes.
pub const MAX_PATH_BYTES: usize = 1_024;

/// The SHA-256 of a file's bytes: 64 lower-case hex digits.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Digest(String);

/// A text that is not 64 lower-case hex digits.
#[derive(Debug, thiserror::Error)]
#[error("not 64 lower-case hex digits")]
pub struct NotADigest;

impl Digest {
    /// `text` as a digest: 64 digits, `0-9` and `a-f`.
    pub fn new(text: &str) -> Result<Self, NotADigest> {
        if text.len() == 64 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
            Ok(Self(text.to_owned()))
        } else {
            Err(NotADigest)
        }
    }

    /// The digest of `bytes`.
    pub fn of(bytes: &[u8]) -> Self {
        Self(crate::hex::sha256(bytes))
    }

    /// The digest a hasher ended with.
    pub fn of_hash(hash: &[u8]) -> Self {
        Self(crate::hex::encode(hash))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A file a Version lists: its digest and size.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct File {
    pub digest: Digest,
    pub size: u64,
}

/// Why a path cannot be a file's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PathFault {
    /// It is empty, begins or ends with `/`, has an empty segment, or a `.`
    /// or `..` segment.
    Shape,
    /// A control character (U+0000 to U+001F, U+007F to U+009F) or a `\`.
    Character,
    /// More than [`MAX_PATH_BYTES`] bytes.
    TooLong,
}

words! {
    /// The rule a Version's list of files breaks (`static-refused`'s `rule`).
    StaticRule {
        /// A path of a file that no file can have.
        Path => "path",
        /// A file larger than 25 MiB.
        FileTooLarge => "file-too-large",
        /// More than 2,000 files.
        TooManyFiles => "too-many-files",
        /// More than 100 MiB in all.
        TooLarge => "too-large",
        /// A size that is not the size of the file held for the digest.
        Size => "size",
    }
}

/// A file a Version is sent with listing: its path, digest and size.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listed {
    pub path: String,
    pub file: File,
}

/// A list of files a Version holds that breaks a rule: which, and, for the
/// rules that are about one file, its path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refused {
    pub rule: StaticRule,
    pub path: Option<String>,
}

/// The first rule `files` breaks, in the order the contract names them:
/// `path`, `file-too-large`, `too-many-files`, `too-large`, and `size` (an
/// entry whose size is not the size `held` gives for its digest; an entry
/// whose digest `held` does not know is not looked at here), the first path
/// in the list for a rule about one file.
#[must_use]
pub fn refusal(files: &[Listed], held: &HashMap<Digest, u64>) -> Option<Refused> {
    let about = |rule: StaticRule, listed: &Listed| Refused {
        rule,
        path: Some(listed.path.clone()),
    };
    if let Some(bad) = files.iter().find(|f| path_fault(&f.path).is_some()) {
        return Some(about(StaticRule::Path, bad));
    }
    if let Some(big) = files.iter().find(|f| f.file.size > MAX_FILE_BYTES) {
        return Some(about(StaticRule::FileTooLarge, big));
    }
    let nothing = |rule: StaticRule| Refused { rule, path: None };
    if files.len() > MAX_FILES {
        return Some(nothing(StaticRule::TooManyFiles));
    }
    let total = files
        .iter()
        .fold(0_u64, |sum, f| sum.saturating_add(f.file.size));
    if total > MAX_TOTAL_BYTES {
        return Some(nothing(StaticRule::TooLarge));
    }
    files
        .iter()
        .find(|f| {
            held.get(&f.file.digest)
                .is_some_and(|size| *size != f.file.size)
        })
        .map(|wrong| about(StaticRule::Size, wrong))
}

/// The first fault of `path` as a file's path beneath a Version's folder,
/// `None` when it has none.
#[must_use]
pub fn path_fault(path: &str) -> Option<PathFault> {
    if path.len() > MAX_PATH_BYTES {
        return Some(PathFault::TooLong);
    }
    if path.chars().any(|c| c == '\\' || c.is_control()) {
        return Some(PathFault::Character);
    }
    if path.is_empty()
        || path
            .split('/')
            .any(|s| s.is_empty() || s == "." || s == "..")
    {
        return Some(PathFault::Shape);
    }
    None
}

/// What the request asks for: a page a browser navigates to, or any other
/// thing (a script's `fetch`, an image, a call of data).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wants {
    Page,
    Other,
}

impl Wants {
    /// `Sec-Fetch-Mode: navigate`, or no `Sec-Fetch-Mode` and an `Accept`
    /// that names `text/html` as a media range (`*/*` and `text/*` do not).
    #[must_use]
    pub fn of(headers: &HeaderMap) -> Self {
        let mode = headers
            .get("sec-fetch-mode")
            .and_then(|value| value.to_str().ok());
        let page = match mode {
            Some(mode) => mode.trim().eq_ignore_ascii_case("navigate"),
            None => headers
                .get_all(ACCEPT)
                .iter()
                .filter_map(|value| value.to_str().ok())
                .flat_map(|value| value.split(','))
                .any(|range| {
                    range.split(';').next().is_some_and(|media| {
                        media
                            .trim()
                            .eq_ignore_ascii_case(crate::storage::HTML_MEDIA)
                    })
                }),
        };
        if page { Self::Page } else { Self::Other }
    }
}

/// The page the single-page application falls back to.
const INDEX: &str = "index.html";

/// A Version's static files, kept in memory: matching a path costs no query.
#[derive(Debug)]
pub struct Site {
    not_found: NotFound,
    files: HashMap<String, File>,
}

impl Site {
    /// A Version's files, by path.
    pub fn new(not_found: NotFound, files: impl IntoIterator<Item = Listed>) -> Self {
        Self {
            not_found,
            files: files
                .into_iter()
                .map(|Listed { path, file }| (path, file))
                .collect(),
        }
    }

    #[must_use]
    pub fn not_found(&self) -> NotFound {
        self.not_found
    }

    /// How many files it has.
    #[must_use]
    pub fn files(&self) -> usize {
        self.files.len()
    }

    /// The file `request_path` (the path of the request target, as sent,
    /// with no query) names, and the file's path: the path percent-decoded
    /// once and compared to the files' exactly, a path that ends in `/`
    /// being that path followed by `index.html`. With
    /// [`NotFound::SinglePageApplication`], a page that names no file is
    /// `index.html` at the root, when there is one.
    #[must_use]
    pub fn lookup(&self, request_path: &str, asked: Wants) -> Option<Matched<'_>> {
        if let Some(found) = self.named(request_path) {
            return Some(found);
        }
        if self.not_found == NotFound::SinglePageApplication && asked == Wants::Page {
            return self.matched(INDEX);
        }
        None
    }

    fn named(&self, request_path: &str) -> Option<Matched<'_>> {
        let decoded = crate::percent::decode_checked(request_path, Plus::Kept).ok()?;
        let relative = decoded.strip_prefix('/')?;
        if relative.is_empty() || relative.ends_with('/') {
            let mut index = relative.to_owned();
            index.push_str(INDEX);
            self.matched(&index)
        } else {
            self.matched(relative)
        }
    }

    fn matched(&self, path: &str) -> Option<Matched<'_>> {
        self.files.get_key_value(path).map(|(path, file)| Matched {
            path: path.as_str(),
            file,
        })
    }
}

/// The file a request's path names: its path and what it is.
#[derive(Clone, Copy, Debug)]
pub struct Matched<'a> {
    pub path: &'a str,
    pub file: &'a File,
}

/// What a `GET` or `HEAD` of a file is answered: the status, the headers,
/// and the bytes of the file to send, if any.
#[derive(Debug)]
pub struct Reply {
    pub status: StatusCode,
    pub headers: Vec<(HeaderName, HeaderValue)>,
    /// `Some` for a `200` or `206`: where the body is, in the file.
    pub body: Option<Span>,
}

const CACHE: &str = "private, no-cache";

/// The value of `Accept-Ranges`: the unit of `http_read`, as text.
const RANGES_UNIT: &str = match std::str::from_utf8(crate::http_read::RANGE_UNIT) {
    Ok(unit) => unit,
    Err(_) => "",
};

/// The answer to a request for the file `path` (`file`), by the request's
/// headers: the decision of `crate::http_read` over the file's entity tag
/// (its SHA-256 in quotes), with no `Last-Modified`, so that the date
/// conditions are ignored, and an `If-Range` that holds a date is no
/// validator.
#[must_use]
pub fn reply(path: &str, file: &File, request: &HeaderMap) -> Reply {
    let text = |name: &str| request.get(name).and_then(|value| value.to_str().ok());
    // The file has no date: an `If-Range` that is not an entity tag is
    // read as no validator that matches (the whole file is sent).
    let if_range = text("if-range").map(|value| {
        let tag = value.trim().starts_with('"') || value.trim().starts_with("W/");
        if tag { value } else { "-" }
    });
    let conditions = Conditions::of_headers(&HeaderTexts {
        if_match: text("if-match"),
        if_none_match: text("if-none-match"),
        if_range,
        ..HeaderTexts::default()
    });
    let range = RangeAsk::of_header(request.get(RANGE).and_then(|value| value.to_str().ok()));
    let representation = Representation {
        size: file.size,
        etag: file.digest.as_str(),
        // Never compared: the date conditions are not given to the decision.
        last_modified: Timestamp::from_unix_seconds(0),
    };
    let tag = format!("\"{}\"", file.digest.as_str());
    let made = |status: StatusCode, body: Option<Span>, pairs: &[(HeaderName, &str)]| Reply {
        status,
        headers: pairs
            .iter()
            .filter_map(|(name, value)| {
                HeaderValue::from_str(value)
                    .ok()
                    .map(|value| (name.clone(), value))
            })
            .collect(),
        body,
    };
    let accept_ranges = HeaderName::from_static("accept-ranges");
    match crate::http_read::decide(&conditions, Some(&range), &representation) {
        Verdict::Read(Taking::Whole) => made(
            StatusCode::OK,
            Some(Span {
                offset: 0,
                length: file.size,
            }),
            &[
                (CONTENT_TYPE, crate::storage::served_type_of(path)),
                (CONTENT_LENGTH, &file.size.to_string()),
                (accept_ranges, RANGES_UNIT),
                (ETAG, &tag),
                (CACHE_CONTROL, CACHE),
            ],
        ),
        Verdict::Read(Taking::Part(span)) => {
            let last = span.offset.saturating_add(span.length).saturating_sub(1);
            made(
                StatusCode::PARTIAL_CONTENT,
                Some(span),
                &[
                    (CONTENT_TYPE, crate::storage::served_type_of(path)),
                    (CONTENT_LENGTH, &span.length.to_string()),
                    (
                        CONTENT_RANGE,
                        &format!("bytes {}-{last}/{}", span.offset, file.size),
                    ),
                    (accept_ranges, RANGES_UNIT),
                    (ETAG, &tag),
                    (CACHE_CONTROL, CACHE),
                ],
            )
        }
        Verdict::NotModified => made(
            StatusCode::NOT_MODIFIED,
            None,
            &[
                (ETAG, &tag),
                (accept_ranges, RANGES_UNIT),
                (CACHE_CONTROL, CACHE),
            ],
        ),
        Verdict::PreconditionFailed => made(
            StatusCode::PRECONDITION_FAILED,
            None,
            &[
                (ETAG, &tag),
                (accept_ranges, RANGES_UNIT),
                (CACHE_CONTROL, CACHE),
            ],
        ),
        Verdict::NotSatisfiable => made(
            StatusCode::RANGE_NOT_SATISFIABLE,
            None,
            &[
                (CONTENT_RANGE, &format!("bytes */{}", file.size)),
                (accept_ranges, RANGES_UNIT),
                (CACHE_CONTROL, CACHE),
            ],
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(text: &str) -> File {
        File {
            digest: Digest::of(text.as_bytes()),
            size: u64::try_from(text.len()).unwrap_or(0),
        }
    }

    fn site(not_found: NotFound) -> Site {
        Site::new(
            not_found,
            [
                Listed {
                    path: "index.html".to_owned(),
                    file: file("home"),
                },
                Listed {
                    path: "docs/index.html".to_owned(),
                    file: file("docs"),
                },
                Listed {
                    path: "app.js".to_owned(),
                    file: file("js"),
                },
                Listed {
                    path: "my file.txt".to_owned(),
                    file: file("space"),
                },
            ],
        )
    }

    fn path_of(site: &Site, request: &str, asked: Wants) -> Option<String> {
        site.lookup(request, asked)
            .map(|found| found.path.to_owned())
    }

    #[test]
    fn a_path_names_a_file_exactly_and_a_slash_adds_index_html() {
        let site = site(NotFound::Handler);
        let some = |p: &str| Some(p.to_owned());
        assert_eq!(path_of(&site, "/", Wants::Other), some("index.html"));
        assert_eq!(path_of(&site, "/app.js", Wants::Other), some("app.js"));
        assert_eq!(
            path_of(&site, "/docs/", Wants::Other),
            some("docs/index.html")
        );
        assert_eq!(
            path_of(&site, "/docs%2Findex.html", Wants::Other),
            some("docs/index.html")
        );
        assert_eq!(
            path_of(&site, "/my%20file.txt", Wants::Other),
            some("my file.txt")
        );
        for none in [
            "/docs",
            "/App.js",
            "//app.js",
            "/a//b",
            "/%2e%2e/app.js",
            "/app.js%00",
            "/%ff",
            "/%252e%252e/x",
            "/app%2",
            "app.js",
        ] {
            assert_eq!(path_of(&site, none, Wants::Other), None, "{none}");
        }
    }

    #[test]
    fn a_single_page_application_answers_a_navigation_with_the_index() {
        let site = site(NotFound::SinglePageApplication);
        assert_eq!(
            path_of(&site, "/nowhere", Wants::Page),
            Some("index.html".to_owned())
        );
        assert_eq!(path_of(&site, "/nowhere", Wants::Other), None);
        assert_eq!(
            path_of(&site, "/app.js", Wants::Page),
            Some("app.js".to_owned())
        );
        let handler = self::site(NotFound::Handler);
        assert_eq!(path_of(&handler, "/nowhere", Wants::Page), None);
    }

    #[test]
    fn a_page_is_a_navigation_or_a_request_that_names_html() {
        let of = |pairs: &[(&str, &str)]| {
            let mut headers = HeaderMap::new();
            for (name, value) in pairs {
                headers.insert(
                    HeaderName::from_bytes(name.as_bytes()).unwrap(),
                    HeaderValue::from_str(value).unwrap(),
                );
            }
            Wants::of(&headers)
        };
        assert_eq!(of(&[("sec-fetch-mode", "navigate")]), Wants::Page);
        assert_eq!(
            of(&[("sec-fetch-mode", "cors"), ("accept", "text/html")]),
            Wants::Other
        );
        assert_eq!(
            of(&[(
                "accept",
                "application/xhtml+xml, text/html;q=0.9, */*;q=0.8"
            )]),
            Wants::Page
        );
        assert_eq!(of(&[("accept", "*/*")]), Wants::Other);
        assert_eq!(of(&[("accept", "text/*")]), Wants::Other);
        assert_eq!(of(&[]), Wants::Other);
    }

    #[test]
    fn the_rules_of_a_path() {
        assert_eq!(path_fault("a/b.txt"), None);
        assert_eq!(path_fault(".well-known/x"), None);
        for shape in ["", "/a", "a/", "a//b", "a/./b", "a/../b", ".", ".."] {
            assert_eq!(path_fault(shape), Some(PathFault::Shape), "{shape:?}");
        }
        for character in ["a\\b", "a\u{0}b", "a\u{1f}b", "a\u{7f}", "a\u{85}b"] {
            assert_eq!(
                path_fault(character),
                Some(PathFault::Character),
                "{character:?}"
            );
        }
        assert_eq!(path_fault(&"a".repeat(1_024)), None);
        assert_eq!(path_fault(&"a".repeat(1_025)), Some(PathFault::TooLong));
    }

    #[test]
    fn a_file_is_answered_whole_by_range_and_on_a_condition() {
        let file = file("0123456789");
        let tag = format!("\"{}\"", file.digest.as_str());
        let ask = |pairs: &[(&str, &str)]| {
            let mut headers = HeaderMap::new();
            for (name, value) in pairs {
                headers.insert(
                    HeaderName::from_bytes(name.as_bytes()).unwrap(),
                    HeaderValue::from_str(value).unwrap(),
                );
            }
            reply("a.css", &file, &headers)
        };
        let whole = ask(&[]);
        assert_eq!(whole.status, StatusCode::OK);
        assert_eq!(
            whole.body,
            Some(Span {
                offset: 0,
                length: 10
            })
        );
        let header = |reply: &Reply, name: &str| {
            reply
                .headers
                .iter()
                .find(|(n, _)| n.as_str() == name)
                .map(|(_, v)| v.to_str().unwrap().to_owned())
        };
        assert_eq!(
            header(&whole, "content-type").as_deref(),
            Some("text/css; charset=utf-8")
        );
        assert_eq!(header(&whole, "etag").as_deref(), Some(tag.as_str()));
        assert_eq!(header(&whole, "last-modified"), None);
        let part = ask(&[("range", "bytes=2-4")]);
        assert_eq!(part.status, StatusCode::PARTIAL_CONTENT);
        assert_eq!(
            header(&part, "content-range").as_deref(),
            Some("bytes 2-4/10")
        );
        assert_eq!(header(&part, "content-length").as_deref(), Some("3"));
        let held_back = ask(&[("if-none-match", &tag)]);
        assert_eq!(held_back.status, StatusCode::NOT_MODIFIED);
        assert!(held_back.body.is_none());
        assert_eq!(
            ask(&[("if-match", "\"x\"")]).status,
            StatusCode::PRECONDITION_FAILED
        );
        let unsatisfiable = ask(&[("range", "bytes=10-")]);
        assert_eq!(unsatisfiable.status, StatusCode::RANGE_NOT_SATISFIABLE);
        assert_eq!(
            header(&unsatisfiable, "content-range").as_deref(),
            Some("bytes */10")
        );
        // Dates are ignored, an If-Range with a date is no validator.
        assert_eq!(
            ask(&[("if-modified-since", "Sun, 06 Nov 2039 08:49:37 GMT")]).status,
            StatusCode::OK
        );
        let dated = ask(&[
            ("range", "bytes=0-1"),
            ("if-range", "Sun, 06 Nov 2039 08:49:37 GMT"),
        ]);
        assert_eq!(dated.status, StatusCode::OK);
    }
}
