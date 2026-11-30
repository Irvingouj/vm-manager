//! The identity provider as the platform uses it (blackbox/CONTRACT.md,
//! "Sign-in and sessions: Starting with OIDC" and "The way through
//! sign-in"): its configuration and its keys, fetched when first needed,
//! and the token endpoint, for a code and for a refresh token.
//!
//! **Kept.** The configuration (`<issuer>/.well-known/openid-configuration`)
//! and the keys (its `jwks_uri`) are each kept for at most [`KEPT_FOR`],
//! then fetched again when next needed. A token that names a key not among
//! them has the keys fetched again, at most once every [`REFETCH_EVERY`].
//! What is kept is bounded: one configuration, at most
//! [`token::MAX_KEYS`] keys, each from an answer of at most
//! [`http::MAX_BODY_BYTES`]. The caches are behind `std` mutexes held only
//! to read or replace them, never across a call; two requests that both
//! find nothing kept may both fetch, which is harmless.
//!
//! Every call ends within [`http::CALL_TIMEOUT`]; a renewal's calls end
//! by its deadline too, all of them together ([`Provider::refresh`]).
//!
//! **What is no answer.** Not reached, late, larger than the bound, not
//! JSON; `408`, `429` and `5xx`; a configuration that names another issuer
//! or lacks an endpoint; keys that cannot be read. Each is logged as
//! `identity-provider-unanswered` with its `call` and `problem`. Every other
//! `4xx` of the token endpoint is a refusal, logged as
//! `identity-provider-refused` with its `error` code only.

use std::sync::Arc;

use parking_lot::Mutex;
use std::time::Duration;

use tokio::time::Instant;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use bytes::Bytes;
use hyper::header::HeaderValue;
use serde::Deserialize;
use url::Url;
use url::form_urlencoded::{Serializer, byte_serialize};

use super::http::{Client, Failure};
use super::settings::Settings;
use super::token::{self, Claims, Expected, Keys, Refused};
use crate::calendar::Timestamp;
use crate::clock::ClockError;
use crate::credentials::secret::Secret;
use crate::hidden::HiddenText;
use crate::log;
use crate::open::{Member, ObjectOnly, read, read_any};
use crate::origin::Scheme;
use crate::trust::{ConfigError, Refusal};

/// How long the configuration and the keys are kept.
pub const KEPT_FOR: Duration = Duration::from_secs(60 * 60);

/// The keys are fetched again for an unknown key at most this often.
pub const REFETCH_EVERY: Duration = Duration::from_secs(60);

/// The longest an endpoint's address may be.
const MAX_ADDRESS_BYTES: usize = 2048;

/// The longest refresh token kept; a longer one is as none.
const MAX_REFRESH_TOKEN_BYTES: usize = 16 * 1024;

/// What went wrong with the provider.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{}", self.reason())]
pub enum Problem {
    /// It could not be reached, did not answer in time, or answered what
    /// cannot be read (larger than the bound, not JSON, an error of its
    /// own, a configuration or keys without what is needed).
    Unanswered(&'static str),
    /// The token endpoint refused (`invalid_grant`, and every other
    /// refusal it gives with a `4xx`).
    Refused,
    /// Its answer has no ID token.
    NoIdToken,
    /// The ID token does not hold.
    Invalid(&'static str),
}

/// Whether the provider's keys are fetched whatever is kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fetch {
    /// Those kept are used while they are fresh.
    IfStale,
    /// Fetched again.
    Again,
}

impl Problem {
    /// What went wrong, as a page may say it: the platform's own words.
    pub fn reason(self) -> &'static str {
        match self {
            Self::Unanswered(why) | Self::Invalid(why) => why,
            Self::Refused => "it refused",
            Self::NoIdToken => "it answered without an ID token",
        }
    }
}

/// The provider's configuration, as far as the platform uses it.
pub struct Configuration {
    pub authorization_endpoint: Url,
    token_endpoint: Url,
    jwks_uri: Url,
    /// Whether the client authenticates with `client_secret_post`: when
    /// the configuration names only that.
    post_secret: bool,
}

/// The provider's discovery document (OpenID Connect Discovery 1.0, section
/// 3) as far as the platform reads it; every other member is ignored, and one
/// of the wrong type is as one that is missing.
#[derive(Deserialize)]
struct Discovery {
    #[serde(default)]
    issuer: Member<String>,
    #[serde(default)]
    authorization_endpoint: Member<String>,
    #[serde(default)]
    token_endpoint: Member<String>,
    #[serde(default)]
    jwks_uri: Member<String>,
    #[serde(default)]
    token_endpoint_auth_methods_supported: Member<Vec<Member<String>>>,
}

/// The token endpoint's answer to a call that went through (RFC 6749,
/// section 5.1, and OpenID Connect Core, section 3.1.3.3): the ID token and,
/// when it gives one, the refresh token. Both are secrets.
#[derive(Deserialize)]
struct TokenAnswer {
    #[serde(default)]
    id_token: Member<HiddenText>,
    #[serde(default)]
    refresh_token: Member<HiddenText>,
}

/// The token endpoint's refusal (RFC 6749, section 5.2): its `error` code.
/// The description and the rest are never read.
#[derive(Deserialize)]
struct TokenRefusal {
    #[serde(default)]
    error: Member<String>,
}

/// What a token endpoint answered that holds.
pub struct Tokens {
    pub claims: Claims,
    pub refresh_token: Option<Secret>,
}

/// One field of a call to the token endpoint's form: its name and value.
/// The value may be a secret (a code, a verifier, a refresh token), so the
/// type has no `Debug` and never prints.
struct FormField<'a> {
    name: &'a str,
    value: &'a str,
}

impl<'a> FormField<'a> {
    fn new(name: &'a str, value: &'a str) -> Self {
        Self { name, value }
    }
}

struct Kept<T> {
    value: Arc<T>,
    at: Instant,
}

#[derive(Default)]
struct KeyState {
    kept: Option<Kept<Keys>>,
    /// When the keys were last asked for, whatever came of it.
    asked: crate::throttle::Throttle,
}

/// The identity provider.
pub struct Provider {
    settings: Arc<Settings>,
    http: Client,
    configuration: Mutex<Option<Kept<Configuration>>>,
    keys: Mutex<KeyState>,
}

impl Provider {
    pub fn new(settings: Arc<Settings>) -> Result<Self, ConfigError> {
        Ok(Self {
            settings,
            http: Client::new()?,
            configuration: Mutex::new(None),
            keys: Mutex::new(KeyState::default()),
        })
    }

    /// The configuration, kept or fetched (by `deadline`, when given).
    pub async fn configuration(
        &self,
        deadline: Option<Instant>,
    ) -> Result<Arc<Configuration>, Problem> {
        {
            let kept = self.configuration.lock();
            if let Some(kept) = kept.as_ref().filter(|k| k.at.elapsed() < KEPT_FOR) {
                return Ok(Arc::clone(&kept.value));
            }
        }
        let address = self
            .settings
            .configuration_address()
            .ok_or(Problem::Unanswered(
                "the configuration's address cannot be made",
            ))?;
        let body = self.get_json(&address, "configuration", deadline).await?;
        let configuration = Arc::new(self.read_configuration(read(&body).ok().as_ref())?);
        *self.configuration.lock() = Some(Kept {
            value: Arc::clone(&configuration),
            at: Instant::now(),
        });
        Ok(configuration)
    }

    /// The configuration of a discovery document; `None` is an answer that is
    /// no object, which names no issuer.
    fn read_configuration(&self, document: Option<&Discovery>) -> Result<Configuration, Problem> {
        let Some(document) = document.filter(|document| {
            document.issuer.is().map(String::as_str) == Some(self.settings.issuer.as_str())
        }) else {
            log_problem("configuration", "another-issuer", None);
            return Err(Problem::Unanswered(
                "its configuration names another issuer than the connection's",
            ));
        };
        let plain = self.settings.plain_http_allowed();
        let endpoint = |member: &Member<String>| -> Option<Url> {
            let text = member.is()?;
            if text.len() > MAX_ADDRESS_BYTES {
                return None;
            }
            let url = Url::parse(text).ok()?;
            // An endpoint's scheme follows the issuer's: `http` only under
            // an `http` (loopback) issuer; under an `https` one every
            // endpoint is `https`, on a loopback host too.
            let scheme_ok = url.scheme() == Scheme::Https.word()
                || (plain && url.scheme() == Scheme::Http.word());
            (scheme_ok && url.host().is_some() && url.fragment().is_none()).then_some(url)
        };
        let methods: Vec<&str> = document
            .token_endpoint_auth_methods_supported
            .is()
            .map(|all| {
                all.iter()
                    .filter_map(|m| m.is().map(String::as_str))
                    .collect()
            })
            .unwrap_or_default();
        let post_secret =
            methods.contains(&"client_secret_post") && !methods.contains(&"client_secret_basic");
        let (Some(authorization_endpoint), Some(token_endpoint), Some(jwks_uri)) = (
            endpoint(&document.authorization_endpoint),
            endpoint(&document.token_endpoint),
            endpoint(&document.jwks_uri),
        ) else {
            log_problem("configuration", "lacks-endpoint", None);
            return Err(Problem::Unanswered(
                "its configuration lacks an endpoint the platform needs (authorization, token or keys), or names one that cannot be used",
            ));
        };
        Ok(Configuration {
            authorization_endpoint,
            token_endpoint,
            jwks_uri,
            post_secret,
        })
    }

    /// `GET` an address that answers JSON: the body, known to be JSON. What
    /// shape it has is the caller's to read.
    async fn get_json(
        &self,
        address: &Url,
        what: &'static str,
        deadline: Option<Instant>,
    ) -> Result<Bytes, Problem> {
        let answer = self
            .http
            .get(address, deadline)
            .await
            .map_err(|f| failed(what, f))?;
        if answer.status != 200 {
            log_problem(what, "status", Some(answer.status));
            return Err(Problem::Unanswered("it answered with an error status"));
        }
        ensure_json(&answer.body, what)?;
        Ok(answer.body)
    }

    /// The keys: those kept, unless [`Fetch::Again`], else fetched.
    async fn keys(
        &self,
        configuration: &Configuration,
        fetch: Fetch,
        deadline: Option<Instant>,
    ) -> Result<Arc<Keys>, Problem> {
        {
            let state = self.keys.lock();
            if fetch == Fetch::IfStale
                && let Some(kept) = state.kept.as_ref().filter(|k| k.at.elapsed() < KEPT_FOR)
            {
                return Ok(Arc::clone(&kept.value));
            }
            state.asked.mark();
        }
        let body = self
            .get_json(&configuration.jwks_uri, "keys", deadline)
            .await?;
        let Some(keys) = Keys::read(&body) else {
            log_problem("keys", "unreadable-keys", None);
            return Err(Problem::Unanswered("its keys cannot be read"));
        };
        let keys = Arc::new(keys);
        self.keys.lock().kept = Some(Kept {
            value: Arc::clone(&keys),
            at: Instant::now(),
        });
        Ok(keys)
    }

    /// Whether the keys may be fetched again for an unknown key now; if so,
    /// the time is taken, so that others wait their minute.
    fn may_ask_again(&self) -> bool {
        self.keys.lock().asked.claim(REFETCH_EVERY)
    }

    /// An ID token checked with the provider's keys, fetched again once
    /// when it names one not among them and a minute has passed.
    async fn verified(
        &self,
        configuration: &Configuration,
        id_token: &Secret,
        nonce: Option<&Secret>,
        deadline: Option<Instant>,
    ) -> Result<Claims, Problem> {
        let expected = Expected {
            issuer: &self.settings.issuer,
            client_id: &self.settings.client_id,
            groups_claim: &self.settings.groups_claim,
            nonce,
        };
        let keys = self.keys(configuration, Fetch::IfStale, deadline).await?;
        match judged(id_token, &keys, &expected, now_seconds()) {
            Err(Refused::UnknownKey) if self.may_ask_again() => {
                let keys = self.keys(configuration, Fetch::Again, deadline).await?;
                // The clock is read again, after the wait for the keys.
                judged(id_token, &keys, &expected, now_seconds()).map_err(refused)
            }
            other => other.map_err(refused),
        }
    }

    /// The code of step 3 exchanged, and the ID token checked with `nonce`.
    pub async fn exchange(
        &self,
        code: &Secret,
        verifier: &Secret,
        redirect_uri: &str,
        nonce: &Secret,
    ) -> Result<Tokens, Problem> {
        let configuration = self.configuration(None).await?;
        let form = [
            FormField::new("grant_type", "authorization_code"),
            FormField::new("code", code.expose()),
            FormField::new("redirect_uri", redirect_uri),
            FormField::new("code_verifier", verifier.expose()),
        ];
        self.token_call(&configuration, &form, Some(nonce), None)
            .await
    }

    /// A renewal with the session's refresh token; the ID token checked
    /// without a `nonce`. Every call it makes (the configuration, the token
    /// endpoint, the keys) ends by `deadline`.
    pub async fn refresh(
        &self,
        refresh_token: &Secret,
        deadline: Instant,
    ) -> Result<Tokens, Problem> {
        let configuration = self.configuration(Some(deadline)).await?;
        let form = [
            FormField::new("grant_type", "refresh_token"),
            FormField::new("refresh_token", refresh_token.expose()),
        ];
        self.token_call(&configuration, &form, None, Some(deadline))
            .await
    }

    /// The body of a call to the token endpoint, and its `Authorization`:
    /// the client authenticated with `client_secret_basic`, or
    /// `client_secret_post` when the configuration names only that.
    fn token_request(
        &self,
        configuration: &Configuration,
        fields: &[FormField<'_>],
    ) -> Result<(String, Option<HeaderValue>), Problem> {
        let settings = &self.settings;
        let mut form = Serializer::new(String::new());
        form.extend_pairs(fields.iter().map(|field| (field.name, field.value)));
        if configuration.post_secret {
            form.append_pair("client_id", &settings.client_id)
                .append_pair("client_secret", settings.client_secret.expose());
            return Ok((form.finish(), None));
        }
        // RFC 6749, 2.3.1: each form-encoded, then joined and base64.
        let id: String = byte_serialize(settings.client_id.as_bytes()).collect();
        let secret: String = byte_serialize(settings.client_secret.expose().as_bytes()).collect();
        let pair = Secret::from_text(format!("{id}:{secret}"));
        let value = format!("Basic {}", STANDARD.encode(pair.expose()));
        let mut header = HeaderValue::from_str(&value)
            .map_err(|_| Problem::Unanswered("the client cannot authenticate"))?;
        header.set_sensitive(true);
        Ok((form.finish(), Some(header)))
    }

    async fn token_call(
        &self,
        configuration: &Configuration,
        fields: &[FormField<'_>],
        nonce: Option<&Secret>,
        deadline: Option<Instant>,
    ) -> Result<Tokens, Problem> {
        let (form, authorization) = self.token_request(configuration, fields)?;
        let answer = self
            .http
            .post_form(&configuration.token_endpoint, form, authorization, deadline)
            .await
            .map_err(|f| failed("token", f))?;
        // 408 and 429 are a provider that cannot answer now, as 5xx are;
        // every other 4xx is a refusal.
        if (400..500).contains(&answer.status) && answer.status != 408 && answer.status != 429 {
            // The provider's `error` code only, never its description.
            let error = read::<TokenRefusal>(&answer.body)
                .ok()
                .and_then(|refusal| refusal.error.is().map(|code| error_code(code)));
            log::report(&IdentityProviderRefused {
                status: answer.status,
                error,
            });
            return Err(Problem::Refused);
        }
        if answer.status != 200 {
            log_problem("token", "status", Some(answer.status));
            return Err(Problem::Unanswered(
                "it answered that it cannot answer now (408, 429 or 5xx), or with another status that is no answer",
            ));
        }
        // Any JSON is an answer; one that is no object, or has no ID token
        // (or one that is no text), has no ID token.
        let json: Member<ObjectOnly<TokenAnswer>> = read_any(&answer.body).map_err(|_| {
            log_problem("token", "not-json", None);
            Problem::Unanswered("it answered what is not JSON")
        })?;
        let Member::Is(ObjectOnly(json)) = json else {
            log_problem("token", "no-id-token", None);
            return Err(Problem::NoIdToken);
        };
        let Some(id_token) = json.id_token.is() else {
            log_problem("token", "no-id-token", None);
            return Err(Problem::NoIdToken);
        };
        // Held as secrets from here on; once a sign-in or renewal.
        let id_token = Secret::from_text(id_token.as_str().to_owned());
        let refresh_token = json
            .refresh_token
            .is()
            .map(HiddenText::as_str)
            .filter(|t| !t.is_empty() && t.len() <= MAX_REFRESH_TOKEN_BYTES)
            .map(|t| Secret::from_text(t.to_owned()));
        let claims = self
            .verified(configuration, &id_token, nonce, deadline)
            .await?;
        Ok(Tokens {
            claims,
            refresh_token,
        })
    }
}

/// Whether `body` is JSON at all; what it holds is for the caller to read.
fn ensure_json(body: &[u8], what: &'static str) -> Result<(), Problem> {
    read_any::<serde::de::IgnoredAny>(body)
        .map(|_| ())
        .map_err(|_| {
            log_problem(what, "not-json", None);
            Problem::Unanswered("it answered what is not JSON")
        })
}

/// An `error` code of the provider's as the log may show it: a short
/// token of letters, digits and `_.-`, else nothing of it.
fn error_code(text: &str) -> String {
    let fine = !text.is_empty()
        && text.len() <= 64
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b));
    if fine {
        text.to_owned()
    } else {
        "(other)".to_owned()
    }
}

/// `token` checked at the time `clock` read. An expiry cannot be judged
/// without the time: a clock that could not be read refuses the token.
fn judged(
    token: &Secret,
    keys: &Keys,
    expected: &Expected<'_>,
    clock: Result<i64, ClockError>,
) -> Result<Claims, Refused> {
    let now = clock.map_err(|_| Refused::Invalid("the system clock cannot be read"))?;
    token::verify(token.expose(), keys, expected, now)
}

/// The time as the seconds a token's `exp` and `iat` are in.
fn now_seconds() -> Result<i64, ClockError> {
    Timestamp::now().map(Timestamp::unix_seconds)
}

fn refused(refused: Refused) -> Problem {
    match refused {
        Refused::UnknownKey => {
            Problem::Invalid("it is signed with a key the provider does not publish")
        }
        Refused::Invalid(why) => Problem::Invalid(why),
    }
}

fn failed(what: &'static str, failure: Failure) -> Problem {
    log_problem(what, failure.as_str(), None);
    Problem::Unanswered(match failure {
        Failure::Unreachable => "it could not be reached",
        Failure::TimedOut => "it did not answer within 10 seconds",
        Failure::TooLarge => "it answered more than 1 MiB",
        Failure::Certificate(refusal) => untrusted(refusal),
    })
}

/// Why the provider's certificate was not trusted, in words that say what
/// to do.
fn untrusted(refusal: Refusal) -> &'static str {
    match refusal {
        Refusal::UnknownAuthority => {
            "its certificate was not trusted: it is issued by a certificate authority the program does not know. If that is your company's own authority, start vibe serve with VIBE_CA_FILE naming a file with its certificate (PEM)"
        }
        Refusal::OtherName => {
            "its certificate was not trusted: it is for another name, not for the issuer's (VIBE_CA_FILE adds authorities, it does not change this)"
        }
        Refusal::Expired => {
            "its certificate was not trusted: it is expired (VIBE_CA_FILE adds authorities, it does not change this)"
        }
        Refusal::NotValidYet => {
            "its certificate was not trusted: it is not valid yet (VIBE_CA_FILE adds authorities, it does not change this)"
        }
        Refusal::Other => {
            "its certificate was not trusted (the authorities trusted are the built-in public ones and those of VIBE_CA_FILE)"
        }
    }
}

/// A record of what went wrong with a call: which, and what kind; nothing
/// that was sent or received.
fn log_problem(call: &str, problem: &str, status: Option<u16>) {
    log::report(&IdentityProviderUnanswered {
        call,
        problem,
        status,
    });
}

log::record_type! {
    /// The identity provider refused with a 4xx: its `error` code only.
    IdentityProviderRefused = "identity-provider-refused", Warn {
        status: u16,
        error: Option<String>,
    }
}

log::record_type! {
    /// What went wrong with a call to the identity provider: which, and what
    /// kind; nothing that was sent or received.
    IdentityProviderUnanswered<'a> = "identity-provider-unanswered", Warn {
        call: &'a str,
        problem: &'a str,
        status: Option<u16>,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_records_are_written_as_the_by_name_code_wrote_them() {
        use crate::log::{Severity, pin};
        pin(
            &super::IdentityProviderRefused {
                status: 400,
                error: Some("invalid_grant".into()),
            },
            Severity::Warn,
            r#"{"error":"invalid_grant","event":"identity-provider-refused","status":400,"time_ms":0}"#,
        );
        pin(
            &super::IdentityProviderRefused {
                status: 401,
                error: None,
            },
            Severity::Warn,
            r#"{"error":null,"event":"identity-provider-refused","status":401,"time_ms":0}"#,
        );
        pin(
            &super::IdentityProviderUnanswered {
                call: "token",
                problem: "status",
                status: Some(503),
            },
            Severity::Warn,
            r#"{"call":"token","event":"identity-provider-unanswered","problem":"status","status":503,"time_ms":0}"#,
        );
        pin(
            &super::IdentityProviderUnanswered {
                call: "token",
                problem: "not-json",
                status: None,
            },
            Severity::Warn,
            r#"{"call":"token","event":"identity-provider-unanswered","problem":"not-json","status":null,"time_ms":0}"#,
        );
    }

    use super::{ClockError, Expected, Keys, Refused, Secret, judged};
    use serde_json::json;

    fn expected() -> Expected<'static> {
        Expected {
            issuer: "https://issuer",
            client_id: "client",
            groups_claim: "groups",
            nonce: None,
        }
    }

    #[test]
    fn an_unreadable_clock_refuses_the_token_and_a_read_one_goes_on_to_the_token() {
        let keys = Keys::read(json!({ "keys": [] }).to_string().as_bytes()).expect("a JWKS");
        let token = Secret::from_text("not.a.token".to_owned());
        assert_eq!(
            judged(&token, &keys, &expected(), Err(ClockError)).err(),
            Some(Refused::Invalid("the system clock cannot be read"))
        );
        assert_ne!(
            judged(&token, &keys, &expected(), Ok(1_800_000_000)).err(),
            Some(Refused::Invalid("the system clock cannot be read"))
        );
    }
}
