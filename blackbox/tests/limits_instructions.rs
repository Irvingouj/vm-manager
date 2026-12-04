//! The instruction file of a new project says what the limits are
//! (CONTRACT.md, "Limits per request: The instruction file"): in a few
//! lines, that a request has limits, that `vibe limits` prints them for the
//! installation, what the code sees at each (`kind: "limit"` with its word
//! for a call; the request ended for CPU, time, memory or the response's
//! size), and that the logs' `limits` say which was reached. As
//! `outbound_instructions.rs` reads it for "Outbound calls".
//!
//! Red now: the template's `AGENTS.md` says nothing of the limits.

use blackbox::project::{new_project, paragraphs, squashed, vm_commands_in};
use blackbox::tool::Machine;

#[test]
fn agents_md_says_in_a_few_lines_what_a_request_s_limits_are() {
    let machine = Machine::new();
    let dir = machine.root().join("limits-notes");
    new_project(&machine, "limits-notes", &dir);
    let text = std::fs::read_to_string(dir.join("AGENTS.md")).unwrap();
    assert!(
        vm_commands_in(&text).iter().any(|c| c == "limits"),
        "expected AGENTS.md to name `vibe limits` in code\n{text}"
    );
    let rule = paragraphs(&text)
        .into_iter()
        .find(|p| p.contains("vibe limits"))
        .unwrap_or_else(|| panic!("expected a paragraph that names `vibe limits`\n{text}"));
    let flat = squashed(&rule);
    let lower = flat.to_lowercase();
    for (words, why) in [
        ("vibe limits", "the command that prints them"),
        ("limit", "the `kind` of a call's answer"),
        ("limits", "the logs' member"),
    ] {
        assert!(
            flat.contains(words),
            "expected the paragraph to have {words:?} ({why}), got\n{rule}"
        );
    }
    for (words, why) in [
        ("cpu", "the request ended for CPU"),
        ("time", "for time"),
        ("memory", "for memory"),
        ("size", "for the response's size"),
        ("log", "that the logs say which was reached"),
    ] {
        assert!(
            lower.contains(words),
            "expected the paragraph to say {words:?} ({why}), got\n{rule}"
        );
    }
    assert!(
        rule.lines().count() <= 14,
        "expected a few lines (at most 14, as the outbound paragraph), got {} lines\n{rule}",
        rule.lines().count()
    );
}
