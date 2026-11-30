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

/// `buffer` filled with random bytes.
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

/// A version 4 UUID.
pub fn uuid() -> Result<uuid::Uuid, NoRandomness> {
    Ok(uuid::Builder::from_random_bytes(bytes::<16>()?).into_uuid())
}

#[cfg(test)]
mod tests {
    use super::*;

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
