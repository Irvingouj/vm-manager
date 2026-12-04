//! Google Workspace, asked with the company's key (blackbox/CONTRACT.md,
//! "Asking the directory for a person's Groups: How each directory is
//! asked"): a JWT signed with the service account's key (`RS256`, by
//! `ring`, which the program has for the provider's keys) is exchanged at
//! the key's `token_uri` for a token of the scope
//! [`SCOPE`]; then `GET <Directory API>/admin/directory/v1/groups?userKey=
//! <address>&maxResults=200`, page after page. Nothing here was run against
//! a real tenant.
//!
//! **The token** is held here, in memory only, with its end: one
//! [`Google`] a connection, its token asked again a minute before it ends.
//! Two questions at once ask for one token, not two: the first to find
//! none starts the asking and puts a `watch` of its outcome in its place;
//! the others wait on that `watch` (by their own deadline). The lock is
//! `parking_lot`'s, held only to look and to replace, never across an
//! await. An asking that is dropped before it ends closes its `watch`; the
//! next to find it closed asks again.

use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use parking_lot::Mutex;
use ring::signature::{RSA_PKCS1_SHA256, RsaKeyPair};
use rustls::pki_types::PrivatePkcs8KeyDer;
use rustls::pki_types::pem::PemObject;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tokio::time::Instant;
use url::Url;
use url::form_urlencoded::Serializer;

use super::{
    Asked, Gathered, Kind, MAX_PAGES, NotAnswered, Reason, Refusal, Status, code_of, endpoint,
    failed, status_of,
};
use crate::calendar::Timestamp;
use crate::credentials::secret::Secret;
use crate::hidden::HiddenText;
use crate::oidc::http::Client;
use crate::open::{Member, read, read_str};

/// The one scope the key is used for.
pub const SCOPE: &str = "https://www.googleapis.com/auth/admin.directory.group.readonly";

/// The grant of the token's call (RFC 7523).
const JWT_BEARER: &str = "urn:ietf:params:oauth:grant-type:jwt-bearer";

/// How long a JWT is good for.
const JWT_LIFETIME: Duration = Duration::from_secs(60);

/// How long before its end a token is asked again.
const ASKED_AGAIN_BEFORE: Duration = Duration::from_secs(60);

/// The largest key file taken, in bytes.
pub const MAX_KEY_BYTES: usize = 16 * 1024;

/// The longest member of a key taken (but the private key), in bytes.
const MAX_MEMBER_BYTES: usize = 1024;

/// How many times a question finds the token's asking ended without an
/// outcome before it gives up (each time it asks itself).
const TOKEN_TRIES: usize = 3;

/// Why a key is not one the connection takes: the words that complete
/// "the key is not a service account's key (...)".
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum KeyProblem {
    #[error("it is larger than 16 KiB")]
    TooLarge,
    #[error("it is not the JSON of a key file")]
    NotJson,
    #[error("its type is not service_account")]
    NotServiceAccount,
    #[error("it has no {0}")]
    Missing(&'static str),
    #[error("its private_key is not the PEM of an RSA private key")]
    NotRsa,
    /// Its `token_uri` is not `https`, nor `http` on a loopback address:
    /// `invalid-endpoint`.
    #[error("its token_uri is not https, nor http on a loopback address")]
    TokenUri,
}

/// The key file as Google gives it: the members read; the others are
/// passed over.
#[derive(Deserialize)]
struct KeyFile {
    #[serde(default, rename = "type")]
    kind: Member<String>,
    #[serde(default)]
    client_email: Member<String>,
    #[serde(default)]
    private_key_id: Member<String>,
    #[serde(default)]
    private_key: Member<HiddenText>,
    #[serde(default)]
    token_uri: Member<String>,
}

/// A key's id (the key file's `private_key_id`, a JWT's `kid`): what
/// names the key, never what signs, so it is shown.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, Deserialize)]
#[serde(transparent)]
pub struct Kid(String);

impl Kid {
    /// The id as the key file gave it.
    pub fn new(id: String) -> Self {
        Self(id)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A service account's key, checked: what signs and what names it. It
/// holds the private key, so it has no `Debug`, `Clone` or `Serialize`.
pub struct StoredKey {
    client_email: String,
    key_id: Kid,
    token_uri: Url,
    /// The PEM, as it is sealed.
    private_key: HiddenText,
    pair: RsaKeyPair,
}

fn short(member: Member<String>, name: &'static str) -> Result<String, KeyProblem> {
    member
        .into_is()
        .filter(|text| !text.is_empty() && text.len() <= MAX_MEMBER_BYTES)
        .ok_or(KeyProblem::Missing(name))
}

impl StoredKey {
    /// The key file of `PUT /v1/oidc`'s `directory.key`, as its JSON text.
    pub fn from_file(text: &HiddenText) -> Result<Self, KeyProblem> {
        if text.as_str().len() > MAX_KEY_BYTES {
            return Err(KeyProblem::TooLarge);
        }
        let file: KeyFile = read_str(text.as_str()).map_err(|_| KeyProblem::NotJson)?;
        if file.kind.is().map(String::as_str) != Some("service_account") {
            return Err(KeyProblem::NotServiceAccount);
        }
        let client_email = short(file.client_email, "client_email")?;
        let key_id = short(file.private_key_id, "private_key_id")?;
        let token_uri = short(file.token_uri, "token_uri")?;
        let private_key = file
            .private_key
            .into_is()
            .ok_or(KeyProblem::Missing("private_key"))?;
        Self::from_parts(client_email, Kid(key_id), &token_uri, private_key)
    }

    /// A key from what is stored of it.
    pub fn from_parts(
        client_email: String,
        key_id: Kid,
        token_uri: &str,
        private_key: HiddenText,
    ) -> Result<Self, KeyProblem> {
        let der = PrivatePkcs8KeyDer::from_pem_slice(private_key.as_str().as_bytes())
            .map_err(|_| KeyProblem::NotRsa)?;
        let pair =
            RsaKeyPair::from_pkcs8(der.secret_pkcs8_der()).map_err(|_| KeyProblem::NotRsa)?;
        let token_uri = endpoint(token_uri).ok_or(KeyProblem::TokenUri)?;
        Ok(Self {
            client_email,
            key_id,
            token_uri,
            private_key,
            pair,
        })
    }

    pub fn client_email(&self) -> &str {
        &self.client_email
    }

    pub fn key_id(&self) -> &Kid {
        &self.key_id
    }

    pub fn token_uri(&self) -> &Url {
        &self.token_uri
    }

    pub fn private_key(&self) -> &HiddenText {
        &self.private_key
    }
}

/// The JWT's header.
#[derive(Serialize)]
struct Header<'a> {
    alg: &'static str,
    typ: &'static str,
    kid: &'a str,
}

/// The JWT's claims.
#[derive(Serialize)]
struct Grant<'a> {
    iss: &'a str,
    scope: &'static str,
    aud: &'a str,
    iat: NumericDate,
    exp: NumericDate,
    #[serde(skip_serializing_if = "Option::is_none")]
    sub: Option<&'a str>,
}

/// A point in time as a JWT writes it (RFC 7519's `NumericDate`): whole
/// seconds since the epoch.
#[derive(Serialize)]
#[serde(transparent)]
struct NumericDate(i64);

impl From<Timestamp> for NumericDate {
    fn from(time: Timestamp) -> Self {
        Self(time.unix_seconds())
    }
}

/// The token endpoint's answer.
#[derive(Deserialize)]
struct TokenAnswer {
    #[serde(default)]
    access_token: Member<HiddenText>,
    #[serde(default)]
    expires_in: Member<i64>,
}

/// The token endpoint's refusal: its `error`.
#[derive(Deserialize)]
struct TokenRefusal {
    #[serde(default)]
    error: Member<String>,
}

/// One page of the Directory API's `groups`.
#[derive(Deserialize)]
struct Page {
    #[serde(default)]
    groups: Member<Vec<Member<GroupObject>>>,
    #[serde(default, rename = "nextPageToken")]
    next: Member<String>,
}

#[derive(Deserialize)]
struct GroupObject {
    #[serde(default)]
    id: Member<String>,
    #[serde(default)]
    name: Member<String>,
    #[serde(default)]
    email: Member<String>,
}

/// Google's error body: `error.errors[0].reason`, else `error.status`.
#[derive(Deserialize)]
struct ErrorBody {
    #[serde(default)]
    error: Member<ErrorMember>,
}

#[derive(Deserialize)]
struct ErrorMember {
    #[serde(default)]
    errors: Member<Vec<Member<ErrorItem>>>,
    #[serde(default)]
    status: Member<String>,
}

#[derive(Deserialize)]
struct ErrorItem {
    #[serde(default)]
    reason: Member<String>,
}

fn error_code(body: &[u8]) -> String {
    let error = read::<ErrorBody>(body).ok().and_then(|b| b.error.into_is());
    let code = error.and_then(|error| {
        let reason = error
            .errors
            .into_is()
            .and_then(|items| items.into_iter().next())
            .and_then(Member::into_is)
            .and_then(|item| item.reason.into_is());
        reason.or_else(|| error.status.into_is())
    });
    code_of(code)
}

/// A token for the key, with when it is to be asked again.
struct Kept {
    token: Secret,
    /// A minute before it ends.
    until: Timestamp,
}

/// What asking for a token came to, for every question that waited for it.
#[derive(Clone)]
enum TokenOutcome {
    Token(Arc<Kept>),
    Refused(Refusal),
    NotAnswered(NotAnswered),
}

/// The token's state.
enum TokenState {
    None,
    Kept(Arc<Kept>),
    /// Being asked; its outcome comes on this.
    Asking(watch::Receiver<Option<TokenOutcome>>),
}

/// What a question does about the token.
enum Turn {
    Use(Arc<Kept>),
    Ask(watch::Sender<Option<TokenOutcome>>),
    Wait(watch::Receiver<Option<TokenOutcome>>),
}

/// The Google directory of a connection.
pub(super) struct Google {
    key: StoredKey,
    subject: Option<String>,
    root: Url,
    token: Mutex<TokenState>,
}

impl Google {
    pub(super) fn new(key: StoredKey, subject: Option<String>, root: Url) -> Self {
        Self {
            key,
            subject,
            root,
            token: Mutex::new(TokenState::None),
        }
    }

    /// The person known to Google as `user_key` asked, by `deadline`.
    pub(super) async fn ask(&self, http: &Client, user_key: &str, deadline: Instant) -> Asked {
        let kept = match self.token(http, deadline).await {
            TokenOutcome::Token(kept) => kept,
            TokenOutcome::Refused(refusal) => return Asked::Refused(refusal),
            TokenOutcome::NotAnswered(why) => return Asked::NotAnswered(why),
        };
        let Some(authorization) = kept.token.bearer() else {
            return Asked::NotAnswered(NotAnswered::because(Reason::Unreadable));
        };
        let mut gathered = Gathered::default();
        let mut page_token: Option<String> = None;
        for _ in 0..MAX_PAGES {
            let Some(url) = self.page(user_key, page_token.as_deref()) else {
                return Asked::NotAnswered(NotAnswered::because(Reason::Unreadable));
            };
            // A header of a few bytes, shared by its pages.
            let answer = match http
                .get_authorized(&url, authorization.clone(), deadline)
                .await
            {
                Ok(answer) => answer,
                Err(failure) => return Asked::NotAnswered(failed(failure)),
            };
            match status_of(&answer) {
                Status::Ok => {}
                Status::Refused => {
                    if answer.status == 401 {
                        // The token is not taken any more: the next
                        // question asks for another.
                        self.forget(&kept);
                    }
                    return Asked::Refused(Refusal {
                        kind: Kind::Google,
                        status: answer.status,
                        code: error_code(&answer.body),
                    });
                }
                Status::NotAnswered(why) => return Asked::NotAnswered(why),
            }
            let Ok(page) = read::<Page>(&answer.body) else {
                return Asked::NotAnswered(NotAnswered::because(Reason::Unreadable));
            };
            // An answer of no Groups has no `groups`.
            let groups = match page.groups {
                Member::Is(groups) => groups,
                Member::Absent => Vec::new(),
                Member::Other(_) => {
                    return Asked::NotAnswered(NotAnswered::because(Reason::Unreadable));
                }
            };
            for group in groups.into_iter().filter_map(Member::into_is) {
                let Some(id) = group.id.into_is() else {
                    continue;
                };
                if let Err(why) = gathered.add(id, group.name.into_is(), group.email.into_is()) {
                    return Asked::Invalid(why);
                }
            }
            match page.next {
                Member::Is(next) if !next.is_empty() => page_token = Some(next),
                Member::Is(_) | Member::Absent => return Asked::Answered(gathered.groups),
                Member::Other(_) => {
                    return Asked::NotAnswered(NotAnswered::because(Reason::Unreadable));
                }
            }
        }
        Asked::NotAnswered(NotAnswered::because(Reason::TooLarge))
    }

    /// The address of one page of `user_key`'s Groups.
    fn page(&self, user_key: &str, page_token: Option<&str>) -> Option<Url> {
        let mut url = self.root.clone();
        url.path_segments_mut()
            .ok()?
            .pop_if_empty()
            .extend(["admin", "directory", "v1", "groups"]);
        {
            let mut query = url.query_pairs_mut();
            query
                .append_pair("userKey", user_key)
                .append_pair("maxResults", "200");
            if let Some(token) = page_token {
                query.append_pair("pageToken", token);
            }
        }
        Some(url)
    }

    /// The token kept, or one asked for now (once for every question that
    /// finds none at the same time).
    async fn token(&self, http: &Client, deadline: Instant) -> TokenOutcome {
        for _ in 0..TOKEN_TRIES {
            let turn = {
                let mut state = self.token.lock();
                match &*state {
                    TokenState::Kept(kept) if still_good(kept) => Turn::Use(Arc::clone(kept)),
                    TokenState::Asking(asking) if asking.has_changed().is_ok() => {
                        Turn::Wait(asking.clone())
                    }
                    TokenState::None | TokenState::Kept(_) | TokenState::Asking(_) => {
                        let (sender, receiver) = watch::channel(None);
                        *state = TokenState::Asking(receiver);
                        Turn::Ask(sender)
                    }
                }
            };
            match turn {
                Turn::Use(kept) => return TokenOutcome::Token(kept),
                Turn::Ask(sender) => {
                    let outcome = self.ask_token(http, deadline).await;
                    *self.token.lock() = match &outcome {
                        TokenOutcome::Token(kept) if still_good(kept) => {
                            TokenState::Kept(Arc::clone(kept))
                        }
                        TokenOutcome::Token(_)
                        | TokenOutcome::Refused(_)
                        | TokenOutcome::NotAnswered(_) => TokenState::None,
                    };
                    // Kept whether or not anybody waits.
                    sender.send_replace(Some(outcome.clone()));
                    return outcome;
                }
                Turn::Wait(mut asking) => {
                    match tokio::time::timeout_at(deadline, asking.wait_for(Option::is_some)).await
                    {
                        Ok(Ok(outcome)) => {
                            if let Some(outcome) = outcome.as_ref() {
                                return outcome.clone();
                            }
                        }
                        // The asking ended without an outcome: ask again.
                        Ok(Err(_)) => {}
                        Err(_) => {
                            return TokenOutcome::NotAnswered(NotAnswered::because(
                                Reason::Timeout,
                            ));
                        }
                    }
                }
            }
        }
        TokenOutcome::NotAnswered(NotAnswered::because(Reason::Timeout))
    }

    /// Forgets `kept`, if it is still the token kept.
    fn forget(&self, kept: &Arc<Kept>) {
        let mut state = self.token.lock();
        if matches!(&*state, TokenState::Kept(now) if Arc::ptr_eq(now, kept)) {
            *state = TokenState::None;
        }
    }

    /// The JWT for the key, signed now.
    fn assertion(&self) -> Option<String> {
        let now = Timestamp::now().ok()?;
        let header = serde_json::to_vec(&Header {
            alg: "RS256",
            typ: "JWT",
            kid: self.key.key_id.as_str(),
        })
        .ok()?;
        let claims = serde_json::to_vec(&Grant {
            iss: &self.key.client_email,
            scope: SCOPE,
            aud: self.key.token_uri.as_str(),
            iat: NumericDate::from(now),
            exp: NumericDate::from(now.plus(JWT_LIFETIME)?),
            sub: self.subject.as_deref(),
        })
        .ok()?;
        let mut signed = URL_SAFE_NO_PAD.encode(header);
        signed.push('.');
        signed.push_str(&URL_SAFE_NO_PAD.encode(claims));
        let mut signature = vec![0_u8; self.key.pair.public().modulus_len()];
        self.key
            .pair
            .sign(
                &RSA_PKCS1_SHA256,
                &crate::random::for_ring(),
                signed.as_bytes(),
                &mut signature,
            )
            .ok()?;
        signed.push('.');
        signed.push_str(&URL_SAFE_NO_PAD.encode(signature));
        Some(signed)
    }

    /// A token asked for at the key's `token_uri`.
    async fn ask_token(&self, http: &Client, deadline: Instant) -> TokenOutcome {
        // The signed assertion is a credential for a minute: hidden, and
        // read out once, into the form sent.
        let Some(assertion) = self.assertion().map(HiddenText::new) else {
            return TokenOutcome::NotAnswered(NotAnswered::because(Reason::Unreadable));
        };
        let form = Serializer::new(String::new())
            .append_pair("grant_type", JWT_BEARER)
            .append_pair("assertion", assertion.as_str())
            .finish();
        let answer = match http
            .post_form(&self.key.token_uri, form, None, Some(deadline))
            .await
        {
            Ok(answer) => answer,
            Err(failure) => return TokenOutcome::NotAnswered(failed(failure)),
        };
        match status_of(&answer) {
            Status::Ok => {}
            Status::Refused => {
                let code = read::<TokenRefusal>(&answer.body)
                    .ok()
                    .and_then(|refusal| refusal.error.into_is());
                return TokenOutcome::Refused(Refusal {
                    kind: Kind::Google,
                    status: answer.status,
                    code: code_of(code),
                });
            }
            Status::NotAnswered(why) => return TokenOutcome::NotAnswered(why),
        }
        let Ok(TokenAnswer {
            access_token: Member::Is(token),
            expires_in,
        }) = read::<TokenAnswer>(&answer.body)
        else {
            return TokenOutcome::NotAnswered(NotAnswered::because(Reason::Unreadable));
        };
        if token.as_str().is_empty() {
            return TokenOutcome::NotAnswered(NotAnswered::because(Reason::Unreadable));
        }
        // Google's tokens last an hour; one that says nothing is used for
        // this question alone.
        let seconds = expires_in.into_is().unwrap_or(0);
        let Ok(now) = Timestamp::now() else {
            return TokenOutcome::NotAnswered(NotAnswered::because(Reason::Unreadable));
        };
        let lasts = Duration::from_secs(u64::try_from(seconds).unwrap_or(0));
        let until = now
            .plus(lasts.saturating_sub(ASKED_AGAIN_BEFORE))
            .unwrap_or(now);
        TokenOutcome::Token(Arc::new(Kept {
            token: Secret::from_hidden(token),
            until,
        }))
    }
}

/// Whether a token kept is still to be used: until a minute before it
/// ends.
fn still_good(kept: &Kept) -> bool {
    Timestamp::now().is_ok_and(|now| now < kept.until)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_that_is_no_service_account_s_says_why() {
        let file = |text: &str| StoredKey::from_file(&HiddenText::new(text.to_owned())).err();
        assert_eq!(file("[]"), Some(KeyProblem::NotJson));
        assert_eq!(
            file(r#"{"type":"authorized_user"}"#),
            Some(KeyProblem::NotServiceAccount)
        );
        assert_eq!(
            file(r#"{"type":"service_account"}"#),
            Some(KeyProblem::Missing("client_email"))
        );
        assert_eq!(
            file(
                r#"{"type":"service_account","client_email":"a@b","private_key_id":"k","token_uri":"https://oauth2.googleapis.com/token","private_key":"no"}"#
            ),
            Some(KeyProblem::NotRsa)
        );
        assert_eq!(
            file(&format!(r#"{{"padding":"{}"}}"#, "x".repeat(MAX_KEY_BYTES))),
            Some(KeyProblem::TooLarge)
        );
    }
}
