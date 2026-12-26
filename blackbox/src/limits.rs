//! What the tests of "Limits per request" share (CONTRACT.md, the chapter
//! of that name): the table of limits, the API that reads and sets them,
//! and the check of a request the platform ended at a limit.

use serde_json::{Value, json};

use crate::http::{Request, Response};
use crate::people::administrator;
use crate::vm::Vm;

/// One limit of the table: its name, unit, default, least and most.
#[derive(Clone, Copy, Debug)]
pub struct Limit {
    pub name: &'static str,
    pub unit: &'static str,
    pub default: u64,
    pub least: u64,
    pub most: u64,
}

/// The eight limits, in the table's order.
pub const LIMITS: [Limit; 8] = [
    Limit {
        name: "request-time",
        unit: "seconds",
        default: 30,
        least: 1,
        most: 300,
    },
    Limit {
        name: "request-cpu",
        unit: "milliseconds",
        default: 2000,
        least: 50,
        most: 60_000,
    },
    Limit {
        name: "request-memory",
        unit: "mebibytes",
        default: 64,
        least: 16,
        most: 512,
    },
    Limit {
        name: "request-operations",
        unit: "calls",
        default: 10_000,
        least: 1,
        most: 1_000_000,
    },
    Limit {
        name: "response-size",
        unit: "mebibytes",
        default: 8,
        least: 1,
        most: 64,
    },
    Limit {
        name: "statement-time",
        unit: "seconds",
        default: 10,
        least: 1,
        most: 300,
    },
    Limit {
        name: "statement-rows",
        unit: "rows",
        default: 10_000,
        least: 1,
        most: 1_000_000,
    },
    Limit {
        name: "statement-size",
        unit: "mebibytes",
        default: 8,
        least: 1,
        most: 64,
    },
];

/// The limit of this name; fails on a name that is none.
pub fn limit(name: &str) -> Limit {
    LIMITS
        .iter()
        .copied()
        .find(|l| l.name == name)
        .unwrap_or_else(|| panic!("the harness's own check: {name:?} is no limit"))
}

/// The path of the limits.
pub const LIMITS_PATH: &str = "/v1/limits";

/// The path of one limit (the name as given: the tests send names that
/// need no encoding, or encode them themselves).
pub fn path_of(name: &str) -> String {
    format!("{LIMITS_PATH}/{name}")
}

/// A request to `path` with `method`, signed in as `user` (or not).
pub fn request(vm: &Vm, user: Option<&crate::http::User>, method: &str, path: &str) -> Request {
    let request = vm.api_request(path).method(method);
    match user {
        Some(user) => request.as_user(user),
        None => request,
    }
}

/// `GET /v1/limits` as `user`, which must be `200`; its `limits`.
pub fn read(vm: &Vm, user: &crate::http::User) -> Vec<Value> {
    let answer = request(vm, Some(user), "GET", LIMITS_PATH).send();
    if answer.status != 200 {
        vm.fail(&format!(
            "expected `200` for GET {LIMITS_PATH}, got\n{}",
            answer.describe()
        ));
    }
    answer.json()["limits"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

/// The object of the limit `name` in [`read`] as the administrator.
pub fn one(vm: &Vm, name: &str) -> Value {
    read(vm, &administrator())
        .into_iter()
        .find(|l| l["name"] == name)
        .unwrap_or_else(|| panic!("no limit {name:?} in GET {LIMITS_PATH}"))
}

/// `PUT /v1/limits/<name>` with `{ "value": value }` as `user`.
pub fn put_as(vm: &Vm, user: &crate::http::User, name: &str, value: &Value) -> Response {
    request(vm, Some(user), "PUT", &path_of(name))
        .json(&json!({ "value": value }))
        .send()
}

/// `DELETE /v1/limits/<name>` as `user`.
pub fn delete_as(vm: &Vm, user: &crate::http::User, name: &str) -> Response {
    request(vm, Some(user), "DELETE", &path_of(name)).send()
}

/// Sets `name` to `value` as the administrator, which must be `200`;
/// returns the answer's object.
pub fn set(vm: &Vm, name: &str, value: u64) -> Value {
    let answer = put_as(vm, &administrator(), name, &json!(value));
    if answer.status != 200 {
        vm.fail(&format!(
            "expected `200` setting {name} to {value}, got\n{}",
            answer.describe()
        ));
    }
    answer.json()
}

/// Puts `name` back as the administrator, which must be `200`.
pub fn put_back(vm: &Vm, name: &str) -> Value {
    let answer = delete_as(vm, &administrator(), name);
    if answer.status != 200 {
        vm.fail(&format!(
            "expected `200` putting {name} back, got\n{}",
            answer.describe()
        ));
    }
    answer.json()
}

/// Fails unless `response` is the platform's answer to a request ended at
/// a limit: `500`, `text/plain`, 1 to 200 bytes, `x-vm-limit` the `word`,
/// and no digit of `number` (the limit's number, when the test knows it)
/// in the body (CONTRACT.md, "A request ended at a limit: what the User is
/// answered").
pub fn assert_ended_at(response: &Response, word: &str, number: Option<u64>) {
    assert_eq!(
        response.status,
        500,
        "expected the `500` of a request ended at `{word}`\n{}",
        response.describe()
    );
    assert_eq!(
        response.header("x-vm-limit"),
        Some(word),
        "expected `x-vm-limit: {word}`\n{}",
        response.describe()
    );
    assert!(
        response
            .header("content-type")
            .is_some_and(|t| t.starts_with("text/plain")),
        "expected `text/plain`\n{}",
        response.describe()
    );
    let length = response.body().len();
    assert!(
        (1..=200).contains(&length),
        "expected a body of 1 to 200 bytes, got {length}\n{}",
        response.describe()
    );
    if let Some(number) = number {
        let text = response.text();
        assert!(
            !text.contains(&number.to_string()),
            "the body holds the limit's number {number}: {text:?}"
        );
    }
}

/// Fails unless `response` is a `500` with no `x-vm-limit`.
pub fn assert_no_limit_header(response: &Response, context: &str) {
    assert!(
        response.header("x-vm-limit").is_none(),
        "{context}: expected no `x-vm-limit`\n{}",
        response.describe()
    );
}

/// The Application the tests of the limits ask (`fixtures/limits.js`).
pub const APP: &str = "limited";

/// Another Application, of `fixtures/honest.js`.
pub const OTHER: &str = "payroll";

/// How long a request of these tests may take before the harness gives up.
pub const REQUEST_WAIT: std::time::Duration = std::time::Duration::from_secs(90);

/// A program with the administrators' Group, [`APP`] (with an own database
/// that has the harness's first tables) and [`OTHER`].
pub struct Limited {
    pub own: crate::own_database::Own,
}

impl Limited {
    pub fn start() -> Self {
        Self::start_with(&crate::vm::VmOptions::new())
    }

    /// As [`Limited::start`], from these options (a memory cap, say).
    pub fn start_with(options: &crate::vm::VmOptions) -> Self {
        Self::start_with_migrations(options, &[])
    }

    /// As [`Limited::start_with`], [`APP`]'s first Version also making
    /// these migrations after the harness's first tables.
    pub fn start_with_migrations(
        options: &crate::vm::VmOptions,
        more: &[crate::own_database::Migration],
    ) -> Self {
        let own = crate::own_database::Own::start_with(options);
        own.create(APP);
        let mut migrations = vec![crate::own_database::first_tables()];
        migrations.extend(more.iter().cloned());
        let body = crate::own_database::version_body_with_migrations(
            &crate::vm::fixture_bundle("limits.js"),
            &[],
            &migrations,
        );
        let sent = own.send_body_verified(APP, &body);
        if sent.status != 201 {
            own.vm.fail(&format!(
                "expected `201` sending limits.js as a Version of {APP:?}, got\n{}",
                sent.describe()
            ));
        }
        own.vm
            .install(OTHER, &crate::vm::fixture_bundle("honest.js"));
        Self { own }
    }

    pub fn vm(&self) -> &Vm {
        &self.own.vm
    }

    /// `GET <path>` of [`APP`] as alice, whatever the answer.
    pub fn get(&self, path: &str) -> Response {
        self.vm()
            .request(APP, path)
            .as_user(&crate::people::alice())
            .timeout(REQUEST_WAIT)
            .send()
    }

    /// As [`Limited::get`], reading an answer of up to `bytes` (a body
    /// larger than the harness's usual cap).
    pub fn get_large(&self, path: &str, bytes: usize) -> Response {
        self.vm()
            .request(APP, path)
            .as_user(&crate::people::alice())
            .timeout(REQUEST_WAIT)
            .answer_up_to(bytes)
            .send()
    }

    /// `GET /sql?sql=<sql>` of [`APP`]; its `answer`.
    pub fn sql(&self, sql: &str) -> Value {
        let answer = self.get(&format!("/sql?sql={}", crate::dev::percent_encode(sql)));
        if answer.status != 200 {
            self.vm().fail(&format!(
                "expected `200` for a statement, got\n{}",
                answer.describe()
            ));
        }
        answer.json()["answer"].clone()
    }

    /// The `printed` records of the request `response` answers.
    pub fn printed_of(&self, response: &Response) -> Vec<Value> {
        self.vm()
            .records_of(response)
            .printed()
            .into_iter()
            .cloned()
            .collect()
    }

    /// Fails unless the next request to [`APP`] and one to [`OTHER`] are
    /// served.
    pub fn assert_still_served(&self) {
        let again = self.get("/spin?ms=1");
        assert_eq!(again.status, 200, "{}", again.describe());
        let other = self
            .vm()
            .request(OTHER, "/")
            .as_user(&crate::people::alice())
            .timeout(REQUEST_WAIT)
            .send();
        assert_eq!(other.status, 200, "{}", other.describe());
    }
}

/// Fails unless `answer` is `{ error: { kind: "limit", limit: word } }`.
pub fn assert_limit_answer(answer: &Value, word: &str) {
    assert_eq!(
        (
            answer["error"]["kind"].as_str(),
            answer["error"]["limit"].as_str()
        ),
        (Some("limit"), Some(word)),
        "expected {{ error: {{ kind: \"limit\", limit: {word:?} }} }}, got {answer}"
    );
}
