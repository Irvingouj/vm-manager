//! The script a request's context runs: the platform's glue
//! (`prelude.js`), the Application's script, then the line that hands the
//! Application's handler to the glue.

use std::sync::LazyLock;

/// `prelude.js` as one line, so that the Application's script keeps its
/// line numbers in stacks: comment lines dropped, the rest joined with
/// spaces (every statement in it ends with a semicolon).
fn prelude() -> String {
    include_str!("prelude.js")
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with("//"))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Run once the Application's script has run to its end; it never runs if
/// the script throws while loading.
const EPILOGUE: &str = "__vm_platform_glue_5c1e.install();";

/// The epilogue of a load (blackbox/CONTRACT.md, "A Version is made only of
/// a bundle that loads"): the handler taken and looked for as a request
/// does, and none thrown as [`NO_HANDLER`].
const LOAD_EPILOGUE: &str = "__vm_platform_glue_5c1e.check();";

/// What the load's epilogue throws when a request would find no handler
/// (`prelude.js`, `check`).
pub const NO_HANDLER: &str = "__vm_platform_glue_5c1e: no handler";

static PRELUDE: LazyLock<String> = LazyLock::new(prelude);

/// The whole script for one context, around the Application's `code`.
pub fn script(code: &str) -> String {
    wrapped(code, EPILOGUE)
}

/// The script of a load: the same, with the load's epilogue.
pub fn load_script(code: &str) -> String {
    wrapped(code, LOAD_EPILOGUE)
}

fn wrapped(code: &str, epilogue: &str) -> String {
    let prelude: &str = &PRELUDE;
    let mut script = String::with_capacity(prelude.len() + code.len() + epilogue.len() + 4);
    script.push_str(prelude);
    script.push(' ');
    script.push_str(code);
    // A last line comment or a missing semicolon in the Application's
    // script must not swallow or join the epilogue.
    script.push_str("\n;");
    script.push_str(epilogue);
    script
}

/// How many columns of the script's first line come before the
/// Application's code: its line 1 is the script's, from the column after.
pub fn first_line_offset() -> u64 {
    let prelude: &str = &PRELUDE;
    u64::try_from(prelude.len())
        .unwrap_or(u64::MAX)
        .saturating_add(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_prelude_is_one_line() {
        assert!(!prelude().contains('\n'));
    }

    #[test]
    fn the_application_s_first_column_is_after_the_offset() {
        let script = load_script("abc");
        let offset = usize::try_from(first_line_offset()).unwrap();
        assert_eq!(script.get(offset..offset + 3), Some("abc"));
    }

    #[test]
    fn the_application_starts_on_the_first_line() {
        let script = script("a;\nb;");
        let mut lines = script.lines();
        assert!(lines.next().is_some_and(|l| l.ends_with(" a;")));
        assert_eq!(lines.next(), Some("b;"));
    }
}
