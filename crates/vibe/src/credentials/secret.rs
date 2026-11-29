//! Values that must never be shown: the client secret, cookie values,
//! one-time codes, `state`, `nonce`, PKCE verifiers, refresh tokens, ID
//! tokens. Each is a [`Secret`] or a [`ClientSecret`], types with no
//! `Debug` and no `Display`: the only way to the text is `expose`, called
//! where the value is sent or hashed. The platform database holds only the
//! SHA-256 of a cookie value or a code ([`digest`]).

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ring::rand::{SecureRandom, SystemRandom};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

/// How many random bytes a value the platform makes holds: 256 bits.
const RANDOM_BYTES: usize = 32;

/// The length of such a value as base64url text.
pub const RANDOM_TEXT_LENGTH: usize = 43;

/// A value never to be shown.
pub struct Secret(String);

impl Secret {
    /// 256 random bits from the operating system, as base64url text;
    /// `None` when the operating system gives no randomness.
    pub fn random() -> Option<Self> {
        let mut bytes = [0_u8; RANDOM_BYTES];
        SystemRandom::new().fill(&mut bytes).ok()?;
        Some(Self(URL_SAFE_NO_PAD.encode(bytes)))
    }

    /// A value received (a token, a code), kept as a secret from now on.
    pub fn from_text(text: String) -> Self {
        Self(text)
    }

    /// The text, where it is sent or hashed.
    pub fn expose(&self) -> &str {
        &self.0
    }

    /// Its SHA-256.
    pub fn digest(&self) -> [u8; 32] {
        digest(&self.0)
    }
}

/// The client secret (`VIBE_OIDC_CLIENT_SECRET`): in no log, no message, no
/// page.
pub struct ClientSecret(String);

impl ClientSecret {
    pub fn new(text: String) -> Self {
        Self(text)
    }

    /// The text, where the client authenticates, where it is sealed into
    /// the platform database, and where the tool sends it once.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

/// The SHA-256 of `text`.
pub fn digest(text: &str) -> [u8; 32] {
    Sha256::digest(text.as_bytes()).into()
}

/// Whether two byte strings are equal, in a time that does not depend on
/// where they differ (their lengths are not secret). The one comparison of
/// secrets in the program: `subtle`'s `ConstantTimeEq`, because
/// `ring::constant_time` is deprecated in the locked ring.
pub fn same(a: &[u8], b: &[u8]) -> bool {
    bool::from(a.ct_eq(b))
}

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

#[cfg(test)]
mod tests {
    use super::same;

    /// The hand-written comparison `same` had before it called `subtle`.
    fn old_same(a: &[u8], b: &[u8]) -> bool {
        if a.len() != b.len() {
            return false;
        }
        let differ = a.iter().zip(b).fold(0_u8, |acc, (x, y)| acc | (x ^ y));
        std::hint::black_box(differ) == 0
    }

    fn table() -> Vec<Vec<u8>> {
        let mut all: Vec<Vec<u8>> = vec![
            Vec::new(),
            b"a".to_vec(),
            b"ab".to_vec(),
            b"abc".to_vec(),
            "héllo wörld, 日本語".as_bytes().to_vec(),
            "héllo wörld, 日本誤".as_bytes().to_vec(),
            vec![0; 43],
            vec![0xff; 43],
            vec![0; 64],
            vec![0; 65],
        ];
        for byte in 0..=u8::MAX {
            all.push(vec![byte]);
            all.push(vec![byte, 0]);
            all.push(vec![0, byte]);
        }
        let mut long = vec![7_u8; 4096];
        all.push(long.clone());
        if let Some(last) = long.last_mut() {
            *last = 8;
        }
        all.push(long.clone());
        if let Some(first) = long.first_mut() {
            *first = 9;
        }
        all.push(long);
        all
    }

    #[test]
    fn same_answers_as_the_hand_written_comparison_on_every_pair() {
        let all = table();
        for a in &all {
            for b in &all {
                assert_eq!(same(a, b), old_same(a, b), "{a:?} against {b:?}");
            }
        }
    }

    #[test]
    fn same_is_equal_for_equal_bytes_and_false_for_another_length() {
        assert!(same(b"", b""));
        assert!(same(b"abc", b"abc"));
        assert!(!same(b"abc", b"abd"));
        assert!(!same(b"abc", b"ab"));
        assert!(!same(b"", b"a"));
    }
}
