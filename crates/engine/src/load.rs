//! What the load of a bundle ended with, read from what the runtime said
//! (blackbox/CONTRACT.md, "A Version is made only of a bundle that loads"):
//! the reason, the error with the stack's lines the bundle's, and where in
//! the bundle it is.

use openworkers_core::TerminationReason;
use vibe_protocol::boundary::{LoadLimit, NotLoaded, Place, Thrown, UNCAUGHT_BYTES};

use openworkers_runtime_v8::v8_helpers::FRAMES_PAST_BOUND;

use crate::glue;

/// What the runtime ends the text of a script that did not compile with
/// (vendor/VENDORED.md, Patch 55).
const COMPILING: &str = " (compiling)";

/// Where a frame of a stack names the script: what follows the `<` of
/// `<anonymous>:<line>:<column>`.
const SCRIPT: &str = "anonymous>:";

/// The script's lines that are the Application's code: the first line (after
/// the prelude's columns) to the last of `code`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Bundle {
    /// The code's last line in the script.
    last_line: u64,
    /// The columns of the script's first line before the code's.
    offset: u64,
}

impl Bundle {
    /// The lines of `code` in the script `glue` makes of it.
    pub(crate) fn of(code: &str) -> Self {
        let breaks = u64::try_from(code.matches('\n').count()).unwrap_or(u64::MAX);
        Self {
            last_line: breaks.saturating_add(1),
            offset: glue::first_line_offset(),
        }
    }

    /// The place in the bundle of the script's `line` and `column`, when it
    /// is in the bundle (not the prelude's, not the epilogue's).
    fn place(self, line: u64, column: u64) -> Option<Place> {
        if line == 0 || line > self.last_line {
            return None;
        }
        if line == 1 {
            let column = column.checked_sub(self.offset).filter(|c| *c > 0)?;
            return Some(Place { line, column });
        }
        Some(Place { line, column })
    }
}

/// Why a bundle whose load the runtime ended with `reason` did not load.
pub(crate) fn not_loaded(reason: &TerminationReason, bundle: Bundle) -> NotLoaded {
    match reason {
        TerminationReason::CpuTimeLimit | TerminationReason::MaxIterationsReached => {
            NotLoaded::NotFinished(LoadLimit::Cpu)
        }
        TerminationReason::WallClockTimeout => NotLoaded::NotFinished(LoadLimit::Time),
        TerminationReason::MemoryLimit => NotLoaded::NotFinished(LoadLimit::Memory),
        TerminationReason::Exception(text) => thrown(text, bundle),
        TerminationReason::InitializationError(_)
        | TerminationReason::Terminated
        | TerminationReason::Aborted
        | TerminationReason::Other(_) => NotLoaded::NotFinished(LoadLimit::Fault),
    }
}

/// The text the runtime read of an error, and the frames it put after a
/// stack longer than [`UNCAUGHT_BYTES`] (vendor/VENDORED.md, patch 63): such
/// a stack was read to that bound and a character, so its frames were not in
/// what was read, and the runtime read them from the stack's end, with the
/// place V8's message object gives last. Only the last mark counts, and only
/// past the bound, where the code's own text cannot reach.
fn read_back(text: &str) -> (&str, Option<&str>) {
    if text.len() <= UNCAUGHT_BYTES {
        return (text, None);
    }
    match text.rsplit_once(FRAMES_PAST_BOUND) {
        Some((error, frames)) if error.len() > UNCAUGHT_BYTES => (error, Some(frames)),
        _ => (text, None),
    }
}

/// What a load that threw `text` (the error's stack, or its text) ended with.
fn thrown(text: &str, bundle: Bundle) -> NotLoaded {
    if text == glue::NO_HANDLER {
        return NotLoaded::NoHandler;
    }
    let (text, frames_past) = read_back(text);
    if let Some(compiled) = text.strip_suffix(COMPILING) {
        let at = compiled
            .lines()
            .last()
            .and_then(frame_place)
            .and_then(|at| bundle.place(at.line, at.column));
        return NotLoaded::SyntaxError(Thrown {
            error: refused_error(compiled, bundle),
            place: at,
        });
    }
    let frames = match frames_past {
        Some(frames) => frames.lines().skip(1),
        None => text.lines().skip(1),
    };
    let at = frames
        .filter_map(frame_place)
        .find_map(|at| bundle.place(at.line, at.column));
    let thrown = Thrown {
        error: refused_error(text, bundle),
        place: at,
    };
    let first = text.lines().next().unwrap_or_default();
    match first.strip_prefix("ReferenceError: ") {
        Some(message) => NotLoaded::NotDefined {
            name: message
                .strip_suffix(" is not defined")
                .filter(|name| name.len() <= NAME_BYTES)
                .map(str::to_owned),
            thrown,
        },
        None => NotLoaded::Threw(thrown),
    }
}

/// The script's line and column a frame of a stack names (`at f
/// (<anonymous>:3:9)`, `at <anonymous>:1:7`).
fn frame_place(frame: &str) -> Option<Place> {
    let frame = frame.trim_start();
    if !frame.starts_with("at ") {
        return None;
    }
    let start = frame.find(SCRIPT)?;
    let rest = frame.get(start.saturating_add(SCRIPT.len())..)?;
    let line = leading_number(rest)?;
    let rest = rest.trim_start_matches(|c: char| c.is_ascii_digit());
    let column = leading_number(rest.strip_prefix(':')?)?;
    Some(Place { line, column })
}

/// The number `text` begins with.
fn leading_number(text: &str) -> Option<u64> {
    let digits = text.len() - text.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    text.get(..digits)?.parse().ok()
}

/// The longest name a `load-not-defined` says (blackbox/CONTRACT.md: at
/// most 256 bytes, null otherwise). The message is read on one line, which
/// may be the whole error, so a longer name is never copied.
const NAME_BYTES: usize = 256;

/// What a frame in the platform's own code around the bundle (the prelude
/// on the script's first line, the epilogue after the bundle) says in place
/// of `<anonymous>:<line>:<column>` (blackbox/CONTRACT.md, "A Version is made
/// only of a bundle that loads"): no place the bundle does not have, so
/// `at start (platform code)`, and `at platform code` with no function name.
const PLATFORM: &str = "platform code";

/// An error of the Application's code as it is shown, in a load's refusal
/// and in a request's `uncaught` alike: `text` (the runtime's, or what the
/// prelude reported) with the frames of the bundle's first line given the
/// bundle's columns, a frame in the platform's own code saying
/// [`PLATFORM`], the compiler's mark not shown. Not cut here: the caller
/// cuts it at [`UNCAUGHT_BYTES`]. A text longer than that was read out of
/// the engine to that bound and a character (vendor/VENDORED.md, patch 63):
/// its last line is cut short, and is kept as it was written, since a frame
/// cut short names no place.
pub(crate) fn shown(text: &str, bundle: Bundle) -> String {
    let (text, _) = read_back(text);
    let text = text.strip_suffix(COMPILING).unwrap_or(text);
    let last_cut =
        (text.len() > UNCAUGHT_BYTES).then(|| text.split('\n').count().saturating_sub(1));
    let mut out = String::with_capacity(text.len());
    for (n, line) in text.split('\n').enumerate() {
        if n > 0 {
            out.push('\n');
        }
        let framed = (n > 0 && last_cut != Some(n))
            .then(|| frame_place(line))
            .flatten();
        let Some(at) = framed else {
            out.push_str(line);
            continue;
        };
        let written = format!("{SCRIPT}{}:{}", at.line, at.column);
        let Some(start) = line.find(&written) else {
            out.push_str(line);
            continue;
        };
        let end = start.saturating_add(written.len());
        let (before, after) = (line.get(..start), line.get(end..));
        let (Some(before), Some(after)) = (before, after) else {
            out.push_str(line);
            continue;
        };
        match bundle.place(at.line, at.column) {
            Some(place) => {
                out.push_str(before);
                out.push_str(&format!("{SCRIPT}{}:{}", place.line, place.column));
            }
            None => {
                // The bracket that opens the script's name goes with it.
                let opening = start
                    .checked_sub(1)
                    .and_then(|at| before.get(at..))
                    .filter(|bracket| bracket.bytes().all(|b| b.is_ascii_punctuation()));
                out.push_str(match opening {
                    Some(bracket) => before.strip_suffix(bracket).unwrap_or(before),
                    None => before,
                });
                out.push_str(PLATFORM);
            }
        }
        out.push_str(after);
    }
    out
}

/// A refused load's error: [`shown`], cut to [`UNCAUGHT_BYTES`] before it
/// leaves the engine process.
fn refused_error(text: &str, bundle: Bundle) -> String {
    let mut error = shown(text, bundle);
    // The one cut of a line's text (the record of a load says no
    // `truncated`: its `error` is the refusal's).
    vibe_protocol::boundary::cut_line(&mut error, UNCAUGHT_BYTES);
    error
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bundle(lines: u64) -> Bundle {
        Bundle {
            last_line: lines,
            offset: 100,
        }
    }

    #[test]
    fn a_frame_names_its_line_and_column() {
        assert_eq!(
            frame_place("    at f (<anonymous>:3:9)"),
            Some(Place { line: 3, column: 9 })
        );
        assert_eq!(
            frame_place("    at <anonymous>:1:107"),
            Some(Place {
                line: 1,
                column: 107
            })
        );
        assert_eq!(frame_place("    at JSON.parse (<anonymous>)"), None);
        assert_eq!(frame_place("Error: <anonymous>:1:2"), None);
    }

    #[test]
    fn the_first_frame_in_the_bundle_is_the_place_and_the_first_line_is_shifted() {
        let text =
            "Error: x\n    at install (<anonymous>:1:50)\n    at get default (<anonymous>:1:105)";
        let NotLoaded::Threw(thrown) = thrown(text, bundle(3)) else {
            panic!("threw")
        };
        assert_eq!(thrown.place, Some(Place { line: 1, column: 5 }));
        assert!(
            thrown.error.ends_with("(<anonymous>:1:5)"),
            "{}",
            thrown.error
        );
        assert!(
            thrown.error.contains("at install (platform code)\n"),
            "a frame in the prelude says no place: {}",
            thrown.error
        );
    }

    #[test]
    fn a_request_s_error_is_shown_as_a_load_s() {
        let text = "Error: <anonymous>:1:150 stays\n    at f (<anonymous>:1:150)\n    at start (<anonymous>:1:20)\n    at <anonymous>:4:1";
        assert_eq!(
            shown(text, bundle(3)),
            "Error: <anonymous>:1:150 stays\n    at f (<anonymous>:1:50)\n    at start (platform code)\n    at platform code"
        );
        assert_eq!(
            shown(
                "SyntaxError: x\n    at <anonymous>:2:3 (compiling)",
                bundle(3)
            ),
            "SyntaxError: x\n    at <anonymous>:2:3"
        );
    }

    #[test]
    fn a_frame_of_the_epilogue_is_not_in_the_bundle() {
        let text = "Error: x\n    at <anonymous>:4:2";
        let NotLoaded::Threw(thrown) = thrown(text, bundle(3)) else {
            panic!("threw")
        };
        assert_eq!(thrown.place, None);
        assert_eq!(thrown.error, "Error: x\n    at platform code");
    }

    #[test]
    fn a_reference_error_names_the_name() {
        let text = "ReferenceError: WebSocket is not defined\n    at <anonymous>:2:1";
        let NotLoaded::NotDefined { thrown, name } = thrown(text, bundle(3)) else {
            panic!("not defined")
        };
        assert_eq!(name.as_deref(), Some("WebSocket"));
        assert_eq!(thrown.place, Some(Place { line: 2, column: 1 }));
    }

    #[test]
    fn a_compile_failure_is_a_syntax_error_at_its_place() {
        let text = "SyntaxError: Unexpected token 'export'\n    at <anonymous>:1:101 (compiling)";
        let NotLoaded::SyntaxError(thrown) = thrown(text, bundle(1)) else {
            panic!("syntax")
        };
        assert_eq!(thrown.place, Some(Place { line: 1, column: 1 }));
        assert_eq!(
            thrown.error,
            "SyntaxError: Unexpected token 'export'\n    at <anonymous>:1:1"
        );
        let NotLoaded::Threw(_) = thrown_of("SyntaxError: x\n    at <anonymous>:1:101") else {
            panic!("a SyntaxError thrown by the code is load-threw")
        };
    }

    fn thrown_of(text: &str) -> NotLoaded {
        thrown(text, bundle(1))
    }

    #[test]
    fn the_error_leaves_the_engine_cut_to_its_bound() {
        let text = format!("Error: {}\n    at <anonymous>:2:1", "é".repeat(20_000));
        let NotLoaded::Threw(thrown) = thrown(&text, bundle(3)) else {
            panic!("threw")
        };
        assert!(thrown.error.len() <= UNCAUGHT_BYTES);
        assert!(thrown.error.len() > UNCAUGHT_BYTES - 4);
        assert_eq!(thrown.place, Some(Place { line: 2, column: 1 }));
    }

    #[test]
    fn a_name_longer_than_256_bytes_is_none() {
        let named = |name: &str| {
            let text = format!("ReferenceError: {name} is not defined\n    at <anonymous>:2:1");
            let NotLoaded::NotDefined { name, .. } = thrown(&text, bundle(3)) else {
                panic!("not defined")
            };
            name
        };
        assert_eq!(named(&"x".repeat(256)), Some("x".repeat(256)));
        assert_eq!(named(&"x".repeat(257)), None);
        assert_eq!(named(&"x".repeat(10_000_000)), None);
    }

    #[test]
    fn the_glue_s_no_handler_is_no_handler() {
        assert!(matches!(
            thrown(glue::NO_HANDLER, bundle(1)),
            NotLoaded::NoHandler
        ));
    }
}
