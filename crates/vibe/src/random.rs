//! Randomness from the operating system, the one source of it in the
//! program (AGENTS.md, rule 19; docs/adr/0033): keys, nonces, seeds,
//! credentials, passwords, the names of staging files and the version 4
//! UUIDs of request ids. `getrandom` is that source (the one `ring` and
//! `uuid` use underneath too); a caller asks this module and does not reach
//! for `ring::rand`, `getrandom` or `Uuid::new_v4`.
//!
//! When the operating system gives none, that is [`NoRandomness`]: one
//! error, which the caller turns into its own refusal. Nothing is made from
//! a weaker source in its place.

/// The operating system gave no randomness.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("the operating system gave no randomness")]
pub struct NoRandomness;

/// What a refused randomness was for, as the record says it.
#[derive(Clone, Copy, serde::Serialize)]
pub enum Wanted {
    /// A credential for the tool.
    #[serde(rename = "a tool credential")]
    ToolCredential,
    /// The seal of the OIDC connection's client secret.
    #[serde(rename = "the OIDC connection")]
    OidcConnection,
    /// The id of a transaction (`tx.begin`).
    #[serde(rename = "a transaction's id")]
    TransactionId,
}

crate::log::record_type! {
    /// The operating system gave no randomness for something that needed it.
    RandomnessFailed = "randomness-failed", Error {
        #[serde(rename = "for")]
        wanted: Wanted
    }
}

/// `buffer` filled with random bytes.
#[expect(
    clippy::disallowed_methods,
    reason = "the one home of the source of randomness (AGENTS.md, rule 19)"
)]
pub fn fill(buffer: &mut [u8]) -> Result<(), NoRandomness> {
    getrandom::fill(buffer).map_err(|_| NoRandomness)
}

/// `N` random bytes.
pub fn bytes<const N: usize>() -> Result<[u8; N], NoRandomness> {
    let mut bytes = [0_u8; N];
    fill(&mut bytes)?;
    Ok(bytes)
}

/// `N` random bytes as `2 * N` lower-case hex digits.
pub fn hex<const N: usize>() -> Result<String, NoRandomness> {
    Ok(crate::hex::encode(&bytes::<N>()?))
}

/// The source `ring` asks for where its own API takes one (an RSA
/// signature's blinding: crate::oidc::directory's JWT), which is this
/// module's source underneath. `ring`'s trait is sealed, so the source is
/// `ring`'s own type, made here and nowhere else.
pub fn for_ring() -> ring::rand::SystemRandom {
    ring::rand::SystemRandom::new()
}

/// A version 4 UUID.
pub fn uuid() -> Result<uuid::Uuid, NoRandomness> {
    Ok(uuid::Builder::from_random_bytes(bytes::<16>()?).into_uuid())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_record_is_written_as_the_by_name_code_wrote_it() {
        use crate::log::{Severity, pin};
        pin(
            &RandomnessFailed {
                wanted: Wanted::ToolCredential,
            },
            Severity::Error,
            r#"{"event":"randomness-failed","for":"a tool credential","time_ms":0}"#,
        );
        pin(
            &RandomnessFailed {
                wanted: Wanted::OidcConnection,
            },
            Severity::Error,
            r#"{"event":"randomness-failed","for":"the OIDC connection","time_ms":0}"#,
        );
        pin(
            &RandomnessFailed {
                wanted: Wanted::TransactionId,
            },
            Severity::Error,
            r#"{"event":"randomness-failed","for":"a transaction's id","time_ms":0}"#,
        );
    }

    #[test]
    fn random_bytes_differ_and_have_their_length() {
        let a = bytes::<32>().unwrap();
        let b = bytes::<32>().unwrap();
        assert_ne!(a, b);
        assert_eq!(hex::<8>().unwrap().len(), 16);
        assert!(hex::<8>().unwrap().bytes().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn a_uuid_is_version_4_in_the_form_a_request_id_has() {
        let id = uuid().unwrap();
        assert_eq!(id.get_version_num(), 4);
        let text = id.to_string();
        assert_eq!(text.len(), 36);
        assert!(uuid::Uuid::parse_str(&text).is_ok());
        assert_ne!(uuid().unwrap(), id);
    }
}
