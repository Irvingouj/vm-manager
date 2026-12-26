//! Deploy help and deployment-doc regression checks for preparation-only
//! `--timeout`, sending limits, static-file checks and mapping fallback.

use blackbox::project::{holds_number, squashed};
use blackbox::release::read_repository_file;
use blackbox::tool::Machine;

fn option_block<'a>(help: &'a str, option: &str) -> &'a str {
    let rest = help
        .split_once(option)
        .unwrap_or_else(|| panic!("help has no {option}"))
        .1;
    let block = rest.split("\n      --").next().unwrap_or(rest);
    block.split("\n  -").next().unwrap_or(block)
}

fn trimmed(text: &str) -> String {
    text.lines()
        .map(str::trim_end)
        .collect::<Vec<_>>()
        .join("\n")
}

fn deploy_page_entry(page: &str) -> String {
    let (_, after_heading) = page
        .split_once("### `vibe deploy`")
        .unwrap_or_else(|| panic!("site/content/commands.md has no `vibe deploy` heading"));
    let (_, after_fence) = after_heading
        .split_once("```text\n")
        .unwrap_or_else(|| panic!("site/content/commands.md has no deploy help block"));
    let (entry, _) = after_fence
        .split_once("\n```")
        .unwrap_or_else(|| panic!("site/content/commands.md's deploy help block is not closed"));
    entry.to_owned()
}

#[test]
fn deploy_help_limits_timeout_to_preparation_and_lists_own_sending_limits() {
    let help = Machine::new().run(&["deploy", "--help"]);
    let text = help.ok_text();
    let timeout = option_block(&text, "--timeout").to_lowercase();
    assert!(
        timeout.contains("preparation"),
        "`vibe deploy --help --timeout` must name preparation:\n{timeout}"
    );
    for number in [1, 3600, 300] {
        assert!(
            holds_number(&timeout, number),
            "`vibe deploy --help --timeout` must show 1, 3600 and 300:\n{timeout}"
        );
    }
    for word in ["source", "static", "version"] {
        assert!(
            timeout.contains(word),
            "`vibe deploy --help --timeout` must name {word}'s separate limits:\n{timeout}"
        );
    }
    assert!(
        !squashed(&text)
            .to_lowercase()
            .contains("sending the version has its own end"),
        "`vibe deploy --help` retains the stale single-Version timeout claim"
    );
}

#[test]
fn commands_page_deploy_entry_matches_captured_vibe_deploy_help() {
    let help = Machine::new().run(&["deploy", "--help"]).ok_text();
    let page = read_repository_file("site/content/commands.md");
    let entry = deploy_page_entry(&page);
    assert_eq!(
        trimmed(&entry),
        trimmed(&help),
        "site/content/commands.md's `vibe deploy` entry does not match `vibe deploy --help`; \
         regenerate it with site/scripts/capture-commands.sh <a built vibe>"
    );
}

#[test]
fn deployment_docs_explain_the_limits_static_checks_and_mapping_fallback() {
    let output = Machine::new()
        .run_with_env(
            &["docs", "deployment", "--json"],
            &[("PATH", "/no-such-bin")],
        )
        .ok_json();
    let body = output["topics"][0]["body"]
        .as_str()
        .filter(|body| !body.trim().is_empty())
        .expect("the deployment topic must have a body");
    let text = squashed(body).to_lowercase();

    assert!(
        text.contains("--timeout") && text.contains("preparation"),
        "deployment docs must explain preparation-only --timeout"
    );
    for phrase in ["5 seconds", "30 seconds", "120 seconds", "10 seconds"] {
        assert!(
            text.contains(phrase),
            "deployment docs must state the exact bound {phrase:?}"
        );
    }
    for token in [
        "project-file",
        "sha-256",
        "project root",
        "bundle_line",
        "bundle_column",
        "migrations",
    ] {
        assert!(text.contains(token), "deployment docs must name {token:?}");
    }
    assert!(
        text.contains("at most") && text.contains("plus one byte"),
        "deployment docs must say the initial hash reads at most the recorded size plus one byte"
    );
    assert!(
        text.contains("exactly the recorded size"),
        "deployment docs must say the initial hash accepts only the exact recorded length"
    );
}

#[test]
fn deployment_docs_do_not_describe_a_platform_external_git_destination() {
    let output = Machine::new()
        .run_with_env(
            &["docs", "deployment", "--json"],
            &[("PATH", "/no-such-bin")],
        )
        .ok_json();
    let body = output["topics"][0]["body"]
        .as_str()
        .filter(|body| !body.trim().is_empty())
        .expect("the deployment topic must have a body");
    let text = squashed(body).to_lowercase();
    for stale in [
        "external_push_may_remain",
        "vibe-external-ref-update",
        "vibe_git_bindings",
        "external-git-publication",
        "external git host controls",
        "external host controls access",
    ] {
        assert!(
            !text.contains(stale),
            "deployment docs still describe a platform external Git destination ({stale:?})"
        );
    }
}
