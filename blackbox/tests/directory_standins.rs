//! The directories' stand-ins asked directly (`blackbox::directory`), so
//! that a red test of the program is never red for the stand-in's own
//! mistake: Microsoft Graph answers the person whose access token the
//! identity provider gave, as scripted, page by page; Google's token
//! endpoint takes a JWT signed with the test's key and no other, and its
//! Directory API answers a bearer it gave.
//!
//! Passes now; pins the rig.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use blackbox::directory::{
    DirGroup, ENDLESS_PAGES, GOOGLE_GROUPS_PATH, GOOGLE_SCOPE, GRAPH_PATH, Google, GoogleKey,
    Graph, JWT_BEARER, Reply,
};
use blackbox::http::{Request, Response, form_encode};
use blackbox::oidc::{Person, Provider};
use serde_json::{Value, json};
use url::Url;

const SELECT: &str = "$select=id,displayName&$top=999";

/// `GET <target>` on a stand-in at `address`, with this bearer.
fn get(address: std::net::SocketAddr, target: &str, bearer: Option<&str>) -> Response {
    let request = Request::new(address, target, "stand-in");
    match bearer {
        Some(token) => request.bearer(token),
        None => request,
    }
    .send()
}

/// The path and query of a next link, if under `root`.
fn under(root: &str, link: &str) -> Option<String> {
    link.strip_prefix(root).map(str::to_owned)
}

fn graph_with(people: &[&str]) -> (Provider, Graph) {
    let provider = Provider::start(&people.iter().map(|p| Person::new(p)).collect::<Vec<_>>());
    let graph = Graph::start(&provider.access_tokens());
    (provider, graph)
}

#[test]
fn graph_answers_the_person_whose_access_token_it_is_page_by_page() {
    // Passes now; pins the rig.
    let (provider, graph) = graph_with(&["ada", "grace"]);
    let tokens = provider.access_tokens();
    let ada = tokens.give("ada");
    graph.reply(
        "ada",
        Reply::paged(
            &[
                DirGroup::group("g-1", "Finance"),
                DirGroup::role("r-1", "Global Reader"),
                DirGroup::unnamed("g-2"),
            ],
            2,
        ),
    );
    let first = get(
        graph.address(),
        &format!("{GRAPH_PATH}?{SELECT}"),
        Some(&ada),
    );
    assert_eq!(first.status, 200, "{}", first.describe());
    let body = first.json();
    assert_eq!(
        body["value"],
        json!([
            { "@odata.type": "#microsoft.graph.group", "id": "g-1", "displayName": "Finance" },
            { "@odata.type": "#microsoft.graph.directoryRole", "id": "r-1", "displayName": "Global Reader" },
        ])
    );
    let next = body["@odata.nextLink"].as_str().unwrap();
    let target = under(&graph.endpoint(), next).expect("a next link under the same root");
    let second = get(graph.address(), &target, Some(&ada)).json();
    assert_eq!(
        second["value"],
        json!([{ "@odata.type": "#microsoft.graph.group", "id": "g-2" }])
    );
    assert!(second.get("@odata.nextLink").is_none());
    // Grace has no reply of her own: no Groups.
    let grace = tokens.give("grace");
    let none = get(
        graph.address(),
        &format!("{GRAPH_PATH}?{SELECT}"),
        Some(&grace),
    );
    assert_eq!(none.json()["value"], json!([]));
    // A bearer the provider never gave.
    let stranger = get(
        graph.address(),
        &format!("{GRAPH_PATH}?{SELECT}"),
        Some("nope"),
    );
    assert_eq!(stranger.status, 401);
    let asked = graph.asked_for("ada");
    assert_eq!(asked.len(), 2);
    assert!(asked.iter().all(|a| a.bearer_known && a.path == GRAPH_PATH));
    assert_eq!(asked[0].query_param("$select"), Some("id,displayName"));
    assert_eq!(asked[0].query_param("$top"), Some("999"));
    assert!(graph.asked().iter().any(|a| !a.bearer_known));
}

#[test]
fn graph_answers_what_is_scripted_instead() {
    // Passes now; pins the rig.
    let (provider, graph) = graph_with(&["ada"]);
    let ada = provider.access_tokens().give("ada");
    let ask = || {
        get(
            graph.address(),
            &format!("{GRAPH_PATH}?{SELECT}"),
            Some(&ada),
        )
    };
    for status in [401, 403, 404, 408, 429, 500, 503] {
        graph.reply("ada", Reply::Status(status));
        let answer = ask();
        assert_eq!(answer.status, status);
        assert!(answer.json()["error"]["code"].is_string());
    }
    graph.reply("ada", Reply::NotJson);
    let answer = ask();
    assert!(serde_json::from_slice::<Value>(answer.body()).is_err());
    graph.reply("ada", Reply::TooLarge);
    assert!(ask().body().len() > 1024 * 1024);
    graph.reply("ada", Reply::AnotherRoot);
    let next = ask().json()["@odata.nextLink"].as_str().unwrap().to_owned();
    assert!(under(&graph.endpoint(), &next).is_none(), "{next}");
    assert!(Url::parse(&next).is_ok());
    graph.reply("ada", Reply::EndlessPages);
    let mut pages = 0;
    let mut target = format!("{GRAPH_PATH}?{SELECT}");
    loop {
        pages += 1;
        let body = get(graph.address(), &target, Some(&ada)).json();
        match body["@odata.nextLink"].as_str() {
            Some(next) => target = under(&graph.endpoint(), next).unwrap(),
            None => break,
        }
    }
    assert_eq!(pages, ENDLESS_PAGES);
    assert!(pages > 20);
    graph.reply(
        "ada",
        Reply::Many {
            count: 1001,
            per_page: 999,
        },
    );
    let first = ask().json();
    let next = first["@odata.nextLink"].as_str().unwrap();
    let second = get(
        graph.address(),
        &under(&graph.endpoint(), next).unwrap(),
        Some(&ada),
    )
    .json();
    assert_eq!(
        first["value"].as_array().unwrap().len() + second["value"].as_array().unwrap().len(),
        1001
    );
    graph.reply("ada", Reply::none());
    graph.delay(Duration::from_millis(600));
    let began = Instant::now();
    assert_eq!(ask().status, 200);
    assert!(began.elapsed() >= Duration::from_millis(600));
}

fn now() -> i64 {
    i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs(),
    )
    .unwrap()
}

/// The claims the platform must sign, at this token endpoint.
fn claims(token_uri: &str, subject: Option<&str>) -> Value {
    let at = now();
    let mut claims = json!({
        "iss": blackbox::directory::CLIENT_EMAIL,
        "scope": GOOGLE_SCOPE,
        "aud": token_uri,
        "iat": at,
        "exp": at + 60,
    });
    if let Some(subject) = subject {
        claims["sub"] = json!(subject);
    }
    claims
}

fn ask_token(google: &Google, jwt: &str) -> Response {
    Request::new(google.address(), "/token", "stand-in")
        .method("POST")
        .header("content-type", "application/x-www-form-urlencoded")
        .body(format!(
            "grant_type={}&assertion={}",
            form_encode(JWT_BEARER),
            form_encode(jwt)
        ))
        .send()
}

#[test]
fn google_gives_a_token_for_a_jwt_of_the_key_and_answers_groups_for_it() {
    // Passes now; pins the rig.
    let key = GoogleKey::main();
    let google = Google::start(&key);
    let token_uri = google.token_uri();
    let answer = ask_token(&google, &key.sign(&claims(&token_uri, None)));
    assert_eq!(answer.status, 200, "{}", answer.describe());
    let body = answer.json();
    assert_eq!(body["token_type"], "Bearer");
    assert!(body["expires_in"].as_u64().is_some());
    let token = body["access_token"].as_str().unwrap().to_owned();
    assert_eq!(google.tokens_given(), 1);
    let assertions = google.assertions();
    assert_eq!(assertions.len(), 1);
    assert_eq!(assertions[0].verified, Ok(()));
    assert_eq!(assertions[0].claims["iss"], key.client_email());
    google.reply(
        "ada@example.test",
        Reply::paged(
            &[
                DirGroup::google("01abc", "Finance", "finance@example.test"),
                DirGroup::google("02def", "Ops", "ops@example.test"),
            ],
            1,
        ),
    );
    let target = format!("{GOOGLE_GROUPS_PATH}?userKey=ada%40example.test&maxResults=200");
    let first = get(google.address(), &target, Some(&token)).json();
    assert_eq!(
        first["groups"][0],
        json!({ "kind": "admin#directory#group", "id": "01abc", "email": "finance@example.test", "name": "Finance", "directMembersCount": "1" })
    );
    let page = first["nextPageToken"].as_str().unwrap();
    let second = get(
        google.address(),
        &format!("{target}&pageToken={page}"),
        Some(&token),
    )
    .json();
    assert_eq!(second["groups"][0]["id"], "02def");
    assert!(second.get("nextPageToken").is_none());
    let asked = google.asked_for("ada@example.test");
    assert_eq!(asked.len(), 2);
    assert!(asked.iter().all(|a| a.bearer_known));
    assert_eq!(asked[0].query_param("maxResults"), Some("200"));
    // A bearer it never gave.
    assert_eq!(
        get(google.address(), &target, Some("ya29.nope")).status,
        401
    );
    google.reply("ada@example.test", Reply::Status(403));
    assert_eq!(get(google.address(), &target, Some(&token)).status, 403);
}

#[test]
fn google_refuses_a_jwt_it_must_not_take() {
    // Passes now; pins the rig.
    let key = GoogleKey::main();
    let google = Google::start(&key);
    let token_uri = google.token_uri();
    let refused = |jwt: &str| {
        let answer = ask_token(&google, jwt);
        assert_eq!(answer.status, 400, "{}", answer.describe());
        assert_eq!(answer.json()["error"], "invalid_grant");
    };
    refused(&GoogleKey::other().sign(&claims(&token_uri, None)));
    let mut wrong = claims(&token_uri, None);
    wrong["aud"] = json!("https://oauth2.googleapis.com/token");
    refused(&key.sign(&wrong));
    let mut wrong = claims(&token_uri, None);
    wrong["scope"] = json!("https://www.googleapis.com/auth/admin.directory.user");
    refused(&key.sign(&wrong));
    let mut wrong = claims(&token_uri, None);
    wrong["exp"] = json!(now() + 3600);
    refused(&key.sign(&wrong));
    // A subject it expects, and one it does not.
    google.expect_subject(Some("admin@example.test"));
    refused(&key.sign(&claims(&token_uri, None)));
    assert_eq!(
        ask_token(
            &google,
            &key.sign(&claims(&token_uri, Some("admin@example.test")))
        )
        .status,
        200
    );
    google.expect_subject(None);
    refused(&key.sign(&claims(&token_uri, Some("admin@example.test"))));
    assert_eq!(google.tokens_given(), 1);
    assert!(
        google
            .assertions()
            .iter()
            .filter(|a| a.verified.is_err())
            .count()
            >= 6
    );
    // Scripted refusal, and a token that ends.
    google.refuse_tokens(Some((401, "unauthorized_client")));
    let answer = ask_token(&google, &key.sign(&claims(&token_uri, None)));
    assert_eq!(answer.status, 401);
    assert_eq!(answer.json()["error"], "unauthorized_client");
    google.refuse_tokens(None);
    google.expires_in(1);
    let token = ask_token(&google, &key.sign(&claims(&token_uri, None))).json()["access_token"]
        .as_str()
        .unwrap()
        .to_owned();
    let target = format!("{GOOGLE_GROUPS_PATH}?userKey=ada%40example.test&maxResults=200");
    assert_eq!(get(google.address(), &target, Some(&token)).status, 200);
    blackbox::wait::eventually_every(Duration::from_secs(3), Duration::from_millis(100), || {
        get(google.address(), &target, Some(&token)).status == 401
    });
    assert_eq!(get(google.address(), &target, Some(&token)).status, 401);
}

#[test]
fn the_key_file_is_google_s_shape_and_never_prints() {
    // Passes now; pins the rig.
    let key = GoogleKey::main();
    let file = key.file_json("http://127.0.0.1:1/token");
    for member in [
        "type",
        "project_id",
        "private_key_id",
        "private_key",
        "client_email",
        "client_id",
        "token_uri",
    ] {
        assert!(file.get(member).is_some(), "{member}");
    }
    assert_eq!(file["type"], "service_account");
    assert!(
        file["private_key"]
            .as_str()
            .unwrap()
            .starts_with("-----BEGIN PRIVATE KEY-----")
    );
    let shown = format!("{key:?}");
    assert!(
        key.secret_lines()
            .iter()
            .all(|l| !shown.contains(l.as_str()))
    );
    let machine = blackbox::tool::Machine::new();
    let path = key.write_into(machine.root(), "http://127.0.0.1:1/token");
    let read: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    assert_eq!(read, file);
}
