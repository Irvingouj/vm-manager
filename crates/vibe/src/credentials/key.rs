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
pub const VARIABLE: &str = crate::config::Variable::SecretKey.name();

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
        // Read now and handed over: no copy is kept by the configuration.
        match crate::config::installation_key() {
            Ok(key) => Ok(key.map(Self)),
            Err(problem) => Err(KeyProblem::Wrong(problem.to_string())),
        }
    }

    /// The key of this base64 text, whose problem `wrong` says in words
    /// that never repeat the text: 32 bytes in base64, and nothing else.
    pub fn from_base64(text: &str, wrong: impl Fn() -> String) -> Result<Self, KeyProblem> {
        crate::config::key_from_base64(text)
            .map(Self)
            .ok_or_else(|| KeyProblem::Wrong(wrong()))
    }

    /// 32 bytes from the operating system's random source; `None` when it
    /// gives no randomness.
    pub fn random() -> Option<Self> {
        let bytes = random::bytes::<KEY_BYTES>().ok()?;
        Some(Self(Hidden::new(bytes)))
    }

    /// The key as base64 text and a newline, the content of the local run's
    /// file: made in a buffer of its final size, so that nothing is
    /// reallocated (and left unwiped); wiped when dropped.
    pub fn to_base64_line(&self) -> zeroize::Zeroizing<String> {
        use base64::Engine as _;
        let size = base64::encoded_len(KEY_BYTES, true).map_or(0, |n| n.saturating_add(1));
        let mut line = zeroize::Zeroizing::new(String::with_capacity(size));
        base64::engine::general_purpose::STANDARD.encode_string(self.0.expose(), &mut line);
        line.push('\n');
        line
    }

    /// The bytes, where a key for one use is made from them.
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
