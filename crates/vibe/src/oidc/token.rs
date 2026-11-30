//! An ID token checked (blackbox/CONTRACT.md, "Sign-in and sessions: The
//! way through sign-in", step 3, and "Renewal"): a JWS in compact form,
//! signed with `RS256` or `ES256` (nothing else: never `none`, never an
//! HMAC) by a key of the provider's of the right type, chosen by `kid`;
//! `iss` the issuer; `aud` the client id (a string, or an array that holds
//! it, and then with several audiences `azp` the client id); `exp` not past
//! (with [`CLOCK_SKEW`]); `nonce` the one sent, when one was sent. Then the
//! claims the platform reads: `sub`, `name`, `email`, and the Groups.
//!
//! Nothing of the token is in an error: each says only which check failed.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ring::signature::{self, RsaPublicKeyComponents, UnparsedPublicKey};
use serde_json::{Map, Value};

use crate::credentials::secret::{Secret, same};
use crate::user::UserId;

/// The clock difference allowed on `exp`, `nbf` and `iat`, in seconds.
pub const CLOCK_SKEW: i64 = 30;

/// The most Groups a person may have, once repeats are dropped.
pub const MAX_GROUPS: usize = 1000;

/// The longest Group, `sub`, `name` or `email`, in bytes.
pub const MAX_CLAIM_BYTES: usize = 256;

/// The most keys of the provider's that are kept.
pub const MAX_KEYS: usize = 100;

/// One of the provider's public keys.
pub struct Key {
    kid: Option<String>,
    alg: Option<String>,
    material: Material,
}

enum Material {
    /// RSA: the modulus and the exponent, big-endian.
    Rsa { n: Vec<u8>, e: Vec<u8> },
    /// P-256: the uncompressed point, `04 || x || y`.
    P256(Vec<u8>),
}

/// The provider's keys, as its JWKS gave them.
pub struct Keys(Vec<Key>);

impl Keys {
    /// The keys of a JWKS that the platform can use (RSA, and EC on P-256,
    /// meant for signatures), at most [`MAX_KEYS`]; `None` when it is not a
    /// JWKS.
    pub fn from_jwks(jwks: &Value) -> Option<Self> {
        let entries = jwks.get("keys")?.as_array()?;
        let keys = entries
            .iter()
            .filter_map(|entry| key_of(entry.as_object()?))
            .take(MAX_KEYS)
            .collect();
        Some(Self(keys))
    }
}

fn base64url(value: Option<&Value>) -> Option<Vec<u8>> {
    URL_SAFE_NO_PAD.decode(value?.as_str()?).ok()
}

words! {
    /// A JWK's `kty` (RFC 7517) that a key is taken for; any other is a key
    /// this program does not use.
    KeyType {
        Rsa => "RSA",
        Ec => "EC",
    }
}

fn key_of(entry: &Map<String, Value>) -> Option<Key> {
    if entry.get("use").is_some_and(|u| u.as_str() != Some("sig")) {
        return None;
    }
    let text = |name: &str| -> Option<String> {
        entry
            .get(name)
            .and_then(Value::as_str)
            .filter(|t| t.len() <= MAX_CLAIM_BYTES)
            .map(str::to_owned)
    };
    let material = match KeyType::of(entry.get("kty").and_then(Value::as_str)?)? {
        KeyType::Rsa => Material::Rsa {
            n: base64url(entry.get("n"))?,
            e: base64url(entry.get("e"))?,
        },
        KeyType::Ec => {
            if entry.get("crv").and_then(Value::as_str) != Some("P-256") {
                return None;
            }
            let x = base64url(entry.get("x"))?;
            let y = base64url(entry.get("y"))?;
            if x.len() != 32 || y.len() != 32 {
                return None;
            }
            let mut point = Vec::with_capacity(65);
            point.push(4);
            point.extend_from_slice(&x);
            point.extend_from_slice(&y);
            Material::P256(point)
        }
    };
    Some(Key {
        kid: text("kid"),
        alg: text("alg"),
        material,
    })
}

/// What a token must hold besides its signature.
pub struct Expected<'a> {
    pub issuer: &'a str,
    pub client_id: &'a str,
    pub groups_claim: &'a str,
    /// The `nonce` of the authorization request; `None` at a renewal, which
    /// asks none.
    pub nonce: Option<&'a Secret>,
}

/// What the platform reads of a token that holds.
pub struct Claims {
    pub sub: UserId,
    pub name: Option<String>,
    pub email: Option<String>,
    pub groups: Vec<String>,
}

/// Why a token is not taken.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Refused {
    /// It names a key that is not among the provider's (or names none and
    /// there is none of its type): the keys may be fetched again.
    #[error("it names a key that is not among the provider's")]
    UnknownKey,
    /// It does not hold; which check failed.
    #[error("{0}")]
    Invalid(&'static str),
}

words! {
    /// The algorithms taken, by their JWS names.
    Alg {
        Rs256 => "RS256",
        Es256 => "ES256",
    }
}

impl Alg {
    fn fits(self, material: &Material) -> bool {
        matches!(
            (self, material),
            (Self::Rs256, Material::Rsa { .. }) | (Self::Es256, Material::P256(_))
        )
    }
}

fn object(part: &str) -> Option<Map<String, Value>> {
    let bytes = URL_SAFE_NO_PAD.decode(part).ok()?;
    match serde_json::from_slice(&bytes).ok()? {
        Value::Object(map) => Some(map),
        _ => None,
    }
}

/// A time claim in whole seconds; `None` when absent, `Err` when it is not
/// a number. A time with a fraction of a second is read as its whole
/// seconds (RFC 7519, NumericDate); one past `i64` as the farthest one.
fn seconds(claims: &Map<String, Value>, name: &str) -> Result<Option<i64>, Refused> {
    let Some(value) = claims.get(name) else {
        return Ok(None);
    };
    if let Some(whole) = value.as_i64() {
        return Ok(Some(whole));
    }
    if value.as_u64().is_some() {
        return Ok(Some(i64::MAX));
    }
    let fraction = value
        .as_f64()
        .filter(|f| f.is_finite())
        .ok_or(Refused::Invalid("a time claim is not a number of seconds"))?;
    // Its whole seconds, written out (a float's text never has an
    // exponent) and read back: no cast. Past `i64`: the farthest time.
    let floor = fraction.floor();
    Ok(Some(
        floor
            .to_string()
            .parse::<i64>()
            .unwrap_or(if floor < 0.0 { i64::MIN } else { i64::MAX }),
    ))
}

/// Checks `token` against `keys` and `expected`, at `now` (seconds since
/// 1970, read once by the caller from [`crate::clock`]).
pub fn verify(
    token: &str,
    keys: &Keys,
    expected: &Expected<'_>,
    now: i64,
) -> Result<Claims, Refused> {
    let mut parts = token.split('.');
    let (Some(header), Some(payload), Some(signature), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(Refused::Invalid("it is not a signed token"));
    };
    let header_fields = object(header).ok_or(Refused::Invalid("its header cannot be read"))?;
    let alg = match header_fields.get("alg").and_then(Value::as_str) {
        Some("RS256") => Alg::Rs256,
        Some("ES256") => Alg::Es256,
        _ => return Err(Refused::Invalid("it is not signed with RS256 or ES256")),
    };
    if header_fields.contains_key("crit") {
        return Err(Refused::Invalid(
            "its header has extensions the platform does not know",
        ));
    }
    let kid = header_fields.get("kid").map(Value::as_str);
    let mut candidates = keys
        .0
        .iter()
        .filter(|k| alg.fits(&k.material) && k.alg.as_deref().is_none_or(|a| a == alg.word()));
    let key = match kid {
        Some(Some(kid)) => candidates
            .find(|k| k.kid.as_deref() == Some(kid))
            .ok_or(Refused::UnknownKey)?,
        Some(None) => return Err(Refused::Invalid("its kid is not text")),
        None => {
            let first = candidates.next().ok_or(Refused::UnknownKey)?;
            if candidates.next().is_some() {
                return Err(Refused::Invalid(
                    "it names no key and the provider has several",
                ));
            }
            first
        }
    };
    let signature = URL_SAFE_NO_PAD
        .decode(signature)
        .map_err(|_| Refused::Invalid("its signature cannot be read"))?;
    // The signing input: the header and the payload as they came, with the
    // dot between them.
    let input_length = header.len() + 1 + payload.len();
    let input = token
        .as_bytes()
        .get(..input_length)
        .ok_or(Refused::Invalid("it is not a signed token"))?;
    let verified = match &key.material {
        Material::Rsa { n, e } => RsaPublicKeyComponents { n, e }
            .verify(&signature::RSA_PKCS1_2048_8192_SHA256, input, &signature)
            .is_ok(),
        Material::P256(point) => UnparsedPublicKey::new(&signature::ECDSA_P256_SHA256_FIXED, point)
            .verify(input, &signature)
            .is_ok(),
    };
    if !verified {
        return Err(Refused::Invalid("its signature does not verify"));
    }
    let claims = object(payload).ok_or(Refused::Invalid("its claims cannot be read"))?;
    check_claims(&claims, expected, now)?;
    read_claims(&claims, expected.groups_claim)
}

fn check_claims(
    claims: &Map<String, Value>,
    expected: &Expected<'_>,
    now: i64,
) -> Result<(), Refused> {
    if claims.get("iss").and_then(Value::as_str) != Some(expected.issuer) {
        return Err(Refused::Invalid("its iss is not the issuer"));
    }
    let audience_holds = match claims.get("aud") {
        Some(Value::String(aud)) => aud == expected.client_id,
        Some(Value::Array(auds)) => {
            let holds = auds.iter().any(|a| a.as_str() == Some(expected.client_id));
            let azp = claims.get("azp").and_then(Value::as_str);
            holds && (auds.len() == 1 || azp == Some(expected.client_id))
        }
        _ => false,
    };
    if !audience_holds {
        return Err(Refused::Invalid("its aud is not the client id"));
    }
    if claims
        .get("azp")
        .is_some_and(|azp| azp.as_str() != Some(expected.client_id))
    {
        return Err(Refused::Invalid("its azp is not the client id"));
    }
    let exp = seconds(claims, "exp")?.ok_or(Refused::Invalid("it has no exp"))?;
    if now > exp.saturating_add(CLOCK_SKEW) {
        return Err(Refused::Invalid("it has expired"));
    }
    if seconds(claims, "nbf")?.is_some_and(|nbf| nbf > now.saturating_add(CLOCK_SKEW)) {
        return Err(Refused::Invalid("it is not valid yet"));
    }
    if seconds(claims, "iat")?.is_some_and(|iat| iat > now.saturating_add(CLOCK_SKEW)) {
        return Err(Refused::Invalid("it was issued in the future"));
    }
    if let Some(nonce) = expected.nonce {
        let given = claims
            .get("nonce")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if !same(given.as_bytes(), nonce.expose().as_bytes()) {
            return Err(Refused::Invalid("its nonce is not the one sent"));
        }
    }
    Ok(())
}

/// Text of at most [`MAX_CLAIM_BYTES`], else nothing.
fn short_text(claims: &Map<String, Value>, name: &str) -> Option<String> {
    claims
        .get(name)
        .and_then(Value::as_str)
        .filter(|t| t.len() <= MAX_CLAIM_BYTES)
        .map(str::to_owned)
}

fn read_claims(claims: &Map<String, Value>, groups_claim: &str) -> Result<Claims, Refused> {
    let sub = claims
        .get("sub")
        .and_then(Value::as_str)
        .and_then(|s| UserId::new(s).ok())
        .ok_or(Refused::Invalid("its sub is missing, empty or too long"))?;
    Ok(Claims {
        sub,
        name: short_text(claims, "name"),
        email: short_text(claims, "email"),
        groups: groups(claims.get(groups_claim))?,
    })
}

/// The Groups claim read: an array of strings, or one string (one Group);
/// absent or of another shape, no Groups. Entries trimmed, empty ones
/// dropped, repeats kept once, in order; more than [`MAX_GROUPS`] once
/// repeats are dropped, or one longer than [`MAX_CLAIM_BYTES`], and the
/// token is not taken.
pub fn groups(claim: Option<&Value>) -> Result<Vec<String>, Refused> {
    let entries: Vec<&str> = match claim {
        Some(Value::String(one)) => vec![one.as_str()],
        Some(Value::Array(all)) => {
            let strings: Option<Vec<&str>> = all.iter().map(Value::as_str).collect();
            strings.unwrap_or_default()
        }
        _ => Vec::new(),
    };
    let mut kept: Vec<String> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for entry in entries.into_iter().map(str::trim) {
        if entry.is_empty() {
            continue;
        }
        if entry.len() > MAX_CLAIM_BYTES {
            return Err(Refused::Invalid("a Group is longer than 256 bytes"));
        }
        if seen.insert(entry) {
            if kept.len() >= MAX_GROUPS {
                return Err(Refused::Invalid("there are more than 1,000 Groups"));
            }
            // The session keeps them: copied once a sign-in or renewal,
            // at most MAX_GROUPS of MAX_CLAIM_BYTES.
            kept.push(entry.to_owned());
        }
    }
    Ok(kept)
}

#[cfg(test)]
mod tests {
    use super::{CLOCK_SKEW, Expected, Keys, Refused, check_claims, verify};
    use base64::Engine;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use ring::rand::SystemRandom;
    use ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair};
    use serde_json::{Map, Value, json};

    const NOW: i64 = 1_800_000_000;

    fn claims(extra: Value) -> Map<String, Value> {
        let mut map = Map::new();
        map.insert("iss".into(), json!("https://issuer"));
        map.insert("aud".into(), json!("client"));
        map.insert("exp".into(), json!(NOW));
        if let Value::Object(more) = extra {
            map.extend(more);
        }
        map
    }

    fn check(claims: &Map<String, Value>, now: i64) -> Result<(), Refused> {
        let expected = Expected {
            issuer: "https://issuer",
            client_id: "client",
            groups_claim: "groups",
            nonce: None,
        };
        check_claims(claims, &expected, now)
    }

    #[test]
    fn a_token_is_expired_after_exp_plus_skew_and_taken_up_to_it() {
        let held = claims(json!({}));
        assert_eq!(
            check(&held, NOW + CLOCK_SKEW + 1),
            Err(Refused::Invalid("it has expired"))
        );
        assert_eq!(check(&held, NOW + CLOCK_SKEW), Ok(()));
        assert_eq!(check(&held, NOW - 10), Ok(()));
    }

    #[test]
    fn nbf_and_iat_in_the_future_beyond_the_skew_are_refused() {
        let early = claims(json!({ "nbf": NOW + CLOCK_SKEW + 100 }));
        assert_eq!(
            check(&early, NOW),
            Err(Refused::Invalid("it is not valid yet"))
        );
        let future = claims(json!({ "iat": NOW + CLOCK_SKEW + 100 }));
        assert_eq!(
            check(&future, NOW),
            Err(Refused::Invalid("it was issued in the future"))
        );
        let fine = claims(json!({ "nbf": NOW, "iat": NOW }));
        assert_eq!(check(&fine, NOW), Ok(()));
    }

    /// An ES256 key pair, the provider's JWKS for it, and a token over
    /// `claims` signed with it.
    fn signed(claims: &Value) -> (Keys, String) {
        let rng = SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng)
            .expect("the operating system gives randomness");
        let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &rng)
            .expect("a generated key reads back");
        let point = pair.public_key().as_ref();
        let jwks = json!({ "keys": [{
            "kty": "EC", "crv": "P-256", "kid": "k1", "use": "sig",
            "x": URL_SAFE_NO_PAD.encode(&point[1..33]),
            "y": URL_SAFE_NO_PAD.encode(&point[33..65]),
        }]});
        let keys = Keys::from_jwks(&jwks).expect("a JWKS");
        let header = URL_SAFE_NO_PAD.encode(json!({ "alg": "ES256", "kid": "k1" }).to_string());
        let payload = URL_SAFE_NO_PAD.encode(claims.to_string());
        let input = format!("{header}.{payload}");
        let signature = pair.sign(&rng, input.as_bytes()).expect("a signature");
        let token = format!("{input}.{}", URL_SAFE_NO_PAD.encode(signature.as_ref()));
        (keys, token)
    }

    #[test]
    fn verify_passes_now_through_to_the_expiry_check() {
        let (keys, token) = signed(&json!({
            "iss": "https://issuer", "aud": "client", "exp": NOW, "sub": "u1",
        }));
        let expected = Expected {
            issuer: "https://issuer",
            client_id: "client",
            groups_claim: "groups",
            nonce: None,
        };
        assert!(verify(&token, &keys, &expected, NOW).is_ok());
        assert_eq!(
            verify(&token, &keys, &expected, NOW + CLOCK_SKEW + 1).err(),
            Some(Refused::Invalid("it has expired"))
        );
    }
}
