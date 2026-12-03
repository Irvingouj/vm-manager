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
use serde::Deserialize;
use serde::de::IgnoredAny;
use std::collections::BTreeMap;

use crate::credentials::secret::{Secret, same};
use crate::hidden::HiddenText;
use crate::open::{Member, ObjectOnly, read};
use crate::user::{GroupsRead, UserId};
use crate::who::Verified;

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

/// A JWK Set (RFC 7517, section 5): an object with `keys`, an array. An entry
/// that is no object is not a key the platform can use, and is skipped.
#[derive(Deserialize)]
struct Jwks {
    keys: Vec<Member<ObjectOnly<Jwk>>>,
}

/// One JWK (RFC 7517, section 4, and RFC 7518, sections 6.2 and 6.3); a
/// member the platform does not use is ignored. Each member is read as what
/// it should be and, when it is something else, the key is not used.
#[derive(Deserialize)]
struct Jwk {
    #[serde(default, rename = "use")]
    usage: Member<String>,
    #[serde(default)]
    kty: Member<String>,
    #[serde(default)]
    n: Member<String>,
    #[serde(default)]
    e: Member<String>,
    #[serde(default)]
    crv: Member<String>,
    #[serde(default)]
    x: Member<String>,
    #[serde(default)]
    y: Member<String>,
    #[serde(default)]
    kid: Member<String>,
    #[serde(default)]
    alg: Member<String>,
}

impl Keys {
    /// The keys of a JWKS (the answer's body) that the platform can use (RSA,
    /// and EC on P-256, meant for signatures), at most [`MAX_KEYS`]; `None`
    /// when it is not a JWKS, or not JSON in a member the platform ignores.
    pub fn read(body: &[u8]) -> Option<Self> {
        let jwks: Jwks = read(body).ok()?;
        let keys = jwks
            .keys
            .into_iter()
            .filter_map(|entry| match entry {
                Member::Is(ObjectOnly(jwk)) => key_of(jwk),
                Member::Other(_) | Member::Absent => None,
            })
            .take(MAX_KEYS)
            .collect();
        Some(Self(keys))
    }
}

fn base64url(value: &Member<String>) -> Option<Vec<u8>> {
    URL_SAFE_NO_PAD.decode(value.is()?).ok()
}

words! {
    /// A JWK's `kty` (RFC 7517) that a key is taken for; any other is a key
    /// this program does not use.
    KeyType {
        Rsa => "RSA",
        Ec => "EC",
    }
}

/// Text of at most [`MAX_CLAIM_BYTES`], else nothing.
fn short_text(member: Member<String>) -> Option<String> {
    member.into_is().filter(|t| t.len() <= MAX_CLAIM_BYTES)
}

fn key_of(jwk: Jwk) -> Option<Key> {
    // A `use` that is there and is not `sig` (or is not text) is not a key
    // for signatures.
    if !jwk.usage.is_absent() && jwk.usage.is().map(String::as_str) != Some("sig") {
        return None;
    }
    let material = match KeyType::of(jwk.kty.is()?)? {
        KeyType::Rsa => Material::Rsa {
            n: base64url(&jwk.n)?,
            e: base64url(&jwk.e)?,
        },
        KeyType::Ec => {
            if jwk.crv.is().map(String::as_str) != Some("P-256") {
                return None;
            }
            let x = base64url(&jwk.x)?;
            let y = base64url(&jwk.y)?;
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
        kid: short_text(jwk.kid),
        alg: short_text(jwk.alg),
        material,
    })
}

/// Whether a token's Groups claim is read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GroupsClaim<'a> {
    /// The claim of this name (`groups` without one).
    Read(&'a str),
    /// Not at all: a directory asked for every person (Entra's `always`)
    /// says the Groups, so no bound or state of the claim applies.
    NotRead,
}

/// What a token must hold besides its signature.
pub struct Expected<'a> {
    pub issuer: &'a str,
    pub client_id: &'a str,
    pub groups_claim: GroupsClaim<'a>,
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
    /// How the Groups were read ([`groups_read`]).
    pub groups_read: GroupsRead,
    /// What the token says of the address: `email_verified`.
    pub verified: Verified,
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

/// The JOSE header (RFC 7515, section 4.1) as far as the platform reads it:
/// `alg`, `crit` and `kid`; every other member is ignored.
#[derive(Deserialize)]
struct Header {
    #[serde(default)]
    alg: Member<String>,
    /// Only whether it is there matters (RFC 7515, section 4.1.11): a `null`
    /// is there.
    #[serde(default)]
    crit: Member<IgnoredAny>,
    #[serde(default)]
    kid: Member<String>,
}

/// A text, or a list of them (RFC 7519, section 4.1.3, `aud`; and the Groups
/// claim, which a provider writes either way). An entry that is not text is
/// a [`Member::Other`], so that a list is counted whole and read entry by
/// entry.
#[derive(Deserialize)]
#[serde(untagged)]
enum OneOrMany {
    One(String),
    Many(Vec<Member<String>>),
}

/// A NumericDate (RFC 7519, section 2): whole seconds, or with a fraction.
/// A number past `i64` is the farthest time.
#[derive(Deserialize)]
#[serde(untagged)]
enum Numeric {
    Whole(i64),
    Large(u64),
    Fraction(f64),
}

/// The claims the platform judges (RFC 7519, section 4.1, and OpenID Connect
/// Core, section 2) and `sub`, `name` and `email`; every other claim is
/// ignored here (the Groups claim, whose name is configured, is read by
/// [`GroupsOf`]). A claim of another type than its own is a
/// [`Member::Other`], which each check refuses where it was refused.
#[derive(Deserialize)]
struct Registered {
    #[serde(default)]
    iss: Member<String>,
    #[serde(default)]
    aud: Member<OneOrMany>,
    #[serde(default)]
    azp: Member<String>,
    #[serde(default)]
    exp: Member<Numeric>,
    #[serde(default)]
    nbf: Member<Numeric>,
    #[serde(default)]
    iat: Member<Numeric>,
    #[serde(default)]
    nonce: Member<HiddenText>,
    #[serde(default)]
    sub: Member<String>,
    #[serde(default)]
    name: Member<String>,
    #[serde(default)]
    email: Member<String>,
    /// Whether the provider checked `email`: `false` binds no pending
    /// address (crate::who).
    #[serde(default)]
    email_verified: Member<bool>,
    /// The claims a provider says are elsewhere (OpenID Connect Core,
    /// section 5.6.2, distributed claims): only which names it has.
    #[serde(default, rename = "_claim_names")]
    claim_names: Member<BTreeMap<String, IgnoredAny>>,
    /// Microsoft Entra ID's word that the Groups are past its limit and
    /// not in the token.
    #[serde(default)]
    hasgroups: Member<bool>,
}

/// Every claim of a token as a possible Groups claim: the claim's name is
/// the connection's, so any member may be it. A `null` is `Is(None)`: as no
/// claim.
#[derive(Deserialize)]
#[serde(transparent)]
struct GroupsOf(BTreeMap<String, Member<Option<OneOrMany>>>);

/// A time claim in whole seconds; `None` when absent, `Err` when it is not
/// a number. A time with a fraction of a second is read as its whole
/// seconds (RFC 7519, NumericDate); one past `i64` as the farthest one.
fn seconds(claim: &Member<Numeric>) -> Result<Option<i64>, Refused> {
    let fraction = match claim {
        Member::Absent => return Ok(None),
        Member::Is(Numeric::Whole(whole)) => return Ok(Some(*whole)),
        Member::Is(Numeric::Large(large)) => {
            return Ok(Some(i64::try_from(*large).unwrap_or(i64::MAX)));
        }
        Member::Is(Numeric::Fraction(fraction)) if fraction.is_finite() => *fraction,
        Member::Is(Numeric::Fraction(_)) | Member::Other(_) => {
            return Err(Refused::Invalid("a time claim is not a number of seconds"));
        }
    };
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
    let header_fields: Header = URL_SAFE_NO_PAD
        .decode(header)
        .ok()
        .and_then(|bytes| read(&bytes).ok())
        .ok_or(Refused::Invalid("its header cannot be read"))?;
    let Some(alg) = header_fields.alg.is().and_then(|alg| Alg::of(alg)) else {
        return Err(Refused::Invalid("it is not signed with RS256 or ES256"));
    };
    if !header_fields.crit.is_absent() {
        return Err(Refused::Invalid(
            "its header has extensions the platform does not know",
        ));
    }
    let mut candidates = keys
        .0
        .iter()
        .filter(|k| alg.fits(&k.material) && k.alg.as_deref().is_none_or(|a| a == alg.word()));
    let key = match &header_fields.kid {
        Member::Is(kid) => candidates
            .find(|k| k.kid.as_deref() == Some(kid.as_str()))
            .ok_or(Refused::UnknownKey)?,
        Member::Other(_) => return Err(Refused::Invalid("its kid is not text")),
        Member::Absent => {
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
    let payload = URL_SAFE_NO_PAD
        .decode(payload)
        .map_err(|_| Refused::Invalid("its claims cannot be read"))?;
    // Read whole, as JSON in every member, before any claim is judged.
    let claims: Registered =
        read(&payload).map_err(|_| Refused::Invalid("its claims cannot be read"))?;
    check_claims(&claims, expected, now)?;
    match expected.groups_claim {
        GroupsClaim::Read(name) => {
            // The configured Groups claim is any member of the same payload,
            // whatever its name (even a registered one), so the payload is
            // read once more for it.
            let every: GroupsOf =
                read(&payload).map_err(|_| Refused::Invalid("its claims cannot be read"))?;
            read_claims(
                claims,
                Some(ClaimFound {
                    member: every.0.get(name),
                    name,
                }),
            )
        }
        GroupsClaim::NotRead => read_claims(claims, None),
    }
}

fn check_claims(claims: &Registered, expected: &Expected<'_>, now: i64) -> Result<(), Refused> {
    let is_client = |text: &String| text == expected.client_id;
    if claims.iss.is().map(String::as_str) != Some(expected.issuer) {
        return Err(Refused::Invalid("its iss is not the issuer"));
    }
    let audience_holds = match &claims.aud {
        Member::Is(OneOrMany::One(aud)) => is_client(aud),
        Member::Is(OneOrMany::Many(auds)) => {
            let holds = auds.iter().any(|a| a.is().is_some_and(is_client));
            let azp_is_client = claims.azp.is().is_some_and(is_client);
            holds && (auds.len() == 1 || azp_is_client)
        }
        Member::Other(_) | Member::Absent => false,
    };
    if !audience_holds {
        return Err(Refused::Invalid("its aud is not the client id"));
    }
    // An `azp` that is there must be the client id (a `null` is there).
    if !claims.azp.is_absent() && !claims.azp.is().is_some_and(is_client) {
        return Err(Refused::Invalid("its azp is not the client id"));
    }
    let exp = seconds(&claims.exp)?.ok_or(Refused::Invalid("it has no exp"))?;
    if now > exp.saturating_add(CLOCK_SKEW) {
        return Err(Refused::Invalid("it has expired"));
    }
    if seconds(&claims.nbf)?.is_some_and(|nbf| nbf > now.saturating_add(CLOCK_SKEW)) {
        return Err(Refused::Invalid("it is not valid yet"));
    }
    if seconds(&claims.iat)?.is_some_and(|iat| iat > now.saturating_add(CLOCK_SKEW)) {
        return Err(Refused::Invalid("it was issued in the future"));
    }
    if let Some(nonce) = expected.nonce {
        let given = claims
            .nonce
            .is()
            .map(HiddenText::as_str)
            .unwrap_or_default();
        if !same(given.as_bytes(), nonce.expose().as_bytes()) {
            return Err(Refused::Invalid("its nonce is not the one sent"));
        }
    }
    Ok(())
}

/// The Groups claim as the payload has it: its member (none when the
/// payload has no member of that name) and its name.
#[derive(Clone, Copy)]
struct ClaimFound<'a> {
    member: Option<&'a Member<Option<OneOrMany>>>,
    name: &'a str,
}

/// The claims of a token that holds; `found` is the Groups claim, none
/// when it is not read ([`GroupsClaim::NotRead`]).
fn read_claims(claims: Registered, found: Option<ClaimFound<'_>>) -> Result<Claims, Refused> {
    let sub = claims
        .sub
        .is()
        .and_then(|s| UserId::new(s).ok())
        .ok_or(Refused::Invalid("its sub is missing, empty or too long"))?;
    // A `null` claim is as no claim.
    let groups_claim = found.as_ref().and_then(|found| found.member);
    let claim = match groups_claim {
        Some(Member::Is(Some(read))) => Some(read),
        Some(Member::Is(None) | Member::Absent | Member::Other(_)) | None => None,
    };
    // A claim not read has no state of its own: the directory's answer
    // gives it (crate::oidc::directory::Told).
    let state = match &found {
        Some(found) => groups_read(&claims, groups_claim, found.name),
        None => GroupsRead::Absent,
    };
    let verified = match claims.email_verified {
        Member::Absent => Verified::Unsaid,
        Member::Is(true) => Verified::Yes,
        // `false`, and anything that is not `true` (a text, a number): not
        // checked (chosen by the agent: only a plain `true` or no member at
        // all binds).
        Member::Is(false) | Member::Other(_) => Verified::No,
    };
    Ok(Claims {
        sub,
        name: short_text(claims.name),
        email: short_text(claims.email),
        groups: match state {
            GroupsRead::Read => groups(claim)?,
            // `asked` and `refused` are the directory's, never a claim's.
            GroupsRead::Elsewhere
            | GroupsRead::Unreadable
            | GroupsRead::Absent
            | GroupsRead::Asked
            | GroupsRead::Refused => Vec::new(),
        },
        groups_read: state,
        verified,
    })
}

/// How the Groups claim reads (blackbox/CONTRACT.md, "Group information
/// that is missing is said"): `read` when it is one string or an array of
/// strings; else `elsewhere` when the token says they are not in it
/// (`_claim_names` has the claim's name, or `hasgroups` is `true`); else
/// `unreadable` when the claim is there in another shape; else `absent` (a
/// `null` claim is as none).
fn groups_read(
    claims: &Registered,
    groups_claim: Option<&Member<Option<OneOrMany>>>,
    claim_name: &str,
) -> GroupsRead {
    let there = match groups_claim {
        Some(Member::Is(Some(OneOrMany::One(_)))) => return GroupsRead::Read,
        Some(Member::Is(Some(OneOrMany::Many(all)))) => {
            if all.iter().all(|entry| entry.is().is_some()) {
                return GroupsRead::Read;
            }
            true
        }
        Some(Member::Other(_)) => true,
        Some(Member::Is(None) | Member::Absent) | None => false,
    };
    let named_elsewhere = claims
        .claim_names
        .is()
        .is_some_and(|names| names.contains_key(claim_name));
    if named_elsewhere || claims.hasgroups.is() == Some(&true) {
        GroupsRead::Elsewhere
    } else if there {
        GroupsRead::Unreadable
    } else {
        GroupsRead::Absent
    }
}

/// The Groups claim read: an array of strings, or one string (one Group);
/// absent or of another shape, no Groups. Entries trimmed, empty ones
/// dropped, repeats kept once, in order; more than [`MAX_GROUPS`] once
/// repeats are dropped, or one longer than [`MAX_CLAIM_BYTES`], and the
/// token is not taken.
fn groups(claim: Option<&OneOrMany>) -> Result<Vec<String>, Refused> {
    let entries: Vec<&str> = match claim {
        Some(OneOrMany::One(one)) => vec![one.as_str()],
        Some(OneOrMany::Many(all)) => {
            let strings: Option<Vec<&str>> = all
                .iter()
                .map(|entry| entry.is().map(String::as_str))
                .collect();
            strings.unwrap_or_default()
        }
        None => Vec::new(),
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
    use super::{
        CLOCK_SKEW, Claims, Expected, GroupsClaim, Keys, MAX_CLAIM_BYTES, MAX_GROUPS, Refused,
        Registered, check_claims, verify,
    };
    use crate::credentials::secret::Secret;
    use crate::open::read;
    use crate::user::GroupsRead;
    use base64::Engine;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use ring::rand::SystemRandom;
    use ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair};
    use serde_json::{Map, Value, json};

    const NOW: i64 = 1_800_000_000;

    fn claims_map(extra: Value) -> Map<String, Value> {
        let mut map = Map::new();
        map.insert("iss".into(), json!("https://issuer"));
        map.insert("aud".into(), json!("client"));
        map.insert("exp".into(), json!(NOW));
        if let Value::Object(more) = extra {
            map.extend(more);
        }
        map
    }

    fn claims(extra: Value) -> Registered {
        read(Value::Object(claims_map(extra)).to_string().as_bytes()).expect("claims")
    }

    /// The claims as they are written, without `iss`, `aud` or `exp` added.
    #[expect(
        clippy::needless_pass_by_value,
        reason = "a test helper called with a json! literal at every site"
    )]
    fn only(json: Value) -> Registered {
        read(json.to_string().as_bytes()).expect("claims")
    }

    fn check(claims: &Registered, now: i64) -> Result<(), Refused> {
        let expected = Expected {
            issuer: "https://issuer",
            client_id: "client",
            groups_claim: GroupsClaim::Read("groups"),
            nonce: None,
        };
        check_claims(claims, &expected, now)
    }

    fn refused_with(why: &'static str) -> Result<(), Refused> {
        Err(Refused::Invalid(why))
    }

    #[test]
    fn iss_must_be_the_issuer_as_text() {
        let why = "its iss is not the issuer";
        for iss in [
            json!("https://other"),
            json!(5),
            json!(null),
            json!(["https://issuer"]),
        ] {
            let held = claims(json!({ "iss": iss }));
            assert_eq!(check(&held, NOW), refused_with(why), "{iss}");
        }
        let missing = only(json!({ "aud": "client", "exp": NOW }));
        assert_eq!(check(&missing, NOW), refused_with(why));
    }

    #[test]
    fn aud_is_the_client_id_alone_or_in_a_list_with_azp() {
        let why = "its aud is not the client id";
        let held = |aud: Value, azp: Option<&str>| {
            let mut extra = json!({ "aud": aud });
            if let Some(azp) = azp {
                extra["azp"] = json!(azp);
            }
            check(&claims(extra), NOW)
        };
        assert_eq!(held(json!("client"), None), Ok(()));
        assert_eq!(held(json!("other"), None), refused_with(why));
        assert_eq!(held(json!(["client"]), None), Ok(()));
        assert_eq!(held(json!(["client", "more"]), None), refused_with(why));
        assert_eq!(held(json!(["client", "more"]), Some("client")), Ok(()));
        assert_eq!(held(json!(["more", "client"]), Some("client")), Ok(()));
        assert_eq!(held(json!(["more"]), None), refused_with(why));
        assert_eq!(
            held(json!(["more", "other"]), Some("client")),
            refused_with(why)
        );
        // An entry that is no text counts in the list and is never the client.
        assert_eq!(held(json!(["client", 5]), None), refused_with(why));
        assert_eq!(held(json!(["client", null]), Some("client")), Ok(()));
        assert_eq!(held(json!([5]), None), refused_with(why));
        for aud in [json!(5), json!(null), json!({ "client": 1 }), json!(true)] {
            assert_eq!(held(aud.clone(), None), refused_with(why), "{aud}");
        }
        let missing = only(json!({ "iss": "https://issuer", "exp": NOW }));
        assert_eq!(check(&missing, NOW), refused_with(why));
    }

    #[test]
    fn azp_that_is_there_must_be_the_client_id_as_text() {
        let why = "its azp is not the client id";
        assert_eq!(check(&claims(json!({ "azp": "client" })), NOW), Ok(()));
        for azp in [json!("other"), json!(null), json!(5), json!(["client"])] {
            let held = claims(json!({ "azp": azp }));
            assert_eq!(check(&held, NOW), refused_with(why), "{azp}");
        }
    }

    #[test]
    fn exp_is_needed_and_a_number_and_a_wrong_type_is_refused() {
        let not_a_number = "a time claim is not a number of seconds";
        let missing = only(json!({ "iss": "https://issuer", "aud": "client" }));
        assert_eq!(check(&missing, NOW), refused_with("it has no exp"));
        for exp in [
            json!("1800000000"),
            json!(null),
            json!(true),
            json!([1]),
            json!({}),
        ] {
            let held = claims(json!({ "exp": exp }));
            assert_eq!(check(&held, NOW), refused_with(not_a_number), "{exp}");
        }
        // A fraction is its whole seconds; a number past `i64` is the farthest time.
        let fraction = claims(json!({ "exp": (NOW as f64) + 0.9 }));
        assert_eq!(check(&fraction, NOW + CLOCK_SKEW), Ok(()));
        assert_eq!(
            check(&fraction, NOW + CLOCK_SKEW + 1),
            refused_with("it has expired")
        );
        let farthest = only(
            json!({ "iss": "https://issuer", "aud": "client", "exp": 18_446_744_073_709_551_615_u64 }),
        );
        assert_eq!(check(&farthest, NOW), Ok(()));
        // A negative one is long past.
        let negative = claims(json!({ "exp": -5 }));
        assert_eq!(check(&negative, NOW), refused_with("it has expired"));
    }

    #[test]
    fn nbf_and_iat_of_the_wrong_type_are_refused_and_null_is_not_absent() {
        let not_a_number = "a time claim is not a number of seconds";
        for name in ["nbf", "iat"] {
            for value in [json!("1"), json!(null), json!(false), json!([])] {
                let held = claims(json!({ name: value }));
                assert_eq!(
                    check(&held, NOW),
                    refused_with(not_a_number),
                    "{name} {value}"
                );
            }
        }
    }

    #[test]
    fn a_nonce_is_compared_as_text_and_only_when_one_was_sent() {
        let sent = Secret::from_text("abc".to_owned());
        let expected = Expected {
            issuer: "https://issuer",
            client_id: "client",
            groups_claim: GroupsClaim::Read("groups"),
            nonce: Some(&sent),
        };
        let why = "its nonce is not the one sent";
        assert_eq!(
            check_claims(&claims(json!({ "nonce": "abc" })), &expected, NOW),
            Ok(())
        );
        for nonce in [
            json!("abd"),
            json!(""),
            json!(5),
            json!(null),
            json!(["abc"]),
        ] {
            let held = claims(json!({ "nonce": nonce }));
            assert_eq!(
                check_claims(&held, &expected, NOW),
                refused_with(why),
                "{nonce}"
            );
        }
        assert_eq!(
            check_claims(&claims(json!({})), &expected, NOW),
            refused_with(why)
        );
        // Asked for none (a renewal), one of any type is ignored.
        assert_eq!(check(&claims(json!({ "nonce": 5 })), NOW), Ok(()));
    }

    #[test]
    fn claims_the_platform_does_not_read_are_ignored() {
        let held = claims(json!({
            "acr": 1, "amr": ["pwd"], "custom": { "a": [null] }, "at_hash": 7, "locale": null,
        }));
        assert_eq!(check(&held, NOW), Ok(()));
    }

    /// What a token's payload gives the platform, once it holds.
    #[expect(
        clippy::needless_pass_by_value,
        reason = "a test helper called with a json! literal at every site"
    )]
    fn read_of(payload: Value, groups_claim: &str) -> Result<Claims, Refused> {
        let expected = Expected {
            issuer: "https://issuer",
            client_id: "client",
            groups_claim: GroupsClaim::Read(groups_claim),
            nonce: None,
        };
        let (keys, token) = signed(&payload);
        verify(&token, &keys, &expected, NOW)
    }

    fn payload(extra: Value) -> Value {
        Value::Object(claims_map(extra))
    }

    #[test]
    fn a_claim_that_is_not_read_has_no_bound_and_no_state() {
        let expected = Expected {
            issuer: "https://issuer",
            client_id: "client",
            groups_claim: GroupsClaim::NotRead,
            nonce: None,
        };
        // Past every bound of a claim that is read: too many Groups, one too
        // long, and the overage marker; none of it counts when it is not read.
        let many: Vec<String> = (0..=MAX_GROUPS).map(|n| format!("g{n}")).collect();
        for claim in [
            json!(many),
            json!(["x".repeat(MAX_CLAIM_BYTES + 1)]),
            json!(5),
            json!(null),
        ] {
            let (keys, token) = signed(&payload(
                json!({ "sub": "u1", "groups": claim, "hasgroups": true }),
            ));
            let got = verify(&token, &keys, &expected, NOW).expect("taken");
            assert_eq!(got.groups, Vec::<String>::new());
            assert_eq!(got.groups_read, GroupsRead::Absent);
        }
        // Read, the same claim of too many Groups fails the sign-in.
        assert!(read_of(payload(json!({ "sub": "u1", "groups": many })), "groups").is_err());
    }

    #[test]
    fn sub_is_text_of_a_user_id_and_name_and_email_are_short_text_or_nothing() {
        let why = Refused::Invalid("its sub is missing, empty or too long");
        for sub in [json!(5), json!(null), json!(""), json!("x".repeat(300))] {
            let got = read_of(payload(json!({ "sub": sub })), "groups");
            assert_eq!(got.err(), Some(why), "{sub}");
        }
        assert_eq!(read_of(payload(json!({})), "groups").err(), Some(why));
        let got = read_of(
            payload(json!({ "sub": "u1", "name": 5, "email": "x".repeat(300) })),
            "groups",
        )
        .expect("taken");
        assert_eq!((got.name, got.email), (None, None));
        let got = read_of(
            payload(json!({ "sub": "u1", "name": "Ada", "email": "ada@example.test" })),
            "groups",
        )
        .expect("taken");
        assert_eq!(got.name.as_deref(), Some("Ada"));
        assert_eq!(got.email.as_deref(), Some("ada@example.test"));
    }

    #[test]
    fn the_groups_claim_is_text_or_a_list_of_text_and_anything_else_is_no_groups() {
        let groups = |value: Value| {
            read_of(payload(json!({ "sub": "u1", "groups": value })), "groups")
                .map(|claims| claims.groups)
        };
        assert_eq!(groups(json!("a")), Ok(vec!["a".to_owned()]));
        assert_eq!(
            groups(json!([" a ", "b", "", "a", "  "])),
            Ok(vec!["a".to_owned(), "b".to_owned()])
        );
        for other in [
            json!(5),
            json!(null),
            json!({ "a": 1 }),
            json!(["a", 5]),
            json!([null]),
        ] {
            assert_eq!(groups(other.clone()), Ok(Vec::new()), "{other}");
        }
        assert_eq!(
            groups(json!(["x".repeat(257)])),
            Err(Refused::Invalid("a Group is longer than 256 bytes"))
        );
        let many: Vec<String> = (0..=1000).map(|n| format!("g{n}")).collect();
        assert_eq!(
            groups(json!(many)),
            Err(Refused::Invalid("there are more than 1,000 Groups"))
        );
        let none = read_of(payload(json!({ "sub": "u1" })), "groups").expect("taken");
        assert!(none.groups.is_empty());
    }

    #[test]
    fn the_groups_claim_may_have_any_name_even_a_registered_one() {
        let got = read_of(
            payload(json!({ "sub": "u1", "roles": ["a", "b"] })),
            "roles",
        )
        .expect("taken");
        assert_eq!(got.groups, ["a", "b"]);
        // Named `sub`, it is the subject's text, as one Group.
        let got = read_of(payload(json!({ "sub": "u1" })), "sub").expect("taken");
        assert_eq!(got.groups, ["u1"]);
        let got = read_of(
            payload(json!({ "sub": "u1", "https://x/groups": "g" })),
            "https://x/groups",
        )
        .expect("taken");
        assert_eq!(got.groups, ["g"]);
    }

    #[test]
    fn a_payload_that_is_not_an_object_is_refused_after_the_signature() {
        for body in [json!([1]), json!("text"), json!(null), json!(5)] {
            let (keys, token) = signed(&body);
            let expected = Expected {
                issuer: "https://issuer",
                client_id: "client",
                groups_claim: GroupsClaim::Read("groups"),
                nonce: None,
            };
            assert_eq!(
                verify(&token, &keys, &expected, NOW).err(),
                Some(Refused::Invalid("its claims cannot be read")),
                "{body}"
            );
        }
    }

    fn expected_of_the_tests() -> Expected<'static> {
        Expected {
            issuer: "https://issuer",
            client_id: "client",
            groups_claim: GroupsClaim::Read("groups"),
            nonce: None,
        }
    }

    #[test]
    fn the_header_is_judged_as_before() {
        let body = payload(json!({ "sub": "u1" }));
        let verdict = |header: Value| {
            let (keys, token) = signed_with(&header, &body);
            verify(&token, &keys, &expected_of_the_tests(), NOW).err()
        };
        assert_eq!(verdict(json!({ "alg": "ES256", "kid": "k1" })), None);
        // No `kid`: the one key of its type.
        assert_eq!(verdict(json!({ "alg": "ES256" })), None);
        // Unknown members are ignored.
        assert_eq!(
            verdict(json!({ "alg": "ES256", "kid": "k1", "typ": "JWT", "x": 1 })),
            None
        );
        let not_signed = Some(Refused::Invalid("it is not signed with RS256 or ES256"));
        for alg in [
            json!("none"),
            json!("HS256"),
            json!(5),
            json!(null),
            json!("es256"),
        ] {
            assert_eq!(
                verdict(json!({ "alg": alg, "kid": "k1" })),
                not_signed,
                "{alg}"
            );
        }
        assert_eq!(verdict(json!({ "kid": "k1" })), not_signed);
        let crit = Some(Refused::Invalid(
            "its header has extensions the platform does not know",
        ));
        for value in [json!(["exp"]), json!(null), json!(5), json!([])] {
            assert_eq!(
                verdict(json!({ "alg": "ES256", "kid": "k1", "crit": value })),
                crit
            );
        }
        let not_text = Some(Refused::Invalid("its kid is not text"));
        for kid in [json!(5), json!(null), json!(["k1"])] {
            assert_eq!(
                verdict(json!({ "alg": "ES256", "kid": kid })),
                not_text,
                "{kid}"
            );
        }
        assert_eq!(
            verdict(json!({ "alg": "ES256", "kid": "other" })),
            Some(Refused::UnknownKey)
        );
    }

    #[test]
    fn a_header_that_is_no_object_cannot_be_read() {
        let body = payload(json!({ "sub": "u1" }));
        for header in [json!([{ "alg": "ES256" }]), json!("ES256"), json!(null)] {
            let (keys, token) = signed_with(&header, &body);
            assert_eq!(
                verify(&token, &keys, &expected_of_the_tests(), NOW).err(),
                Some(Refused::Invalid("its header cannot be read")),
                "{header}"
            );
        }
    }

    #[expect(
        clippy::needless_pass_by_value,
        reason = "a test helper called with a json! literal at every site"
    )]
    fn jwks_of(keys: Value) -> Option<Keys> {
        Keys::read(json!({ "keys": keys }).to_string().as_bytes())
    }

    #[test]
    fn a_key_set_is_an_object_with_a_list_of_keys_and_only_usable_keys_are_kept() {
        for not_a_set in [
            json!([]),
            json!("x"),
            json!(null),
            json!({}),
            json!({ "keys": {} }),
        ] {
            assert!(
                Keys::read(not_a_set.to_string().as_bytes()).is_none(),
                "{not_a_set}"
            );
        }
        assert!(Keys::read(b"not json").is_none());
        assert!(jwks_of(json!([])).is_some_and(|keys| keys.0.is_empty()));
        let x = URL_SAFE_NO_PAD.encode([1_u8; 32]);
        let ec = |extra: Value| {
            let mut key = json!({ "kty": "EC", "crv": "P-256", "x": x, "y": x });
            if let (Value::Object(key), Value::Object(extra)) = (&mut key, extra) {
                key.extend(extra);
            }
            key
        };
        let set = jwks_of(json!([
            ec(json!({ "kid": "usable" })),
            ec(json!({ "use": "enc" })),
            ec(json!({ "use": 5 })),
            ec(json!({ "use": null })),
            ec(json!({ "crv": "P-384" })),
            ec(json!({ "crv": 5 })),
            ec(json!({ "x": 5 })),
            ec(json!({ "x": "***" })),
            ec(json!({ "y": URL_SAFE_NO_PAD.encode([1_u8; 31]) })),
            ec(json!({ "kty": "oct" })),
            ec(json!({ "kty": 5 })),
            "not an object",
            ec(json!({ "use": "sig", "kid": 5, "alg": "x".repeat(300) })),
        ]))
        .expect("a set");
        let kids: Vec<Option<&str>> = set.0.iter().map(|k| k.kid.as_deref()).collect();
        assert_eq!(kids, [Some("usable"), None]);
        assert!(set.0.iter().all(|k| k.alg.is_none()));
        let rsa = jwks_of(json!([{ "kty": "RSA", "n": "AQAB", "e": "AQAB" },
                                 { "kty": "RSA", "n": "AQAB" }]))
        .expect("a set");
        assert_eq!(rsa.0.len(), 1);
        let many: Vec<Value> = (0..150)
            .map(|n| ec(json!({ "kid": format!("k{n}") })))
            .collect();
        assert_eq!(
            jwks_of(json!(many)).expect("a set").0.len(),
            super::MAX_KEYS
        );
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
        signed_with(&json!({ "alg": "ES256", "kid": "k1" }), claims)
    }

    /// The same, with the header as given.
    fn signed_with(header: &Value, claims: &Value) -> (Keys, String) {
        signed_raw(header.to_string().as_bytes(), claims.to_string().as_bytes())
    }

    /// The same, with the header's and the claims' bytes as given (what
    /// `json!` cannot write: a number past a float, bytes that are no UTF-8).
    fn signed_raw(header: &[u8], claims: &[u8]) -> (Keys, String) {
        signed_segments(
            &URL_SAFE_NO_PAD.encode(header),
            &URL_SAFE_NO_PAD.encode(claims),
        )
    }

    /// The same, with the header's and the claims' segments written as given
    /// (padded, of another alphabet) and signed as they are.
    fn signed_segments(header: &str, payload: &str) -> (Keys, String) {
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
        let keys = Keys::read(jwks.to_string().as_bytes()).expect("a JWKS");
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
            groups_claim: GroupsClaim::Read("groups"),
            nonce: None,
        };
        assert!(verify(&token, &keys, &expected, NOW).is_ok());
        assert_eq!(
            verify(&token, &keys, &expected, NOW + CLOCK_SKEW + 1).err(),
            Some(Refused::Invalid("it has expired"))
        );
    }

    /// Members that are no JSON (a number past a float, bytes that are no
    /// UTF-8, a lone surrogate, nesting deeper than 128): the reader before
    /// the typed one (`serde_json::Value`) refused the whole text, and a
    /// derived reader skips a member it does not name without looking.
    fn not_json() -> Vec<(&'static str, Vec<u8>)> {
        let mut deep = vec![b'['; 200];
        deep.extend(vec![b']'; 200]);
        vec![
            ("past a float", b"1e400".to_vec()),
            ("no UTF-8", b"\"\xff\"".to_vec()),
            ("a lone surrogate", br#""\ud800""#.to_vec()),
            ("deeper than 128", deep),
        ]
    }

    /// `start` (an object's text without its closing brace), a member `x`
    /// holding `inner`, and the brace.
    fn with_member(start: &str, inner: &[u8]) -> Vec<u8> {
        let mut text = start.as_bytes().to_vec();
        text.extend_from_slice(br#","x":"#);
        text.extend_from_slice(inner);
        text.push(b'}');
        text
    }

    #[test]
    fn a_member_that_is_no_json_is_refused_where_the_platform_ignores_it() {
        let claims = format!(r#"{{"iss":"https://issuer","aud":"client","exp":{NOW},"sub":"u1""#);
        let expired = format!(
            r#"{{"iss":"https://issuer","aud":"client","exp":{},"sub":"u1""#,
            NOW - 1000
        );
        let header = r#"{"alg":"ES256","kid":"k1""#;
        let good_claims = format!("{claims}}}");
        let good_header = format!("{header}}}");
        let (keys, token) = signed_raw(good_header.as_bytes(), good_claims.as_bytes());
        assert!(verify(&token, &keys, &expected_of_the_tests(), NOW).is_ok());
        for (what, inner) in not_json() {
            let (keys, token) = signed_raw(&with_member(header, &inner), good_claims.as_bytes());
            assert_eq!(
                verify(&token, &keys, &expected_of_the_tests(), NOW).err(),
                Some(Refused::Invalid("its header cannot be read")),
                "header, {what}"
            );
            // The claims are read whole before any of them is judged: an
            // expired token whose claims cannot be read says so.
            for start in [&claims, &expired] {
                let (keys, token) = signed_raw(good_header.as_bytes(), &with_member(start, &inner));
                assert_eq!(
                    verify(&token, &keys, &expected_of_the_tests(), NOW).err(),
                    Some(Refused::Invalid("its claims cannot be read")),
                    "claims, {what}"
                );
            }
            let x = URL_SAFE_NO_PAD.encode([1_u8; 32]);
            let key = format!(r#"{{"kty":"EC","crv":"P-256","x":"{x}","y":"{x}""#);
            let set = format!(r#"{{"keys":[{key}}}]"#);
            assert!(
                Keys::read(&with_member(&set, &inner)).is_none(),
                "set, {what}"
            );
            let mut in_a_key = br#"{"keys":["#.to_vec();
            in_a_key.extend(with_member(&key, &inner));
            in_a_key.extend_from_slice(b"]}");
            assert!(Keys::read(&in_a_key).is_none(), "key, {what}");
        }
    }

    #[test]
    fn a_member_given_twice_is_refused() {
        let body = payload(json!({ "sub": "u1" })).to_string();
        let twice_alg = br#"{"alg":"HS256","alg":"ES256","kid":"k1"}"#;
        let (keys, token) = signed_raw(twice_alg, body.as_bytes());
        assert_eq!(
            verify(&token, &keys, &expected_of_the_tests(), NOW).err(),
            Some(Refused::Invalid("its header cannot be read"))
        );
        let twice_iss = format!(
            r#"{{"iss":"https://other","iss":"https://issuer","aud":"client","exp":{NOW},"sub":"u1"}}"#
        );
        let (keys, token) = signed_raw(
            json!({ "alg": "ES256", "kid": "k1" })
                .to_string()
                .as_bytes(),
            twice_iss.as_bytes(),
        );
        assert_eq!(
            verify(&token, &keys, &expected_of_the_tests(), NOW).err(),
            Some(Refused::Invalid("its claims cannot be read"))
        );
        let x = URL_SAFE_NO_PAD.encode([1_u8; 32]);
        let key =
            format!(r#"{{"kty":"EC","crv":"P-256","x":"{x}","y":"{x}","kid":"a","kid":"b"}}"#);
        let set = Keys::read(format!(r#"{{"keys":[{key}]}}"#).as_bytes()).expect("a set");
        assert!(set.0.is_empty(), "a key with a member twice is not used");
        assert!(Keys::read(br#"{"keys":[],"keys":[]}"#).is_none());
    }

    #[test]
    fn the_compact_form_is_judged_as_before() {
        let body = payload(json!({ "sub": "u1" })).to_string();
        let header = json!({ "alg": "ES256", "kid": "k1" }).to_string();
        let (keys, token) = signed_raw(header.as_bytes(), body.as_bytes());
        let verdict = |token: &str| verify(token, &keys, &expected_of_the_tests(), NOW).err();
        assert_eq!(verdict(&token), None);
        let mut parts = token.split('.');
        let (h, p, s) = (
            parts.next().expect("a header"),
            parts.next().expect("claims"),
            parts.next().expect("a signature"),
        );
        let not_signed = Some(Refused::Invalid("it is not a signed token"));
        for form in [
            String::new(),
            h.to_owned(),
            format!("{h}.{p}"),
            format!("{h}.{p}.{s}.{s}"),
            format!("{h}.{p}.{s}."),
        ] {
            assert_eq!(verdict(&form), not_signed, "{form}");
        }
        let unreadable = Some(Refused::Invalid("its signature cannot be read"));
        for signature in [
            format!("{s}=="),
            format!("+{}", s.chars().skip(1).collect::<String>()),
            "*".into(),
        ] {
            assert_eq!(verdict(&format!("{h}.{p}.{signature}")), unreadable);
        }
        let not_verified = Some(Refused::Invalid("its signature does not verify"));
        assert_eq!(verdict(&format!("{h}.{p}.")), not_verified);
        let other = URL_SAFE_NO_PAD.encode(payload(json!({ "sub": "u2" })).to_string());
        assert_eq!(verdict(&format!("{h}.{other}.{s}")), not_verified);
        // A padded header cannot be read; padded claims, signed as they are,
        // verify and cannot be read.
        let padded_header = base64::engine::general_purpose::URL_SAFE.encode(&header);
        assert!(padded_header.ends_with('='));
        assert_eq!(
            verdict(&format!("{padded_header}.{p}.{s}")),
            Some(Refused::Invalid("its header cannot be read"))
        );
        let padded_body = ["", " ", "  "]
            .iter()
            .map(|space| base64::engine::general_purpose::URL_SAFE.encode(format!("{body}{space}")))
            .find(|text| text.ends_with('='))
            .expect("one of three lengths is padded");
        let (keys, token) = signed_segments(&URL_SAFE_NO_PAD.encode(&header), &padded_body);
        assert_eq!(
            verify(&token, &keys, &expected_of_the_tests(), NOW).err(),
            Some(Refused::Invalid("its claims cannot be read"))
        );
    }

    #[test]
    fn only_rs256_and_es256_by_their_exact_names_are_taken() {
        let body = payload(json!({ "sub": "u1" }));
        let verdict = |header: Value| {
            let (keys, token) = signed_with(&header, &body);
            verify(&token, &keys, &expected_of_the_tests(), NOW).err()
        };
        let not_signed = Some(Refused::Invalid("it is not signed with RS256 or ES256"));
        for alg in [
            "none", "None", "NONE", "nOnE", "", "HS256", "HS512", "RS384", "ES384", "PS256",
            "EdDSA", "ES256 ", " ES256", "Es256",
        ] {
            assert_eq!(
                verdict(json!({ "alg": alg, "kid": "k1" })),
                not_signed,
                "{alg}"
            );
        }
        // RS256 is a name taken, and no key of the provider's is an RSA key.
        assert_eq!(
            verdict(json!({ "alg": "RS256", "kid": "k1" })),
            Some(Refused::UnknownKey)
        );
        // `typ` is not judged, now as before.
        for typ in [json!("JWT"), json!("at+jwt"), json!(5), json!(null)] {
            assert_eq!(
                verdict(json!({ "alg": "ES256", "kid": "k1", "typ": typ })),
                None
            );
        }
    }
}
