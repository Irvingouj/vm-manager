//! The installation's key (blackbox/CONTRACT.md, "The installation's key";
//! ADR 0018): `VIBE_SECRET_KEY`, 32 random bytes in base64, in the
//! environment of `vibe serve` only. Every key that seals something is made
//! from it, one for each use (crate::credentials::seal).
//!
//! The local run has a key of its own, made at its first run and kept in
//! `.vibe/local/secret-key` (crate::tool::local; blackbox/CONTRACT.md,
//! "Resources and Grants in full: At start"): never read from the
//! environment, never printed. It seals the local platform database's
//! Resources and own databases as an installation's does.
//!
//! [`InstallationKey`] has no `Display` and a (derived) `Debug` that shows
//! `<hidden>` and nothing of the key, and no message
//! about the variable ever repeats its value.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;

use crate::hidden::{Hidden, HiddenKey};
use crate::random;

/// Why a key could not be had: a message for the operator, never the key
/// or the text it was read from.
#[derive(Debug, thiserror::Error)]
pub enum KeyProblem {
    /// The text is not 32 bytes in base64; the caller's sentence, which
    /// names the variable or the file and never repeats the text.
    #[error("{0}")]
    Wrong(String),
    /// A key for one use could not be derived or made.
    #[error("{0}")]
    Sealing(String),
}

// TRANSITIONAL: `main.rs` still has a `String` for its error and uses `?` on
// the functions that return `KeyProblem`; this goes when `main.rs` is retyped.
impl From<KeyProblem> for String {
    fn from(problem: KeyProblem) -> Self {
        problem.to_string()
    }
}

/// The variable that holds the key.
pub const VARIABLE: &str = "VIBE_SECRET_KEY";

/// How many bytes the key is.
pub const KEY_BYTES: usize = 32;

/// The installation's key.
#[derive(Debug)]
pub struct InstallationKey(HiddenKey<KEY_BYTES>);

impl InstallationKey {
    /// The key in `VIBE_SECRET_KEY`: `None` when the variable is not set; a
    /// message naming the variable, never its value, when it is set to
    /// anything but 32 bytes in base64 (empty included).
    pub fn from_environment() -> Result<Option<Self>, KeyProblem> {
        let Some(value) = std::env::var_os(VARIABLE) else {
            return Ok(None);
        };
        let wrong = || {
            format!(
                "{VARIABLE} is not an installation's key: it must be 32 random bytes in base64, as `openssl rand -base64 32` makes them"
            )
        };
        let value = value
            .into_string()
            .map_err(|_| KeyProblem::Wrong(wrong()))?;
        Ok(Some(Self::from_base64(&value, wrong)?))
    }

    /// The key of this base64 text, whose problem `wrong` says in words
    /// that never repeat the text: 32 bytes in base64, and nothing else.
    pub fn from_base64(text: &str, wrong: impl Fn() -> String) -> Result<Self, KeyProblem> {
        let bytes = STANDARD
            .decode(text.trim())
            .map_err(|_| KeyProblem::Wrong(wrong()))?;
        let key = <[u8; KEY_BYTES]>::try_from(bytes.as_slice())
            .map_err(|_| KeyProblem::Wrong(wrong()))?;
        Ok(Self(Hidden::new(key)))
    }

    /// 32 bytes from the operating system's random source; `None` when it
    /// gives no randomness.
    pub fn random() -> Option<Self> {
        let bytes = random::bytes::<KEY_BYTES>().ok()?;
        Some(Self(Hidden::new(bytes)))
    }

    /// The bytes, where a key for one use is made from them, and where the
    /// local run writes its key to its file.
    pub fn expose(&self) -> &[u8; KEY_BYTES] {
        self.0.expose()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_text_that_is_not_a_key_says_the_callers_sentence_and_nothing_of_the_text() {
        let wrong = || "KEY is not an installation's key".to_owned();
        for text in ["not base64 !!", "aGVsbG8=", ""] {
            let problem = InstallationKey::from_base64(text, wrong).err();
            assert_eq!(
                problem.map(|p| p.to_string()).as_deref(),
                Some("KEY is not an installation's key")
            );
        }
        let sealing = KeyProblem::Sealing("a key for sealing cannot be derived".to_owned());
        assert_eq!(sealing.to_string(), "a key for sealing cannot be derived");
        assert_eq!(String::from(sealing), "a key for sealing cannot be derived");
    }
}
