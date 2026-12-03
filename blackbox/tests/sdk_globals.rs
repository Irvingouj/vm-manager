//! The declarations of the globals and the running program cannot drift
//! apart unseen (CONTRACT.md, "A project is type-checked against what the
//! platform serves: The declarations and the running program cannot drift
//! apart unseen"). One test holds both directions against a deployed
//! Application (`fixtures/globals-walk.js`) that answers, at load and in a
//! request, the own property names of its `globalThis` and the `typeof` of
//! each name it is sent:
//!
//! - every name `sdk/globals.d.ts` declares (as the SDK's tooling prints
//!   them: `node sdk/tooling/main.js globals`) is there;
//! - every own property of `globalThis` is declared, is one of the standard
//!   built-ins ES2022 declares (TypeScript's `lib.es2022`, read by
//!   `fixtures/globals/es2022-names.mjs`), or is kept out on purpose
//!   (`sdk/globals-kept-out.json`, each with its reason);
//! - the list kept out says only what is true: no name on it is declared,
//!   each is one the program has (or one of ES2022's that it lacks), and
//!   each has a reason.
//!
//! Every offending name is printed at once, so that one run says
//! everything.

use std::collections::BTreeSet;
use std::fs;

use blackbox::Vm;
use blackbox::http::{keys_of, strings_of};
use blackbox::people::alice;
use blackbox::sdk::{node, repository_root};
use serde_json::{Value, json};

/// A JSON array of names a command printed; fails unless it ended with 0.
fn names_printed(args: &[&str]) -> BTreeSet<String> {
    let printed = node(args);
    assert_eq!(
        printed.code,
        Some(0),
        "`node {}` did not end with 0\n{}\n{}",
        args.join(" "),
        printed.stdout,
        printed.stderr
    );
    let names: Vec<String> = serde_json::from_str(&printed.stdout).unwrap_or_else(|e| {
        panic!(
            "`node {}` did not print a JSON array of names: {e}\n{}",
            args.join(" "),
            printed.stdout
        )
    });
    names.into_iter().collect()
}

/// `sdk/globals-kept-out.json`: each name with its reason.
fn kept_out() -> Vec<(String, String)> {
    let path = repository_root().join("sdk/globals-kept-out.json");
    let text =
        fs::read_to_string(&path).unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
    let entries: Vec<Value> = serde_json::from_str(&text)
        .unwrap_or_else(|e| panic!("{} is not a JSON array: {e}", path.display()));
    entries
        .iter()
        .map(|entry| {
            let mut members: Vec<&str> = entry
                .as_object()
                .map(|o| o.keys().map(String::as_str).collect())
                .unwrap_or_default();
            members.sort_unstable();
            assert_eq!(
                members,
                ["name", "reason"],
                "expected each entry kept out to be {{ name, reason }}, got {entry}"
            );
            (
                entry["name"].as_str().unwrap_or_default().to_owned(),
                entry["reason"].as_str().unwrap_or_default().to_owned(),
            )
        })
        .collect()
}

fn strings(value: &Value) -> BTreeSet<String> {
    strings_of(value).into_iter().collect()
}

/// What `sdk/globals.d.ts` declares, as `fixtures/globals/declared-members.mjs`
/// reads it with TypeScript's checker: the rows of members, and every name
/// declared or referred to as a type. A member of the language's own
/// library (`lib.es*.d.ts`) is in a row's `language`, not its `members`.
fn declarations() -> Value {
    let printed = node(&["blackbox/fixtures/globals/declared-members.mjs"]);
    assert_eq!(
        printed.code,
        Some(0),
        "`node blackbox/fixtures/globals/declared-members.mjs` did not end with 0\n{}\n{}",
        printed.stdout,
        printed.stderr
    );
    serde_json::from_str(&printed.stdout).unwrap_or_else(|e| {
        panic!(
            "the declarations' members are not JSON: {e}\n{}",
            printed.stdout
        )
    })
}

/// A row of `sdk/tooling/globals-members-omitted.json`.
struct Omitted {
    of: String,
    member: String,
    reason: String,
}

/// `sdk/tooling/globals-members-omitted.json`, or what is wrong with it.
fn omitted() -> Result<Vec<Omitted>, String> {
    let path = repository_root().join("sdk/tooling/globals-members-omitted.json");
    let text =
        fs::read_to_string(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let entries: Vec<Value> = serde_json::from_str(&text)
        .map_err(|e| format!("{} is not a JSON array: {e}", path.display()))?;
    entries
        .iter()
        .map(|entry| {
            let mut members = keys_of(entry);
            members.sort();
            if members != ["member", "of", "reason"] {
                return Err(format!(
                    "expected each row omitted to be {{ of, member, reason }}, got {entry}"
                ));
            }
            Ok(Omitted {
                of: entry["of"].as_str().unwrap_or_default().to_owned(),
                member: entry["member"].as_str().unwrap_or_default().to_owned(),
                reason: entry["reason"].as_str().unwrap_or_default().to_owned(),
            })
        })
        .collect()
}

/// The classes whose members cannot be seen from outside: no instance can
/// be made with no effect outside the Application, and the prototype does
/// not show them. Their prototype's members are not compared; each row
/// must stay true (no instance made, and none of the declared members on
/// the prototype), and the count only shrinks.
const UNOBSERVABLE: [(&str, &str); 0] = [];
/// How many rows [`UNOBSERVABLE`] holds: lowered when one is taken out,
/// never raised (every class served can be seen today: an instance is made
/// of each, or taken, but `ReadableStreamBYOBRequest`, whose prototype
/// shows its members).
const UNOBSERVABLE_AT_MOST: usize = 0;

#[test]
fn every_global_declared_is_there_and_every_global_there_is_declared_or_kept_out() {
    // Red now: the tooling has no `globals` command and there is no
    // `sdk/globals.d.ts` nor `sdk/globals-kept-out.json`; the first of them
    // fails first.
    let declared = names_printed(&["sdk/tooling/main.js", "globals"]);
    let es2022 = names_printed(&["blackbox/fixtures/globals/es2022-names.mjs"]);
    let kept = kept_out();
    let kept_names: BTreeSet<String> = kept.iter().map(|(n, _)| n.clone()).collect();

    let declarations = declarations();
    let rows: Vec<Value> = declarations["members"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert!(
        rows.iter().any(|r| r["path"] == "console"),
        "the members of the declarations were not read: {declarations}"
    );
    let mut offending = Vec::new();
    let omitted = omitted().unwrap_or_else(|problem| {
        offending.push(problem);
        Vec::new()
    });
    let mut sent: Vec<Value> = rows
        .iter()
        .map(|r| json!({ "path": r["path"], "kind": r["kind"], "members": r["members"] }))
        .collect();
    sent.extend(
        omitted
            .iter()
            .map(|o| json!({ "path": o.of, "kind": "any", "members": [o.member] })),
    );

    let vm = Vm::with_stand_in(&[("globals", "globals-walk.js")]);
    let asked: Vec<&String> = declared.iter().chain(&es2022).chain(&kept_names).collect();
    let body = json!({ "names": asked, "members": sent });
    let response = vm
        .request("globals", "/report")
        .method("POST")
        .as_user(&alice())
        .json(&body)
        .send();
    if response.status != 200 {
        vm.fail(&format!(
            "expected 200 from the fixture's report, got\n{}",
            response.describe()
        ));
    }
    let report = response.json();

    let mut kept_true = BTreeSet::new();
    for (when, scope) in [
        ("at load", &report["atLoad"]),
        ("in a request", &report["inRequest"]),
    ] {
        let own = strings(&scope["own"]);
        assert!(
            own.len() > 20,
            "{when}: the fixture's own names of globalThis were not read: {scope}"
        );
        let type_of = |name: &str| scope["typeofs"][name].as_str().unwrap_or("?").to_owned();
        let has = |name: &str| own.contains(name) || type_of(name) != "undefined";

        let missing: Vec<String> = declared
            .iter()
            .filter(|n| type_of(n) == "undefined" || type_of(n).starts_with("threw"))
            .map(|n| format!("{n} ({})", type_of(n)))
            .collect();
        if !missing.is_empty() {
            offending.push(format!(
                "{when}, declared in sdk/globals.d.ts and not there: {missing:?}"
            ));
        }
        let undeclared: Vec<&String> = own
            .iter()
            .filter(|n| !declared.contains(*n) && !es2022.contains(*n) && !kept_names.contains(*n))
            .collect();
        if !undeclared.is_empty() {
            offending.push(format!(
                "{when}, own properties of globalThis neither declared, nor ES2022's, nor kept out: {undeclared:?}"
            ));
        }
        let es_lacking: Vec<&String> = es2022
            .iter()
            .filter(|n| !has(n) && !kept_names.contains(*n))
            .collect();
        if !es_lacking.is_empty() {
            offending.push(format!(
                "{when}, ES2022's built-ins the program lacks and the list does not keep out: {es_lacking:?}"
            ));
        }
        for name in &kept_names {
            let lacking_es = es2022.contains(name) && !has(name);
            let own_extra = own.contains(name) && !es2022.contains(name);
            if lacking_es || own_extra {
                kept_true.insert(name.clone());
            }
        }
    }
    // A name kept out is true when it is so at load or in a request: the
    // handler's slot `default` is there only once the module has run.
    let untrue: Vec<&String> = kept_names.difference(&kept_true).collect();
    if !untrue.is_empty() {
        offending.push(format!(
            "kept out but not a name the program has (nor one of ES2022's it lacks), at load or in a request: {untrue:?}"
        ));
    }
    let both: Vec<&String> = kept_names.intersection(&declared).collect();
    if !both.is_empty() {
        offending.push(format!("kept out and also declared: {both:?}"));
    }
    let no_reason: Vec<&String> = kept
        .iter()
        .filter(|(_, reason)| reason.trim().is_empty())
        .map(|(name, _)| name)
        .collect();
    if !no_reason.is_empty() {
        offending.push(format!("kept out with no reason: {no_reason:?}"));
    }
    if kept.len() != kept_names.len() {
        offending.push(format!(
            "a name kept out twice: {} entries, {} names",
            kept.len(),
            kept_names.len()
        ));
    }
    members_disagree(&report, &rows, &omitted, &declared, &mut offending);
    assert!(
        offending.is_empty(),
        "the declarations, the lists kept out and omitted, and the running program disagree:\n{}",
        offending.join("\n")
    );
}

/// The members of the declarations against the running program, both
/// ways (CONTRACT.md, "Members"): what each declared row gives is there
/// (an optional member too: a member declared and never there is still
/// declared), and each row of the omitted list names a member of a declared
/// global that is not there and is not declared, with a reason.
fn members_disagree(
    report: &Value,
    rows: &[Value],
    omitted: &[Omitted],
    declared: &BTreeSet<String>,
    offending: &mut Vec<String>,
) {
    let looked: Vec<Value> = report["members"].as_array().cloned().unwrap_or_default();
    assert_eq!(
        looked.len(),
        rows.len() + omitted.len(),
        "the fixture did not look at every row it was sent: {report}"
    );
    let made = &report["made"];
    for (row, seen) in rows.iter().zip(&looked) {
        let path = row["path"].as_str().unwrap_or_default();
        let kind = row["kind"].as_str().unwrap_or_default();
        if seen["found"] != json!(true) {
            offending.push(format!("{path}: declared, and no object there to look at"));
            continue;
        }
        let absent = strings(&seen["absent"]);
        let members = strings(&row["members"]);
        let optional = strings(&row["optional"]);
        if let Some((_, reason)) = UNOBSERVABLE.iter().find(|(name, _)| *name == path)
            && kind == "prototype"
        {
            let instance_made = made[path] == json!("ok");
            if instance_made || absent.len() < members.len() {
                offending.push(format!(
                    "{path} is counted as a class whose members cannot be seen ({reason}), but they can (an instance made: {instance_made}; members seen: {:?}): take its row out",
                    members.difference(&absent).collect::<Vec<_>>()
                ));
            }
            continue;
        }
        if !absent.is_empty() {
            let said: Vec<String> = absent
                .iter()
                .map(|m| {
                    if optional.contains(m) {
                        format!("{m} (optional)")
                    } else {
                        m.clone()
                    }
                })
                .collect();
            let instance = if kind == "prototype" {
                match made[path].as_str() {
                    Some("ok") => ", looked for on an instance",
                    Some(_) => ", no instance made (it threw), looked for on the prototype",
                    None => ", looked for on the prototype",
                }
            } else {
                ""
            };
            offending.push(format!(
                "{path} ({kind}{instance}): declared and not there: {said:?}"
            ));
        }
    }
    assert_eq!(
        UNOBSERVABLE.len(),
        UNOBSERVABLE_AT_MOST,
        "the classes whose members cannot be seen are counted, and the count only shrinks: a row taken out lowers UNOBSERVABLE_AT_MOST with it"
    );
    for (row, seen) in omitted.iter().zip(looked.iter().skip(rows.len())) {
        let at = format!("omitted {}.{}", row.of, row.member);
        if row.reason.trim().is_empty() {
            offending.push(format!("{at}: no reason"));
        }
        let global = row.of.split('.').next().unwrap_or_default();
        if !declared.contains(global) {
            offending.push(format!("{at}: `{global}` is not a declared global"));
        }
        if !strings(&seen["absent"]).contains(&row.member) {
            offending.push(format!(
                "{at}: the running program has it, so it is not to be omitted: take its row out"
            ));
        }
        let also_declared = rows
            .iter()
            .any(|r| r["path"] == row.of.as_str() && strings(&r["members"]).contains(&row.member));
        if also_declared {
            offending.push(format!("{at}: omitted and also declared"));
        }
        let of_the_language = rows
            .iter()
            .any(|r| r["path"] == row.of.as_str() && strings(&r["language"]).contains(&row.member));
        if of_the_language {
            offending.push(format!(
                "{at}: a member of the language's own library, which these declarations do not give and the test does not compare: take its row out"
            ));
        }
    }
}

#[test]
fn the_declarations_hold_nothing_of_a_canvas_webgl_a_service_worker_or_a_window() {
    // Passes now; pins an explicit list (it was a few prefixes)
    // (CONTRACT.md, "Members": "The
    // declarations hold no interface of WebGL, of a canvas, of a service
    // worker or of a window"). The names are read with TypeScript's parser:
    // every name declared, and every name used as a type, in
    // sdk/globals.d.ts (comments are not read).
    let declarations = declarations();
    let names = strings(&declarations["names"]);
    assert!(
        names.contains("Request") && names.contains("Console"),
        "the names of the declarations were not read: {declarations}"
    );
    // Held by an explicit list (CONTRACT.md, "Members"): every name
    // sdk/tooling/globals-narrowed.json leaves out of a union, every name
    // in sdk/globals-kept-out.json, and these families of lib.webworker by
    // prefix.
    let mut refused: BTreeSet<String> = kept_out().into_iter().map(|(name, _)| name).collect();
    let narrowed_path = repository_root().join("sdk/tooling/globals-narrowed.json");
    let narrowed: Value = serde_json::from_str(
        &fs::read_to_string(&narrowed_path)
            .unwrap_or_else(|e| panic!("cannot read {}: {e}", narrowed_path.display())),
    )
    .unwrap_or_else(|e| panic!("{} is not JSON: {e}", narrowed_path.display()));
    for row in narrowed.as_array().into_iter().flatten() {
        refused.extend(strings(&row["members"]));
    }
    assert!(
        refused.contains("MessagePort") && refused.contains("RTCDataChannel"),
        "the harness's own check: the narrowed unions were read: {refused:?}"
    );
    // A name left out of a union, or kept out, is forbidden only when it is
    // not a served global (`sdk/tooling/globals-served.json`'s `served`) nor
    // a name of the language's library (`ArrayBuffer`).
    let served_path = repository_root().join("sdk/tooling/globals-served.json");
    let served_file: Value = serde_json::from_str(
        &fs::read_to_string(&served_path)
            .unwrap_or_else(|e| panic!("cannot read {}: {e}", served_path.display())),
    )
    .unwrap_or_else(|e| panic!("{} is not JSON: {e}", served_path.display()));
    let served = strings(&served_file["served"]);
    assert!(
        served.contains("ReadableStream"),
        "the harness's own check: the served globals were read: {served:?}"
    );
    let language = names_printed(&["blackbox/fixtures/globals/es2022-names.mjs"]);
    refused.retain(|n| !served.contains(n) && !language.contains(n));
    let families = [
        "WebGL",
        "WEBGL_",
        "OES_",
        "EXT_",
        "KHR_",
        "OVR_",
        "ANGLE_",
        "Canvas",
        "OffscreenCanvas",
        "ImageBitmap",
        "ImageData",
        "Path2D",
        "TextMetrics",
        "DOMMatrix",
        "DOMPoint",
        "DOMRect",
        "Video",
        "Audio",
        "Media",
        "RTC",
        "ServiceWorker",
        "Window",
        "Worker",
        "MessagePort",
        "MessageChannel",
        "MessageEvent",
        "BroadcastChannel",
        "WebSocket",
        "EventSource",
        "XMLHttpRequest",
        "IDB",
        "Cache",
        "Notification",
        "Push",
        "Storage",
        "Navigator",
        "Lock",
        "Permission",
        "FontFace",
        "FileSystem",
        "WebTransport",
        "GPU",
    ];
    let browser: Vec<&String> = names
        .iter()
        // `XMLHttpRequestBodyInit` is the standard's own name for the type of
        // a request's or a response's body (`BodyInit` is `ReadableStream |
        // XMLHttpRequestBodyInit` in TypeScript's library), no interface of
        // `XMLHttpRequest`; the declarations keep the library's names.
        .filter(|n| n.as_str() != "XMLHttpRequestBodyInit")
        .filter(|n| refused.contains(*n) || families.iter().any(|p| n.starts_with(p)))
        .collect();
    assert!(
        browser.is_empty(),
        "sdk/globals.d.ts declares or refers to these names of a canvas, WebGL, a media frame, a service worker or a window: {browser:?}"
    );
}

#[test]
fn the_declarations_do_not_cut_the_languages_types() {
    // Red now: `interface DOMException extends Omit<Error, "cause">`
    // (CONTRACT.md, "Members": a member a declared global has from the
    // language's own library is not compared, and the declarations do not
    // cut the language's types). Read as text: no `extends Omit<` at all
    // (no type of these declarations is built by cutting another).
    let text = fs::read_to_string(repository_root().join("sdk/globals.d.ts"))
        .unwrap_or_else(|e| panic!("cannot read sdk/globals.d.ts: {e}"));
    let cut: Vec<&str> = text
        .lines()
        .filter(|line| line.contains("extends Omit<"))
        .collect();
    assert!(
        cut.is_empty(),
        "sdk/globals.d.ts builds a type by cutting another: {cut:?}"
    );
}

#[test]
fn every_transferable_the_declarations_name_is_transferred_by_structured_clone() {
    // Red now: an ArrayBuffer is transferred; a ReadableStream and a
    // WritableStream are cloned as no stream and left unlocked; a
    // TransformStream throws "function could not be cloned". CONTRACT.md,
    // "Members": what the
    // declarations name is there and does what the standard says. For each
    // member of the declared union `Transferable` (read with TypeScript's
    // parser), the running Application makes one, calls
    // `structuredClone(x, { transfer: [x] })`, and says whether the clone is
    // of the same class and what became of the original: an ArrayBuffer is
    // detached (`byteLength` 0), a stream is locked.
    let members = names_printed(&[
        "blackbox/fixtures/globals/union-members.mjs",
        "Transferable",
    ]);
    assert!(
        members.contains("ArrayBuffer"),
        "the harness's own check: the union was read: {members:?}"
    );
    let vm = Vm::with_stand_in(&[("globals", "globals-walk.js")]);
    let response = vm
        .request("globals", "/transfer")
        .method("POST")
        .as_user(&alice())
        .json(&json!({ "names": members }))
        .send();
    if response.status != 200 {
        vm.fail(&format!(
            "expected 200 from the fixture's transfer, got\n{}",
            response.describe()
        ));
    }
    let answer = response.json();
    let mut failed = Vec::new();
    for name in &members {
        let got = &answer[name.as_str()];
        let original = &got["original"];
        let as_standard = match name.as_str() {
            "ArrayBuffer" => original["byteLength"] == 0,
            "ReadableStream" | "WritableStream" => original["locked"] == true,
            "TransformStream" => original["readable"] == true && original["writable"] == true,
            _ => false,
        };
        if got["sameClass"] != true || !as_standard {
            failed.push(format!("{name}: {got}"));
        }
    }
    assert!(
        failed.is_empty(),
        "these members of `Transferable` are not transferred as the standard says (or the walk cannot make them): {failed:?}\nall: {answer}"
    );
}
