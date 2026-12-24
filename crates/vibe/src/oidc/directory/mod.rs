//! Asking the company's directory for a person's Groups (blackbox/
//! CONTRACT.md, "Asking the directory for a person's Groups"; ADR 0025,
//! decision 6): the one home of it. A sign-in and a renewal each call
//! [`Directory::ask`] where they read the person's Groups from the ID token
//! until now, and match its [`Asked`] whole: the Groups the directory
//! answered, a refusal, a directory that did not answer, or nothing asked
//! (the claim stands, as [`super::token`] read it).
//!
//! - **Microsoft Entra ID** ([`entra`]) is asked with the person's own
//!   access token; **Google Workspace** ([`google`]) with a token the
//!   platform gets for the company's key, kept in memory until a minute
//!   before it ends.
//! - **The calls** are the provider's ([`super::http::Client`]:
//!   `crate::client`, TLS with the installation's trust, no redirect
//!   followed, each answer read to [`super::http::MAX_BODY_BYTES`]); the
//!   whole question, the key's token included, ends by one [`deadline`].
//! - **What is kept** of the Groups a sign-in or a renewal brings: the
//!   person's ids where their Groups are (the session, the tool credential),
//!   and the ids with their names in the table `directory_groups`, written
//!   by [`keep_seen`] right after the sign-in's or the renewal's transaction, bounded at
//!   [`MAX_SEEN`].

mod entra;
mod google;

use std::collections::HashSet;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::time::Instant;
use url::Url;

use super::http::{Answer, Client, Failure};
use super::token::{Claims, MAX_CLAIM_BYTES, MAX_GROUPS};
use crate::calendar::Interval;
use crate::credentials::secret::Secret;
use crate::hidden::HiddenText;
use crate::log;
use crate::origin::{Address, Host, Scheme};
use crate::platform_db::{Client as DbClient, DbError, PlatformDatabase};
use crate::resource_name::Group;
use crate::throttle::Throttle;
use crate::trust::ConfigError;
use crate::user::GroupsRead;

pub use google::{KeyProblem, Kid, MAX_KEY_BYTES, StoredKey};

/// The longest the whole question may take, the key's token included: the
/// time a renewal has with the provider.
pub const ASK_LIMIT: Duration = Duration::from_secs(10);

/// The most pages of one answer followed; past them the directory is not
/// answering (`too-large`).
pub const MAX_PAGES: usize = 20;

/// `directory-not-answered` is written at most once in this time for each
/// reason.
pub const NOT_ANSWERED_EVERY: Duration = Duration::from_secs(60);

/// The most directory Groups the platform keeps the names of; past it the
/// longest unseen go first.
pub const MAX_SEEN: i64 = 50_000;

/// How long a row's `seen_at` stands before a sign-in or a renewal that is
/// told of the Group again writes it anew: `seen_at` is good to the hour.
pub const SEEN_GOOD_FOR: Duration = Duration::from_secs(60 * 60);

/// The longest name of a directory Group kept, in bytes; a longer one is
/// kept as no name.
pub const MAX_NAME_BYTES: usize = 1024;

/// The longest code of a directory's refusal said, in bytes.
pub const MAX_CODE_BYTES: usize = 256;

/// When the question asked now must have ended: the one deadline of it.
pub fn deadline() -> Instant {
    Instant::now() + ASK_LIMIT
}

words! {
    /// Which directory a connection asks.
    Kind {
        Entra => "entra",
        Google => "google",
    }
}

sql_words!(Kind, "a directory the program does not know");

words! {
    /// When Microsoft Entra ID is asked: only for a person whose token
    /// says their Groups are elsewhere, or for everyone.
    Ask {
        WhenElsewhere => "when-elsewhere",
        Always => "always",
    }
}

sql_words!(
    Ask,
    "a way of asking the directory the program does not know"
);

words! {
    /// Why a directory did not answer, as `directory-not-answered` says it.
    Reason {
        Timeout => "timeout",
        Unreachable => "unreachable",
        Status => "status",
        Unreadable => "unreadable",
        TooLarge => "too-large",
        AnotherRoot => "another-root",
    }
}

/// Microsoft Graph's root, where a connection names none.
const GRAPH: Address<'static> = Address {
    scheme: Scheme::Https,
    host: Host::Name("graph.microsoft.com"),
    port: None,
    path: "",
};

/// Google's Directory API's root, where a connection names none.
const GOOGLE_DIRECTORY: Address<'static> = Address {
    scheme: Scheme::Https,
    host: Host::Name("admin.googleapis.com"),
    port: None,
    path: "",
};

/// A Group the directory answered: its id, its name and (Google) its
/// address.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirectoryGroup {
    pub id: String,
    pub name: Option<String>,
    pub address: Option<String>,
}

/// The directory said no: its status and its code, as the log says them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refusal {
    pub kind: Kind,
    pub status: u16,
    /// At most [`MAX_CODE_BYTES`]; empty when the answer had none.
    pub code: String,
}

/// The directory did not answer: why, and the status when that is why.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NotAnswered {
    pub reason: Reason,
    pub status: Option<u16>,
}

impl NotAnswered {
    fn because(reason: Reason) -> Self {
        Self {
            reason,
            status: None,
        }
    }
}

/// The words a sign-in's page says it in: which of the ways it did not
/// answer (the time is [`ASK_LIMIT`]'s).
impl std::fmt::Display for NotAnswered {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.reason {
            Reason::Timeout => write!(
                f,
                "it did not answer within {} seconds",
                ASK_LIMIT.as_secs()
            ),
            Reason::Unreachable => f.write_str("it could not be reached"),
            Reason::Status => f.write_str("it answered that it cannot answer now"),
            Reason::Unreadable => f.write_str("its answer could not be read"),
            Reason::TooLarge => f.write_str("its answer was larger than the platform reads"),
            Reason::AnotherRoot => f.write_str("its answer went on at another address"),
        }
    }
}

/// What asking the directory came to, for a sign-in or a renewal: each
/// caller matches it whole.
#[derive(Debug, PartialEq, Eq)]
pub enum Asked {
    /// Nobody was asked: the claim stands as the token read it (the
    /// connection has no directory, or `when-elsewhere` and the token holds
    /// the Groups).
    NotAsked,
    /// The directory answered: the person's Groups (none is an answer).
    Answered(Vec<DirectoryGroup>),
    /// The directory said no: the person has no Groups from it.
    Refused(Refusal),
    /// The directory did not answer: the sign-in does not complete, the
    /// renewal is unavailable.
    NotAnswered(NotAnswered),
    /// The answer does not hold as a token's claim would not (more than
    /// 1,000 Groups, an id longer than 256 bytes): the sign-in fails.
    Invalid(Invalid),
}

/// Why an answer of the directory does not hold, as a token's claim
/// would not.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Invalid {
    #[error("a Group's id is longer than {MAX_CLAIM_BYTES} bytes")]
    IdTooLong,
    #[error("there are more than {MAX_GROUPS} Groups")]
    TooMany,
}

/// What a sign-in or a renewal tells of the directory, written with the
/// person ([`super::sessions`]): the Groups it was told of, the refusal, or
/// nothing.
#[derive(Debug, Default)]
pub enum Told {
    #[default]
    Nothing,
    Seen(Vec<DirectoryGroup>),
    Refused(Refusal),
}

impl Told {
    /// What `asked` tells, with the person's Groups and their state in
    /// `claims` set to the directory's; `Err` for an answer the sign-in or
    /// the renewal cannot go on with, which the caller says in its own
    /// words.
    pub fn of(asked: Asked, claims: &mut Claims) -> Result<Self, Stopped> {
        match asked {
            Asked::NotAsked => Ok(Self::Nothing),
            Asked::Answered(groups) => {
                // Copied once a sign-in or renewal: the session keeps the
                // ids, the table their names.
                claims.groups = groups.iter().map(|g| g.id.clone()).collect();
                claims.groups_read = GroupsRead::Asked;
                Ok(Self::Seen(groups))
            }
            Asked::Refused(refusal) => {
                claims.groups = Vec::new();
                claims.groups_read = GroupsRead::Refused;
                Ok(Self::Refused(refusal))
            }
            Asked::NotAnswered(why) => Err(Stopped::NotAnswered(why)),
            Asked::Invalid(why) => Err(Stopped::Invalid(why)),
        }
    }

    /// The refusal it tells, if it is one.
    pub fn refusal(&self) -> Option<&Refusal> {
        match self {
            Self::Refused(refusal) => Some(refusal),
            Self::Nothing | Self::Seen(_) => None,
        }
    }
}

/// Why a sign-in or a renewal does not go on past the directory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stopped {
    NotAnswered(NotAnswered),
    Invalid(Invalid),
}

/// Where a directory is called: the root the connection gave, or the
/// vendor's.
pub struct Endpoint {
    /// As given (`endpoint`), kept as it was; none for the vendor's.
    given: Option<String>,
    root: Url,
}

impl Endpoint {
    /// The root of `kind`'s directory: `given` when it is one a directory
    /// may be called at (`https`, or `http` on a loopback address, by the
    /// issuer's rule), the vendor's without it; none for a `given` that is
    /// not one.
    pub fn of(given: Option<String>, kind: Kind) -> Option<Self> {
        let root = match &given {
            Some(address) => endpoint(address)?,
            None => Url::parse(
                &match kind {
                    Kind::Entra => GRAPH,
                    Kind::Google => GOOGLE_DIRECTORY,
                }
                .text(),
            )
            .ok()?,
        };
        Some(Self { given, root })
    }
}

/// A connection's directory, checked: what is stored and what asks.
pub enum Setting {
    Entra {
        ask: Ask,
        endpoint: Endpoint,
    },
    Google {
        /// Boxed: the key pair is most of the size.
        key: Box<StoredKey>,
        subject: Option<String>,
        endpoint: Endpoint,
    },
}

/// The columns of `oidc_connection` that say its directory, but the key.
pub struct Columns<'a> {
    pub kind: Kind,
    pub ask: Option<Ask>,
    pub endpoint: Option<&'a str>,
    pub client_email: Option<&'a str>,
    pub key_id: Option<&'a Kid>,
    pub token_uri: Option<&'a Url>,
    pub subject: Option<&'a str>,
}

impl Setting {
    pub fn kind(&self) -> Kind {
        match self {
            Self::Entra { .. } => Kind::Entra,
            Self::Google { .. } => Kind::Google,
        }
    }

    /// What is stored of it beside the sealed key.
    pub fn columns(&self) -> Columns<'_> {
        match self {
            Self::Entra { ask, endpoint } => Columns {
                kind: Kind::Entra,
                ask: Some(*ask),
                endpoint: endpoint.given.as_deref(),
                client_email: None,
                key_id: None,
                token_uri: None,
                subject: None,
            },
            Self::Google {
                key,
                subject,
                endpoint,
            } => Columns {
                kind: Kind::Google,
                ask: None,
                endpoint: endpoint.given.as_deref(),
                client_email: Some(key.client_email()),
                key_id: Some(key.key_id()),
                token_uri: Some(key.token_uri()),
                subject: subject.as_deref(),
            },
        }
    }

    /// The key's private half, where it is sealed.
    pub fn private_key(&self) -> Option<&HiddenText> {
        match self {
            Self::Entra { .. } => None,
            Self::Google { key, .. } => Some(key.private_key()),
        }
    }
}

/// Whether `address` is one a directory (or a key's `token_uri`) may be
/// called at: `https`, or `http` on a loopback address, by the issuer's
/// rule.
pub fn endpoint(address: &str) -> Option<Url> {
    if address.len() > 2048 || super::settings::check_issuer(address).is_err() {
        return None;
    }
    Url::parse(address).ok()
}

/// The marks of `directory-not-answered`, one for each reason.
#[derive(Default)]
struct Marks {
    timeout: Throttle,
    unreachable: Throttle,
    status: Throttle,
    unreadable: Throttle,
    too_large: Throttle,
    another_root: Throttle,
}

impl Marks {
    fn of(&self, reason: Reason) -> &Throttle {
        match reason {
            Reason::Timeout => &self.timeout,
            Reason::Unreachable => &self.unreachable,
            Reason::Status => &self.status,
            Reason::Unreadable => &self.unreadable,
            Reason::TooLarge => &self.too_large,
            Reason::AnotherRoot => &self.another_root,
        }
    }
}

enum Way {
    Entra {
        ask: Ask,
        root: Url,
    },
    /// Boxed: the key pair is most of the size.
    Google(Box<google::Google>),
}

/// The directory of the connection in use, which asks.
pub struct Directory {
    way: Way,
    http: Client,
    marks: Marks,
}

log::record_type! {
    /// A directory said no to the question of a person's Groups.
    DirectoryRefused<'a> = "directory-refused", Warn {
        user: &'a str,
        kind: Kind,
        status: u16,
        error: &'a str,
    }
}

log::record_type! {
    /// A directory did not answer the question of a person's Groups.
    DirectoryNotAnswered<'a> = "directory-not-answered", Error {
        user: &'a str,
        kind: Kind,
        reason: Reason,
        status: Option<u16>,
    }
}

impl Directory {
    /// The error is a message for the operator.
    pub fn new(setting: Setting) -> Result<Self, ConfigError> {
        let way = match setting {
            Setting::Entra { ask, endpoint } => Way::Entra {
                ask,
                root: endpoint.root,
            },
            Setting::Google {
                key,
                subject,
                endpoint,
            } => Way::Google(Box::new(google::Google::new(*key, subject, endpoint.root))),
        };
        Ok(Self {
            way,
            http: Client::new()?,
            marks: Marks::default(),
        })
    }

    pub fn kind(&self) -> Kind {
        match self.way {
            Way::Entra { .. } => Kind::Entra,
            Way::Google(_) => Kind::Google,
        }
    }

    /// The person of `claims` asked about, as the connection says: with
    /// their `access_token` (Entra), by `deadline`. A directory that did
    /// not answer is logged here, at most once a minute for each reason.
    pub async fn ask(
        &self,
        claims: &Claims,
        access_token: Option<&Secret>,
        deadline: Instant,
    ) -> Asked {
        let asked = match &self.way {
            Way::Entra { ask, root } => {
                let elsewhere = claims.groups_read == GroupsRead::Elsewhere;
                match (ask, elsewhere) {
                    (Ask::WhenElsewhere, false) => return Asked::NotAsked,
                    (Ask::WhenElsewhere, true) | (Ask::Always, _) => {}
                }
                match access_token {
                    Some(token) => entra::ask(&self.http, root, token, deadline).await,
                    // The token endpoint gave none: nothing to ask with.
                    None => Asked::NotAnswered(NotAnswered::because(Reason::Unreadable)),
                }
            }
            Way::Google(google) => {
                let user_key = claims.email.as_deref().unwrap_or(claims.sub.as_str());
                google.ask(&self.http, user_key, deadline).await
            }
        };
        if let Asked::NotAnswered(why) = &asked
            && self.marks.of(why.reason).claim(NOT_ANSWERED_EVERY)
        {
            log::report(&DirectoryNotAnswered {
                user: claims.sub.as_str(),
                kind: self.kind(),
                reason: why.reason,
                status: why.status,
            });
        }
        asked
    }
}

/// A call that brought no answer, as the directory not answering.
fn failed(failure: Failure) -> NotAnswered {
    NotAnswered::because(match failure {
        Failure::Unreachable | Failure::Certificate(_) => Reason::Unreachable,
        Failure::TimedOut => Reason::Timeout,
        Failure::TooLarge => Reason::TooLarge,
    })
}

/// How an answer's status reads.
enum Status {
    /// `200`: read the body.
    Ok,
    /// A refusal: `401`, `403`, any other `4xx` but `408` and `429`.
    Refused,
    /// Anything else: not an answer.
    NotAnswered(NotAnswered),
}

fn status_of(answer: &Answer) -> Status {
    match answer.status {
        200 => Status::Ok,
        408 | 429 => Status::NotAnswered(NotAnswered {
            reason: Reason::Status,
            status: Some(answer.status),
        }),
        400..=499 => Status::Refused,
        other => Status::NotAnswered(NotAnswered {
            reason: Reason::Status,
            status: Some(other),
        }),
    }
}

/// A directory's code as the log and the page say it: at most
/// [`MAX_CODE_BYTES`], cut at a character's edge.
fn code_of(code: Option<String>) -> String {
    let mut code = code.unwrap_or_default();
    if code.len() > MAX_CODE_BYTES {
        let mut end = MAX_CODE_BYTES;
        while !code.is_char_boundary(end) {
            end = end.saturating_sub(1);
        }
        code.truncate(end);
    }
    code
}

/// The Groups gathered from the pages of one answer: each id once, in the
/// order first answered, bounded as a token's claim is.
#[derive(Default)]
struct Gathered {
    groups: Vec<DirectoryGroup>,
    seen: HashSet<String>,
}

impl Gathered {
    /// One more Group; `Err` when the answer does not hold.
    fn add(
        &mut self,
        id: String,
        name: Option<String>,
        address: Option<String>,
    ) -> Result<(), Invalid> {
        if id.is_empty() {
            return Ok(());
        }
        if id.len() > MAX_CLAIM_BYTES {
            return Err(Invalid::IdTooLong);
        }
        if self.seen.contains(&id) {
            return Ok(());
        }
        if self.groups.len() >= MAX_GROUPS {
            return Err(Invalid::TooMany);
        }
        self.seen.insert(id.clone());
        self.groups.push(DirectoryGroup {
            id,
            name: name.filter(|n| !n.is_empty() && n.len() <= MAX_NAME_BYTES),
            address: address.filter(|a| !a.is_empty() && a.len() <= MAX_NAME_BYTES),
        });
        Ok(())
    }
}

/// Whether `next` is under `root`: the same scheme, host and port, and a
/// path whose segments begin with the root's, segment by segment (a root
/// `/tenant` does not take `/tenantX`).
fn under(root: &Url, next: &Url) -> bool {
    let root_path = segments(root);
    let next_path = segments(next);
    root.scheme() == next.scheme()
        && root.host() == next.host()
        && root.port_or_known_default() == next.port_or_known_default()
        && next_path.starts_with(&root_path)
}

/// The segments of `url`'s path, as sent, the empty ones (a trailing `/`)
/// left out.
fn segments(url: &Url) -> Vec<&str> {
    url.path_segments()
        .map(|parts| parts.filter(|part| !part.is_empty()).collect())
        .unwrap_or_default()
}

/// A row of the table of directory Groups seen, as `GET
/// /v1/directory-groups` answers it.
#[derive(Debug, Serialize, Deserialize, PartialEq)]
pub struct SeenGroup {
    pub group: Group,
    pub display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    pub seen_at: crate::calendar::Timestamp,
}

impl crate::platform_db::FromRow for SeenGroup {
    type Error = DbError;

    fn from_row(row: &tokio_postgres::Row) -> Result<Self, DbError> {
        Ok(Self {
            group: crate::platform_db::column(row, "group_id")?,
            display_name: crate::platform_db::column(row, "display_name")?,
            email: crate::platform_db::column(row, "address")?,
            seen_at: crate::platform_db::column(row, "seen_at")?,
        })
    }
}

/// A person's Group with its name as the platform was told it, as `GET
/// /v1/me`, `/me` and `vibe whoami --json` say it (`directory_groups`).
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct NamedGroup {
    pub group: Group,
    pub display_name: Option<String>,
}

impl crate::platform_db::FromRow for NamedGroup {
    type Error = DbError;

    fn from_row(row: &tokio_postgres::Row) -> Result<Self, DbError> {
        Ok(Self {
            group: crate::platform_db::column(row, "group_id")?,
            display_name: crate::platform_db::column(row, "display_name")?,
        })
    }
}

#[derive(Default)]
pub struct Names {
    pub person: crate::who::PersonShown,
    pub groups: Vec<NamedGroup>,
}

/// One statement for the signed-in person and their Groups (at most 1,000).
/// Return the person once, even with no Groups or no matching User.
pub async fn named(
    database: &PlatformDatabase,
    subject: Option<&crate::user::UserId>,
    groups: &[String],
) -> Result<Names, DbError> {
    use crate::platform_db::FromRow;

    if subject.is_none() && groups.is_empty() {
        return Ok(Names::default());
    }
    let id = subject.map(crate::user::UserId::as_str);
    let rows = database
        .pool()
        .run(async |client: &mut DbClient| {
            client
                .query(
                    "SELECT names.name, names.email, names.group_id, names.display_name
                     FROM (
                         SELECT 0 AS n, u.name, u.email, NULL AS group_id, NULL AS display_name
                         FROM (VALUES ($2::text)) AS subject(id)
                         LEFT JOIN users u ON u.id = subject.id
                         UNION ALL
                         SELECT g.n, NULL, NULL, g.id, d.display_name
                         FROM unnest($1::text[]) WITH ORDINALITY AS g (id, n)
                         LEFT JOIN directory_groups d ON d.group_id = g.id
                     ) AS names ORDER BY names.n",
                    &[&groups, &id],
                )
                .await
                .map_err(DbError::from)
        })
        .await?;
    let (person, groups) = rows
        .split_first()
        .ok_or(DbError::unexpected("missing signed-in person"))?;
    Ok(Names {
        person: crate::who::PersonShown::from_row(person)?,
        groups: crate::platform_db::all(groups)?,
    })
}

/// What `GET /v1/directory-groups` answers: the Groups seen, and whether
/// more matched than it holds (a wire shape: `more` is JSON's bool).
#[derive(Debug, Serialize, Deserialize, PartialEq)]
pub struct SeenList {
    pub groups: Vec<SeenGroup>,
    pub more: bool,
}

/// The most rows one read of the table answers.
pub const MAX_LISTED: i64 = 1000;

/// The longest text `?q=` takes, in bytes.
pub const MAX_QUERY_BYTES: usize = 256;

/// The directory Groups seen whose name, address or id holds `query`
/// (letter case ignored), by name then id: at most [`MAX_LISTED`], and
/// whether there are more.
pub async fn seen(database: &PlatformDatabase, query: Option<&str>) -> Result<SeenList, DbError> {
    let fetched = MAX_LISTED.saturating_add(1);
    let rows = database
        .pool()
        .run(async |client: &mut DbClient| {
            client
                .query(
                    "SELECT group_id, display_name, address, seen_at FROM directory_groups
                     WHERE $1::text IS NULL
                        OR strpos(lower(coalesce(display_name, '')), lower($1)) > 0
                        OR strpos(lower(coalesce(address, '')), lower($1)) > 0
                        OR strpos(lower(group_id), lower($1)) > 0
                     ORDER BY lower(directory_groups.display_name) NULLS LAST,
                              directory_groups.group_id
                     LIMIT $2",
                    &[&query, &fetched],
                )
                .await
                .map_err(DbError::from)
        })
        .await?;
    let mut groups = crate::platform_db::all::<SeenGroup>(&rows)?;
    let more = i64::try_from(groups.len()).map_or(true, |n| n > MAX_LISTED);
    groups.truncate(usize::try_from(MAX_LISTED).unwrap_or(usize::MAX));
    Ok(SeenList { groups, more })
}

/// The directory Groups a sign-in or a renewal was told of, kept with
/// their names: one statement of arrays (each id once, sorted, so that two
/// sign-ins at once take the rows' locks in one order) that writes a row
/// only when it is new, its name or address changed, or its `seen_at` is
/// older than [`SEEN_GOOD_FOR`] (so a renewal that brings nothing new
/// writes nothing), then, when it added a row, the longest unseen dropped
/// past [`MAX_SEEN`]. Run right after the sign-in's or the renewal's transaction, never
/// inside it: a failure here is logged by the caller and the sign-in or the renewal goes
/// on.
///
/// The drop walks the index `directory_groups_seen (seen_at, group_id)`
/// backward, newest first, past [`MAX_SEEN`] entries and deletes what
/// follows: no sort (an index-only scan backward). At 50,000 rows of
/// 41-byte ids it read about 840 pages of 8 KiB from memory in 4 ms
/// (Postgres 18, `EXPLAIN ANALYZE`, measured 2026-12-03); longer ids read
/// more pages. It runs only when a sign-in or renewal added a Group never
/// seen.
pub(super) async fn keep_seen(
    database: &PlatformDatabase,
    pin: &super::connection::Pinned,
    told: &Told,
) -> Result<(), DbError> {
    let Told::Seen(groups) = told else {
        return Ok(());
    };
    if groups.is_empty() {
        return Ok(());
    }
    let mut sorted: Vec<&DirectoryGroup> = groups.iter().collect();
    sorted.sort_by(|a, b| a.id.cmp(&b.id));
    let ids: Vec<&str> = sorted.iter().map(|g| g.id.as_str()).collect();
    let names: Vec<Option<&str>> = sorted.iter().map(|g| g.name.as_deref()).collect();
    let addresses: Vec<Option<&str>> = sorted.iter().map(|g| g.address.as_deref()).collect();
    database
        .pool()
        .run(async |client: &mut DbClient| {
            let row = client
                .query_one(
                    "WITH told AS (
                         INSERT INTO directory_groups (group_id, display_name, address)
                         SELECT * FROM unnest($1::text[], $2::text[], $3::text[])
                         WHERE EXISTS (SELECT 1 FROM oidc_connection
                                        WHERE id = 1 AND generation = $5 FOR SHARE)
                         ORDER BY 1
                         ON CONFLICT (group_id) DO UPDATE
                             SET display_name = excluded.display_name,
                                 address = excluded.address, seen_at = now()
                             WHERE directory_groups.display_name
                                       IS DISTINCT FROM excluded.display_name
                                OR directory_groups.address IS DISTINCT FROM excluded.address
                                OR directory_groups.seen_at < now() - $4::interval
                         RETURNING xmax = 0 AS added
                     )
                     SELECT count(*) FILTER (WHERE added) AS added FROM told",
                    &[
                        &ids,
                        &names,
                        &addresses,
                        &Interval(SEEN_GOOD_FOR),
                        &pin.generation(),
                    ],
                )
                .await?;
            let added: i64 = crate::platform_db::column(&row, "added")?;
            if added > 0 {
                client
                    .execute(
                        "DELETE FROM directory_groups WHERE group_id IN (
                             SELECT group_id FROM directory_groups
                             ORDER BY directory_groups.seen_at DESC,
                                      directory_groups.group_id DESC
                             OFFSET $1)",
                        &[&MAX_SEEN],
                    )
                    .await?;
            }
            Ok(())
        })
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_vendors_roots_read() {
        assert_eq!(GRAPH.text(), "https://graph.microsoft.com");
        assert_eq!(GOOGLE_DIRECTORY.text(), "https://admin.googleapis.com");
    }

    #[test]
    fn a_page_under_the_root_is_followed_and_one_elsewhere_is_not() {
        let root = Url::parse("http://127.0.0.1:4000").unwrap();
        let same = Url::parse("http://127.0.0.1:4000/v1.0/me/transitiveMemberOf?x=1").unwrap();
        let other = Url::parse("https://graph.another.example.test/v1.0/me").unwrap();
        let port = Url::parse("http://127.0.0.1:4001/v1.0/me").unwrap();
        assert!(under(&root, &same));
        assert!(!under(&root, &other));
        assert!(!under(&root, &port));
        let rooted = Url::parse("https://graph.example.test/tenant").unwrap();
        assert!(under(
            &rooted,
            &Url::parse("https://graph.example.test/tenant/v1.0/me").unwrap()
        ));
        assert!(!under(
            &rooted,
            &Url::parse("https://graph.example.test/other/v1.0/me").unwrap()
        ));
    }

    #[test]
    fn a_root_is_compared_segment_by_segment_not_as_text() {
        let rooted = Url::parse("https://graph.example.test/tenant").unwrap();
        let slashed = Url::parse("https://graph.example.test/tenant/").unwrap();
        let longer = Url::parse("https://graph.example.test/tenantX/v1.0/me").unwrap();
        let itself = Url::parse("https://graph.example.test/tenant").unwrap();
        let deeper = Url::parse("https://graph.example.test/tenant/v1.0/me").unwrap();
        assert!(!under(&rooted, &longer));
        assert!(!under(&slashed, &longer));
        assert!(under(&rooted, &itself));
        assert!(under(&slashed, &deeper));
        assert!(under(&rooted, &deeper));
        let two = Url::parse("https://graph.example.test/a/b").unwrap();
        assert!(!under(
            &two,
            &Url::parse("https://graph.example.test/a/bc/me").unwrap()
        ));
        assert!(!under(
            &two,
            &Url::parse("https://graph.example.test/a").unwrap()
        ));
    }

    #[test]
    fn a_timeout_says_the_limit_it_waited() {
        let words = NotAnswered::because(Reason::Timeout).to_string();
        assert_eq!(
            words,
            format!("it did not answer within {} seconds", ASK_LIMIT.as_secs())
        );
        assert_eq!(words, "it did not answer within 10 seconds");
        assert_eq!(
            Invalid::TooMany.to_string(),
            "there are more than 1000 Groups"
        );
        assert_eq!(
            Invalid::IdTooLong.to_string(),
            "a Group's id is longer than 256 bytes"
        );
    }

    #[test]
    fn the_groups_gathered_are_each_once_and_bounded_as_a_claim() {
        let mut gathered = Gathered::default();
        gathered.add("a".into(), Some("A".into()), None).unwrap();
        gathered.add("a".into(), None, None).unwrap();
        gathered.add(String::new(), None, None).unwrap();
        assert_eq!(gathered.groups.len(), 1);
        assert_eq!(
            gathered.add("x".repeat(257), None, None),
            Err(Invalid::IdTooLong)
        );
        let mut many = Gathered::default();
        for n in 0..MAX_GROUPS {
            many.add(format!("g{n}"), None, None).unwrap();
        }
        assert_eq!(
            many.add("one-more".into(), None, None),
            Err(Invalid::TooMany)
        );
    }

    #[test]
    fn a_code_is_cut_to_256_bytes_at_a_character() {
        assert_eq!(code_of(None), "");
        assert_eq!(code_of(Some("é".repeat(200))).len(), 256);
        assert_eq!(code_of(Some("x".repeat(300))).len(), 256);
    }

    #[test]
    fn the_records_are_written_as_the_contract_says() {
        use crate::log::{Severity, pin};
        pin(
            &DirectoryRefused {
                user: "u",
                kind: Kind::Entra,
                status: 403,
                error: "Authorization_RequestDenied",
            },
            Severity::Warn,
            r#"{"error":"Authorization_RequestDenied","event":"directory-refused","kind":"entra","status":403,"time_ms":0,"user":"u"}"#,
        );
        pin(
            &DirectoryNotAnswered {
                user: "u",
                kind: Kind::Google,
                reason: Reason::TooLarge,
                status: None,
            },
            Severity::Error,
            r#"{"event":"directory-not-answered","kind":"google","reason":"too-large","status":null,"time_ms":0,"user":"u"}"#,
        );
    }
}
