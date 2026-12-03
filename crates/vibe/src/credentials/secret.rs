//! Values that must never be shown: the client secret, cookie values,
//! one-time codes, `state`, `nonce`, PKCE verifiers, refresh tokens, ID
//! tokens. Each is a [`Secret`] or a [`ClientSecret`], types over
//! [`crate::hidden::Hidden`], with no `Display` and a (derived) `Debug`
//! that shows `<hidden>` and nothing of the value: the only way to the text is `expose`, called
//! where the value is sent or hashed. The platform database holds only the
//! SHA-256 of a cookie value or a code ([`digest`]).

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sha2::{Digest, Sha256};

use crate::hidden::HiddenText;
use crate::random;

/// How many random bytes a value the platform makes holds: 256 bits.
const RANDOM_BYTES: usize = 32;

/// The length of such a value as base64url text.
pub const RANDOM_TEXT_LENGTH: usize = 43;

/// A value never to be shown.
#[derive(Debug)]
pub struct Secret(HiddenText);

impl Secret {
    /// 256 random bits from the operating system, as base64url text;
    /// `None` when the operating system gives no randomness.
    pub fn random() -> Option<Self> {
        let bytes = random::bytes::<RANDOM_BYTES>().ok()?;
        Some(Self(HiddenText::new(URL_SAFE_NO_PAD.encode(bytes))))
    }

    /// A value received (a token, a code), kept as a secret from now on.
    pub fn from_text(text: String) -> Self {
        Self(HiddenText::new(text))
    }

    /// A value received already hidden (a token read from an answer).
    pub fn from_hidden(text: HiddenText) -> Self {
        Self(text)
    }

    /// The text, where it is sent or hashed.
    pub fn expose(&self) -> &str {
        self.0.as_str()
    }

    /// Its SHA-256.
    pub fn digest(&self) -> [u8; 32] {
        digest(self.0.as_str())
    }

    /// A bearer token as the `Authorization` header that carries it,
    /// marked sensitive (a directory asked for a person's Groups); none
    /// when the token is no header's text.
    pub fn bearer(&self) -> Option<hyper::header::HeaderValue> {
        let text = zeroize::Zeroizing::new(format!("Bearer {}", self.0.as_str()));
        let mut value = hyper::header::HeaderValue::from_str(&text).ok()?;
        value.set_sensitive(true);
        Some(value)
    }

    /// The secret itself, for a body that sends it (written through
    /// `hidden::store`).
    pub fn hidden(&self) -> &HiddenText {
        &self.0
    }
}

/// The client secret (`VIBE_OIDC_CLIENT_SECRET`): in no log, no message, no
/// page.
#[derive(Debug)]
pub struct ClientSecret(HiddenText);

impl ClientSecret {
    pub fn new(text: String) -> Self {
        Self(HiddenText::new(text))
    }

    /// The text, where the client authenticates, where it is sealed into
    /// the platform database, and where the tool sends it once.
    pub fn expose(&self) -> &str {
        self.0.as_str()
    }
}

/// The SHA-256 of `text`.
pub fn digest(text: &str) -> [u8; 32] {
    Sha256::digest(text.as_bytes()).into()
}

pub use crate::hidden::same;

/// Whether `text` is a value the platform could have made: 43 characters of
/// base64url.
pub fn looks_random(text: &str) -> bool {
    text.len() == RANDOM_TEXT_LENGTH
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// `BASE64URL(SHA-256(verifier))`: the PKCE `S256` challenge.
pub fn s256(verifier: &Secret) -> String {
    URL_SAFE_NO_PAD.encode(verifier.digest())
}
