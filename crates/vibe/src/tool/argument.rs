//! The words that refuse a command-line argument: what the tool's value
//! parsers give clap, which prints them as `error: invalid value '..' for
//! '..': <the words>` (exit code `2`).

use crate::outbound::{EntryProblem, problem_words};

/// The sentence that refuses a name that is not an Application's: said by
/// the two parsers that read one.
pub(super) const NOT_AN_APPLICATION_NAME: &str = "not an Application's name: 1 to 63 lower-case letters, digits and hyphens, not starting or ending with a hyphen, and not beginning with xn--";

/// Why a command-line value is refused. A sentence with parts has a variant;
/// the others are `Fixed`, said at the parser that refuses. It is for a
/// person and nobody compares it.
#[derive(Debug, thiserror::Error)]
pub(super) enum Rejected {
    /// A fixed sentence.
    #[error("{0}")]
    Fixed(&'static str),
    #[error("use 1 to {most} bytes without control characters")]
    StandInValue { most: usize },
    #[error(
        "that name is one of the platform's own ({}): choose another",
        crate::origin::reserved_names_text()
    )]
    ReservedApplicationName,
    #[error("must be 1 to {most} bytes")]
    EntryLength { most: usize },
    #[error("{}", problem_words(*.problem))]
    NotAnEntry { problem: EntryProblem },
    #[error("not a host: at most {most} bytes")]
    HostTooLong { most: usize },
    #[error("not a migration's name: use 1 to {most} lower-case letters, digits and _")]
    NotAMigrationName { most: usize },
    #[error(
        "{name} is the tool's own: Host, Content-Length and every x-vm- header are set by vibe request"
    )]
    HeaderIsTheTools { name: String },
    #[error("not a limit: the limits are {}", crate::limits::LimitName::listed())]
    NotALimit,
}

#[cfg(test)]
mod tests {
    use super::Rejected;
    use crate::outbound::EntryProblem;

    /// The sentences with parts are those of the HEAD parsers (the others
    /// are pinned beside the parser that says them).
    #[test]
    fn each_sentence_with_parts_is_the_one_the_parsers_gave() {
        let cases: Vec<(Rejected, String)> = vec![
            (Rejected::StandInValue { most: 256 }, "use 1 to 256 bytes without control characters".into()),
            (Rejected::ReservedApplicationName, format!("that name is one of the platform's own ({}): choose another", crate::origin::reserved_names_text())),
            (Rejected::EntryLength { most: 256 }, "must be 1 to 256 bytes".into()),
            (Rejected::HostTooLong { most: 300 }, "not a host: at most 300 bytes".into()),
            (Rejected::NotAMigrationName { most: 100 }, "not a migration's name: use 1 to 100 lower-case letters, digits and _".into()),
            (Rejected::HeaderIsTheTools { name: "host".into() }, "host is the tool's own: Host, Content-Length and every x-vm- header are set by vibe request".into()),
            (Rejected::Fixed("a sentence"), "a sentence".into()),
            (
                Rejected::NotAnEntry { problem: EntryProblem::Port },
                "the port is not a number from 1 to 65535: an entry is a host — a name such as api.example.com, a name with a port such as api.example.com:8443, a wildcard such as *.example.com, or an address such as 203.0.113.7 or [2001:db8::7], with or without a port".into(),
            ),
        ];
        for (rejected, expected) in cases {
            assert_eq!(rejected.to_string(), expected);
        }
    }
}
