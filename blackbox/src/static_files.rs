//! The harness's own pieces for the tests of static files (CONTRACT.md,
//! "Static files"; ticket "Static files"):
//!
//! - the files of a fixture site, with the bytes they hold ([`site`]) and
//!   the SHA-256 of each ([`File::sha256`]), and a table of extensions and
//!   the content type each is served with ([`CONTENT_TYPES`]);
//! - sending files and a Version straight to the platform's API
//!   ([`put_file`], [`send_site`], [`publish`]), so that the tests of
//!   serving do not need a build;
//! - a project on the Builder's machine with a `public/` folder and a
//!   handler that answers a marker ([`static_project`], [`manifest_with`]),
//!   which `vibe deploy` and the local run take;
//! - the answers' checks: a file's headers ([`assert_file_answer`]) and the
//!   handler's marker ([`is_handler_answer`]).

use std::fs;
use std::path::Path;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::api::{Api, SOME_GIT_COMMIT, marked_bundle};
use crate::deploy::{commit_all, init_repository};
use crate::http::Response;
use crate::project::checked_project;
use crate::sdk::TempProject;
use crate::sql::Sql;
use crate::vm::Vm;

/// The name of the Application most tests of static files make.
pub const APP: &str = "site";

/// The folder of a project the fixture site is written to.
pub const DIRECTORY: &str = "public";

/// One file of a site: its path beneath the folder, and its bytes.
#[derive(Clone, Debug)]
pub struct File {
    pub path: String,
    pub bytes: Vec<u8>,
}

impl File {
    pub fn new(path: &str, bytes: impl Into<Vec<u8>>) -> Self {
        Self {
            path: path.to_owned(),
            bytes: bytes.into(),
        }
    }

    /// The SHA-256 of the bytes, 64 lower-case hex digits.
    pub fn sha256(&self) -> String {
        sha256_hex(&self.bytes)
    }

    /// The entry a Version lists: `{ path, sha256, size }`.
    pub fn entry(&self) -> Value {
        json!({ "path": self.path, "sha256": self.sha256(), "size": self.bytes.len() })
    }
}

/// The SHA-256 of `bytes`, 64 lower-case hex digits.
pub fn sha256_hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut text = String::with_capacity(64);
    for byte in Sha256::digest(bytes) {
        text.push(char::from(DIGITS[usize::from(byte >> 4)]));
        text.push(char::from(DIGITS[usize::from(byte & 15)]));
    }
    text
}

/// `len` bytes that tell where they are: byte `i` is `(i * 7 + 3) % 256`.
pub fn pattern(len: usize) -> Vec<u8> {
    (0..len)
        .map(|i| u8::try_from((i * 7 + 3) % 256).unwrap_or_default())
        .collect()
}

/// The bytes of the fixture recording: 5,000 of [`pattern`] (not a real
/// recording: the platform serves bytes).
pub fn recording() -> Vec<u8> {
    pattern(5_000)
}

/// The fixture site: a page, a script, a stylesheet, a recording, a
/// manifest, a nested folder with its own `index.html`, a file whose name
/// begins with a dot (not carried by the tool), `.well-known/x.txt`, an
/// empty file, a name with a space, a name with non-Latin letters, and two
/// names that differ in letter case only on a disk that tells them apart.
pub fn site() -> Vec<File> {
    vec![
        File::new(
            "index.html",
            "<!doctype html>\n<title>home</title>\n<script src=\"/app.js\"></script>\n",
        ),
        File::new("app.js", "console.log(\"app\");\n"),
        File::new("style.css", "body { margin: 0 }\n"),
        File::new("audio/clip.m4a", recording()),
        File::new("manifest.webmanifest", "{\"name\":\"site\"}\n"),
        File::new("docs/index.html", "<!doctype html>\n<title>docs</title>\n"),
        File::new("docs/guide.html", "<!doctype html>\n<title>guide</title>\n"),
        File::new(".well-known/x.txt", "well known\n"),
        File::new(".hidden", "not carried\n"),
        File::new("audio/.DS_Store", "not carried\n"),
        File::new("sub/.private/y.txt", "not carried\n"),
        File::new("empty.txt", ""),
        File::new("my file.txt", "with a space\n"),
        File::new("données/é.txt", "non-Latin\n"),
        File::new("Readme.txt", "upper case R\n"),
    ]
}

/// A file of the site by its path.
pub fn file(site: &[File], path: &str) -> File {
    site.iter()
        .find(|f| f.path == path)
        .cloned()
        .unwrap_or_else(|| panic!("the fixture site has no file {path:?}"))
}

/// The files the tool carries (CONTRACT.md, "Static files: What is carried"):
/// all but those whose name begins with `.`, `.well-known` excepted.
pub fn carried(site: &[File]) -> Vec<File> {
    site.iter()
        .filter(|f| {
            f.path
                .split('/')
                .all(|part| !part.starts_with('.') || part == ".well-known")
        })
        .cloned()
        .collect()
}

/// An extension and the `Content-Type` a file with it is served with
/// (CONTRACT.md, "Static files: A file's answer").
pub const CONTENT_TYPES: &[(&str, &str)] = &[
    ("html", "text/html; charset=utf-8"),
    ("htm", "text/html; charset=utf-8"),
    ("css", "text/css; charset=utf-8"),
    ("js", "text/javascript; charset=utf-8"),
    ("mjs", "text/javascript; charset=utf-8"),
    ("txt", "text/plain; charset=utf-8"),
    ("csv", "text/csv; charset=utf-8"),
    ("md", "text/markdown; charset=utf-8"),
    ("json", "application/json"),
    ("map", "application/json"),
    ("webmanifest", "application/manifest+json"),
    ("xml", "application/xml"),
    ("wasm", "application/wasm"),
    ("svg", "image/svg+xml"),
    ("png", "image/png"),
    ("gif", "image/gif"),
    ("webp", "image/webp"),
    ("avif", "image/avif"),
    ("jpg", "image/jpeg"),
    ("jpeg", "image/jpeg"),
    ("ico", "image/x-icon"),
    ("mp3", "audio/mpeg"),
    ("m4a", "audio/mp4"),
    ("wav", "audio/wav"),
    ("ogg", "audio/ogg"),
    ("mp4", "video/mp4"),
    ("webm", "video/webm"),
    ("woff", "font/woff"),
    ("woff2", "font/woff2"),
    ("ttf", "font/ttf"),
    ("otf", "font/otf"),
    ("pdf", "application/pdf"),
    ("zip", "application/zip"),
];

/// The `Content-Type` the table gives a path, `application/octet-stream`
/// for an extension it lacks and for none, the extension in any letter case.
pub fn content_type_of(path: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or(path);
    let extension = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase());
    extension
        .and_then(|e| CONTENT_TYPES.iter().find(|(x, _)| *x == e).map(|(_, t)| *t))
        .unwrap_or("application/octet-stream")
        .to_owned()
}

/// `PUT /v1/applications/<application>/static/files/<sha256>` with `bytes`
/// as the body, the SHA-256 being that of `bytes`.
pub fn put_file(api: &Api<'_>, application: &str, bytes: &[u8]) -> Response {
    put_file_as(api, application, &sha256_hex(bytes), bytes)
}

/// The same with the SHA-256 in the path as given.
pub fn put_file_as(api: &Api<'_>, application: &str, sha256: &str, bytes: &[u8]) -> Response {
    api.request(&format!(
        "/v1/applications/{application}/static/files/{sha256}"
    ))
    .method("PUT")
    .header("content-type", "application/octet-stream")
    .body(bytes)
    .timeout(std::time::Duration::from_secs(60))
    .send()
}

/// `POST /v1/applications/<application>/static/missing` with these digests.
pub fn missing(api: &Api<'_>, application: &str, digests: &[String]) -> Response {
    api.post(
        &format!("/v1/applications/{application}/static/missing"),
        &json!({ "sha256": digests }),
    )
}

/// The digests of `files` that the installation lacks for `application`,
/// which must answer `200`.
pub fn missing_of(api: &Api<'_>, application: &str, files: &[File]) -> Vec<String> {
    let digests: Vec<String> = files.iter().map(File::sha256).collect();
    let answer = missing(api, application, &digests);
    answer.expect_status(200);
    answer.json()["missing"]
        .as_array()
        .unwrap_or_else(|| panic!("expected `missing` an array, got {}", answer.describe()))
        .iter()
        .filter_map(|d| d.as_str().map(str::to_owned))
        .collect()
}

/// More than one cleanup batch: 300 completed files and 150 staged pieces.
pub fn seed_many_static(sql: &Sql, application: &str, by: &str) {
    let application = crate::admin::literal(application);
    let by = crate::admin::literal(by);
    sql.batch(&format!(
        "INSERT INTO static_files (application_name, sha256, size, sent_by)
           SELECT {application}, lpad(to_hex(n), 64, '0'), 1, {by}
             FROM generate_series(1, 300) n;
         INSERT INTO static_file_pieces (application_name, sha256, upload, piece, bytes)
           SELECT {application}, lpad(to_hex(n), 64, '0'),
                  CASE WHEN n <= 300 THEN 0 ELSE 7 END, 0, decode('6b', 'hex')
             FROM generate_series(1, 450) n"
    ));
}

/// The body of a Version: `bundle`, no Resource, [`SOME_GIT_COMMIT`] and
/// this `static` member.
pub fn version_with(bundle: &str, static_member: &Value) -> Value {
    json!({
        "bundle": bundle,
        "declared_access": { "resources": {} },
        "git_commit": SOME_GIT_COMMIT,
        "static": static_member,
    })
}

/// `{ "not_found": <word>, "files": [ <entry>, ... ] }` for these files.
pub fn static_member(not_found: &str, files: &[File]) -> Value {
    json!({ "not_found": not_found, "files": files.iter().map(File::entry).collect::<Vec<_>>() })
}

/// Sends every file (each must be `200` or `201`), then the Version made of
/// [`marked_bundle`] `marker` listing them; returns the Version's answer.
pub fn send_site(
    api: &Api<'_>,
    application: &str,
    marker: &str,
    not_found: &str,
    files: &[File],
) -> Response {
    for f in files {
        let sent = put_file(api, application, &f.bytes);
        assert!(
            sent.status == 200 || sent.status == 201,
            "expected `200` or `201` sending {:?}, got\n{}",
            f.path,
            sent.describe()
        );
    }
    api.send_version_verified(
        application,
        &version_with(&marked_bundle(marker), &static_member(not_found, files)),
    )
}

/// Creates `application` as the User of `api`, shares it with everyone, and
/// sends [`send_site`]'s Version, which must be `201`; returns its record.
pub fn publish(
    api: &Api<'_>,
    application: &str,
    marker: &str,
    not_found: &str,
    files: &[File],
) -> Value {
    api.create_application(application).expect_status(201);
    api.share_with_everyone(application);
    send_site(api, application, marker, not_found, files)
        .expect_status(201)
        .json()
}

/// A program (with Platform administrators, [`crate::admin::start`]),
/// [`APP`] made by alice with the fixture site's carried files and
/// `not_found`, shared with everyone.
pub fn vm_with_site(not_found: &str) -> Vm {
    let vm = crate::admin::start();
    let alice = crate::people::alice();
    publish(
        &vm.api_as(&alice),
        APP,
        "handler",
        not_found,
        &carried(&site()),
    );
    vm
}

/// True when the answer is `fixtures/which-version.js`'s: a JSON object
/// with `marker` (and the host's `whoami`, so a `host-call` record).
pub fn is_handler_answer(response: &Response) -> bool {
    response.status == 200
        && serde_json::from_slice::<Value>(response.body()).is_ok_and(|v| v.get("marker").is_some())
}

/// Fails unless `response` is a `200` of this file: its bytes, its
/// `Content-Type` by the table, `Content-Length`, `Accept-Ranges: bytes`,
/// `ETag` its SHA-256 in quotes, `Cache-Control: private, no-cache`, and no
/// `Last-Modified`.
pub fn assert_file_answer(response: &Response, file: &File, context: &str) {
    assert_eq!(
        response.status,
        200,
        "{context}: expected `200`\n{}",
        response.describe()
    );
    assert_eq!(
        response.body(),
        file.bytes.as_slice(),
        "{context}: expected the file's bytes"
    );
    assert_file_headers(response, file, file.bytes.len(), context);
}

/// The headers of a `200` or `206` of `file`, `length` bytes sent.
pub fn assert_file_headers(response: &Response, file: &File, length: usize, context: &str) {
    let want_type = content_type_of(&file.path);
    let say = |name: &str| format!("{context}: expected `{name}`\n{}", response.describe());
    assert_eq!(
        response.header("content-type"),
        Some(want_type.as_str()),
        "{}",
        say("content-type")
    );
    assert_eq!(
        response.header("content-length"),
        Some(length.to_string().as_str()),
        "{}",
        say("content-length")
    );
    assert_eq!(
        response.header("accept-ranges"),
        Some("bytes"),
        "{}",
        say("accept-ranges: bytes")
    );
    assert_eq!(
        response.header("etag"),
        Some(format!("\"{}\"", file.sha256()).as_str()),
        "{}",
        say("etag: the SHA-256 in quotes")
    );
    assert_eq!(
        response.header("cache-control"),
        Some("private, no-cache"),
        "{}",
        say("cache-control: private, no-cache")
    );
    assert!(
        response.header("last-modified").is_none(),
        "{}",
        say("no last-modified")
    );
    assert!(
        response.header("x-vm-request-id").is_some(),
        "{}",
        say("x-vm-request-id")
    );
}

/// A Manifest of `name` with this `static` literal (`None`: no `static`)
/// and no Resource.
pub fn manifest_with(name: &str, static_literal: Option<&str>) -> String {
    let member = static_literal
        .map(|s| format!("  static: {s},\n"))
        .unwrap_or_default();
    format!(
        "import {{ defineManifest }} from \"@vm/sdk\";\n\nexport default defineManifest({{\n  name: \"{name}\",\n  description: \"A project of static files.\",\n  resources: {{}},\n{member}}});\n"
    )
}

/// The handler of the projects: every request it is given is answered
/// `handler:<method>:<path and query>:<user id>` as `text/plain`, with
/// `x-from: handler`, and it prints `handled <method> <path>`.
pub const HANDLER_TS: &str = r#"import { defineApp } from "@vm/sdk";
import manifest from "../manifest.ts";

export default defineApp(manifest, {
  async fetch(request, ctx) {
    const url = new URL(request.url);
    console.log("handled " + request.method + " " + url.pathname);
    return new Response("handler:" + request.method + ":" + url.pathname + url.search + ":" + ctx.user().id, {
      headers: { "content-type": "text/plain; charset=utf-8", "x-from": "handler" },
    });
  },
});
"#;

/// Writes `files` beneath `directory` of a project, making folders.
pub fn write_files(dir: &Path, directory: &str, files: &[File]) {
    for f in files {
        let path = dir.join(directory).join(&f.path);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .unwrap_or_else(|e| panic!("cannot make {}: {e}", parent.display()));
        }
        fs::write(&path, &f.bytes)
            .unwrap_or_else(|e| panic!("cannot write {}: {e}", path.display()));
    }
}

/// A project of the harness's own ([`checked_project`]) named `name`, its
/// Manifest with `static_literal`, [`HANDLER_TS`] as its handler and `files`
/// in `public/`; not a repository (a project to check).
pub fn static_project_unversioned(
    label: &str,
    name: &str,
    static_literal: Option<&str>,
    files: &[File],
) -> TempProject {
    let project = checked_project(label);
    project.write("manifest.ts", &manifest_with(name, static_literal));
    project.write("src/index.ts", HANDLER_TS);
    write_files(&project.dir, DIRECTORY, files);
    project
}

/// [`static_project_unversioned`] in a repository of its own, committed.
pub fn static_project(
    label: &str,
    name: &str,
    static_literal: Option<&str>,
    files: &[File],
) -> TempProject {
    let project = static_project_unversioned(label, name, static_literal, files);
    init_repository(&project.dir);
    commit_all(&project.dir, "A project with static files");
    project
}

/// The `static` literal of the usual projects.
pub const STATIC_PUBLIC: &str = "{ directory: \"public\" }";

/// The same with `notFound: "single-page-application"`.
pub const STATIC_SPA: &str = "{ directory: \"public\", notFound: \"single-page-application\" }";

/// What a browser's address bar sends: a navigation asking for a page.
pub const NAVIGATION: &[(&str, &str)] = &[
    ("sec-fetch-mode", "navigate"),
    (
        "accept",
        "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
    ),
];

/// What a script's `fetch` of data sends: no navigation.
pub const DATA_FETCH: &[(&str, &str)] =
    &[("sec-fetch-mode", "cors"), ("accept", "application/json")];

/// A request to [`APP`] as [`crate::people::rita`], with these headers.
pub fn ask(vm: &Vm, method: &str, target: &str, headers: &[(&str, &str)]) -> Response {
    ask_as(vm, &crate::people::rita(), method, target, headers)
}

/// A request to [`APP`] as this User, with these headers.
pub fn ask_as(
    vm: &Vm,
    user: &crate::http::User,
    method: &str,
    target: &str,
    headers: &[(&str, &str)],
) -> Response {
    let mut request = vm.request(APP, target).method(method).as_user(user);
    for (name, value) in headers {
        request = request.header(name, value);
    }
    request.send()
}

/// A `GET` of `target` to [`APP`] as [`crate::people::rita`].
pub fn get(vm: &Vm, target: &str) -> Response {
    ask(vm, "GET", target, &[])
}
