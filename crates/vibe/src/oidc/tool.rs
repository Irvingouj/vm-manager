//! The tool signs in through the browser, on the platform's side
//! (blackbox/CONTRACT.md, "Signing the tool in").
//!
//! 1. `GET /tool?challenge=&port=&machine=` ([`Oidc::tool_begin`]): an
//!    authorization of its own at the provider, whatever this browser's
//!    platform session, sealed into `state` like every sign-in under way
//!    (crate::oidc::under_way). **Nothing is kept**: a link opened and
//!    never finished, however many, takes nothing of the platform's.
//! 2. Back at `/callback` (crate::oidc), the code exchanged and the ID
//!    token checked: the sign-in now **awaits an answer**, a row of
//!    `tool_sign_ins` ([`Oidc::tool_awaiting`]). After the redirect,
//!    [`Oidc::tool_confirmation`] checks the row and asks for the answer.
//! 3. `POST /tool` ([`Oidc::tool_answer`]): confirmed, declined, or a
//!    wrong check code.
//! 4. `POST /v1/tool-sign-ins` ([`Oidc::take_tool_sign_in`]), by the tool:
//!    the credential, once, for the verifier whose challenge was confirmed,
//!    with the grant when there is a port.
//!
//! **Bounds.** At most [`MAX_AWAITING`] sign-ins awaiting an answer for
//! each User: the oldest goes when one more is made. Each awaits at most
//! [`AWAIT`]; every older one is deleted whenever one is made, so
//! the table holds at most five for each User who signed in at the
//! provider in the last ten minutes. [`MAX_WRONG_CODES`] wrong check codes
//! end a sign-in. The form's body is read up to
//! [`crate::body::MAX_FORM_BYTES`] within
//! [`crate::page_input::FORM_READ_TIMEOUT`]. `POST /v1/tool-sign-ins` looks at no more than
//! [`MAX_SAME_CHALLENGE`] sign-ins of one challenge.
//!
//! **What is kept, and how.** The page's `sign_in` value, the browser's
//! cookie and the grant only as their SHA-256; the refresh token sealed
//! with the `sign_in` value's digest as the associated data, then sealed
//! again with the credential's when the credential is made. Every
//! comparison of a value presented with one kept (the browser, the grant,
//! the check code) is made in constant time.
//!
//! **The check code** ([`check_code`]) is made from the challenge: the
//! first 40 bits of SHA-256 of a fixed label and the challenge's 32 bytes,
//! in eight characters of Crockford's base32 (digits and capital letters
//! without `I`, `L`, `O` and `U`). The tool shows it; the page never does.

use crate::platform_db::Client;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use bytes::Bytes;
use http_body_util::Full;
use hyper::http::request::Parts;
use hyper::{Response, StatusCode};
use sha2::{Digest, Sha256};

use std::time::Duration;

use super::connection::{CHECKING_CONNECTION, Connected, Pinned, Status};
use super::pages::{self, Person};
use super::provider::Tokens;
use super::sessions::log_database;
use super::under_way::{MAX_MACHINE, ToolUnderWay};
use super::{Oidc, SIGN_IN_COOKIE_LIFETIME};
use crate::administrators::Standing;
use crate::answer::{Answer, RefusalReason};
use crate::calendar::Interval;
use crate::cookies;
use crate::credentials::secret::{Secret, digest, looks_random, same};
use crate::log;
use crate::platform_db::{DbError, FromRow, all, column};
use crate::tool_credentials::{FromSignIn, IdentityDetails, MadeView, MakeError, NotSealed};
use crate::user::{GroupsRead, ProviderGroup, User, UserId};

/// The most sign-ins of the tool awaiting an answer for one User.
pub const MAX_AWAITING: i64 = 5;

/// How long a sign-in of the tool awaits an answer, in seconds.
pub const AWAIT: Duration = Duration::from_secs(600);

/// The wrong check codes that end a sign-in.
pub const MAX_WRONG_CODES: i32 = 5;

/// The most sign-ins of one challenge looked at by `POST /v1/tool-sign-ins`.
pub const MAX_SAME_CHALLENGE: i64 = 16;

/// The lowest port a sign-in with a port may name.
pub const LOWEST_PORT: u16 = 1024;

const CHECK_CODE_LABEL: &[u8] = b"vm: the check code of a sign-in of the tool\0";

/// One symbol of Crockford's base32 for a value of five bits: the digits,
/// then the capital letters without I, L, O and U. Arithmetic and not a
/// table, so that nothing can be missing (it is total on `value & 31`).
/// Kept by hand (AGENTS.md, rule 13): `data-encoding` writes the same
/// symbols (held by a test below) but has no Crockford constant, and a
/// `Specification` built at run time is fallible, which `check_code` is not.
fn crockford(value: u8) -> u8 {
    let value = value & 31;
    if value < 10 {
        b'0' + value
    } else {
        let letter = value - 10;
        b'A' + letter
            + u8::from(letter >= 8)
            + u8::from(letter >= 10)
            + u8::from(letter >= 12)
            + u8::from(letter >= 17)
    }
}

/// The check code of a challenge, without its hyphen: eight characters of
/// Crockford's base32 (five bits each, no padding) of the first five bytes
/// of the hash. It cannot fail: `hashed` is an array, and its first five
/// bytes are named by a pattern.
pub fn check_code(challenge: &[u8; 32]) -> [u8; 8] {
    let mut hash = Sha256::new();
    hash.update(CHECK_CODE_LABEL);
    hash.update(challenge);
    let hashed: [u8; 32] = hash.finalize().into();
    let [a, b, c, d, e, ..] = hashed;
    let bits = u64::from_be_bytes([0, 0, 0, a, b, c, d, e]);
    let symbol = |shift: u32| crockford(u8::try_from((bits >> shift) & 31).unwrap_or(0));
    [
        symbol(35),
        symbol(30),
        symbol(25),
        symbol(20),
        symbol(15),
        symbol(10),
        symbol(5),
        symbol(0),
    ]
}

/// The check code as shown: `XXXX-XXXX`.
pub fn shown_code(code: &[u8; 8]) -> String {
    let (first, second) = code.split_at(4);
    format!(
        "{}-{}",
        String::from_utf8_lossy(first),
        String::from_utf8_lossy(second)
    )
}

/// A check code as typed: in either case, with or without the hyphen and
/// spaces; `None` when it is not eight characters then.
fn typed_code(text: &str) -> Option<[u8; 8]> {
    let mut code = [0_u8; 8];
    let mut count = 0_usize;
    for byte in text.bytes() {
        if byte == b'-' || byte.is_ascii_whitespace() {
            continue;
        }
        let slot = code.get_mut(count)?;
        *slot = byte.to_ascii_uppercase();
        count += 1;
    }
    (count == code.len()).then_some(code)
}

/// What `GET /tool` asks for, checked.
struct Asked {
    challenge: [u8; 32],
    port: Option<u16>,
    machine: String,
}

/// The query of `GET /tool`, as the address holds it.
#[derive(Debug, serde::Deserialize)]
pub(crate) struct ToolParams {
    challenge: Option<String>,
    port: Option<String>,
    machine: Option<String>,
}

/// The query of `GET /tool`: a `challenge` of 43 base64url characters, a
/// `port` of 1024 to 65535 when there is one, a `machine` of at most 64
/// bytes (control characters dropped); each at most once (the extractor
/// refuses one given twice). Other parameters are not looked at. `None`
/// when it is not so.
fn read_query(given: ToolParams) -> Option<Asked> {
    let ToolParams {
        challenge,
        port,
        machine,
    } = given;
    let challenge = challenge?;
    if !looks_random(&challenge) {
        return None;
    }
    let challenge =
        <[u8; 32]>::try_from(URL_SAFE_NO_PAD.decode(challenge).ok()?.as_slice()).ok()?;
    let port = match port {
        None => None,
        Some(text) => {
            if text.is_empty() || text.len() > 5 || !text.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let port: u16 = text.parse().ok()?;
            if port < LOWEST_PORT {
                return None;
            }
            Some(port)
        }
    };
    let machine = machine?;
    if machine.len() > MAX_MACHINE {
        return None;
    }
    let machine: String = machine.chars().filter(|c| !c.is_control()).collect();
    Some(Asked {
        challenge,
        port,
        machine,
    })
}

/// Its columns `id`, `browser`, `challenge`, `port`, `machine`, `user_id`,
/// `name` and `email`.
impl FromRow for Awaiting {
    type Error = DbError;

    fn from_row(row: &tokio_postgres::Row) -> Result<Self, DbError> {
        let challenge: Vec<u8> = column(row, "challenge")?;
        let port: Option<i32> = column(row, "port")?;
        Ok(Self {
            id: column(row, "id")?,
            browser: column(row, "browser")?,
            challenge: <[u8; 32]>::try_from(challenge.as_slice())
                .map_err(|_| DbError::unexpected("a sign-in of the tool's challenge"))?,
            port: port.and_then(|p| u16::try_from(p).ok()),
            machine: column(row, "machine")?,
            user: UserId::from_owned(column(row, "user_id")?)
                .map_err(|_| DbError::unexpected("a stored user id"))?,
            name: column(row, "name")?,
            email: column(row, "email")?,
        })
    }
}

impl FromRow for Confirmed {
    type Error = DbError;

    fn from_row(row: &tokio_postgres::Row) -> Result<Self, DbError> {
        let digest: Vec<u8> = column(row, "digest")?;
        let grant: Option<Vec<u8>> = column(row, "grant_digest")?;
        Ok(Self {
            id: column(row, "id")?,
            digest: <[u8; 32]>::try_from(digest.as_slice())
                .map_err(|_| DbError::unexpected("a sign-in of the tool's digest"))?,
            with_port: column(row, "with_port")?,
            grant: grant.and_then(|g| <[u8; 32]>::try_from(g.as_slice()).ok()),
            person: crate::who::PersonShown::from_row(row)?,
            user: UserId::from_owned(column(row, "user_id")?)
                .map_err(|_| DbError::unexpected("a stored user id"))?,
            groups: column(row, "groups")?,
            groups_read: column(row, "groups_read")?,
            refresh_token: column(row, "refresh_token")?,
        })
    }
}

/// A sign-in awaiting an answer, as `POST /tool` finds it.
struct Awaiting {
    id: i64,
    browser: Vec<u8>,
    challenge: [u8; 32],
    port: Option<u16>,
    machine: String,
    user: UserId,
    name: Option<String>,
    email: Option<String>,
}

/// What `POST /tool` posted.
struct Posted {
    sign_in: String,
    answer: Answered,
    code: Option<String>,
}

words! {
    /// What the person answered on the tool's sign-in page.
    Answered {
        Confirm => "confirm",
        Decline => "decline",
    }
}

/// The form of `POST /tool`, as the body holds it.
#[derive(serde::Deserialize)]
pub(super) struct ToolForm {
    sign_in: Option<String>,
    answer: Option<String>,
    code: Option<String>,
}

/// The form of `POST /tool`: `sign_in`, `answer` (`confirm` or `decline`)
/// and `code`, each at most once (the reader refuses one given twice);
/// `None` when it is not such a form.
fn read_form(form: ToolForm) -> Option<Posted> {
    let answer = Answered::of(&form.answer?)?;
    Some(Posted {
        sign_in: form.sign_in.filter(|s| !s.is_empty())?,
        answer,
        code: form.code,
    })
}

type Page = Response<Full<Bytes>>;

log::record_type! {
    /// A tool sign-in was ended by the platform.
    ToolSignInEnded = "tool-sign-in-ended", Info { reason: &'static str }
}

impl Oidc {
    /// Step 1: `GET /tool`.
    pub(super) async fn tool_begin(
        &self,
        connected: &Connected,
        parts: &Parts,
        port: Option<u16>,
        query: Result<ToolParams, crate::page_input::FormError>,
    ) -> Page {
        let Some(asked) = query.ok().and_then(read_query) else {
            return pages::tool_failed(
                &self.domain,
                StatusCode::BAD_REQUEST,
                "This address is not one that the command vibe sign-in makes: it needs a challenge of 43 base64url characters, a port of 1024 to 65535 when there is one, and the machine's name of at most 64 bytes, each once.",
            );
        };
        let configuration = match connected.provider.configuration(None).await {
            Ok(configuration) => configuration,
            Err(problem) => {
                return pages::tool_failed(
                    &self.domain,
                    StatusCode::BAD_GATEWAY,
                    &format!(
                        "The company's sign-in could not be used: {}.",
                        problem.reason()
                    ),
                );
            }
        };
        let Some(browser) = self.browser_value(parts) else {
            return pages::unavailable(&self.domain, None);
        };
        let Some(begun) = self.states.begin_tool(
            &digest(&browser),
            &asked.challenge,
            asked.port,
            &asked.machine,
        ) else {
            return pages::unavailable(&self.domain, None);
        };
        let authorization = self.authorization(connected, &configuration, &begun, port);
        let cookie = self.sign_in_cookie(&browser, SIGN_IN_COOKIE_LIFETIME);
        pages::redirect(authorization.as_str(), cookie.into_iter().collect())
    }

    /// Step 2: someone signed in at the provider; the sign-in now awaits an
    /// answer. Keep only its secret until the browser follows the redirect.
    pub(super) async fn tool_awaiting(
        &self,
        pin: &Pinned,
        under_way: &ToolUnderWay,
        browser: &[u8; 32],
        tokens: &Tokens,
    ) -> Option<Secret> {
        let value = Secret::random()?;
        let row_digest = value.digest();
        let sealed = match &tokens.refresh_token {
            Some(token) => Some(self.sessions.seal_token(token, &row_digest)?),
            None => None,
        };
        let claims = &tokens.claims;
        let port = under_way.port.map(i32::from);
        let stored = self
            .database
            .pool()
            .run(async |client: &mut Client| {
                // The User's row, made or updated first, is locked to the
                // end: two sign-ins of one User take turns.
                let transaction = client.transaction().await?;
                // A pending address of any list is bound here, as at a
                // sign-in of the browser.
                let binding = self
                    .sessions
                    .sign_in(transaction, pin, claims, &tokens.told)
                    .await?;
                let transaction = binding.transaction();
                transaction
                    .execute(
                        "DELETE FROM tool_sign_ins
                         WHERE made_at <= now() - $1::interval",
                        &[&Interval(AWAIT)],
                    )
                    .await?;
                transaction
                    .execute(
                        "INSERT INTO tool_sign_ins (digest, browser, challenge, port, machine,
                             user_id, name, email, groups, refresh_token, groups_read)
                         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)",
                        &[
                            &row_digest.as_slice(),
                            &browser.as_slice(),
                            &under_way.challenge.as_slice(),
                            &port,
                            &under_way.machine,
                            &claims.sub.as_str(),
                            &claims.name,
                            &claims.email,
                            &claims.groups,
                            &sealed,
                            &claims.groups_read,
                        ],
                    )
                    .await?;
                transaction
                    .execute(
                        "DELETE FROM tool_sign_ins WHERE user_id = $1 AND id IN (
                             SELECT id FROM tool_sign_ins WHERE user_id = $1
                             ORDER BY id DESC OFFSET $2)",
                        &[&claims.sub.as_str(), &MAX_AWAITING],
                    )
                    .await?;
                binding.commit().await
            })
            .await;
        match stored {
            Ok(()) => self.sessions.keep_seen(pin, &tokens.told).await,
            Err(error) => {
                log_database(&error);
                return None;
            }
        }
        Some(value)
    }

    /// A sign-in revoked or expired between the callback and its result
    /// must no longer offer a confirmation form.
    pub(super) async fn tool_confirmation(&self, value: Secret, browser: &[u8; 32]) -> Page {
        match self.awaiting(&value.digest()).await {
            Ok(Some(awaiting)) if same(&awaiting.browser, browser) => {
                self.ask_tool(&awaiting, value.expose(), pages::Code::Asked)
            }
            Ok(_) => pages::tool_over(&self.domain),
            Err(error) => {
                log_database(&error);
                pages::unavailable(&self.domain, None)
            }
        }
    }

    /// Step 3: `POST /tool`, from the page (its origin was checked
    /// already).
    pub(super) async fn tool_answer(
        &self,
        parts: &Parts,
        form: crate::page_input::PageForm,
    ) -> Page {
        // Whatever is wrong with the form (not declared one, over 4 KiB,
        // late, not as the page sends it) is the one page.
        let Some(posted) = form.read::<ToolForm>().await.ok().and_then(read_form) else {
            return pages::tool_not_a_form(&self.domain);
        };
        let Some(browser) =
            cookies::find(&parts.headers, cookies::sign_in_name(self.scheme())).map(digest)
        else {
            return pages::tool_over(&self.domain);
        };
        let sign_in = digest(&posted.sign_in);
        let awaiting = match self.awaiting(&sign_in).await {
            Ok(Some(awaiting)) if same(&awaiting.browser, &browser) => awaiting,
            Ok(_) => return pages::tool_over(&self.domain),
            Err(error) => {
                log_database(&error);
                return pages::unavailable(&self.domain, None);
            }
        };
        let done = match (posted.answer, awaiting.port) {
            (Answered::Decline, _) => self.declined(&awaiting).await,
            (Answered::Confirm, Some(port)) => self.confirmed_with_port(&awaiting, port).await,
            (Answered::Confirm, None) => {
                let right = posted
                    .code
                    .as_deref()
                    .and_then(typed_code)
                    .is_some_and(|typed| same(&typed, &check_code(&awaiting.challenge)));
                if right {
                    self.confirmed(&awaiting).await
                } else {
                    self.wrong_code(&awaiting, &posted.sign_in).await
                }
            }
        };
        done.unwrap_or_else(|error| {
            log_database(&error);
            pages::unavailable(&self.domain, None)
        })
    }

    /// The sign-in awaiting an answer whose `sign_in` value has this
    /// SHA-256, if it is not over.
    async fn awaiting(&self, sign_in: &[u8; 32]) -> Result<Option<Awaiting>, DbError> {
        let row = self
            .database
            .pool()
            .run(async |client: &mut Client| {
                client
                    .query_opt(
                        "SELECT id, browser, challenge, port, machine, user_id, name, email
                         FROM tool_sign_ins
                         WHERE digest = $1 AND NOT confirmed
                           AND made_at > now() - $2::interval",
                        &[&sign_in.as_slice(), &Interval(AWAIT)],
                    )
                    .await
                    .map_err(DbError::from)
            })
            .await?;
        let Some(row) = row else { return Ok(None) };
        Ok(Some(Awaiting::from_row(&row)?))
    }

    async fn declined(&self, awaiting: &Awaiting) -> Result<Page, DbError> {
        self.end_sign_in(awaiting.id).await?;
        Ok(pages::tool_declined(&self.domain))
    }

    async fn end_sign_in(&self, id: i64) -> Result<u64, DbError> {
        self.database
            .pool()
            .run(async |client: &mut Client| {
                client
                    .execute("DELETE FROM tool_sign_ins WHERE id = $1", &[&id])
                    .await
                    .map_err(DbError::from)
            })
            .await
    }

    /// Marks it confirmed, with the grant's SHA-256 when there is one;
    /// `false` when it was answered meanwhile.
    async fn confirm(&self, id: i64, grant: Option<&[u8; 32]>) -> Result<bool, DbError> {
        let grant = grant.map(<[u8; 32]>::as_slice);
        let updated = self
            .database
            .pool()
            .run(async |client: &mut Client| {
                // Never one that five wrong check codes ended: the count
                // and the end are one transaction under the row's lock
                // ([`Self::wrong_code`]), and this waits for it.
                client
                    .execute(
                        "UPDATE tool_sign_ins SET confirmed = true, grant_digest = $2
                         WHERE id = $1 AND NOT confirmed AND wrong_codes < $3",
                        &[&id, &grant, &MAX_WRONG_CODES],
                    )
                    .await
                    .map_err(DbError::from)
            })
            .await?;
        Ok(updated == 1)
    }

    /// Confirmed with a port: the browser goes on to the tool on this
    /// computer with a one-time grant. Only ever to `127.0.0.1`.
    async fn confirmed_with_port(&self, awaiting: &Awaiting, port: u16) -> Result<Page, DbError> {
        let Some(grant) = Secret::random() else {
            return Ok(pages::unavailable(&self.domain, None));
        };
        if !self.confirm(awaiting.id, Some(&grant.digest())).await? {
            return Ok(pages::tool_over(&self.domain));
        }
        let location = crate::origin::Address {
            scheme: crate::origin::Scheme::Http,
            host: crate::origin::Host::Loopback,
            port: Some(port),
            path: &format!("/?grant={}", grant.expose()),
        }
        .text();
        Ok(pages::see_other(&location))
    }

    /// Confirmed with the right check code: the tool takes it at its next
    /// poll.
    async fn confirmed(&self, awaiting: &Awaiting) -> Result<Page, DbError> {
        if !self.confirm(awaiting.id, None).await? {
            return Ok(pages::tool_over(&self.domain));
        }
        Ok(pages::tool_signed_in(&self.domain))
    }

    /// A wrong check code: counted; the page again, or, at the fifth, the
    /// sign-in over.
    async fn wrong_code(&self, awaiting: &Awaiting, sign_in: &str) -> Result<Page, DbError> {
        let id = awaiting.id;
        // One act: the row locked, the count read, and then either counted
        // or, at the fifth, the sign-in deleted, in one transaction. A
        // confirm waits on the lock and then finds the row gone.
        let counted = self
            .database
            .pool()
            .run(async |client: &mut Client| {
                let transaction = client.transaction().await?;
                let row = transaction
                    .query_opt(
                        "SELECT wrong_codes FROM tool_sign_ins
                         WHERE id = $1 AND NOT confirmed FOR UPDATE",
                        &[&id],
                    )
                    .await?;
                let Some(row) = row else {
                    return Ok(None);
                };
                let wrong: i32 = row
                    .try_get("wrong_codes")
                    .map_err(|_| DbError::unexpected("a count of wrong check codes"))?;
                let wrong = wrong.saturating_add(1);
                if wrong >= MAX_WRONG_CODES {
                    transaction
                        .execute("DELETE FROM tool_sign_ins WHERE id = $1", &[&id])
                        .await?;
                } else {
                    transaction
                        .execute(
                            "UPDATE tool_sign_ins SET wrong_codes = $2 WHERE id = $1",
                            &[&id, &wrong],
                        )
                        .await?;
                }
                transaction.commit().await?;
                Ok(Some(wrong))
            })
            .await?;
        let Some(wrong) = counted else {
            return Ok(pages::tool_over(&self.domain));
        };
        if wrong >= MAX_WRONG_CODES {
            log::report(&ToolSignInEnded {
                reason: "wrong-check-codes",
            });
            return Ok(pages::tool_over(&self.domain));
        }
        Ok(self.ask_tool(awaiting, sign_in, pages::Code::Wrong))
    }

    fn ask_tool(&self, awaiting: &Awaiting, sign_in: &str, code: pages::Code) -> Page {
        pages::tool_ask(
            &self.domain,
            &Person {
                id: awaiting.user.as_str(),
                name: awaiting.name.as_deref(),
                email: awaiting.email.as_deref(),
            },
            &awaiting.machine,
            awaiting.port,
            sign_in,
            code,
        )
    }

    /// Step 4: `POST /v1/tool-sign-ins`, by anyone, with `{ verifier,
    /// grant? }`.
    pub async fn take_tool_sign_in(&self, body: TakeBody, details: IdentityDetails) -> Answer {
        let not_confirmed = || {
            Answer::error(
                StatusCode::CONFLICT,
                RefusalReason::SignInNotConfirmed,
                "no sign-in of the tool with this verifier has been confirmed in the browser (yet): ask again in a few seconds",
            )
        };
        let TakeBody { verifier, grant } = body;
        if verifier.as_str().len() > crate::tool_credentials::MAX_PRESENTED
            || grant
                .as_ref()
                .is_some_and(|g| g.as_str().len() > crate::tool_credentials::MAX_PRESENTED)
        {
            return not_confirmed();
        }
        let status = self.status();
        if status == Status::NotConfigured {
            return not_confirmed();
        }
        let challenge: [u8; 32] = Sha256::digest(verifier.as_str().as_bytes()).into();
        let found = match self.confirmed_of(&challenge).await {
            Ok(found) => found,
            Err(error) => return Answer::unavailable(&error),
        };
        let grant = grant.as_ref().map(|g| g.as_str()).map(digest);
        // The two ways are kept apart: a request that carries a grant,
        // whatever it is, takes only a sign-in begun with a port, and only
        // with that sign-in's grant; one without takes only a sign-in begun
        // without a port.
        let Some(taken) = found.into_iter().find(|c| match (c.with_port, &grant) {
            // Begun with a port, asked with a grant: the grant it was
            // confirmed with, and no other.
            (true, Some(given)) => c.grant.as_ref().is_some_and(|kept| same(kept, given)),
            // Begun with a port, asked without a grant: never.
            (true, None) => false,
            // Begun without a port, asked with a grant: never.
            (false, Some(_)) => false,
            // Begun without a port, asked without a grant: its check code
            // was typed in the browser.
            (false, None) => true,
        }) else {
            return not_confirmed();
        };
        // Check the challenge and grant as usual, but leave a valid
        // confirmation untouched if the connection is being read back.
        if status.recovering() || self.status().recovering() {
            return Answer::error(
                StatusCode::SERVICE_UNAVAILABLE,
                RefusalReason::Unavailable,
                CHECKING_CONNECTION,
            );
        }
        let user =
            User::new(taken.user, ProviderGroup::all(taken.groups)).read_as(taken.groups_read);
        let refresh = taken
            .refresh_token
            .as_deref()
            .and_then(|sealed| self.sessions.open_token(sealed, &taken.digest));
        let seal = |credential: &[u8; 32]| -> Result<Option<Vec<u8>>, NotSealed> {
            match &refresh {
                Some(token) => self
                    .sessions
                    .seal_token(token, credential)
                    .map(Some)
                    .ok_or(NotSealed),
                None => Ok(None),
            }
        };
        let made = self
            .credentials
            .make_from_sign_in(
                &user,
                &FromSignIn {
                    sign_in: taken.id,
                    seal: &seal,
                },
            )
            .await;
        let made = match made {
            Ok(Some(made)) => made,
            Ok(None) => return not_confirmed(),
            Err(MakeError::Database(error)) => return Answer::unavailable(&error),
            Err(MakeError::Randomness) => {
                log::report(&crate::random::RandomnessFailed {
                    wanted: crate::random::Wanted::ToolCredential,
                });
                return Answer::error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    RefusalReason::Unavailable,
                    "the platform could not make a credential: try again shortly",
                );
            }
        };
        // No stand-in with OIDC: the list alone decides.
        let administrator = self.administrators.standing(&user, None) == Standing::Administrator;
        Answer::json(
            StatusCode::CREATED,
            &MadeView {
                credential: made.credential.hidden(),
                user: &user.id,
                person: match details {
                    IdentityDetails::IdOnly => crate::who::PersonShown::default(),
                    IdentityDetails::NameAndEmail => taken.person,
                },
                groups: &user.groups,
                platform_administrator: administrator,
                expires_at: made.expires_at,
            },
        )
    }

    /// The confirmed sign-ins of this challenge that are not over, oldest
    /// first, at most [`MAX_SAME_CHALLENGE`].
    async fn confirmed_of(&self, challenge: &[u8; 32]) -> Result<Vec<Confirmed>, DbError> {
        let rows = self
            .database
            .pool()
            .run(async |client: &mut Client| {
                client
                    .query(
                        "SELECT id, digest, port IS NOT NULL AS with_port, grant_digest, user_id, groups,
                                name, email, groups_read, refresh_token
                         FROM tool_sign_ins
                         WHERE challenge = $1 AND confirmed
                           AND made_at > now() - $2::interval
                         ORDER BY id LIMIT $3",
                        &[&challenge.as_slice(), &Interval(AWAIT), &MAX_SAME_CHALLENGE],
                    )
                    .await
                    .map_err(DbError::from)
            })
            .await?;
        all(&rows)
    }
}

/// A confirmed sign-in of the tool.
struct Confirmed {
    id: i64,
    digest: [u8; 32],
    with_port: bool,
    grant: Option<[u8; 32]>,
    user: UserId,
    person: crate::who::PersonShown,
    groups: Vec<String>,
    groups_read: GroupsRead,
    refresh_token: Option<Vec<u8>>,
}

/// The body of `POST /v1/tool-sign-ins`: a JSON object with a string
/// `verifier` and, if any, a string `grant`, and no other member.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TakeBody {
    verifier: crate::hidden::HiddenText,
    grant: Option<crate::hidden::HiddenText>,
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_record_is_written_as_the_by_name_code_wrote_it() {
        crate::log::pin(
            &super::ToolSignInEnded {
                reason: "wrong-check-codes",
            },
            crate::log::Severity::Info,
            r#"{"event":"tool-sign-in-ended","reason":"wrong-check-codes","time_ms":0}"#,
        );
    }

    use super::{check_code, crockford, shown_code};

    #[test]
    fn every_value_of_five_bits_has_its_symbol_of_crockfords_alphabet() {
        let symbols: Vec<u8> = (0..32).map(crockford).collect();
        assert_eq!(symbols, b"0123456789ABCDEFGHJKMNPQRSTVWXYZ");
    }

    #[test]
    fn the_check_code_is_eight_characters_of_crockfords_alphabet_and_is_what_it_was() {
        let challenges: [[u8; 32]; 4] = [
            [0; 32],
            [255; 32],
            [7; 32],
            core::array::from_fn(|i| u8::try_from(i * 8).unwrap()),
        ];
        let codes: Vec<String> = challenges
            .iter()
            .map(|c| String::from_utf8(check_code(c).to_vec()).unwrap())
            .collect();
        // What the hand-written encoder gave, before `data-encoding` wrote it.
        assert_eq!(codes, ["D7RA9917", "K27J146V", "1ZHAWPAR", "BQBDXY3P"]);
        for code in &codes {
            assert_eq!(code.len(), 8);
            assert!(
                code.bytes()
                    .all(|b| b"0123456789ABCDEFGHJKMNPQRSTVWXYZ".contains(&b))
            );
        }
        assert_eq!(shown_code(&check_code(&challenges[0])).len(), 9);
    }

    /// The evidence for keeping `crockford` by hand (rule 13): `data-encoding`
    /// writes the same eight symbols, but has no Crockford constant, and a
    /// `Specification` is built at run time and returns a `Result`, which the
    /// infallible `check_code` would have to turn into a refusal or a panic.
    /// The oracle here is `data-encoding`'s own encoder with Crockford's
    /// alphabet; there is nothing to decode (a typed code is only upper-cased
    /// and compared, so `I`, `L` and `O` are not read as `1`, `1` and `0`).
    #[test]
    fn data_encoding_with_crockfords_alphabet_writes_what_the_hand_code_writes() {
        let mut spec = data_encoding::Specification::new();
        spec.symbols.push_str("0123456789ABCDEFGHJKMNPQRSTVWXYZ");
        let oracle = spec.encoding().unwrap();
        let mut challenges: Vec<[u8; 32]> = vec![[0; 32], [255; 32], [7; 32]];
        for _ in 0..2_000 {
            challenges.push(crate::random::bytes::<32>().unwrap());
        }
        for challenge in &challenges {
            let hashed = {
                use sha2::{Digest, Sha256};
                let mut hash = Sha256::new();
                hash.update(super::CHECK_CODE_LABEL);
                hash.update(challenge);
                let hashed: [u8; 32] = hash.finalize().into();
                hashed
            };
            let want = oracle.encode(&hashed[..5]);
            assert_eq!(want.as_bytes(), check_code(challenge));
        }
        // Every five bytes with one byte at an edge, not only hashes.
        for edge in [0_u8, 1, 0x7f, 0x80, 0xff] {
            for at in 0..5 {
                let mut five = [0x55_u8; 5];
                five[at] = edge;
                let [a, b, c, d, e] = five;
                let bits = u64::from_be_bytes([0, 0, 0, a, b, c, d, e]);
                let by_hand: Vec<u8> = (0..8)
                    .map(|i| super::crockford(u8::try_from((bits >> (35 - 5 * i)) & 31).unwrap()))
                    .collect();
                assert_eq!(oracle.encode(&five).as_bytes(), by_hand.as_slice());
            }
        }
    }
}
