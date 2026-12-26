//! Verified hosted Git source for Version fixtures (CONTRACT.md, "Every new
//! Version requires verified source", product decision #202).
//!
//! An ordinary test submits Versions through the explicit
//! [`crate::Api::send_version_verified`] (or an explicit verified body built
//! by [`verified_version_body`]) with a body that names a bundle, Declared
//! access and a fixture commit. Since #202 every new Version also needs the
//! Application's id and a receipt from a recorded built-in Git push for that
//! Application, commit and signed-in User. This module supplies that source
//! honestly, through the real source API:
//!
//! - [`FIXTURE_COMMITS`] are fifteen real commits in one linear history,
//!   carried by the precomputed per-commit reachable-history packs in
//!   `fixtures/verified-source.packs`;
//! - [`publish`] reads the Application's immutable id and current push tip,
//!   posts that commit's pack and commit to
//!   `POST /v1/applications/<name>/source` with a fresh request id, and
//!   returns the server's receipt;
//! - a receipt is cached on the rig [`crate::Platform`] (shared by its Vm
//!   restarts, gone when the platform is dropped), keyed by (Application name
//!   and immutable id, User, commit), because a receipt stays valid for
//!   further Version submissions with the same facts. A deleted and recreated
//!   Application has a new id, so the key misses and the fixture publishes to
//!   the new repository;
//! - publications of one hosted repository (Application name and immutable
//!   id on that platform) take the same fixed lock stripe, so they read the
//!   current push tip and post source one at a time. Different commits or
//!   Users then do not contend on an expected tip read before another
//!   publication committed; different repositories proceed independently
//!   unless their deterministic hashes share a stripe.
//!
//! Tests whose subject is a malformed, legacy or mismatched submission use
//! [`crate::Api::send_version_raw`], `Own::send_body_raw` or `post_raw` and
//! never reach this module. The verified helpers require an ordinary fixture
//! body and fail loudly on a malformed one instead of guessing.

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use base64::Engine as _;
use serde_json::{Value, json};

/// Fifteen real commits, oldest to newest, in one linear history. They are
/// the commits of `fixtures/verified-source.packs`.
pub const FIXTURE_COMMITS: [&str; 15] = [
    "b3af30faafef528c26f378c5eb7f8b33ef1306a7",
    "a7635356129f8d9740e5bb87c3dc0896d949ce43",
    "d74c7d4a621a61c41c73f6ec41a0c8d55426d074",
    "9ced8eb5e3a763bc3d216ed7d4a3a0170da9bb0e",
    "67810a21c62be6594af2be7cd48bb0517234b80c",
    "801d693af974b16721d02935941124dadbee990c",
    "e9d899f7252e5096df9f3f0c2cd4520246b0557f",
    "563afe6e3db1ae0cb8abff4bd7fab818f8143070",
    "99ef77cc0ecfa1c7cbf49783b2bbd9406f44a21a",
    "fe78901362e9aadf12200bc6fd05608a6edb867a",
    "68f24a16b2a7dcb196e8fbb58cb60d1304e743bf",
    "06d28c0c4f7caed1c72ed4b2a4e44c9628708b56",
    "85fd8c01c6a68de2dd03d50afd50e9144f6b67ee",
    "8d5c576c047c5a70c8ab6751ddcaf1fa22eb8e6f",
    "d3f45f3bba5dae9d14a7650d9d5bbdd17ce0e6ae",
];

/// The real commit a fixture body uses when the test does not care which.
pub const FIXTURE_COMMIT: &str = FIXTURE_COMMITS[0];

/// Precomputed packs, one for each fixture commit's complete reachable
/// history, as lines `<commit> <base64 pack>`.
const FIXTURE_PACKS: &str = include_str!("../fixtures/verified-source.packs");

/// The fixture commit at `n` (1 to 15), as a 40-hex SHA-1.
pub fn commit_of(n: u64) -> String {
    assert!(
        (1..=15).contains(&n),
        "the harness's own bound: commit_of(1..=15)"
    );
    let index = usize::try_from(n - 1).expect("commit_of index fits usize");
    FIXTURE_COMMITS[index].to_owned()
}

/// Whether `commit` is one of the fixture's real commits.
pub fn is_fixture_commit(commit: &str) -> bool {
    FIXTURE_COMMITS.contains(&commit)
}

/// The base64 pack holding the complete history reachable from `commit`.
fn fixture_pack(commit: &str) -> &'static str {
    let pack = FIXTURE_PACKS
        .lines()
        .find_map(|line| line.strip_prefix(commit)?.strip_prefix(' '))
        .unwrap_or_else(|| panic!("fixtures/verified-source.packs has no pack for {commit}"));
    // The pack is base64 of a Git pack; check its magic once per call (cheap
    // compared to the HTTP publication).
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(pack)
        .expect("fixtures/verified-source.packs line is valid base64");
    assert!(
        bytes.starts_with(b"PACK"),
        "fixtures/verified-source.packs line is not a Git pack"
    );
    pack
}

/// A receipt cached for one Application identity, User and commit.
fn cache_key(application: &str, application_id: i64, user_key: &str, commit: &str) -> CacheKey {
    CacheKey {
        application: application.to_owned(),
        application_id,
        user: user_key.to_owned(),
        commit: commit.to_owned(),
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct CacheKey {
    application: String,
    application_id: i64,
    user: String,
    commit: String,
}

/// The receipt cache and publication locks belong to one rig platform and
/// vanish with it.
///
/// The receipt map holds at most [`MAX_SOURCE_RECEIPTS`] entries. Once full,
/// existing entries keep being reused; a new key's receipt is returned to its
/// caller but not cached, so that key publishes again next time.
///
/// Publication locks are a fixed array of [`SOURCE_LOCK_STRIPES`] stripes,
/// one mutex per stripe. A hosted repository (Application name and immutable
/// id on this platform) always hashes to the same stripe for the whole life
/// of the platform, so same-repository callers serialize before reading the
/// push tip and posting source; there is no overflow lock to change a key's
/// lock. Distinct repositories proceed concurrently when their hashes differ
/// and serialize in bounded fashion when they share a stripe. No cache mutex
/// is held while an HTTP request runs.
pub struct SourceCache {
    receipts: Mutex<HashMap<CacheKey, String>>,
    publication_locks: [Mutex<()>; SOURCE_LOCK_STRIPES],
}

/// Most receipts kept for one platform. A capacity-bound test fixture uses
/// a handful of keys per Application; excess keys simply are not cached.
const MAX_SOURCE_RECEIPTS: usize = 256;

/// Fixed deterministic publication-lock stripes for one platform. Same
/// repositories always hash to the same stripe; repository hashes that share
/// a stripe serialize on it, with no dynamic lock table or overflow lock.
const SOURCE_LOCK_STRIPES: usize = 256;

/// How long a fixture source publication waits out the installation's
/// bounded Git-worker busy refusal (`503 unavailable`).
const SOURCE_PUBLICATION_WAIT: Duration = Duration::from_secs(20);

fn repository_stripe(application: &str, application_id: i64) -> usize {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    let mut hash = OFFSET;
    let id_bytes = application_id.to_le_bytes();
    for byte in application.as_bytes().iter().copied().chain(id_bytes) {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(PRIME);
    }
    let stripe_count = u64::try_from(SOURCE_LOCK_STRIPES).expect("stripe count fits u64");
    usize::try_from(hash % stripe_count).expect("stripe index fits usize")
}

impl SourceCache {
    pub(crate) fn new() -> Self {
        Self {
            receipts: Mutex::new(HashMap::new()),
            publication_locks: std::array::from_fn(|_| Mutex::new(())),
        }
    }

    fn receipt(&self, key: &CacheKey) -> Option<String> {
        self.receipts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(key)
            .cloned()
    }

    fn store_receipt(&self, key: CacheKey, receipt: String) {
        let mut receipts = self
            .receipts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if receipts.contains_key(&key) || receipts.len() < MAX_SOURCE_RECEIPTS {
            receipts.insert(key, receipt);
        }
    }

    fn repository_lock(&self, application: &str, application_id: i64) -> &Mutex<()> {
        let stripe = repository_stripe(application, application_id);
        &self.publication_locks[stripe]
    }
}

/// A fresh request id (32 lower-case hex digits) for each fixture publication.
fn next_request_id() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    format!("{n:032x}")
}

/// The fixture body fields an ordinary verified submission may carry. A test
/// that wants to send any other shape (malformed, legacy, field a client does
/// not own) uses a raw submission API.
const FIXTURE_BODY_FIELDS: [&str; 6] = [
    "bundle",
    "declared_access",
    "git_commit",
    "migrations",
    "structures",
    "static",
];

/// Checks that `body` is an ordinary fixture body and returns its real fixture
/// commit. Panics on anything else: verified fixture helpers are only for
/// positive fixture submissions, never for malformed or negative tests.
fn fixture_commit_of(body: &Value) -> &str {
    let object = body.as_object().unwrap_or_else(|| {
        panic!(
            "verified Version fixture body must be a JSON object; use an explicit raw submission for negative tests"
        )
    });
    for source_field in ["application_id", "hosted_receipt"] {
        assert!(
            !object.contains_key(source_field),
            "verified Version fixture body already carries {source_field:?}; use send_version_raw for an explicit body"
        );
    }
    if let Some(unexpected) = object
        .keys()
        .find(|key| !FIXTURE_BODY_FIELDS.contains(&key.as_str()))
    {
        panic!(
            "verified Version fixture body has unexpected member {unexpected:?}; use a raw submission for malformed or negative bodies"
        );
    }
    assert!(
        object.get("bundle").is_some_and(Value::is_string),
        "verified Version fixture body needs a string `bundle`; use a raw submission for malformed bodies"
    );
    assert!(
        object.get("declared_access").is_some_and(Value::is_object),
        "verified Version fixture body needs an object `declared_access`; use a raw submission for malformed bodies"
    );
    let commit = object
        .get("git_commit")
        .and_then(Value::as_str)
        .unwrap_or_else(|| {
            panic!(
                "verified Version fixture body needs a string `git_commit`; use a raw submission for malformed bodies"
            )
        });
    assert!(
        is_fixture_commit(commit),
        "verified Version fixture body commit {commit:?} is not a real fixture commit; use commit_of(1..=15) or a raw explicit body"
    );
    commit
}

/// The immutable Application id and server receipt of a fixture source
/// publication.
pub struct PublishedSource {
    pub application_id: i64,
    pub receipt: String,
}

/// Retrieves (or publishes, if needed) a verified source receipt for
/// `commit` of `application`, as the signed-in User `user_key`, through the
/// given signed-in API accessors and the platform's receipt cache. Panics with
/// a useful message if the fixture setup itself is refused; negative tests
/// must use explicit raw submissions instead.
pub fn publish_with(
    platform: &crate::postgres::Platform,
    user_key: &str,
    get: impl Fn(&str) -> crate::http::Response,
    post: impl Fn(&str, &Value) -> crate::http::Response,
    application: &str,
    commit: &str,
) -> PublishedSource {
    assert!(
        is_fixture_commit(commit),
        "the verified-source fixture has no real Git commit {commit:?}; use commit_of(1..=15) or an explicit \
         verified body (see blackbox::source)"
    );
    let app = get(&format!("/v1/applications/{application}"));
    assert!(
        app.status == 200,
        "verified-source fixture: expected `200` reading Application {application:?} as {user_key:?} before \
         publishing its source, got\n{}",
        app.describe()
    );
    let application_id = app.json()["application_id"]
        .as_i64()
        .filter(|id| *id > 0)
        .unwrap_or_else(|| {
            panic!(
                "verified-source fixture: GET /v1/applications/{application} did not carry a \
                 positive application_id: {}",
                app.json()
            )
        });
    let cache = platform.source_cache();
    let key = cache_key(application, application_id, user_key, commit);
    if let Some(receipt) = cache.receipt(&key) {
        return PublishedSource {
            application_id,
            receipt,
        };
    }
    // Serialize every publication of this hosted repository, whatever its
    // User or commit, before reading the push tip and posting source. No
    // cache mutex is held across the HTTP requests below.
    let repository_lock = cache.repository_lock(application, application_id);
    let _guard = repository_lock
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(receipt) = cache.receipt(&key) {
        return PublishedSource {
            application_id,
            receipt,
        };
    }
    let pushes = get(&format!("/v1/applications/{application}/pushes"));
    assert!(
        pushes.status == 200,
        "verified-source fixture: expected `200` reading pushes of {application:?} as {user_key:?}, got\n{}",
        pushes.describe()
    );
    let expected = pushes.json()["pushes"]
        .as_array()
        .and_then(|rows| rows.first())
        .map(|row| row["git_commit"].clone())
        .unwrap_or(Value::Null);
    let body = json!({
        "application_id": application_id,
        "expected": expected,
        "git_commit": commit,
        "pack": fixture_pack(commit),
        "request_id": next_request_id(),
    });
    // The installation admits a bounded number of Git workers at once and
    // refuses excess source publications at once with `503 unavailable`.
    // Concurrent fixture setup across unrelated Applications therefore
    // retries the same idempotent publication (same request id and body)
    // within a bounded time.
    let source_url = format!("/v1/applications/{application}/source");
    let answer = crate::wait::poll_until(
        SOURCE_PUBLICATION_WAIT,
        Duration::from_millis(100),
        || post(&source_url, &body),
        |answer| !(answer.status == 503 && answer.json()["error"]["reason"] == "unavailable"),
    );
    assert!(
        answer.status == 201,
        "verified-source fixture: expected `201` publishing commit {commit} for {application:?} as {user_key:?}, got\n{}",
        answer.describe()
    );
    let published = answer.json();
    assert_eq!(
        published["application_id"],
        json!(application_id),
        "verified-source fixture: publication answered another application_id: {published}"
    );
    assert_eq!(
        published["git_commit"],
        json!(commit),
        "verified-source fixture: publication answered another commit: {published}"
    );
    let receipt = published["receipt"]
        .as_str()
        .filter(|receipt| !receipt.is_empty())
        .unwrap_or_else(|| {
            panic!("verified-source fixture: publication carried no receipt: {published}")
        })
        .to_owned();
    cache.store_receipt(key, receipt.clone());
    PublishedSource {
        application_id,
        receipt,
    }
}

/// Retrieves (or publishes) a receipt through `api` (the stand-in User of a
/// harness [`Api`]).
pub fn publish(api: &crate::api::Api<'_>, application: &str, commit: &str) -> PublishedSource {
    publish_with(
        api.platform(),
        &api.user().id,
        |target| api.get(target),
        |target, body| api.post(target, body),
        application,
        commit,
    )
}

/// The verified body for an ordinary fixture Version: checks that `body` is
/// an ordinary fixture body, publishes its source through the real API and
/// adds `application_id` and `hosted_receipt`. Panics when `body` is not a
/// fixture body, so malformed and negative tests cannot be silently filled.
pub fn verified_version_body_with(
    platform: &crate::postgres::Platform,
    user_key: &str,
    get: impl Fn(&str) -> crate::http::Response,
    post: impl Fn(&str, &Value) -> crate::http::Response,
    application: &str,
    body: &Value,
) -> Value {
    assert!(
        !crate::history_earlier::earlier_program_chosen(),
        "an earlier program predates verified source; send its legacy raw Version body instead"
    );
    let commit = fixture_commit_of(body);
    let PublishedSource {
        application_id,
        receipt,
    } = publish_with(platform, user_key, get, post, application, commit);
    let mut verified = body.clone();
    verified["application_id"] = json!(application_id);
    verified["hosted_receipt"] = Value::String(receipt);
    verified
}

/// [`verified_version_body_with`] through `api`.
pub fn verified_version_body(api: &crate::api::Api<'_>, application: &str, body: &Value) -> Value {
    verified_version_body_with(
        api.platform(),
        &api.user().id,
        |target| api.get(target),
        |target, body| api.post(target, body),
        application,
        body,
    )
}

/// [`verified_version_body_with`] for requests signed with a tool credential
/// (the credential itself is never part of the cache key).
pub fn verified_version_body_bearer(
    vm: &crate::vm::Vm,
    credential: &str,
    application: &str,
    body: &Value,
) -> Value {
    let user_key = crate::static_files::sha256_hex(credential.as_bytes());
    verified_version_body_with(
        vm.platform(),
        &user_key,
        |target| crate::tool::bearer(vm, target, credential).send(),
        |target, body| {
            crate::tool::bearer(vm, target, credential)
                .method("POST")
                .json(body)
                .send()
        },
        application,
        body,
    )
}
