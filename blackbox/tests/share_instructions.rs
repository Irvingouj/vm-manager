//! The instruction file of a new project says what an Application's share
//! is (CONTRACT.md, "Resources and Grants in full: The instruction file",
//! stage four): all its requests together have at most 128 file bodies open
//! and 64 outbound calls under way at once and at most 64 MiB in the
//! arguments of calls not yet answered; an operation past that waits about
//! 5 seconds and fails `unavailable`; the cure is in the code: read a body
//! to its end or `cancel()` it, and do not keep bodies or answers open
//! longer than the work needs.
//!
//! Stage C of "Limits per request" adds three shares ("An Application's
//! share of what the program holds": `requests`, `operations`, `results`),
//! which the paragraph names in a sentence: the requests served at once (a
//! quarter of the program's room, which depends on the machine's cores, so
//! no fixed number), 64 operations under way on databases and Storage, and
//! 64 MiB of statements' results held at once. The file stays within its
//! 120 lines. Red now: the paragraph names the first three shares only.

use blackbox::project::{new_project, paragraphs, squashed};
use blackbox::tool::Machine;

#[test]
fn agents_md_has_a_paragraph_on_an_applications_share_of_bodies_calls_and_arguments() {
    let machine = Machine::new();
    let dir = machine.root().join("share-notes");
    new_project(&machine, "share-notes", &dir);
    let text = std::fs::read_to_string(dir.join("AGENTS.md")).unwrap();
    let rule = paragraphs(&text)
        .into_iter()
        .find(|p| p.contains("128") && p.contains("64"))
        .unwrap_or_else(|| {
            panic!(
                "expected a paragraph that names the 128 file bodies and the 64 calls of an Application\n{text}"
            )
        });
    let flat = squashed(&rule);
    let lower = flat.to_lowercase();
    for (words, why) in [
        ("128", "128 file bodies open"),
        ("64 outbound calls", "64 outbound calls under way"),
        (
            "64 MiB",
            "64 MiB in the arguments of calls not yet answered",
        ),
        ("5 seconds", "the wait of about 5 seconds"),
        ("unavailable", "that the operation then fails `unavailable`"),
        ("cancel()", "that a body is read to its end or cancelled"),
    ] {
        assert!(
            flat.contains(words),
            "expected the paragraph to have {words:?} ({why}), got\n{rule}"
        );
    }
    for (words, why) in [
        ("application", "that the share is an Application's"),
        ("file bod", "that it is about file bodies"),
        ("at once", "that the numbers are for what is open at once"),
        ("requests", "that all its requests count together"),
        ("end", "that a body is read to its end"),
    ] {
        assert!(
            lower.contains(words),
            "expected the paragraph to say {words:?} ({why}), got\n{rule}"
        );
    }
    assert!(
        lower.contains("together") || lower.contains("all its requests"),
        "expected the paragraph to say that an Application's requests count together, got\n{rule}"
    );
    // The three shares of stage C, each in a sentence of the paragraph.
    let sentences: Vec<String> = lower.split(". ").map(str::to_owned).collect();
    for (needs, why) in [
        (
            &["64", "operations"][..],
            "the 64 operations under way on databases and Storage",
        ),
        (
            &["64 mib", "result"][..],
            "the 64 MiB of results held at once",
        ),
    ] {
        assert!(
            sentences
                .iter()
                .any(|s| needs.iter().all(|word| s.contains(word))),
            "expected a sentence of the paragraph with {needs:?} ({why}), got\n{rule}"
        );
    }
    assert!(
        sentences
            .iter()
            .any(|s| s.contains("requests at once") || s.contains("served at once")),
        "expected a sentence of the paragraph on the requests an Application has served at once (\"requests at once\" or \"served at once\"), got\n{rule}"
    );
    let lines = text.lines().count();
    assert!(
        lines <= 120,
        "expected AGENTS.md within its 120 lines, it has {lines}"
    );
}
