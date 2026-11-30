//! A sign-in under way, between step 2 and step 3 (blackbox/CONTRACT.md,
//! "Sign-in and sessions: The way through sign-in"): **the platform keeps
//! nothing of it.** What the callback needs travels in the `state` sent to
//! the identity provider, which brings it back:
//!
//! - when it began (whole seconds since 1970), so that the 10 minutes are
//!   checked from what is sealed;
//! - a seed of 256 random bits, from which the `nonce` and the PKCE
//!   verifier are derived (each the SHA-256 of a label of its own and the
//!   seed): neither can be had from the other, nor from the `state`
//!   without the key;
//! - the `state` of step 1 (at most [`MAX_STEP_ONE_STATE`] bytes), the
//!   Application's name (a DNS label, at most 63 bytes), and `next` (at
//!   most [`MAX_NEXT`] bytes).
//!
//! In a fixed layout, no field names: `began (8, big-endian) || seed (32)
//! || length (1) || state || length (1) || name || next`. It is sealed
//! (crate::credentials::seal, the key of [`Use::SignInState`], made from the
//! installation's key with its own HKDF salt) with the SHA-256 of the sign-in
//! address's cookie as the associated data, so it opens only in the
//! browser that began it, and nobody without the key can read one or make
//! one. Sealed and in base64url, a sign-in of a 43-byte step-1 `state`, a
//! name of 6 bytes and a `next` of `/` is a `state` of 162 characters.
//!
//! A sign-in of the tool under way (crate::oidc::tool) is carried the same
//! way, sealed with a key of its own ([`Use::ToolSignInState`]) and
//! marked `t.` before its base64url, in the layout `began (8) || seed (32)
//! || challenge (32) || port (2, big-endian, 0 for none) || machine` (at
//! most 64 bytes).
//!
//! So sign-ins begun and never finished, however many, take nothing of the
//! platform's; and one under way goes on across a start of the program with
//! the same installation's key. A `state` can be shown again within its 10
//! minutes, in its browser only: the provider's code it comes with is good
//! once.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sha2::{Digest, Sha256};

use std::time::Duration;

use crate::calendar::Timestamp;
use crate::credentials::key::{InstallationKey, KeyProblem};
use crate::credentials::seal::{Sealer, Use};
use crate::credentials::secret::Secret;
use crate::hidden::{Hidden, HiddenKey};
use crate::random;
use crate::registry::ApplicationName;

/// The longest `state` of step 1 taken, in bytes.
pub const MAX_STEP_ONE_STATE: usize = 128;

/// The longest `next` carried through the provider, in bytes; a longer one
/// is `/`.
pub const MAX_NEXT: usize = 1024;

/// How long a sign-in may stay under way.
pub const MAX_AGE: Duration = Duration::from_secs(10 * 60);

/// A clock this much behind the one that sealed a `state` still takes it.
const CLOCK_SKEW: Duration = Duration::from_secs(60);

/// The longest sealed `state` read, as text: more than any this platform
/// makes.
const MAX_SEALED_TEXT: usize = 4096;

const SEED_BYTES: usize = 32;

/// What marks the `state` of a sign-in of the tool.
const TOOL_MARK: &str = "t.";

/// The longest machine's name carried, in bytes.
pub const MAX_MACHINE: usize = 64;

/// What the callback of a sign-in of the tool needs, opened.
pub struct ToolUnderWay {
    seed: HiddenKey<SEED_BYTES>,
    /// The challenge, decoded.
    pub challenge: [u8; 32],
    pub port: Option<u16>,
    pub machine: String,
}

impl ToolUnderWay {
    pub fn nonce(&self) -> Secret {
        nonce_of(self.seed.expose())
    }

    pub fn verifier(&self) -> Secret {
        verifier_of(self.seed.expose())
    }
}

/// A `state` opened: the sign-in of an Application, or of the tool.
pub enum Opened {
    Application(UnderWay),
    Tool(ToolUnderWay),
}

/// What the callback needs, opened.
pub struct UnderWay {
    seed: HiddenKey<SEED_BYTES>,
    /// The `state` of step 1.
    pub state: String,
    pub application: ApplicationName,
    pub next: String,
}

/// Why a `state` was not taken.
#[derive(Debug, thiserror::Error)]
pub enum NotTaken {
    /// It does not open in this browser: another browser's, changed, not
    /// one of the platform's.
    #[error("it does not open in this browser")]
    Unreadable,
    /// It opened, and was begun more than 10 minutes ago.
    #[error("it was begun more than 10 minutes ago")]
    TooOld,
    /// The platform's clock cannot be read: the age of the sign-in cannot be
    /// told, and that is the platform's failing, not the browser's.
    #[error("the platform's clock cannot be read")]
    NoClock,
}

/// What step 2 sends to the provider.
pub struct Begun {
    /// The sealed `state`.
    pub state: Secret,
    pub nonce: Secret,
    pub verifier: Secret,
}

fn derived(label: &[u8], seed: &[u8; SEED_BYTES]) -> Secret {
    let mut hash = Sha256::new();
    hash.update(label);
    hash.update(seed);
    Secret::from_text(URL_SAFE_NO_PAD.encode(hash.finalize()))
}

fn nonce_of(seed: &[u8; SEED_BYTES]) -> Secret {
    derived(b"vm: the nonce of a sign-in\0", seed)
}

fn verifier_of(seed: &[u8; SEED_BYTES]) -> Secret {
    derived(b"vm: the PKCE verifier of a sign-in\0", seed)
}

/// Now; `None` when the clock cannot be read, and the caller then refuses
/// (a sign-in is never begun or judged at the time 0).
fn now() -> Option<Timestamp> {
    Timestamp::now().ok()
}

/// When a sign-in began, as the layouts hold it: whole seconds since 1970 (8
/// bytes, big-endian, written and read where each layout is).
fn began_seconds(began: Timestamp) -> u64 {
    u64::try_from(began.unix_seconds()).unwrap_or_default()
}

/// [`began_seconds`] read back. A word past what an `i64` of seconds holds is
/// the farthest time there is, which is after any clock plus the skew: the
/// state is too old, as it always was.
fn began_of(word: u64) -> Timestamp {
    Timestamp::from_unix_seconds(i64::try_from(word).unwrap_or(i64::MAX))
}

impl UnderWay {
    pub fn nonce(&self) -> Secret {
        nonce_of(self.seed.expose())
    }

    pub fn verifier(&self) -> Secret {
        verifier_of(self.seed.expose())
    }
}

/// Seals and opens the `state` of sign-ins under way.
pub struct States {
    sealer: Sealer,
    tool: Sealer,
}

impl States {
    /// The error is a message for the operator.
    pub fn new(key: &InstallationKey) -> Result<Self, KeyProblem> {
        Ok(Self {
            sealer: Sealer::new(key, Use::SignInState)?,
            tool: Sealer::new(key, Use::ToolSignInState)?,
        })
    }

    /// A sign-in of the tool begun now in the browser whose
    /// sign-in-address cookie has the SHA-256 `browser`. `None` when the
    /// operating system gives no randomness, or the machine's name is
    /// longer than [`MAX_MACHINE`] (the caller has checked it).
    pub fn begin_tool(
        &self,
        browser: &[u8; 32],
        challenge: &[u8; 32],
        port: Option<u16>,
        machine: &str,
    ) -> Option<Begun> {
        self.begin_tool_at(now(), browser, challenge, port, machine)
    }

    /// [`States::begin_tool`] at `now` (`None`: the clock could not be
    /// read, and nothing is begun).
    fn begin_tool_at(
        &self,
        now: Option<Timestamp>,
        browser: &[u8; 32],
        challenge: &[u8; 32],
        port: Option<u16>,
        machine: &str,
    ) -> Option<Begun> {
        if machine.len() > MAX_MACHINE {
            return None;
        }
        let seed: HiddenKey<SEED_BYTES> = Hidden::new(random::bytes::<SEED_BYTES>().ok()?);
        let (nonce, verifier) = (nonce_of(seed.expose()), verifier_of(seed.expose()));
        let plain = ToolLayout {
            began: now?,
            seed,
            challenge: *challenge,
            port: port.unwrap_or(0),
            machine,
        }
        .write();
        let sealed = self.tool.seal_bytes(plain, browser)?;
        Some(Begun {
            state: Secret::from_text(format!("{TOOL_MARK}{}", URL_SAFE_NO_PAD.encode(sealed))),
            nonce,
            verifier,
        })
    }

    /// A sign-in begun now in the browser whose sign-in-address cookie
    /// has the SHA-256 `browser`. `None` when the operating system gives no
    /// randomness, or a part is longer than its bound (the caller has
    /// checked them).
    pub fn begin(
        &self,
        browser: &[u8; 32],
        state: &str,
        application: &ApplicationName,
        next: &str,
    ) -> Option<Begun> {
        self.begin_at(now(), browser, state, application, next)
    }

    /// [`States::begin`] at `now` (`None`: the clock could not be read, and
    /// nothing is begun).
    fn begin_at(
        &self,
        now: Option<Timestamp>,
        browser: &[u8; 32],
        state: &str,
        application: &ApplicationName,
        next: &str,
    ) -> Option<Begun> {
        if state.len() > MAX_STEP_ONE_STATE || next.len() > MAX_NEXT {
            return None;
        }
        let seed: HiddenKey<SEED_BYTES> = Hidden::new(random::bytes::<SEED_BYTES>().ok()?);
        let (nonce, verifier) = (nonce_of(seed.expose()), verifier_of(seed.expose()));
        let plain = ApplicationLayout {
            began: now?,
            seed,
            state,
            application: application.as_str(),
            next,
        }
        .write()?;
        let sealed = self.sealer.seal_bytes(plain, browser)?;
        Some(Begun {
            state: Secret::from_text(URL_SAFE_NO_PAD.encode(sealed)),
            nonce,
            verifier,
        })
    }

    /// The sign-in a `state` holds, in the browser whose sign-in-address
    /// cookie has the SHA-256 `browser` (`None`: it has none).
    pub fn open(&self, text: &str, browser: Option<&[u8; 32]>) -> Result<Opened, NotTaken> {
        self.open_at(now(), text, browser)
    }

    /// [`States::open`] at `now` (`None`: the clock could not be read, which
    /// is [`NotTaken::NoClock`] once the `state` has opened).
    fn open_at(
        &self,
        now: Option<Timestamp>,
        text: &str,
        browser: Option<&[u8; 32]>,
    ) -> Result<Opened, NotTaken> {
        let browser = browser.ok_or(NotTaken::Unreadable)?;
        if text.len() > MAX_SEALED_TEXT {
            return Err(NotTaken::Unreadable);
        }
        let (sealer, encoded, tool) = match text.strip_prefix(TOOL_MARK) {
            Some(rest) => (&self.tool, rest, true),
            None => (&self.sealer, text, false),
        };
        let sealed = URL_SAFE_NO_PAD
            .decode(encoded)
            .map_err(|_| NotTaken::Unreadable)?;
        let plain = sealer
            .open_bytes(&sealed, browser)
            .ok_or(NotTaken::Unreadable)?;
        let (began, opened) = if tool {
            let layout = ToolLayout::read(&plain).ok_or(NotTaken::Unreadable)?;
            (layout.began, Opened::Tool(layout.into_under_way()))
        } else {
            let layout = ApplicationLayout::read(&plain).ok_or(NotTaken::Unreadable)?;
            let began = layout.began;
            let under_way = layout.into_under_way().ok_or(NotTaken::Unreadable)?;
            (began, Opened::Application(under_way))
        };
        // Whole seconds, as the age always was judged: a state of 600 s and
        // 999 ms is not yet too old.
        let now = Timestamp::from_unix_seconds(now.ok_or(NotTaken::NoClock)?.unix_seconds());
        let too_old = began.until(now).is_some_and(|age| age > MAX_AGE)
            || now.plus(CLOCK_SKEW).is_none_or(|latest| began > latest);
        if too_old {
            return Err(NotTaken::TooOld);
        }
        Ok(opened)
    }
}

/// The layout of a sign-in of an Application, the one place it is written
/// and read: `began (8, big-endian) || seed (32) || length (1) || state ||
/// length (1) || name || next`. `T` is the text's type: borrowed where it is
/// written, owned where it is read back.
struct ApplicationLayout<T> {
    began: Timestamp,
    seed: HiddenKey<SEED_BYTES>,
    state: T,
    application: T,
    next: T,
}

impl<T: AsRef<str>> ApplicationLayout<T> {
    /// The bytes; `None` when a length does not fit its byte.
    fn write(&self) -> Option<Vec<u8>> {
        let (state, application, next) = (
            self.state.as_ref(),
            self.application.as_ref(),
            self.next.as_ref(),
        );
        let state_length = u8::try_from(state.len()).ok()?;
        let name_length = u8::try_from(application.len()).ok()?;
        let mut plain =
            Vec::with_capacity(8 + SEED_BYTES + 2 + state.len() + application.len() + next.len());
        plain.extend_from_slice(&began_seconds(self.began).to_be_bytes());
        plain.extend_from_slice(self.seed.expose());
        plain.push(state_length);
        plain.extend_from_slice(state.as_bytes());
        plain.push(name_length);
        plain.extend_from_slice(application.as_bytes());
        plain.extend_from_slice(next.as_bytes());
        Some(plain)
    }
}

impl ApplicationLayout<String> {
    /// The layout read back; `None` when it is not one (which a sealed value
    /// that opened never is, unless the key is shared with another layout).
    fn read(plain: &[u8]) -> Option<Self> {
        let (began, rest) = plain.split_first_chunk::<8>()?;
        let (seed, rest) = rest.split_first_chunk::<SEED_BYTES>()?;
        let (state_length, rest) = rest.split_first()?;
        let (state, rest) = rest.split_at_checked(usize::from(*state_length))?;
        let (name_length, rest) = rest.split_first()?;
        let (application, next) = rest.split_at_checked(usize::from(*name_length))?;
        // Owned text out of the opened bytes: once a callback, each bounded.
        Some(Self {
            began: began_of(u64::from_be_bytes(*began)),
            seed: Hidden::new(*seed),
            state: String::from_utf8(state.to_vec()).ok()?,
            application: String::from_utf8(application.to_vec()).ok()?,
            next: String::from_utf8(next.to_vec()).ok()?,
        })
    }

    /// The sealed text's name is made the type here, once: a name that
    /// fails the rule is a state that does not read.
    fn into_under_way(self) -> Option<UnderWay> {
        Some(UnderWay {
            seed: self.seed,
            state: self.state,
            application: ApplicationName::shaped(&self.application).ok()?,
            next: self.next,
        })
    }
}

/// The layout of a sign-in of the tool, the one place it is written and
/// read: `began (8) || seed (32) || challenge (32) || port (2, big-endian,
/// 0 for none) || machine`.
struct ToolLayout<T> {
    began: Timestamp,
    seed: HiddenKey<SEED_BYTES>,
    challenge: [u8; 32],
    port: u16,
    machine: T,
}

impl<T: AsRef<str>> ToolLayout<T> {
    fn write(&self) -> Vec<u8> {
        let machine = self.machine.as_ref();
        let mut plain = Vec::with_capacity(8 + SEED_BYTES + 32 + 2 + machine.len());
        plain.extend_from_slice(&began_seconds(self.began).to_be_bytes());
        plain.extend_from_slice(self.seed.expose());
        plain.extend_from_slice(&self.challenge);
        plain.extend_from_slice(&self.port.to_be_bytes());
        plain.extend_from_slice(machine.as_bytes());
        plain
    }
}

impl ToolLayout<String> {
    fn read(plain: &[u8]) -> Option<Self> {
        let (began, rest) = plain.split_first_chunk::<8>()?;
        let (seed, rest) = rest.split_first_chunk::<SEED_BYTES>()?;
        let (challenge, rest) = rest.split_first_chunk::<32>()?;
        let (port, machine) = rest.split_first_chunk::<2>()?;
        // Owned text out of the opened bytes: once a callback, at most 64.
        Some(Self {
            began: began_of(u64::from_be_bytes(*began)),
            seed: Hidden::new(*seed),
            challenge: *challenge,
            port: u16::from_be_bytes(*port),
            machine: String::from_utf8(machine.to_vec()).ok()?,
        })
    }

    fn into_under_way(self) -> ToolUnderWay {
        ToolUnderWay {
            seed: self.seed,
            challenge: self.challenge,
            port: (self.port != 0).then_some(self.port),
            machine: self.machine,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{CLOCK_SKEW, MAX_AGE, NotTaken, Opened, States};
    use crate::calendar::Timestamp;

    /// The time `seconds` after the epoch.
    fn at(seconds: u64) -> Timestamp {
        Timestamp::from_unix_seconds(i64::try_from(seconds).unwrap_or_default())
    }
    use crate::credentials::key::InstallationKey;

    const BROWSER: [u8; 32] = [7; 32];
    const NOW: u64 = 1_800_000_000;

    fn states() -> States {
        let key = InstallationKey::random().expect("the operating system gives randomness");
        States::new(&key).expect("a key makes the sealers")
    }

    fn shop() -> crate::registry::ApplicationName {
        crate::registry::ApplicationName::new("shop").expect("a name")
    }

    fn begun(states: &States, now: u64) -> String {
        let begun = states
            .begin_at(Some(at(now)), &BROWSER, "s", &shop(), "/")
            .expect("a sign-in begins");
        begun.state.expose().to_owned()
    }

    #[test]
    fn the_age_is_judged_in_whole_seconds_and_a_word_past_i64_is_too_old() {
        let states = states();
        let state = begun(&states, NOW);
        let after = |micros: i64| {
            Timestamp::from_unix_micros(i64::try_from(NOW).unwrap_or(0) * 1_000_000 + micros)
        };
        let max = i64::try_from(MAX_AGE.as_micros()).unwrap_or(0);
        for (late, taken) in [(max, true), (max + 999_000, true), (max + 1_000_000, false)] {
            let opened = states.open_at(Some(after(late)), &state, Some(&BROWSER));
            assert_eq!(opened.is_ok(), taken, "{late} microseconds after");
            if !taken {
                assert!(matches!(opened, Err(NotTaken::TooOld)));
            }
        }
        let plain = application_bytes(u64::MAX, "s", "shop", "/");
        let sealed = states.sealer.seal_bytes(plain, &BROWSER).unwrap();
        let text = URL_SAFE_NO_PAD.encode(sealed);
        assert!(matches!(
            states.open_at(Some(at(NOW)), &text, Some(&BROWSER)),
            Err(NotTaken::TooOld)
        ));
    }

    #[test]
    fn no_clock_begins_nothing() {
        let states = states();
        assert!(states.begin_at(None, &BROWSER, "s", &shop(), "/").is_none());
        assert!(
            states
                .begin_tool_at(None, &BROWSER, &[1; 32], None, "machine")
                .is_none()
        );
    }

    #[test]
    fn no_clock_does_not_open_a_state_and_says_so() {
        let states = states();
        let state = begun(&states, NOW);
        assert!(matches!(
            states.open_at(None, &state, Some(&BROWSER)),
            Err(NotTaken::NoClock)
        ));
        // A state that does not open is still that, clock or none.
        assert!(matches!(
            states.open_at(None, "garbage", Some(&BROWSER)),
            Err(NotTaken::Unreadable)
        ));
    }

    #[test]
    fn a_state_opens_within_its_age_and_not_after() {
        let states = states();
        let state = begun(&states, NOW);
        assert!(matches!(
            states.open_at(Some(at(NOW + 5)), &state, Some(&BROWSER)),
            Ok(Opened::Application(_))
        ));
        assert!(matches!(
            states.open_at(
                Some(at(NOW + MAX_AGE.as_secs() + 1)),
                &state,
                Some(&BROWSER)
            ),
            Err(NotTaken::TooOld)
        ));
        assert!(matches!(
            states.open_at(
                Some(at(NOW - CLOCK_SKEW.as_secs() - 1)),
                &state,
                Some(&BROWSER)
            ),
            Err(NotTaken::TooOld)
        ));
    }

    use base64::Engine;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;

    const SEED: [u8; 32] = [3; 32];

    /// What the layout of a sign-in of an Application is, written out here
    /// byte by byte from the module's documentation: `began (8, big-endian)
    /// || seed (32) || length (1) || state || length (1) || name || next`.
    fn application_bytes(began: u64, state: &str, name: &str, next: &str) -> Vec<u8> {
        let mut plain = began.to_be_bytes().to_vec();
        plain.extend_from_slice(&SEED);
        plain.push(u8::try_from(state.len()).unwrap());
        plain.extend_from_slice(state.as_bytes());
        plain.push(u8::try_from(name.len()).unwrap());
        plain.extend_from_slice(name.as_bytes());
        plain.extend_from_slice(next.as_bytes());
        plain
    }

    /// `began (8) || seed (32) || challenge (32) || port (2, big-endian, 0
    /// for none) || machine`.
    fn tool_bytes(began: u64, challenge: &[u8; 32], port: u16, machine: &str) -> Vec<u8> {
        let mut plain = began.to_be_bytes().to_vec();
        plain.extend_from_slice(&SEED);
        plain.extend_from_slice(challenge);
        plain.extend_from_slice(&port.to_be_bytes());
        plain.extend_from_slice(machine.as_bytes());
        plain
    }

    /// Bytes laid out by the documented layout (what a program of an earlier
    /// version sealed into a `state` still in flight) open and read.
    #[test]
    fn a_state_sealed_as_the_layout_is_documented_is_read() {
        let states = states();
        let plain = application_bytes(NOW, "step-one", "shop", "/orders?x=1");
        let sealed = states.sealer.seal_bytes(plain, &BROWSER).unwrap();
        let text = URL_SAFE_NO_PAD.encode(sealed);
        match states.open_at(Some(at(NOW + 1)), &text, Some(&BROWSER)) {
            Ok(Opened::Application(under_way)) => {
                assert_eq!(under_way.state, "step-one");
                assert_eq!(under_way.application, shop());
                assert_eq!(under_way.next, "/orders?x=1");
                assert_eq!(under_way.nonce().expose(), super::nonce_of(&SEED).expose());
                assert_eq!(
                    under_way.verifier().expose(),
                    super::verifier_of(&SEED).expose()
                );
            }
            _ => panic!("the documented layout does not open"),
        }
        // Empty parts are parts too.
        let plain = application_bytes(NOW, "", "a", "");
        let sealed = states.sealer.seal_bytes(plain, &BROWSER).unwrap();
        let text = URL_SAFE_NO_PAD.encode(sealed);
        assert!(matches!(
            states.open_at(Some(at(NOW)), &text, Some(&BROWSER)),
            Ok(Opened::Application(_))
        ));
        // A layout that is cut short is not read.
        let mut plain = application_bytes(NOW, "step-one", "shop", "/");
        plain.truncate(40);
        let sealed = states.sealer.seal_bytes(plain, &BROWSER).unwrap();
        let text = URL_SAFE_NO_PAD.encode(sealed);
        assert!(matches!(
            states.open_at(Some(at(NOW)), &text, Some(&BROWSER)),
            Err(NotTaken::Unreadable)
        ));
    }

    #[test]
    fn a_state_of_the_tool_sealed_as_the_layout_is_documented_is_read() {
        let states = states();
        for (port, expected) in [(7777_u16, Some(7777_u16)), (0, None)] {
            let plain = tool_bytes(NOW, &[9; 32], port, "my laptop");
            let sealed = states.tool.seal_bytes(plain, &BROWSER).unwrap();
            let text = format!("t.{}", URL_SAFE_NO_PAD.encode(sealed));
            match states.open_at(Some(at(NOW + 1)), &text, Some(&BROWSER)) {
                Ok(Opened::Tool(under_way)) => {
                    assert_eq!(under_way.challenge, [9; 32]);
                    assert_eq!(under_way.port, expected);
                    assert_eq!(under_way.machine, "my laptop");
                    assert_eq!(under_way.nonce().expose(), super::nonce_of(&SEED).expose());
                }
                _ => panic!("the documented layout does not open"),
            }
        }
    }

    /// What is begun is laid out as documented: the bytes inside the seal.
    #[test]
    fn a_begun_state_is_laid_out_as_documented() {
        let states = states();
        let begun = states
            .begin_at(Some(at(NOW)), &BROWSER, "step-one", &shop(), "/orders")
            .unwrap();
        let sealed = URL_SAFE_NO_PAD.decode(begun.state.expose()).unwrap();
        let plain = states.sealer.open_bytes(&sealed, &BROWSER).unwrap();
        let mut seed = [0_u8; 32];
        seed.copy_from_slice(&plain[8..40]);
        let mut expected = application_bytes(NOW, "step-one", "shop", "/orders");
        expected[8..40].copy_from_slice(&seed);
        assert_eq!(plain, expected);
        assert_eq!(begun.nonce.expose(), super::nonce_of(&seed).expose());

        let begun = states
            .begin_tool_at(Some(at(NOW)), &BROWSER, &[5; 32], Some(4000), "box")
            .unwrap();
        let encoded = begun.state.expose().strip_prefix("t.").unwrap();
        let sealed = URL_SAFE_NO_PAD.decode(encoded).unwrap();
        let plain = states.tool.open_bytes(&sealed, &BROWSER).unwrap();
        seed.copy_from_slice(&plain[8..40]);
        let mut expected = tool_bytes(NOW, &[5; 32], 4000, "box");
        expected[8..40].copy_from_slice(&seed);
        assert_eq!(plain, expected);
        let begun = states
            .begin_tool_at(Some(at(NOW)), &BROWSER, &[5; 32], None, "box")
            .unwrap();
        let sealed = URL_SAFE_NO_PAD
            .decode(begun.state.expose().strip_prefix("t.").unwrap())
            .unwrap();
        let plain = states.tool.open_bytes(&sealed, &BROWSER).unwrap();
        assert_eq!(&plain[72..74], &[0, 0]);
    }
}
