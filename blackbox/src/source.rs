//! Verified hosted Git source for Version fixtures (CONTRACT.md, "Every new
//! Version requires verified source", product decision #202).
//!
//! An ordinary test submits Versions through [`crate::Api::send_version`] with
//! a body that names a bundle, Declared access and a commit. Since #202 every
//! new Version also needs the Application's id and a receipt from a recorded
//! built-in Git push for that Application, commit and signed-in User. This
//! module supplies that source honestly, through the real source API:
//!
//! - [`FIXTURE_COMMITS`] are fifteen real commits in one linear history,
//!   carried by the precomputed per-commit reachable-history packs in
//!   `fixtures/verified-source.packs`;
//! - [`publish`] reads the Application's immutable id and current push tip,
//!   posts that commit's pack and commit to
//!   `POST /v1/applications/<name>/source` with a fresh request id, and
//!   returns the server's receipt;
//! - a receipt is cached per (platform database, Application name and id,
//!   User, commit), because a receipt stays valid for further Version
//!   submissions with the same facts. A deleted and recreated Application has
//!   a new id, so the key misses and the fixture publishes to the new
//!   repository.
//!
//! Tests whose subject is a malformed, legacy or mismatched submission use
//! [`crate::Api::send_version_raw`] (or `post_raw`) and never reach this
//! module.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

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

/// A cached server receipt for one Application identity, User and commit.
#[derive(Clone)]
struct CachedReceipt {
    application_id: i64,
    receipt: String,
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct Key {
    platform: String,
    application: String,
    application_id: i64,
    user: String,
    commit: String,
}

/// A process-wide serialization and cache of fixture source publications.
fn cache() -> &'static Mutex<HashMap<Key, CachedReceipt>> {
    static CACHE: OnceLock<Mutex<HashMap<Key, CachedReceipt>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// A fresh request id (32 lower-case hex digits) for each fixture publication.
fn next_request_id() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    format!("{n:032x}")
}

/// Retrieves (or publishes, if needed) a verified source receipt for
/// `commit` of `application`, as the signed-in User `user_key`, through the
/// given signed-in API accessors. Panics with a useful message if the fixture
/// setup itself is refused; negative tests must use `send_version_raw`
/// instead of reaching this helper.
pub fn publish_with(
    platform: &str,
    user_key: &str,
    get: impl Fn(&str) -> crate::http::Response,
    post: impl Fn(&str, &Value) -> crate::http::Response,
    application: &str,
    commit: &str,
) -> (i64, String) {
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
    let key = Key {
        platform: platform.to_owned(),
        application: application.to_owned(),
        application_id,
        user: user_key.to_owned(),
        commit: commit.to_owned(),
    };
    let mut cache = cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(cached) = cache.get(&key) {
        return (cached.application_id, cached.receipt.clone());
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
    let answer = post(&format!("/v1/applications/{application}/source"), &body);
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
    cache.insert(
        key,
        CachedReceipt {
            application_id,
            receipt: receipt.clone(),
        },
    );
    (application_id, receipt)
}

/// Retrieves (or publishes) a receipt through `api` (the stand-in User of a
/// harness [`Api`]).
pub fn publish(api: &crate::api::Api<'_>, application: &str, commit: &str) -> (i64, String) {
    publish_with(
        api.platform_name(),
        &api.user().id,
        |target| api.get(target),
        |target, body| api.post(target, body),
        application,
        commit,
    )
}

/// The body a Version fixture needs for verified source, added to `body`
/// only when it is one of the ordinary fixture bodies (a string `bundle`, an
/// object `declared_access`, a real fixture `git_commit` and no source
/// member of its own). A body that already carries `application_id` or
/// `hosted_receipt`, or is malformed, is left exactly as given.
pub fn attach_with(
    platform: &str,
    user_key: &str,
    get: impl Fn(&str) -> crate::http::Response,
    post: impl Fn(&str, &Value) -> crate::http::Response,
    application: &str,
    body: &Value,
) -> Value {
    let Some(object) = body.as_object() else {
        return body.clone();
    };
    if object.contains_key("application_id") || object.contains_key("hosted_receipt") {
        return body.clone();
    }
    let Some(commit) = object.get("git_commit").and_then(Value::as_str) else {
        return body.clone();
    };
    if !object.get("bundle").is_some_and(Value::is_string)
        || !object.get("declared_access").is_some_and(Value::is_object)
        || !is_fixture_commit(commit)
    {
        return body.clone();
    }
    let (application_id, receipt) =
        publish_with(platform, user_key, get, post, application, commit);
    let mut verified = body.clone();
    verified["application_id"] = json!(application_id);
    verified["hosted_receipt"] = Value::String(receipt);
    verified
}

/// [`attach_with`] through `api`.
pub fn attach(api: &crate::api::Api<'_>, application: &str, body: &Value) -> Value {
    attach_with(
        api.platform_name(),
        &api.user().id,
        |target| api.get(target),
        |target, body| api.post(target, body),
        application,
        body,
    )
}

/// [`attach_with`] for requests signed with a tool credential (the bearer
/// bearer is never part of the cache key).
pub fn attach_bearer(
    vm: &crate::vm::Vm,
    credential: &str,
    application: &str,
    body: &Value,
) -> Value {
    let user_key = crate::static_files::sha256_hex(credential.as_bytes());
    attach_with(
        vm.platform().name(),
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
