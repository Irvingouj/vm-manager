//! The limits in the local run (CONTRACT.md, "Limits per request: The
//! local run"): `vibe request` and `vibe dev` run with the defaults or with
//! the `limits` of `vibe.dev.json`; a `limits` that is not that shape is
//! `test-users-file`; `x-vm-limit` and the count of calls are as on the
//! platform; `vibe pull` writes no `limits`.
//!
//! `vibe request` prints the request's `limits` (the array an entry of the
//! Application's logs has) with `--json`, and in words a line for each
//! record after the uncaught errors.

use blackbox::dev::Dev;
use blackbox::local::{BUILDER, Board, dev_json, write_dev_json};
use serde_json::{Value, json};

const APP: &str = "local-limits";

const HANDLER: &str = r#"import { defineApp } from "@vm/sdk";
import manifest from "../manifest.ts";

declare const env: { VM: { invoke(operation: string, args: unknown): Promise<unknown> } };

export default defineApp(manifest, {
  async fetch(request) {
    const url = new URL(request.url);
    const n = Number(url.searchParams.get("n") ?? "0");
    if (url.pathname === "/rows") {
      // One statement of six rows on the pulled `devops`, then, with
      // `throw`, an uncaught error.
      const answer = await env.VM.invoke("query", { resource: "devops", sql: "select generate_series(1, 6)" });
      if (url.searchParams.get("throw")) throw new Error("thrown after the rows");
      return Response.json({ answer });
    }
    if (url.pathname === "/spin") {
      const until = Date.now() + n;
      while (Date.now() < until) {
        // spin
      }
      return Response.json({ spun: n });
    }
    // n calls of an operation the host does not know, each answered.
    const counts: Record<string, number> = {};
    for (let i = 0; i < n; i++) {
      const answer = (await env.VM.invoke("nonesuch", {})) as {
        ok?: unknown;
        error?: { kind: string; limit?: string };
        refused?: { refusal?: { reason?: string } };
      };
      const kind = answer.error
        ? `error:${answer.error.kind}:${answer.error.limit ?? ""}`
        : answer.refused
          ? `refused:${answer.refused.refusal?.reason}`
          : "other";
      counts[kind] = (counts[kind] ?? 0) + 1;
    }
    return Response.json({ counts });
  },
});
"#;

/// A pulled project with [`HANDLER`] as its code.
fn board() -> Board {
    let board = Board::named(APP, "read", "read");
    board.project.write("src/index.ts", HANDLER);
    board
}

/// Sets `limits` in the project's `vibe.dev.json`, keeping the rest.
fn with_limits(board: &Board, limits: Value) {
    let mut file = dev_json(board.dir());
    file["limits"] = limits;
    write_dev_json(board.dir(), &file);
}

/// Passes now; pins that a pull writes no `limits`.
#[test]
fn a_pull_writes_no_limits() {
    let board = board();
    let file = dev_json(board.dir());
    assert!(file.get("limits").is_none(), "{file}");
}

/// Red now: `vibe.dev.json` has no `limits`, and the local run says no
/// `x-vm-limit`.
#[test]
fn vm_request_runs_under_the_limits_of_vm_dev_json_and_the_defaults_without() {
    let board = board();
    // Half a second of CPU is under the default 2 seconds.
    let spun = board.request_ok("/spin?n=500", BUILDER, &["--timeout", "60"]);
    assert_eq!(spun.status(), 200, "{}", spun.describe());
    with_limits(
        &board,
        json!({ "request-cpu": 100, "request-operations": 3 }),
    );
    let spun = board.request_ok("/spin?n=500", BUILDER, &["--timeout", "60"]);
    assert_eq!(spun.status(), 500, "{}", spun.describe());
    assert_eq!(
        spun.body["headers"]["x-vm-limit"][0],
        "cpu",
        "{}",
        spun.describe()
    );
    // The count of calls: three answered as themselves, two `operations`.
    let called = board.request_ok("/calls?n=5", BUILDER, &["--timeout", "60"]);
    assert_eq!(called.status(), 200, "{}", called.describe());
    assert_eq!(
        called.json()["counts"],
        json!({ "refused:unknown-operation": 3, "error:limit:operations": 2 }),
        "{}",
        called.describe()
    );
}

/// Red now: `vibe dev` does not take `limits` from `vibe.dev.json`.
#[test]
fn vm_dev_ends_a_loop_at_a_lowered_request_cpu_with_x_vm_limit_cpu() {
    let board = board();
    with_limits(&board, json!({ "request-cpu": 100 }));
    let dev = Dev::start(&board.local, board.dir(), APP);
    let mut browser = dev.browser();
    browser.choose(BUILDER);
    let spun = browser.get("/spin?n=1500");
    assert_eq!(spun.status, 500, "{}", spun.describe());
    assert_eq!(
        spun.header("x-vm-limit"),
        Some("cpu"),
        "{}",
        spun.describe()
    );
    dev.stop("INT").expect_code(0);
}

/// Red now: a `limits` of another shape is not refused.
#[test]
fn a_limits_of_another_shape_is_test_users_file() {
    let board = board();
    for limits in [
        json!(5),
        json!(["request-cpu"]),
        json!({ "no-such-limit": 5 }),
        json!({ "request-cpu": 49 }),
        json!({ "request-cpu": 60_001 }),
        json!({ "request-cpu": "100" }),
        json!({ "request-cpu": 100.5 }),
    ] {
        with_limits(&board, limits.clone());
        board
            .request("/spin?n=1", BUILDER, &["--timeout", "60"])
            .json_error(1, "test-users-file");
    }
    // The least and the most are taken.
    for limits in [
        json!({ "request-cpu": 50 }),
        json!({ "request-cpu": 60_000 }),
        json!({}),
    ] {
        with_limits(&board, limits.clone());
        let answer = board.request_ok("/spin?n=1", BUILDER, &["--timeout", "60"]);
        assert_eq!(answer.status(), 200, "{limits}: {}", answer.describe());
    }
}

/// Red now: `vibe request` prints no `limits`.
#[test]
fn vm_request_prints_the_request_s_limits_in_json_and_in_words() {
    let board = board();
    with_limits(&board, json!({ "statement-rows": 5 }));
    let none = board.request_ok("/spin?n=1", BUILDER, &["--timeout", "60"]);
    assert_eq!(none.body["limits"], json!([]), "{}", none.describe());
    let rows = board.request_ok("/rows", BUILDER, &["--timeout", "60"]);
    assert_eq!(rows.status(), 200, "{}", rows.describe());
    assert_eq!(
        rows.json()["answer"]["error"],
        json!({ "kind": "limit", "limit": "rows" }),
        "{}",
        rows.describe()
    );
    assert_eq!(
        rows.body["limits"],
        json!([{ "limit": "rows", "operation": "query", "times": 1 }]),
        "{}",
        rows.describe()
    );
    // In words: a line for the record, after the uncaught error.
    let words =
        board
            .local
            .request_in_words(board.dir(), "/rows?throw=1", BUILDER, &["--timeout", "60"]);
    words.expect_code(0);
    let lines: Vec<&str> = words.stdout.lines().collect();
    let uncaught = lines
        .iter()
        .position(|l| l.contains("thrown after the rows"))
        .unwrap_or_else(|| panic!("the uncaught error in the words\n{}", words.stdout));
    let record = lines
        .iter()
        .position(|l| l.contains("rows") && l.contains("query") && !l.contains("thrown"))
        .unwrap_or_else(|| panic!("a line for the record `rows` in `query`\n{}", words.stdout));
    assert!(
        record > uncaught,
        "the record's line after the uncaught errors\n{}",
        words.stdout
    );
}
