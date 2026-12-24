//! Offline Builder reference (#180). The catalogue is discovered through the
//! binary, including topics added after these tests were written.

use std::collections::BTreeSet;
use std::fs;

use blackbox::project::{Tree, new_args, paragraphs, squashed, stand_ins, tarball_path};
use blackbox::tool::{Machine, Run, assert_wrong_command_line};
use serde_json::{Value, json};

fn offline(machine: &Machine, args: &[&str]) -> Run {
    machine.run_with_env(args, &[("PATH", "/no-such-bin")])
}

fn field<'a>(entry: &'a Value, key: &str) -> &'a str {
    entry[key]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| panic!("missing or blank {key}: {entry}"))
}

fn index(machine: &Machine) -> Value {
    let page = offline(machine, &["docs", "--json"]).ok_json();
    let version = offline(machine, &["--version"]).ok_text();
    assert_eq!(
        version.lines().next().unwrap(),
        format!("vibe {}", field(&page, "tool_version"))
    );
    field(&page, "sdk_version");
    assert_eq!(page.get("project_sdk_version"), Some(&Value::Null));
    assert_eq!(page["warnings"], json!([]));
    assert_eq!(page.as_object().unwrap().len(), 5);
    let topics = page["topics"].as_array().unwrap();
    let ids: Vec<_> = topics.iter().map(|t| field(t, "id")).collect();
    assert!(ids.windows(2).all(|w| w[0] < w[1]), "{ids:?}");
    for id in [
        "database",
        "deployment",
        "frontend",
        "jobs",
        "storage",
        "testing",
    ] {
        assert!(ids.contains(&id), "{id} absent from {ids:?}");
    }
    page
}

fn human_page(text: &str, page: &Value) {
    let text = squashed(text);
    for key in ["tool_version", "sdk_version"] {
        assert!(text.contains(field(page, key)), "{text}");
    }
    for topic in page["topics"].as_array().unwrap() {
        for key in topic.as_object().unwrap().keys() {
            let value = squashed(field(topic, key));
            assert!(text.contains(&value), "missing {key}: {value}\n{text}");
        }
    }
}

fn references(markdown: &str) -> BTreeSet<&str> {
    markdown
        .split("vibe docs ")
        .skip(1)
        .map(|tail| {
            tail.split(|c: char| c.is_whitespace() || "`'\"),;:]}".contains(c))
                .next()
                .unwrap()
                .trim_end_matches('.')
        })
        .filter(|id| !id.starts_with('-') && !id.starts_with('<') && !id.starts_with('['))
        .collect()
}

fn mentions(text: &str, alternatives: &[&str]) -> bool {
    alternatives.iter().any(|word| text.contains(word))
}

#[test]
fn every_index_entry_opens_offline_with_examples_and_resolving_cross_references() {
    let machine = Machine::new();
    let page = index(&machine);
    human_page(&offline(&machine, &["docs"]).ok_text(), &page);
    let topics = page["topics"].as_array().unwrap();
    let ids: BTreeSet<_> = topics.iter().map(|t| field(t, "id")).collect();
    for topic in topics {
        let id = field(topic, "id");
        field(topic, "title");
        field(topic, "summary");
        assert_eq!(topic.as_object().unwrap().len(), 3, "{topic}");
        let detail = offline(&machine, &["docs", id, "--json"]).ok_json();
        let body = field(&detail["topics"][0], "body");
        let mut expected = page.clone();
        expected["topics"] = json!([topic]);
        expected["topics"][0]["body"] = json!(body);
        assert_eq!(detail, expected);
        human_page(&offline(&machine, &["docs", id]).ok_text(), &detail);
        for key in ["body", "summary", "title"] {
            let links = references(field(&detail["topics"][0], key));
            assert!(
                links.is_subset(&ids),
                "{id}: unresolved {:?}",
                links.difference(&ids)
            );
        }
        let lower = squashed(body).to_ascii_lowercase();
        assert!(
            mentions(&lower, &["```", "`vibe ", "`npm ", "~~~"]),
            "{id}: no example"
        );
        assert!(
            mentions(
                &lower,
                &[
                    "prereq",
                    "require",
                    "need",
                    "before",
                    "first",
                    "must",
                    "start with",
                    "depend",
                    "assum"
                ]
            ),
            "{id}: no prerequisites"
        );
        let guidance: &[&[&str]] = match id {
            "storage" => &[&["private"], &["shared"]],
            "testing" => &[
                &["allow", "grant", "authoriz"],
                &["deni", "deny", "refus", "forbidden", "403"],
                &["--as"],
            ],
            "frontend" => &[
                &["vite"],
                &[
                    "build-free",
                    "no build",
                    "no-build",
                    "without a build",
                    "plain",
                    "static",
                ],
            ],
            "deployment" => &[&["vibe check"], &["vibe deploy"]],
            _ => &[],
        };
        for words in guidance {
            assert!(mentions(&lower, words), "{id}: missing {words:?}");
        }
    }
}

#[test]
fn search_filters_the_index_by_literal_substrings_including_body_only_hits() {
    let machine = Machine::new();
    let page = index(&machine);
    let topics = page["topics"].as_array().unwrap();
    let details: Vec<_> = topics
        .iter()
        .map(|t| offline(&machine, &["docs", field(t, "id"), "--json"]).ok_json())
        .collect();
    // Choose a real word from a body that is absent from every index field.
    let metadata = topics
        .iter()
        .flat_map(|t| ["id", "title", "summary"].map(|k| field(t, k)))
        .collect::<Vec<_>>()
        .join("\n")
        .to_ascii_lowercase();
    let body_only = details
        .iter()
        .flat_map(|d| field(&d["topics"][0], "body").split(|c: char| !c.is_ascii_alphabetic()))
        .find(|word| word.len() >= 5 && !metadata.contains(&word.to_ascii_lowercase()))
        .unwrap();
    for query in [
        "TaBaS",
        field(&topics[0], "title"),
        field(&topics[1], "summary"),
        body_only,
        ".*[no-such-topic]",
    ] {
        let needle = query.to_ascii_lowercase();
        let mut hits = Vec::new();
        let mut misses = Vec::new();
        for (topic, detail) in topics.iter().zip(&details) {
            if ["id", "title", "summary", "body"].iter().any(|k| {
                field(&detail["topics"][0], k)
                    .to_ascii_lowercase()
                    .contains(&needle)
            }) {
                hits.push(topic);
            } else {
                misses.push(topic);
            }
        }
        if query.starts_with(".*") {
            assert!(hits.is_empty());
        }
        let mut expected = page.clone();
        expected["topics"] = json!(hits);
        let upper = query.to_ascii_uppercase();
        assert_eq!(
            offline(&machine, &["docs", "--search", &upper, "--json"]).ok_json(),
            expected,
            "{query}"
        );
        let text = offline(&machine, &["docs", "--search", &upper]).ok_text();
        human_page(&text, &expected);
        for missed in misses {
            assert!(
                !squashed(&text).contains(&squashed(field(missed, "summary"))),
                "{text}"
            );
        }
    }
}

#[test]
fn topics_are_exact_ids_not_paths_and_bad_search_is_usage() {
    let machine = Machine::new();
    fs::write(machine.cwd().join("jobs.md"), "private-file-marker").unwrap();
    for id in ["job", "JOBS", "jobs.md", "./jobs.md", "unknown-topic"] {
        for message in [
            offline(&machine, &["docs", id, "--json"]).json_error(1, "topic-not-found"),
            offline(&machine, &["docs", id]).text_error(1),
        ] {
            assert!(
                message.contains("vibe docs") && !message.contains("private-file-marker"),
                "{message}"
            );
        }
    }
    for args in [
        &["docs", "jobs", "--search", "jobs"][..],
        &["docs", "--search", ""],
        &["docs", "--search", " \t\n", "--json"],
    ] {
        assert_wrong_command_line(&offline(&machine, args));
    }
}

#[test]
fn both_starters_ship_the_whole_live_index_and_keep_the_short_safety_rules() {
    let machine = Machine::new();
    let page = index(&machine);
    let ids: BTreeSet<_> = page["topics"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| field(t, "id"))
        .collect();
    for name in ["plain", "vite"] {
        let mut args = new_args(name, None);
        if name == "vite" {
            args.extend(["--template", "vite"]);
        }
        offline(&machine, &args).ok_json();
        let dir = machine.cwd().join(name);
        assert!(
            dir.join(tarball_path(field(&page, "sdk_version")))
                .is_file()
        );
        let guide = fs::read_to_string(dir.join("AGENTS.md")).unwrap();
        assert!(
            guide.len() <= 16 * 1024 && guide.lines().count() <= 120,
            "{name}"
        );
        assert_eq!(references(&guide), ids, "{name}");
        let rules = paragraphs(&guide.to_ascii_lowercase());
        for (subject, action) in [
            (
                &["vibe pull", "grant", "access"][..],
                &["refus", "deni", "ask", "permission"][..],
            ),
            (
                &["deploy", "share", "publish"],
                &["confirm", "ask", "approv", "explicit", "permission"],
            ),
            (
                &["destruct", "drop ", "delet", "data loss", "lose data"],
                &[
                    "confirm", "ask", "approv", "never", "explicit", "warn", "stop",
                ],
            ),
            (
                &["vibe check"],
                &["vibe request", "test", "verif", "deploy", "before"],
            ),
        ] {
            assert!(
                rules
                    .iter()
                    .any(|p| mentions(p, subject) && mentions(p, action)),
                "{name}: missing rule for {subject:?}"
            );
        }
    }
}

#[test]
fn installed_metadata_only_with_build_equality_workspace_and_actionable_warnings() {
    let machine = Machine::new();
    let page = index(&machine);
    let bundled = field(&page, "sdk_version");
    let base = bundled.split_once("-sdk.h").unwrap().0;
    let other = format!("{base}-sdk.h{}", "f".repeat(64));
    let dir = machine.cwd().join("existing");
    offline(&machine, &new_args("existing", None)).ok_json();
    fs::write(dir.join("AGENTS.md"), "Builder's own instructions").unwrap();
    fs::write(dir.join("manifest.ts"), "throw new Error('do not load me')").unwrap();
    let bin = stand_ins(
        &machine.root().join("bin"),
        &[("node", ": > \"$HOME/ran\""), ("npm", ": > \"$HOME/ran\"")],
    );
    let run = |args: &[&str]| machine.run_with_env(args, &[("PATH", bin.to_str().unwrap())]);
    let sdk = dir.join("node_modules/@vm/sdk");
    fs::create_dir_all(&sdk).unwrap();
    for (installed, mismatch) in [
        (None, false),
        (Some(bundled), false),
        (Some(base), false),
        (Some("0.0.0"), true),
        (Some(other.as_str()), true),
        (Some("99.0.0"), true),
    ] {
        if let Some(version) = installed {
            fs::write(
                sdk.join("package.json"),
                json!({"name":"@vm/sdk","version":version}).to_string(),
            )
            .unwrap();
        }
        let before = Tree::of(&dir);
        let result = run(&["docs", "--project", "existing", "--json"]).ok_json();
        let text = run(&["docs", "--project", "existing"]).ok_text();
        let mut expected = page.clone();
        expected["project_sdk_version"] = json!(installed);
        expected["warnings"] = result["warnings"].clone();
        assert_eq!(result, expected);
        human_page(&text, &result);
        let warnings = result["warnings"].as_array().unwrap();
        assert_eq!(!warnings.is_empty(), mismatch, "{result}");
        if let Some(version) = installed {
            assert!(text.contains(version), "{text}");
        }
        if !mismatch {
            assert!(!text.contains("vibe sdk update"), "{text}");
        } else {
            let warning = warnings
                .iter()
                .map(|w| w.as_str().unwrap())
                .collect::<Vec<_>>()
                .join(" ");
            for words in [&warning, &text] {
                assert!(
                    !mentions(
                        &words.to_ascii_lowercase(),
                        &[
                            "server version:",
                            "installation version:",
                            "remote version:"
                        ]
                    ),
                    "{words}"
                );
                for required in [installed.unwrap(), bundled, "vibe sdk update"] {
                    assert!(words.contains(required), "{words}");
                }
                if installed == Some(other.as_str()) {
                    assert!(
                        !mentions(&words.to_ascii_lowercase(), &["older", "newer"]),
                        "{words}"
                    );
                }
            }
        }
        assert_eq!(before.differences(&Tree::of(&dir)), Vec::<String>::new());
        assert!(!machine.home().join("ran").exists());
    }
    let local = machine.cwd().join("node_modules/@vm/sdk");
    fs::create_dir_all(&local).unwrap();
    fs::write(
        local.join("package.json"),
        json!({"name":"@vm/sdk","version":bundled}).to_string(),
    )
    .unwrap();
    let here = offline(&machine, &["docs", "jobs", "--json"]).ok_json();
    assert_eq!(here["project_sdk_version"], bundled);
    assert_eq!(here["warnings"], json!([]));
    let there = offline(
        &machine,
        &[
            "docs",
            "--project",
            "existing",
            "--search",
            "jobs",
            "--json",
        ],
    )
    .ok_json();
    assert_eq!(there["project_sdk_version"], "99.0.0");
    assert!(!there["warnings"].as_array().unwrap().is_empty());
}
